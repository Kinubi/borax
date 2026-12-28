//! Putting a node together.
//!
//! Everything a node does lives in `borax-node`. What is left for a
//! runtime is to choose the parts and connect them:
//!
//! ```text
//!   sled ── KeyValueStore ─┐
//!   key file ── Identity ──┼─> NodeEngine ── runner::run
//!   system clock ── Platform                     │ commands / events
//!                                           MultiNetwork
//!                                            │        │
//!                                         libp2p     iroh
//! ```
//!
//! [`start`] does exactly that and nothing more. To build a different kind
//! of node (another database, another transport, an RPC server next to it)
//! copy this function and change the part you need.

use std::path::PathBuf;

use anyhow::{Context, Result, anyhow};
use async_channel::{Receiver, Sender};
use borax_core::crypto::{Identity, SoftwareIdentity};
use borax_core::genesis::Genesis;
use borax_network::hello::{LocalNode, PeerRole};
use borax_network::libp2p::{Libp2pConfig, Libp2pNetwork, Multiaddr};
use borax_network::multi::MultiNetwork;
use borax_node::config::NodeConfig;
use borax_node::engine::{NodeEngine, Notification};
use borax_node::nodestats::NodeStats;
use borax_node::runner::{self, LocalCommand, NodeChannels};
use tokio::task::JoinHandle;

use crate::keys;
use crate::platform::TokioPlatform;
use crate::store::SledStore;

/// How many messages may wait in each channel between the node and a
/// transport before the sender is made to wait.
const CHANNEL_DEPTH: usize = 256;

/// iroh settings for [`NodeOptions`].
#[cfg(feature = "iroh")]
#[derive(Debug, Clone, Default)]
pub struct IrohOptions {
    /// Endpoints to stay connected to.
    pub peers: Vec<borax_network::iroh::DialAddress>,
    /// UDP port for the iroh endpoint; chosen by the system if `None`.
    pub port: Option<u16>,
    /// Where to tell other nodes the iroh endpoint is, as `host:port`.
    pub advertise: Vec<String>,
    /// Skip the public relays and address lookup; reach peers by socket
    /// address only.
    pub direct_only: bool,
}

/// What to run.
pub struct NodeOptions {
    /// Where the database and transport keys live.
    pub data_dir: PathBuf,
    pub genesis: Genesis,
    /// The node's chain identity. Used for block production if `node`
    /// enables it, and to identify the node to its peers either way.
    pub identity: SoftwareIdentity,
    pub node: NodeConfig,
    /// libp2p addresses to accept connections on.
    pub listen: Vec<Multiaddr>,
    /// libp2p addresses of peers to stay connected to.
    pub peers: Vec<Multiaddr>,
    /// libp2p addresses to tell other nodes to reach this one at. Empty
    /// means the addresses the listeners are bound to.
    pub advertise: Vec<Multiaddr>,
    /// Also run the iroh transport.
    #[cfg(feature = "iroh")]
    pub iroh: Option<IrohOptions>,
}

impl NodeOptions {
    /// A node that follows the chain, listens nowhere and dials nobody.
    /// Set the public fields to change that.
    pub fn new(data_dir: PathBuf, genesis: Genesis, identity: SoftwareIdentity) -> Self {
        Self {
            data_dir,
            genesis,
            identity,
            node: NodeConfig::default(),
            listen: Vec::new(),
            peers: Vec::new(),
            advertise: Vec::new(),
            #[cfg(feature = "iroh")]
            iroh: None,
        }
    }
}

/// A node that has been started.
pub struct RunningNode {
    /// Submit transactions or shut the node down.
    pub commands: Sender<LocalCommand>,
    /// What the node is doing. Reading this is optional.
    pub notifications: Receiver<Notification>,
    /// libp2p addresses other nodes can dial, each ending in the peer id.
    pub listen_addrs: Vec<Multiaddr>,
    /// The iroh address other nodes can dial, if iroh is running.
    #[cfg(feature = "iroh")]
    pub iroh_addr: Option<borax_network::iroh::EndpointAddr>,
    task: JoinHandle<Result<()>>,
}

pub(crate) async fn request_stats(commands: &Sender<LocalCommand>) -> Result<NodeStats> {
    let (reply_tx, reply_rx) = async_channel::bounded(1);
    commands.send(LocalCommand::GetStats(reply_tx)).await?;
    Ok(reply_rx.recv().await?)
}

