use alloc::vec;
use alloc::vec::Vec;
use rp_core::models::block::Block;
use rp_core::state::State;
use rp_core::traits::{FromBytes, Hashable, ToBytes};

use super::{NodeEngine, ParkedBlock};
use crate::contract::{BlockHash, NodeAction, PeerId};

impl NodeEngine {
    /// Imports a block on top of the current head, or parks it and asks storage
    /// for its parent snapshot.
    pub(super) fn ingest_block(&mut self, peer: PeerId, block: Block) -> Vec<NodeAction> {
        if self.blockchain.head_hash != block.previous_hash {
            let parent_hash = block.previous_hash;
            self.pending_blocks
                .entry(parent_hash)
                .or_default()
                .push(ParkedBlock { peer, block });
            return vec![NodeAction::LoadSnapshot {
                block_hash: parent_hash,
            }];
        }

        let parent_state = self.blockchain.state.clone();
        let imported_block = match self.blockchain.add_block(block.clone(), &parent_state) {
            Ok(imported_block) => imported_block,
            Err(_) => {
                return vec![NodeAction::ReportEvent {
                    message: "failed importing block",
                }];
            }
        };

        let block_hash = block.hash();
        let mut actions = vec![
            NodeAction::PersistBlock { block },
            NodeAction::PersistSnapshot {
                block_hash,
                state_bytes: imported_block.next_state.to_bytes(),
            },
            NodeAction::ReportEvent {
                message: "Block added",
            },
        ];

        if imported_block.became_head {
            actions.extend(self.import_parked_blocks(block_hash, &imported_block.next_state));
        }

        actions
    }

    pub(super) fn handle_storage_loaded(
        &mut self,
        block_hash: BlockHash,
        state_bytes: Option<Vec<u8>>,
    ) -> Vec<NodeAction> {
        let Some((parent_peer, parent_height)) =
            self.pending_blocks
                .get(&block_hash)
                .and_then(|parked_blocks| {
                    parked_blocks.first().map(|parked_block| {
                        (
                            parked_block.peer,
                            parked_block.block.height.saturating_sub(1),
                        )
                    })
                })
        else {
            return vec![NodeAction::ReportEvent {
                message: "unexpected snapshot result",
            }];
        };

        let Some(state_bytes) = state_bytes else {
            return self.request_parent_block(parent_peer, parent_height);
        };

        match State::from_bytes(&state_bytes) {
            Ok(state) => self.import_parked_blocks(block_hash, &state),
            Err(_) => vec![NodeAction::ReportEvent {
                message: "invalid snapshot bytes",
            }],
        }
    }

    fn import_parked_blocks(
        &mut self,
        parent_hash: BlockHash,
        parent_state: &State,
    ) -> Vec<NodeAction> {
        let Some(parked_blocks) = self.pending_blocks.remove(&parent_hash) else {
            return Vec::new();
        };

        let mut actions = Vec::new();

        for parked_block in parked_blocks {
            let imported_block = match self
                .blockchain
                .add_block(parked_block.block.clone(), parent_state)
            {
                Ok(imported_block) => imported_block,
                Err(_) => {
                    actions.push(NodeAction::ReportEvent {
                        message: "failed importing parked block",
                    });
                    continue;
                }
            };

            let block_hash = parked_block.block.hash();
            actions.push(NodeAction::PersistBlock {
                block: parked_block.block,
            });
            actions.push(NodeAction::PersistSnapshot {
                block_hash,
                state_bytes: imported_block.next_state.to_bytes(),
            });

            if imported_block.became_head {
                actions.extend(self.import_parked_blocks(block_hash, &imported_block.next_state));
            }
        }

        actions
    }
}
