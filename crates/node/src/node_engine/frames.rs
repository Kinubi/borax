use alloc::vec;
use alloc::vec::Vec;
use rp_core::models::transaction::Transaction;
use rp_core::traits::{FromBytes, ToBytes};

use super::NodeEngine;
use crate::contract::{NodeAction, PeerId};
use crate::network::message::{AnnounceKind, AnnounceRequest, NetworkMessage};

impl NodeEngine {
    pub(super) fn handle_frame(&mut self, peer: PeerId, frame: &[u8]) -> Vec<NodeAction> {
        let Ok(message) = NetworkMessage::from_bytes(frame) else {
            return vec![NodeAction::ReportEvent {
                message: "invalid frame",
            }];
        };

        match message {
            NetworkMessage::AnnounceRequest(request) => match request.kind {
                AnnounceKind::NewBlock(block) => self.ingest_block(peer, block),
                AnnounceKind::NewTransaction(tx) => self.handle_announced_transaction(peer, tx),
            },
            NetworkMessage::SyncRequest(request) => self.handle_sync_request(peer, request),
            NetworkMessage::SyncResponse(response) => self.handle_sync_response(peer, response),
            NetworkMessage::AnnounceResponse(_) => vec![NodeAction::FrameReceived { peer }],
        }
    }

    pub(super) fn submit_local_transaction(&mut self, transaction: Transaction) -> Vec<NodeAction> {
        match self.blockchain.add_transaction(transaction.clone()) {
            Ok(true) => vec![NodeAction::BroadcastFrame {
                frame: NetworkMessage::AnnounceRequest(AnnounceRequest::transaction(transaction))
                    .to_bytes(),
            }],
            Ok(false) => Vec::new(),
            Err(_) => vec![NodeAction::ReportEvent {
                message: "invalid transaction",
            }],
        }
    }

    fn handle_announced_transaction(&mut self, peer: PeerId, tx: Transaction) -> Vec<NodeAction> {
        match self.blockchain.add_transaction(tx.clone()) {
            Ok(true) => self.relay_transaction(peer, &tx),
            Ok(false) => Vec::new(),
            Err(error) => vec![NodeAction::ReportEvent { message: error }],
        }
    }

    fn relay_transaction(&self, source_peer: PeerId, transaction: &Transaction) -> Vec<NodeAction> {
        let frame =
            NetworkMessage::AnnounceRequest(AnnounceRequest::transaction(transaction.clone()))
                .to_bytes();

        self.peers
            .iter()
            .filter(|(peer, state)| **peer != source_peer && state.connected)
            .map(|(peer, _)| NodeAction::SendFrame {
                peer: *peer,
                frame: frame.clone(),
            })
            .collect()
    }
}