impl RunningNode {
    /// Asks the node to stop and waits until it has.
    pub async fn shutdown(self) -> Result<()> {
        let _ = self.commands.send(LocalCommand::Shutdown).await;
        self.wait().await
    }

    pub async fn stats(&self) -> Result<NodeStats> {
        request_stats(&self.commands).await
    }

    /// Waits until the node stops by itself, which it only does on error.
    pub async fn wait(self) -> Result<()> {
        self.task.await.context("the node task panicked")?
    }
}

/// Opens the database, starts the transports and runs the node in the
/// background.
pub async fn start(options: NodeOptions) -> Result<RunningNode> {
    std::fs::create_dir_all(&options.data_dir)?;

    let store =
        SledStore::open(&options.data_dir.join("db")).context("could not open the database")?;
    let local = LocalNode {
        max_frame_len: options.node.max_frame_len,
        max_blocks_per_response: options.node.max_blocks_per_response,
        ..LocalNode::new(options.genesis.block().hash(), PeerRole::Node)
    };

    // One pair of channels per transport, then MultiNetwork in front of
    // them so the engine sees a single network.
    let mut multi = MultiNetwork::new();

    let mut libp2p_config = Libp2pConfig::new(keys::load_or_create_libp2p_key(
        &options.data_dir.join("libp2p.key"),
    )?);
    libp2p_config.listen = options.listen;
    libp2p_config.dial = options.peers;
    libp2p_config.advertise = options.advertise;
    let mut libp2p = Libp2pNetwork::new(&options.identity, local.clone(), libp2p_config)?;
    let listen_addrs = libp2p.listen_addrs().await?;
    let (commands, driver_commands) = async_channel::bounded(CHANNEL_DEPTH);
    let (driver_events, events) = async_channel::bounded(CHANNEL_DEPTH);
    tokio::spawn(async move {
        if let Err(error) = libp2p.run(driver_commands, driver_events).await {
            log::error!("libp2p transport stopped: {error}");
        }
    });
    multi.add(commands, events);

    #[cfg(feature = "iroh")]
    let iroh_addr = match options.iroh {
        Some(iroh_options) => {
            use borax_network::iroh::{self, IrohConfig, IrohNetwork, Reach};

            let mut config = IrohConfig::new(keys::load_or_create_iroh_key(
                &options.data_dir.join("iroh.key"),
            )?);
            config.dial = iroh_options.peers;
            config.port = iroh_options.port;
            config.advertise = iroh_options.advertise;
            if iroh_options.direct_only {
                config.reach = Reach::Direct;
            }
            let endpoint = iroh::bind(&config).await?;
            let address = endpoint.addr();
            let network = IrohNetwork::new(endpoint, &options.identity, local.clone(), config)?;
            let (commands, driver_commands) = async_channel::bounded(CHANNEL_DEPTH);
            let (driver_events, events) = async_channel::bounded(CHANNEL_DEPTH);
            tokio::spawn(async move {
                if let Err(error) = network.run(driver_commands, driver_events).await {
                    log::error!("iroh transport stopped: {error}");
                }
            });
            multi.add(commands, events);
            Some(address)
        }
        None => None,
    };

    let (network_commands, multi_commands) = async_channel::bounded(CHANNEL_DEPTH);
    let (multi_events, network_events) = async_channel::bounded(CHANNEL_DEPTH);
    tokio::spawn(async move {
        if let Err(error) = multi.run(multi_commands, multi_events).await {
            log::error!("network stopped: {error}");
        }
    });

    log::info!(
        "chain address {}",
        borax_core::hex::encode(&options.identity.public_key_bytes())
    );
    let engine = NodeEngine::new(
        &options.genesis,
        Box::new(store),
        Box::new(options.identity),
        options.node,
    )
    .map_err(|error| anyhow!("could not open the chain: {error:?}"))?;

    let (commands, local_commands) = async_channel::bounded(CHANNEL_DEPTH);
    let (notification_sender, notifications) = async_channel::bounded(CHANNEL_DEPTH);
    let channels = NodeChannels {
        network_events,
        network_commands,
        local_commands,
        notifications: Some(notification_sender),
    };
    let task = tokio::spawn(async move {
        runner::run(engine, TokioPlatform, channels)
            .await
            .map_err(|error| anyhow!("node stopped: {error}"))
    });

    Ok(RunningNode {
        commands,
        notifications,
        listen_addrs,
        #[cfg(feature = "iroh")]
        iroh_addr,
        task,
    })
}
