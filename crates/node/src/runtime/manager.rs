use log::info;

use super::messages::{
    EventRx, NetworkCommand, NetworkTx, RuntimeEvent, StorageCommand, StorageTx, WakeCommand,
    WakeTx,
};
use crate::contract::{NodeAction, NodeInput};
use crate::errors::{ChannelKind, ManagerError};
use crate::node_engine::NodeEngine;

const TAG: &str = "node";

pub struct NodeManager {
    node_engine: NodeEngine,
    event_rx: EventRx,
    network_tx: NetworkTx,
    storage_tx: StorageTx,
    wake_tx: WakeTx,
}

impl NodeManager {
    pub fn new(
        node_engine: NodeEngine,
        event_rx: EventRx,
        network_tx: NetworkTx,
        storage_tx: StorageTx,
        wake_tx: WakeTx,
    ) -> Self {
        Self {
            node_engine,
            event_rx,
            network_tx,
            storage_tx,
            wake_tx,
        }
    }

    /// Runs until every event sender has been dropped.
    pub async fn run(&mut self) -> Result<(), ManagerError> {
        info!(target: TAG, "Running Runtime");
        info!(target: TAG, "Loading latest snapshot");
        self.send_storage(StorageCommand::LoadLatestSnapshot)
            .await?;

        while let Ok(event) = self.event_rx.recv().await {
            let actions = match event {
                RuntimeEvent::LatestSnapshotLoaded { block, state_bytes } => {
                    self.node_engine.restore_latest_snapshot(block, state_bytes)
                }
                RuntimeEvent::Tick { now_ms } => self.node_engine.step(NodeInput::Tick { now_ms }),
                RuntimeEvent::PeerConnected { peer } => {
                    self.node_engine.step(NodeInput::PeerConnected { peer })
                }
                RuntimeEvent::PeerDisconnected { peer } => {
                    self.node_engine.step(NodeInput::PeerDisconnected { peer })
                }
                RuntimeEvent::FrameReceived { peer, frame } => {
                    info!(target: TAG, "Frame: {:?} received", frame);
                    self.node_engine
                        .step(NodeInput::FrameReceived { peer, frame })
                }
                RuntimeEvent::StorageLoaded {
                    block_hash,
                    state_bytes,
                } => self.node_engine.step(NodeInput::StorageLoaded {
                    block_hash,
                    state_bytes,
                }),
            };

            for action in actions {
                self.handle_action(action).await?;
            }
        }

        Ok(())
    }

    async fn handle_action(&mut self, action: NodeAction) -> Result<(), ManagerError> {
        match action {
            NodeAction::SendFrame { peer, frame } => {
                self.send_network(NetworkCommand::SendFrame { peer, frame })
                    .await
            }
            NodeAction::BroadcastFrame { frame } => {
                self.send_network(NetworkCommand::BroadcastFrame { frame })
                    .await
            }
            NodeAction::DisconnectPeer { peer } => {
                self.send_network(NetworkCommand::DisconnectPeer { peer })
                    .await
            }
            NodeAction::RequestBlocks {
                peer,
                from_height,
                to_height,
            } => {
                self.send_network(NetworkCommand::RequestBlocks {
                    peer,
                    from_height,
                    to_height,
                })
                .await
            }
            NodeAction::LoadSnapshot { block_hash } => {
                self.send_storage(StorageCommand::LoadSnapshot { block_hash })
                    .await
            }
            NodeAction::PersistBlock { block } => {
                self.send_storage(StorageCommand::PersistBlock { block })
                    .await
            }
            NodeAction::PersistSnapshot {
                block_hash,
                state_bytes,
            } => {
                self.send_storage(StorageCommand::PersistSnapshot {
                    block_hash,
                    state_bytes,
                })
                .await
            }
            NodeAction::ScheduleWake { at_ms } => {
                self.send_wake(WakeCommand::Schedule { at_ms }).await
            }
            NodeAction::CancelWake => self.send_wake(WakeCommand::Cancel).await,
            NodeAction::FrameReceived { peer } => {
                info!(target: TAG, "Peer frame from {:?} received, but no action", peer);
                Ok(())
            }
            NodeAction::PersistCompleted { persist_type } => {
                info!(target: TAG, "Persist: {:?} completed", persist_type);
                Ok(())
            }
            NodeAction::ReportEvent { message } => {
                info!(target: TAG, "{message}");
                Ok(())
            }
        }
    }

    async fn send_network(&self, command: NetworkCommand) -> Result<(), ManagerError> {
        self.network_tx
            .send(command)
            .await
            .map_err(|_| ManagerError::ChannelClosed(ChannelKind::Network))
    }

    async fn send_storage(&self, command: StorageCommand) -> Result<(), ManagerError> {
        self.storage_tx
            .send(command)
            .await
            .map_err(|_| ManagerError::ChannelClosed(ChannelKind::Storage))
    }

    async fn send_wake(&self, command: WakeCommand) -> Result<(), ManagerError> {
        self.wake_tx
            .send(command)
            .await
            .map_err(|_| ManagerError::ChannelClosed(ChannelKind::Wake))
    }
}

#[cfg(test)]
mod tests {
    use core::future::Future;
    use core::pin::pin;
    use core::task::{Context, Poll, Waker};

    use super::*;
    use crate::blockchain::Blockchain;
    use crate::runtime::messages::*;

    // Channels are pre-filled and senders dropped, so every poll makes progress.
    fn block_on<F: Future>(future: F) -> F::Output {
        let mut future = pin!(future);
        let mut cx = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
                return output;
            }
        }
    }

    struct Channels {
        event_tx: EventTx,
        network_rx: NetworkRx,
        storage_rx: StorageRx,
        wake_rx: WakeRx,
    }

    fn setup() -> (NodeManager, Channels) {
        let (event_tx, event_rx) = async_channel::bounded(16);
        let (network_tx, network_rx) = async_channel::bounded(16);
        let (storage_tx, storage_rx) = async_channel::bounded(16);
        let (wake_tx, wake_rx) = async_channel::bounded(16);
        let engine = NodeEngine::new(Blockchain::new().unwrap());
        let manager = NodeManager::new(engine, event_rx, network_tx, storage_tx, wake_tx);

        (
            manager,
            Channels {
                event_tx,
                network_rx,
                storage_rx,
                wake_rx,
            },
        )
    }

    #[test]
    fn test_run_routes_actions_and_stops_when_events_close() {
        let (mut manager, channels) = setup();
        let peer = [7u8; 32];
        channels
            .event_tx
            .try_send(RuntimeEvent::PeerConnected { peer })
            .ok()
            .unwrap();
        drop(channels.event_tx);

        assert_eq!(block_on(manager.run()), Ok(()));
        assert!(matches!(
            channels.storage_rx.try_recv(),
            Ok(StorageCommand::LoadLatestSnapshot)
        ));
        assert!(matches!(
            channels.network_rx.try_recv(),
            Ok(NetworkCommand::RequestBlocks { peer: p, from_height: 1, .. }) if p == peer
        ));
        assert!(matches!(
            channels.wake_rx.try_recv(),
            Ok(WakeCommand::Schedule { .. })
        ));
    }

    #[test]
    fn test_run_reports_closed_command_channel() {
        let (mut manager, channels) = setup();
        drop(channels.storage_rx);

        assert_eq!(
            block_on(manager.run()),
            Err(ManagerError::ChannelClosed(ChannelKind::Storage))
        );
    }
}
