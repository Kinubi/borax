//! Tunables of a node.

use borax_network::wire::{DEFAULT_MAX_BLOCKS_PER_RESPONSE, DEFAULT_MAX_FRAME_LEN};

/// Per-node settings. None of these affect consensus; two nodes with
/// different configurations still agree on the chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeConfig {
    /// Authenticated nodes and clients combined, across transports.
    pub max_connections: usize,
    /// Inbound requests allowed per identity in a one-second window.
    pub requests_per_second: u32,
    /// How long to refuse a peer dropped for a protocol violation.
    pub ban_duration_ms: u64,
    /// Bootstrap a fresh store from this operator-trusted checkpoint instead
    /// of replaying genesis. Never obtained from the peer being queried.
    pub trusted_checkpoint: Option<borax_core::crypto::Hash>,
    /// Maximum encoded checkpoint to buffer or serve. Zero disables serving.
    pub max_checkpoint_bytes: u32,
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
    /// How often to ask a peer for the addresses of other nodes and to try
    /// connecting to some of them. `None` turns peer discovery off: the
    /// node then only talks to the peers its transports are configured
    /// with, and tells nobody about the nodes it knows.
    pub discovery_interval_ms: Option<u64>,
    /// Discovered nodes are dialled while fewer than this many nodes are
    /// connected.
    pub target_peers: usize,
    /// How many other nodes' addresses to remember.
    pub max_known_peers: usize,
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            max_connections: 64,
            requests_per_second: 512,
            ban_duration_ms: 60_000,
            trusted_checkpoint: None,
            max_checkpoint_bytes: 8 * 1024 * 1024,
            produce_blocks: false,
            max_frame_len: DEFAULT_MAX_FRAME_LEN,
            max_blocks_per_response: DEFAULT_MAX_BLOCKS_PER_RESPONSE,
            block_retention: None,
            snapshot_interval: None,
            mempool_capacity: 4096,
            request_timeout_ms: 15_000,
            discovery_interval_ms: Some(30_000),
            target_peers: 8,
            max_known_peers: 256,
        }
    }
}

impl NodeConfig {
    /// Settings sized for a microcontroller: a small pool, short history and
    /// small sync pages.
    pub fn embedded() -> Self {
        Self {
            max_blocks_per_response: 8,
            max_connections: 8,
            max_checkpoint_bytes: 256 * 1024,
            block_retention: Some(256),
            mempool_capacity: 128,
            target_peers: 4,
            max_known_peers: 32,
            ..Self::default()
        }
    }
}
