//! Running several transports as one network.
//!
//! [`MultiNetwork`] sits between a node and any number of drivers and makes
//! them look like a single driver. The node sees one set of peers; each
//! request goes out on whichever transport its peer is connected through.
//!
//! This is how networks are bridged. A node that runs both the libp2p and
//! the iroh driver is a peer on both. A block it receives from one side is
//! validated and announced to all of its peers, including those on the
//! other side. Nothing is translated, because every driver carries the same
//! frames.

use std::collections::HashMap;

use futures::stream::{self, StreamExt};

use borax_core::crypto::PeerId;

use crate::driver::{
    CommandReceiver, CommandSender, EventReceiver, EventSender, NetworkCommand, NetworkEvent,
};
use crate::error::NetworkError;

enum Input {
    Command(NetworkCommand),
    /// The node dropped its command sender.
    CommandsClosed,
    Event(usize, NetworkEvent),
    /// Driver `usize` has stopped.
    DriverStopped(usize),
}

/// Joins several drivers into one.
#[derive(Default)]
pub struct MultiNetwork {
    drivers: Vec<(CommandSender, EventReceiver)>,
}

impl MultiNetwork {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a driver, given the application's ends of its two channels.
    pub fn add(&mut self, commands: CommandSender, events: EventReceiver) -> &mut Self {
        self.drivers.push((commands, events));
        self
    }

