use alloc::vec;
use alloc::vec::Vec;
use rp_core::traits::ToBytes;

use super::{NodeEngine, PendingRequest};
use crate::contract::{NodeAction, PeerId};
use crate::network::message::{NetworkMessage, SyncRequest, SyncResponse};

const REQUEST_TIMEOUT_MS: u64 = 30_000;

impl NodeEngine {
    pub(super) fn prune_expired_requests(&mut self, now_ms: u64) {
        self.pending_requests
            .retain(|request| request.deadline_ms > now_ms);
    }

    pub(super) fn sync_wake_action(&mut self) -> Option<NodeAction> {
        let next_wake_at_ms = self
            .pending_requests
            .iter()
            .map(|request| request.deadline_ms)
            .min();

        if next_wake_at_ms == self.scheduled_wake_at_ms {
            return None;
        }

        self.scheduled_wake_at_ms = next_wake_at_ms;

        match next_wake_at_ms {
            Some(at_ms) => Some(NodeAction::ScheduleWake { at_ms }),
            None => Some(NodeAction::CancelWake),
        }
    }

    pub(super) fn queue_block_request(
        &mut self,
        peer: PeerId,
        from_height: u64,
        to_height: u64,
    ) -> NodeAction {
        self.pending_requests.push(PendingRequest {
            peer,
            from_height,
            to_height,
            deadline_ms: self.current_time_ms.saturating_add(REQUEST_TIMEOUT_MS),
        });

        NodeAction::RequestBlocks {
            peer,
            from_height,
            to_height,
        }
    }

    pub(super) fn request_parent_block(
        &mut self,
        peer: PeerId,
        parent_height: u64,
    ) -> Vec<NodeAction> {
        vec![
            NodeAction::ReportEvent {
                message: "parent snapshot missing",
            },
            self.queue_block_request(peer, parent_height, parent_height),
        ]
    }

    pub(super) fn handle_sync_request(
        &mut self,
        peer: PeerId,
        request: SyncRequest,
    ) -> Vec<NodeAction> {
        let blocks = self
            .blockchain
            .get_blocks(request.from_height, request.to_height);
        let earliest_contiguous_height = self.blockchain.earliest_contiguous_height();
        let latest_height = self.blockchain.get_latest_block().height;

        let highest_served_height = blocks.last().map(|block| block.height);
        let has_more = highest_served_height
            .map(|height| height < latest_height)
            .unwrap_or(false);

        let next_height = if let Some(height) = highest_served_height {
            if has_more {
                Some(height.saturating_add(1))
            } else {
                None
            }
        } else if request.from_height < earliest_contiguous_height
            && earliest_contiguous_height <= latest_height
        {
            Some(earliest_contiguous_height)
        } else {
            None
        };

        vec![NodeAction::SendFrame {
            peer,
            frame: NetworkMessage::SyncResponse(SyncResponse {
                blocks,
                has_more,
                next_height,
            })
            .to_bytes(),
        }]
    }

    pub(super) fn handle_sync_response(
        &mut self,
        peer: PeerId,
        response: SyncResponse,
    ) -> Vec<NodeAction> {
        let mut actions = Vec::new();

        let completed_requests = self
            .pending_requests
            .iter()
            .filter(|request| request.peer == peer)
            .cloned()
            .collect::<Vec<_>>();
        self.pending_requests.retain(|request| request.peer != peer);

        for block in response.blocks {
            actions.extend(self.ingest_block(peer, block));
        }

        if let Some(next_height) = response.next_height {
            for request in &completed_requests {
                if let Some(action) = self.continue_request(request, next_height) {
                    actions.push(action);
                }
            }
        }

        if actions.is_empty() {
            vec![NodeAction::FrameReceived { peer }]
        } else {
            actions
        }
    }

    fn continue_request(
        &mut self,
        request: &PendingRequest,
        next_height: u64,
    ) -> Option<NodeAction> {
        if next_height == 0 {
            return None;
        }

        let next_to_height = if next_height <= request.to_height {
            request.to_height
        } else {
            let span = request.to_height.saturating_sub(request.from_height);
            next_height.saturating_add(span)
        };

        Some(self.queue_block_request(request.peer, next_height, next_to_height))
    }
}
