//! Drives a [`NodeEngine`] from channels and a clock.
//!
//! [`run`] is the only async code in this crate. It is executor-agnostic:
//! the caller supplies time through the [`Platform`] trait and connects the
//! network through `async-channel` queues, which work on tokio, on embedded
//! executors and in plain `block_on` loops alike.

use core::fmt;
use core::future::{Future, poll_fn};
use core::pin::pin;
use core::task::Poll;

use async_channel::{Receiver, Sender};
use borax_core::models::transaction::Transaction;
use borax_network::driver::{NetworkCommand, NetworkEvent};
use log::{debug, info, warn};

use crate::engine::{NodeAction, NodeEngine, NodeInput, Notification};
use crate::nodestats::NodeStats;

/// The two things a node needs from its host besides storage and a network.
pub trait Platform {
    /// Unix time in milliseconds. Slots are derived from this, so nodes need
    /// roughly synchronised clocks (within one slot).
    fn now_ms(&self) -> u64;

    /// Completes after about `duration_ms` milliseconds.
    fn sleep_ms(&self, duration_ms: u64) -> impl Future<Output = ()>;
}

/// Requests to a running node from the rest of the program.
#[derive(Debug, Clone)]
pub enum LocalCommand {
    /// Put a locally created transaction into the pool and gossip it.
    SubmitTransaction(Transaction),
    GetStats(async_channel::Sender<NodeStats>),
    /// Stop the node. [`run`] returns `Ok(())`.
    Shutdown,
}

/// The channels a running node is wired to.
pub struct NodeChannels {
    /// Events from the network transport.
    pub network_events: Receiver<NetworkEvent>,
    /// Commands to the network transport.
    pub network_commands: Sender<NetworkCommand>,
    /// Commands from the host program. If every sender is dropped the node
    /// keeps running on network input alone.
    pub local_commands: Receiver<LocalCommand>,
    /// Where progress reports go, if anyone wants them. Reports are dropped
    /// when the channel is full, so a slow consumer never stalls the node.
    pub notifications: Option<Sender<Notification>>,
}

/// Why [`run`] stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunError {
    /// The network transport went away.
    NetworkClosed,
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

impl core::error::Error for RunError {}

enum Wake {
    Network(Option<NetworkEvent>),
    Local(Option<LocalCommand>),
    Timer,
}

/// Runs `engine` until it is shut down or the network closes.
pub async fn run<P: Platform>(
    mut engine: NodeEngine,
    platform: P,
    channels: NodeChannels,
) -> Result<(), RunError> {
    let NodeChannels {
        network_events,
        network_commands,
        local_commands,
        notifications,
    } = channels;
    let mut local_open = true;

    {
        let status = engine.status();
        info!(
            "node started at height {} (finalized {})",
            status.head_height, status.finalized_height
        );
    }

    let mut input = NodeInput::Tick;
    loop {
        let actions = engine.step(platform.now_ms(), input);
        for action in actions {
            match action {
                NodeAction::Network(command) => {
                    network_commands
                        .send(command)
                        .await
                        .map_err(|_| RunError::NetworkClosed)?;
                }
                NodeAction::Notify(notification) => {
                    log_notification(&notification);
                    if let Some(sender) = &notifications {
                        let _ = sender.try_send(notification);
                    }
                }
            }
        }

        input = loop {
            let now_ms = platform.now_ms();
            let sleep_ms = engine
                .next_wake_ms(now_ms)
                .map(|deadline| deadline.saturating_sub(now_ms));

            let wake = {
                let mut network = pin!(network_events.recv());
                let mut local = pin!(local_commands.recv());
                let mut timer = pin!(async {
                    match sleep_ms {
                        Some(duration) => platform.sleep_ms(duration).await,
                        None => core::future::pending().await,
                    }
                });

                poll_fn(|cx| {
                    if let Poll::Ready(event) = network.as_mut().poll(cx) {
                        return Poll::Ready(Wake::Network(event.ok()));
                    }
                    if local_open && let Poll::Ready(command) = local.as_mut().poll(cx) {
                        return Poll::Ready(Wake::Local(command.ok()));
                    }
                    if timer.as_mut().poll(cx).is_ready() {
                        return Poll::Ready(Wake::Timer);
                    }
                    Poll::Pending
                })
                .await
            };

            match wake {
                Wake::Network(Some(event)) => break NodeInput::Network(event),
                Wake::Network(None) => return Err(RunError::NetworkClosed),
                Wake::Local(Some(LocalCommand::SubmitTransaction(transaction))) => {
                    break NodeInput::SubmitTransaction(transaction);
                }
                Wake::Local(Some(LocalCommand::GetStats(reply_tx))) => {
                    let _ = reply_tx.try_send(engine.stats(platform.now_ms()));
                    // The command may have won the poll against a due slot timer.
                    break NodeInput::Tick;
                }
                Wake::Local(Some(LocalCommand::Shutdown)) => return Ok(()),
                Wake::Local(None) => local_open = false,
                Wake::Timer => break NodeInput::Tick,
            }
        };
    }
}

fn log_notification(notification: &Notification) {
    match notification {
        Notification::PeerConnected { peer, role } => {
            info!("peer {} connected as {:?}", short(peer), role);
        }
        Notification::PeerDisconnected { peer } => info!("peer {} disconnected", short(peer)),
        Notification::HeadChanged {
            height,
            slot,
            hash,
            transactions,
            reverted,
        } => {
            if *reverted > 0 {
                warn!(
                    "reorganised: {reverted} block(s) replaced, head now {height} ({})",
                    short(hash)
                );
            } else {
                info!(
                    "head {height} slot {slot} ({}) with {transactions} transaction(s)",
                    short(hash)
                );
            }
        }
        Notification::BlockProduced { height, slot, .. } => {
            info!("proposed block {height} in slot {slot}");
        }
        Notification::TransactionPooled { id } => debug!("pooled transaction {}", short(id)),
        Notification::EquivocationDetected { validator, slot } => {
            warn!(
                "validator {} signed two blocks for slot {slot}; slash queued",
                short(validator)
            );
        }
        Notification::PeerDropped { peer, reason } => {
            warn!("dropped peer {}: {:?}", short(peer), reason);
        }
        Notification::StorageError => warn!("storage error"),
    }
}

/// First four bytes as hex, enough to tell things apart in a log.
fn short(bytes: &[u8]) -> ShortHex<'_> {
    ShortHex(&bytes[..bytes.len().min(4)])
}

struct ShortHex<'a>(&'a [u8]);

impl fmt::Display for ShortHex<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}
