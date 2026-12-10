//! A Borax node for the ESP32-P4.
//!
//! This is the same node as `borax-runtime`, built from the same crates, with
//! the parts a microcontroller needs swapped in:
//!
//! | part | desktop | here |
//! |---|---|---|
//! | storage | sled | [`store`]: the NVS flash partition |
//! | identity | key file | [`identity`]: an eFuse key, or a key in NVS |
//! | network | rust-libp2p | the `lite` stack over [`socket`] |
//! | clock | system time | system time, set by SNTP in [`wifi`] |
//! | settings | command line | [`config`]: build-time environment |
//!
//! Everything else, from block validation to sync to fork choice, is the
//! shared code in `borax-core` and `borax-node`.

pub mod config;
pub mod identity;
pub mod platform;
pub mod socket;
pub mod store;
pub mod wifi;

use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::thread;

use borax_core::crypto::Identity;
use borax_core::hex;
use borax_network::hello::{LocalNode, PeerRole};
use borax_network::lite::{LiteConfig, LiteNetwork};
use borax_node::config::NodeConfig;
use borax_node::engine::NodeEngine;
use borax_node::runner::{self, NodeChannels};
use esp_idf_hal::peripherals::Peripherals;
use esp_idf_hal::task::block_on;
use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_svc::sys::EspError;
use futures::future::{self, Either};

use crate::config::Config;
use crate::identity::DeviceIdentity;
use crate::platform::EspPlatform;
use crate::store::NvsStore;

/// The node and the network stack run on one thread with this much stack.
/// Block validation and the Noise handshake are the deep call chains.
const NODE_STACK_SIZE: usize = 96 * 1024;
const CHANNEL_DEPTH: usize = 16;

/// Why the node could not start or stopped.
#[derive(Debug)]
pub enum Error {
    Config(&'static str),
    Esp(EspError),
    Identity(&'static str),
    Node(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(message) => write!(f, "configuration: {message}"),
            Self::Esp(error) => write!(f, "ESP-IDF: {error}"),
            Self::Identity(message) => write!(f, "identity: {message}"),
            Self::Node(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for Error {}

/// Brings the device up and runs the node. Returns only on failure.
pub fn run() -> Result<(), Error> {
    // The main task's stack is small; do the work on a thread sized for it.
    thread::Builder::new()
        .name("node".into())
        .stack_size(NODE_STACK_SIZE)
        .spawn(|| block_on(node()))
        .map_err(|error| Error::Node(format!("could not start the node thread: {error}")))?
        .join()
        .map_err(|_| Error::Node("the node thread panicked".into()))?
}

async fn node() -> Result<(), Error> {
    let config = Config::from_build_env()?;
    let peripherals = Peripherals::take().map_err(Error::Esp)?;
    let sys_loop = EspSystemEventLoop::take().map_err(Error::Esp)?;
    let nvs = EspDefaultNvsPartition::take().map_err(Error::Esp)?;

    // Both must outlive the node, so they are held until the end.
    let station = wifi::connect(
        peripherals.modem,
        sys_loop,
        nvs.clone(),
        config.wifi_ssid,
        config.wifi_password,
    )
    .await?;
    let _sntp = wifi::sync_clock().await?;

    let identity = DeviceIdentity::load(nvs.clone())?;
    log::info!(
        "chain address {}",
        hex::encode(&identity.public_key_bytes())
    );

    let node_config = NodeConfig {
        produce_blocks: config.validator,
        ..NodeConfig::embedded()
    };
    let local = LocalNode {
        max_frame_len: node_config.max_frame_len,
        max_blocks_per_response: node_config.max_blocks_per_response,
        ..LocalNode::new(config.genesis.block().hash(), PeerRole::Node)
    };

    // The network: the lite stack, dialling the configured peers. If the
    // device listens, it tells other nodes the address Wi-Fi gave it, so
    // that nodes it has never been told about can find it.
    let advertise = match config.listen_port {
        Some(port) => {
            let ip = station
                .wifi()
                .sta_netif()
                .get_ip_info()
                .map_err(Error::Esp)?
                .ip;
            vec![SocketAddr::new(IpAddr::V4(ip), port)]
        }
        None => Vec::new(),
    };
    let lite_config = LiteConfig {
        dial: config.resolve_peers(),
        advertise,
        ..LiteConfig::default()
    };
    if lite_config.dial.is_empty() {
        log::warn!("no peers configured (BORAX_PEERS); the node will only accept connections");
    }
    let mut network = LiteNetwork::new(EspPlatform, &identity, local, lite_config)
        .map_err(|error| Error::Node(format!("network: {error}")))?;
    if let Some(port) = config.listen_port {
        let incoming = socket::listen(port)
            .map_err(|error| Error::Node(format!("could not listen on port {port}: {error}")))?;
        network = network.with_incoming(incoming);
        log::info!("listening on port {port} as {}", network.peer_id());
    }

    // The node: the shared engine on NVS storage.
    let store = NvsStore::open(nvs).map_err(Error::Esp)?;
    let engine = NodeEngine::new(
        &config.genesis,
        Box::new(store),
        Box::new(identity),
        node_config,
    )
    .map_err(|error| Error::Node(format!("could not open the chain: {error:?}")))?;

    let (network_commands, driver_commands) = async_channel::bounded(CHANNEL_DEPTH);
    let (driver_events, network_events) = async_channel::bounded(CHANNEL_DEPTH);
    // Nothing on the device submits transactions or asks the node to stop.
    let (_local, local_commands) = async_channel::bounded(1);
    let channels = NodeChannels {
        network_events,
        network_commands,
        local_commands,
        notifications: None,
    };

    // Two futures, one thread: whichever finishes first ends the node.
    let network = Box::pin(network.run(driver_commands, driver_events));
    let node = Box::pin(runner::run(engine, EspPlatform, channels));
    match future::select(network, node).await {
        Either::Left((result, _)) => Err(Error::Node(match result {
            Ok(()) => "the network stopped".into(),
            Err(error) => format!("the network stopped: {error}"),
        })),
        Either::Right((result, _)) => Err(Error::Node(match result {
            Ok(()) => "the node stopped".into(),
            Err(error) => format!("the node stopped: {error}"),
        })),
    }
}
