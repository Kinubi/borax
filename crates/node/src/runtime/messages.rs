use alloc::vec::Vec;
use async_channel::{Receiver, Sender};
use rp_core::models::block::Block;

use crate::contract::{BlockHash, PeerId};

pub enum RuntimeEvent {
    Tick {
        now_ms: u64,
    },
    PeerConnected {
        peer: PeerId,
    },
    PeerDisconnected {
        peer: PeerId,
    },
    FrameReceived {
        peer: PeerId,
        frame: Vec<u8>,
    },
    StorageLoaded {
        block_hash: BlockHash,
        state_bytes: Option<Vec<u8>>,
    },
    LatestSnapshotLoaded {
        block: Option<Block>,
        state_bytes: Option<Vec<u8>>,
    },
}

pub enum NetworkCommand {
    SendFrame {
        peer: PeerId,
        frame: Vec<u8>,
    },
    BroadcastFrame {
        frame: Vec<u8>,
    },
    DisconnectPeer {
        peer: PeerId,
    },
    RequestBlocks {
        peer: PeerId,
        from_height: u64,
        to_height: u64,
    },
}

pub enum StorageCommand {
    LoadLatestSnapshot,
    PersistBlock {
        block: Block,
    },
    PersistSnapshot {
        block_hash: BlockHash,
        state_bytes: Vec<u8>,
    },
    LoadSnapshot {
        block_hash: BlockHash,
    },
}

pub enum WakeCommand {
    Schedule { at_ms: u64 },
    Cancel,
}

pub type EventTx = Sender<RuntimeEvent>;
pub type EventRx = Receiver<RuntimeEvent>;
pub type NetworkTx = Sender<NetworkCommand>;
pub type NetworkRx = Receiver<NetworkCommand>;
pub type StorageTx = Sender<StorageCommand>;
pub type StorageRx = Receiver<StorageCommand>;
pub type WakeTx = Sender<WakeCommand>;
pub type WakeRx = Receiver<WakeCommand>;
