//! A Borax node for the ESP32-P4.
//!
//! This is the same node as `borax-runtime`, built from the same crates, with
//! the parts a microcontroller needs swapped in:
//!
//! | part | desktop | here |
//! |---|---|---|
//! | storage | sled | [`store`]: the NVS flash partition |
//! | identity | key file | [`identity`]: an eFuse key, or a key in NVS |
//! | network | rust-libp2p, optionally iroh | iroh, with the TLS backend in [`crypto`] |
//! | clock | system time | system time, set by SNTP in [`wifi`] |
//! | settings | command line | [`config`]: build-time environment |
//!
//! Everything else, from block validation to sync to fork choice, is the
//! shared code in `borax-core` and `borax-node`.

pub mod config;
pub mod crypto;
pub mod diagnostics;
pub mod dns;
pub mod identity;
pub mod platform;
pub mod store;
pub mod wifi;

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::thread;

use borax_core::crypto::Identity;
use borax_core::hex;
use borax_network::hello::{LocalNode, PeerRole};
use borax_network::iroh::{Endpoint, IrohConfig, IrohNetwork, Reach};
use borax_network::wire::ALPN;
use borax_node::config::NodeConfig;
use borax_node::engine::NodeEngine;
use borax_node::runner::{self, NodeChannels};
use esp_idf_hal::peripherals::Peripherals;
use esp_idf_hal::task::block_on;
use esp_idf_svc::eventloop::EspSystemEventLoop;
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_svc::sys::{self, EspError};
use futures::future::{self, Either};
use iroh::dns::DnsResolver;
use iroh::endpoint::presets;

use crate::config::Config;
use crate::diagnostics::Diagnostics;
use crate::identity::DeviceIdentity;
use crate::platform::EspPlatform;
use crate::store::NvsStore;
/// The node and the network stack run on one thread with this much stack.
/// Block validation and the QUIC handshake are the deep call chains.
const NODE_STACK_SIZE: usize = 96 * 1024;
/// Stack of the one extra thread Tokio keeps for blocking calls, which
/// here are only name lookups.
const BLOCKING_STACK_SIZE: usize = 8 * 1024;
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
    // Tokio wakes its event loop through an eventfd. ESP-IDF has those,
    // but only once the driver for them is registered.
    let eventfd = sys::esp_vfs_eventfd_config_t { max_fds: 5 };
    // SAFETY: called once, before anything uses an eventfd, with a valid
    // configuration that the call copies.
    sys::esp!(unsafe { sys::esp_vfs_eventfd_register(&eventfd) }).map_err(Error::Esp)?;

    // The main task's stack is small; do the work on a thread sized for it.
    thread::Builder::new()
        .name("node".into())
        .stack_size(NODE_STACK_SIZE)
        .spawn(start)
        .map_err(|error| Error::Node(format!("could not start the node thread: {error}")))?
        .join()
        .map_err(|_| Error::Node("the node thread panicked".into()))?
}

fn start() -> Result<(), Error> {
    let mut config = Config::from_build_env()?;
    let peripherals = Peripherals::take().map_err(Error::Esp)?;
    let sys_loop = EspSystemEventLoop::take().map_err(Error::Esp)?;
    let nvs = EspDefaultNvsPartition::take().map_err(Error::Esp)?;

    // Wi-Fi and the clock use ESP-IDF's own timers and need no runtime.
    let mut station = block_on(wifi::connect(
        peripherals.modem,
        sys_loop,
        nvs.clone(),
        config.wifi_ssid,
        config.wifi_password,
    ))?;
    loop {
        let (address, sntp) = block_on(wifi::sync_clock(&mut station))?;

        // iroh needs Tokio. One thread is enough, and all the device can
        // afford: every thread has its own stack.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .thread_stack_size(BLOCKING_STACK_SIZE)
            .build()
            .map_err(|error| Error::Node(format!("could not start the runtime: {error}")))?;
        let running = Box::pin(node(config, nvs.clone(), IpAddr::V4(address)));
        let monitor = Box::pin(wifi::monitor(&mut station, sntp, address));
        match runtime.block_on(future::select(running, monitor)) {
            Either::Left((result, _)) => return result,
            Either::Right((result, _)) => result?,
        }
        // Drop all endpoint and background tasks before binding the same port.
        drop(runtime);
        config = Config::from_build_env()?;
    }
}

async fn node(config: Config, nvs: EspDefaultNvsPartition, address: IpAddr) -> Result<(), Error> {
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

    // The network: an iroh endpoint that talks to other endpoints directly.
    // The endpoint is built here rather than by `borax_network::iroh::bind`
    // because the device needs its own TLS backend and name resolver.
    let mut iroh_config = IrohConfig::new(identity::load_or_create_iroh_key(nvs.clone())?);
    iroh_config.reach = Reach::Direct;
    iroh_config.dial = config.peers;
    // iroh cannot list the network interfaces here, so tell it what to
    // give other nodes as this one's address.
    iroh_config.advertise = vec![SocketAddr::new(address, config.port).to_string()];
    if iroh_config.dial.is_empty() {
        log::warn!("no peers configured (BORAX_PEERS); the node will only accept connections");
    }
    let endpoint = Endpoint::builder(presets::Empty)
        .crypto_provider(Arc::new(crypto::provider()))
        .dns_resolver(DnsResolver::custom(dns::SystemResolver))
        .secret_key(iroh_config.secret_key.clone())
        .alpns(vec![ALPN.to_vec()])
        .bind_addr(SocketAddr::new(Ipv4Addr::UNSPECIFIED.into(), config.port))
        .map_err(|error| Error::Node(format!("could not bind port {}: {error}", config.port)))?
        .bind()
        .await
        .map_err(|error| Error::Node(format!("could not start iroh: {error}")))?;
    // The address other nodes can be given to dial this one.
    for socket in endpoint.bound_sockets() {
        if socket.is_ipv4() {
            log::info!(
                "iroh address {}@{}",
                endpoint.id(),
                SocketAddr::new(address, socket.port())
            );
        }
    }
    let network = IrohNetwork::new(endpoint, &identity, local, iroh_config)
        .map_err(|error| Error::Node(format!("network: {error}")))?;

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
    // While the node catches up, or sets up connections in pure-Rust
    // cryptography, this thread can stay busy for seconds on end. The
    // system's idle task, which runs below every other task, then never
    // gets a turn, and the task watchdog reports it. Stand aside briefly
    // twice a second so that it does.
    tokio::spawn(async {
        loop {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    });

    tokio::spawn(async {
        loop {
            log::info!("{}", Diagnostics::capture());
            let (written, skipped) = store::take_write_sample();
            log::info!("chain blob bytes since last sample: written={written} skipped={skipped}");
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        }
    });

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