    /// Runs until the node closes `commands` or drops the receiver of
    /// `events` (returns `Ok`), or until every driver has stopped (returns
    /// [`NetworkError::Closed`]).
    ///
    /// A peer that connects over a second transport while it is already
    /// connected over another is disconnected from the second.
    pub async fn run(
        self,
        commands: CommandReceiver,
        events: EventSender,
    ) -> Result<(), NetworkError> {
        let senders: Vec<CommandSender> = self.drivers.iter().map(|(tx, _)| tx.clone()).collect();
        let mut running = senders.len();
        if running == 0 {
            return Err(NetworkError::Config("no drivers were added".into()));
        }

        let driver_events = stream::select_all(self.drivers.into_iter().enumerate().map(
            |(index, (_, receiver))| {
                receiver
                    .map(move |event| Input::Event(index, event))
                    .chain(stream::once(async move { Input::DriverStopped(index) }))
                    .boxed()
            },
        ));
        let commands = commands
            .map(Input::Command)
            .chain(stream::once(async { Input::CommandsClosed }));
        let mut inputs = Box::pin(stream::select(commands, driver_events));

        // Which driver each peer is connected through.
        let mut peers: HashMap<PeerId, usize> = HashMap::new();
        // Inbound request ids as the node sees them, mapped back to the
        // driver that reported the request and the id it used.
        let mut inbound: HashMap<u64, (usize, PeerId, u64)> = HashMap::new();
        let mut next_id: u64 = 1;

        while let Some(input) = inputs.next().await {
            let forward = match input {
                Input::CommandsClosed => return Ok(()),
                Input::Command(NetworkCommand::Dial { address }) => {
                    // Only the driver for the address's transport acts
                    // on it.
                    for sender in &senders {
                        let _ = sender
                            .send(NetworkCommand::Dial {
                                address: address.clone(),
                            })
                            .await;
                    }
                    None
                }
                Input::Command(command) => {
                    let (peer, failed_id) = match &command {
                        NetworkCommand::Request { peer, id, .. } => (*peer, Some(*id)),
                        NetworkCommand::Respond { peer, .. }
                        | NetworkCommand::Disconnect { peer } => (*peer, None),
                        NetworkCommand::Dial { .. } => unreachable!("handled above"),
                    };
                    let routed = match command {
                        NetworkCommand::Respond { peer, id, response } => inbound
                            .remove(&id)
                            .filter(|(_, owner, _)| *owner == peer)
                            .map(|(driver, _, id)| {
                                (driver, NetworkCommand::Respond { peer, id, response })
                            }),
                        other => peers.get(&peer).map(|driver| (*driver, other)),
                    };
                    match routed {
                        Some((driver, command)) => {
                            let _ = senders[driver].send(command).await;
                            None
                        }
                        None => failed_id.map(|id| NetworkEvent::RequestFailed { peer, id }),
                    }
                }
                Input::Event(driver, event) => match event {
                    NetworkEvent::PeerConnected { info } => match peers.get(&info.peer) {
                        Some(existing) if *existing != driver => {
                            let peer = info.peer;
                            let _ = senders[driver]
                                .send(NetworkCommand::Disconnect { peer })
                                .await;
                            None
                        }
                        _ => {
                            peers.insert(info.peer, driver);
                            Some(NetworkEvent::PeerConnected { info })
                        }
                    },
                    NetworkEvent::PeerDisconnected { peer } => {
                        if peers.get(&peer) == Some(&driver) {
                            peers.remove(&peer);
                            inbound.retain(|_, (_, owner, _)| *owner != peer);
                            Some(NetworkEvent::PeerDisconnected { peer })
                        } else {
                            None
                        }
                    }
                    NetworkEvent::Request { peer, id, request } => {
                        if peers.get(&peer) == Some(&driver) {
                            let local_id = next_id;
                            next_id += 1;
                            inbound.insert(local_id, (driver, peer, id));
                            Some(NetworkEvent::Request {
                                peer,
                                id: local_id,
                                request,
                            })
                        } else {
                            None
                        }
                    }
                    // Outbound request ids are the node's own and need no
                    // translation.
                    event @ (NetworkEvent::Response { .. }
                    | NetworkEvent::RequestFailed { .. }
                    | NetworkEvent::LocalAddress { .. }) => Some(event),
                },
                Input::DriverStopped(driver) => {
                    log::warn!("network driver {driver} stopped");
                    running -= 1;
                    let gone: Vec<PeerId> = peers
                        .iter()
                        .filter(|(_, owner)| **owner == driver)
                        .map(|(peer, _)| *peer)
                        .collect();
                    for peer in gone {
                        peers.remove(&peer);
                        inbound.retain(|_, (_, owner, _)| *owner != peer);
                        if events
                            .send(NetworkEvent::PeerDisconnected { peer })
                            .await
                            .is_err()
                        {
                            return Ok(());
                        }
                    }
                    if running == 0 {
                        return Err(NetworkError::Closed);
                    }
                    None
                }
            };

            if let Some(event) = forward
                && events.send(event).await.is_err()
            {
                return Ok(());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hello::{PeerInfo, PeerRole};
    use crate::wire::{Request, Response};
    use borax_core::crypto::{Identity, SoftwareIdentity};
    use futures::executor::LocalPool;
    use futures::task::LocalSpawnExt;

    struct FakeDriver {
        commands: CommandReceiver,
        events: EventSender,
    }

    fn info(seed: u8) -> PeerInfo {
        let identity = SoftwareIdentity::from_bytes(&[seed; 32]).unwrap();
        PeerInfo {
            peer: identity.peer_id(),
            public_key: identity.verifying_key(),
            role: PeerRole::Node,
            max_frame_len: 1024,
            max_blocks_per_response: 4,
        }
    }

    #[test]
    fn routes_by_peer_and_keeps_inbound_ids_apart() {
        let mut pool = LocalPool::new();
        let mut multi = MultiNetwork::new();
        let mut fakes = Vec::new();
        for _ in 0..2 {
            let (command_tx, command_rx) = async_channel::unbounded();
            let (event_tx, event_rx) = async_channel::unbounded();
            multi.add(command_tx, event_rx);
            fakes.push(FakeDriver {
                commands: command_rx,
                events: event_tx,
            });
        }
        let (commands, command_rx) = async_channel::unbounded();
        let (event_tx, events) = async_channel::unbounded();
        pool.spawner()
            .spawn_local(async move {
                let _ = multi.run(command_rx, event_tx).await;
            })
            .unwrap();

        pool.run_until(async {
            let (left, right) = (info(1), info(2));

            // One peer on each driver.
            fakes[0]
                .events
                .send(NetworkEvent::PeerConnected { info: left.clone() })
                .await
                .unwrap();
            fakes[1]
                .events
                .send(NetworkEvent::PeerConnected {
                    info: right.clone(),
                })
                .await
                .unwrap();
            for _ in 0..2 {
                assert!(matches!(
                    events.recv().await.unwrap(),
                    NetworkEvent::PeerConnected { .. }
                ));
            }

            // Requests go to the driver that owns the peer.
            commands
                .send(NetworkCommand::Request {
                    peer: right.peer,
                    id: 5,
                    request: Request::Status,
                })
                .await
                .unwrap();
            assert!(matches!(
                fakes[1].commands.recv().await.unwrap(),
                NetworkCommand::Request { id: 5, .. }
            ));

            // Both drivers report an inbound request with the same id.
            for (fake, peer) in [(&fakes[0], left.peer), (&fakes[1], right.peer)] {
                fake.events
                    .send(NetworkEvent::Request {
                        peer,
                        id: 1,
                        request: Request::Status,
                    })
                    .await
                    .unwrap();
            }
            let mut seen = Vec::new();
            for _ in 0..2 {
                let NetworkEvent::Request { peer, id, .. } = events.recv().await.unwrap() else {
                    panic!("expected a request");
                };
                seen.push((peer, id));
            }
            assert_ne!(seen[0].1, seen[1].1);

            // Each answer finds its way back with the driver's own id.
            for (peer, id) in seen {
                commands
                    .send(NetworkCommand::Respond {
                        peer,
                        id,
                        response: Response::Ack,
                    })
                    .await
                    .unwrap();
                let fake = if peer == left.peer {
                    &fakes[0]
                } else {
                    &fakes[1]
                };
                assert!(matches!(
                    fake.commands.recv().await.unwrap(),
                    NetworkCommand::Respond { id: 1, .. }
                ));
            }

            // The same peer arriving on the other driver is turned away
            // there and stays connected here.
            fakes[1]
                .events
                .send(NetworkEvent::PeerConnected { info: left.clone() })
                .await
                .unwrap();
            assert!(matches!(
                fakes[1].commands.recv().await.unwrap(),
                NetworkCommand::Disconnect { peer } if peer == left.peer
            ));
            fakes[1]
                .events
                .send(NetworkEvent::PeerDisconnected { peer: left.peer })
                .await
                .unwrap();

            // A request for an unknown peer fails immediately.
            commands
                .send(NetworkCommand::Request {
                    peer: [0u8; 32],
                    id: 6,
                    request: Request::Status,
                })
                .await
                .unwrap();
            assert!(matches!(
                events.recv().await.unwrap(),
                NetworkEvent::RequestFailed { id: 6, .. }
            ));

            // When a driver stops, its peers are reported gone.
            let stopped = fakes.remove(1);
            drop(stopped);
            assert!(matches!(
                events.recv().await.unwrap(),
                NetworkEvent::PeerDisconnected { peer } if peer == right.peer
            ));
        });
    }
}
