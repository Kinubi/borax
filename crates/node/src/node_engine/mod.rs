mod frames;
mod import;
mod sync;
#[cfg(test)]
mod tests;

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use rp_core::models::block::Block;
use rp_core::state::State;
use rp_core::traits::FromBytes;

use crate::blockchain::Blockchain;
use crate::contract::{BlockHash, NodeAction, NodeInput, PeerId};

pub struct ParkedBlock {
    pub peer: PeerId,
    pub block: Block,
}

pub struct NodeEngine {
    blockchain: Blockchain,
    pub peers: BTreeMap<PeerId, PeerState>,
    pub pending_requests: Vec<PendingRequest>,
    pub pending_blocks: BTreeMap<BlockHash, Vec<ParkedBlock>>,
    current_time_ms: u64,
    scheduled_wake_at_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct PeerState {
    pub connected: bool,
    pub last_seen_ms: u64,
}

#[derive(Debug, Clone)]
pub struct PendingRequest {
    pub peer: PeerId,
    pub from_height: u64,
    pub to_height: u64,
    pub deadline_ms: u64,
}

impl NodeEngine {
    pub fn new(blockchain: Blockchain) -> Self {
        Self {
            blockchain,
            peers: BTreeMap::new(),
            pending_requests: Vec::new(),
            pending_blocks: BTreeMap::new(),
            current_time_ms: 0,
            scheduled_wake_at_ms: None,
        }
    }

    pub fn restore_latest_snapshot(
        &mut self,
        block: Option<Block>,
        state_bytes: Option<Vec<u8>>,
    ) -> Vec<NodeAction> {
        let (Some(block), Some(state_bytes)) = (block, state_bytes) else {
            return vec![NodeAction::ReportEvent {
                message: "no snapshot restored",
            }];
        };

        let restored_state = match State::from_bytes(&state_bytes) {
            Ok(state) => state,
            Err(_) => {
                return vec![NodeAction::ReportEvent {
                    message: "invalid startup snapshot bytes",
                }];
            }
        };

        if block.state_root != restored_state.compute_state_root() {
            return vec![NodeAction::ReportEvent {
                message: "startup snapshot state root mismatch",
            }];
        }

        self.blockchain.restore_head(block, restored_state);

        vec![NodeAction::ReportEvent {
            message: "startup snapshot restored",
        }]
    }

    pub fn step(&mut self, input: NodeInput) -> Vec<NodeAction> {
        let mut actions = match input {
            NodeInput::Tick { now_ms } => {
                self.current_time_ms = now_ms;
                self.prune_expired_requests(now_ms);
                Vec::new()
            }
            NodeInput::PeerConnected { peer } => self.handle_peer_connected(peer),
            NodeInput::PeerDisconnected { peer } => self.handle_peer_disconnected(peer),
            NodeInput::FrameReceived { peer, frame } => self.handle_frame(peer, &frame),
            NodeInput::LocalTransactionSubmitted { transaction } => {
                self.submit_local_transaction(transaction)
            }
            NodeInput::StorageLoaded {
                block_hash,
                state_bytes,
            } => self.handle_storage_loaded(block_hash, state_bytes),
            NodeInput::PersistCompleted { persist_type } => {
                vec![NodeAction::PersistCompleted { persist_type }]
            }
            NodeInput::ImportRequested {
                peer,
                from_height,
                to_height,
            } => vec![self.queue_block_request(peer, from_height, to_height)],
        };

        if let Some(action) = self.sync_wake_action() {
            actions.push(action);
        }

        actions
    }

    fn handle_peer_connected(&mut self, peer: PeerId) -> Vec<NodeAction> {
        self.peers.insert(
            peer,
            PeerState {
                connected: true,
                last_seen_ms: 0,
            },
        );

        // Request blocks from the new peer starting after our current head
        let local_height = self.blockchain.get_latest_block().height;
        let from_height = local_height.saturating_add(1);
        let to_height = local_height.saturating_add(100);
        vec![
            NodeAction::ReportEvent {
                message: "peer connected",
            },
            self.queue_block_request(peer, from_height, to_height),
        ]
    }

    fn handle_peer_disconnected(&mut self, peer: PeerId) -> Vec<NodeAction> {
        self.peers.remove(&peer);
        self.pending_requests.retain(|request| request.peer != peer);
        vec![NodeAction::ReportEvent {
            message: "peer disconnected",
        }]
    }
}
