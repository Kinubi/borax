//! Tunables of a node.

use rust_proof_network::wire::{DEFAULT_MAX_BLOCKS_PER_RESPONSE, DEFAULT_MAX_FRAME_LEN};

/// Per-node settings. None of these affect consensus; two nodes with
/// different configurations still agree on the chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeConfig {
    /// Propose blocks when the node's identity is the selected validator.
    pub produce_blocks: bool,
    /// Largest network frame this node sends or accepts.
    pub max_frame_len: u32,
    /// Most blocks this node sends or requests in one response.
    pub max_blocks_per_response: u16,
    /// How many recent canonical blocks to keep on disk. `None` keeps
    /// everything. Constrained devices should set this; a node that prunes
    /// cannot serve peers that are syncing from genesis.
    pub block_retention: Option<u64>,
    /// Write a state snapshot every this many finalized blocks. `None` uses
    /// the chain's finality depth.
    pub snapshot_interval: Option<u64>,
    /// Maximum number of pending transactions.
    pub mempool_capacity: usize,
    /// How long to wait for a peer to answer before giving up on a request.
    pub request_timeout_ms: u64,
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            produce_blocks: false,
            max_frame_len: DEFAULT_MAX_FRAME_LEN,
            max_blocks_per_response: DEFAULT_MAX_BLOCKS_PER_RESPONSE,
            block_retention: None,
            snapshot_interval: None,
            mempool_capacity: 4096,
            request_timeout_ms: 15_000,
        }
    }
}

impl NodeConfig {
    /// Settings sized for a microcontroller: a small pool, short history and
    /// small sync pages.
    pub fn embedded() -> Self {
        Self {
            max_blocks_per_response: 8,
            block_retention: Some(256),
            mempool_capacity: 128,
            ..Self::default()
        }
    }
}
