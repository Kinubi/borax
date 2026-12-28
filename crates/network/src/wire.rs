//! The request/response protocol spoken between nodes and by clients.
//!
//! Every interaction is one [`Request`] answered by one [`Response`], each
//! sent as a single length-prefixed `postcard` frame (see
//! [`crate::framing`]). On stream-multiplexed transports each exchange gets
//! its own stream. Gossip is built from the same primitive: a node that
//! accepts a new block or transaction announces it to its other peers.

use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

use borax_core::crypto::{Hash, VerifyingKey};
use borax_core::models::block::Block;
use borax_core::models::transaction::Transaction;

use crate::discovery::PeerRecord;

/// Protocol id of the handshake, for transports that negotiate by name.
pub const HELLO_PROTOCOL: &str = "/borax/hello/1";
/// Protocol id of the request/response protocol.
pub const REQUEST_PROTOCOL: &str = "/borax/req/1";
/// ALPN used on QUIC transports.
pub const ALPN: &[u8] = b"borax/1";

/// Default cap on the size of one frame. Small enough for a microcontroller
/// to buffer.
pub const DEFAULT_MAX_FRAME_LEN: u32 = 64 * 1024;
/// Default cap on blocks returned for one [`Request::Blocks`].
pub const DEFAULT_MAX_BLOCKS_PER_RESPONSE: u16 = 16;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Request {
    /// Ask for the peer's view of the chain.
    Status,
    /// Ask for canonical blocks with heights in `from_height..=to_height`.
    Blocks { from_height: u64, to_height: u64 },
    /// Offer a block the peer may not have yet.
    AnnounceBlock(Block),
    /// Offer a pending transaction the peer may not have yet.
    AnnounceTransaction(Transaction),
    /// Ask for one account's balances.
    Account {
        #[serde(with = "borax_core::crypto::serde_verifying_key")]
        key: VerifyingKey,
    },
    /// Submit a transaction and learn whether the node accepted it into its
    /// pool. This is what wallets use; nodes gossip with
    /// [`Request::AnnounceTransaction`].
    SubmitTransaction(Transaction),
    /// Ask for the addresses of nodes the peer knows, its own included.
    Peers,
    /// Read a slice of a finalized checkpoint, starting at a byte offset.
    Checkpoint { pin: Hash, offset: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Response {
    Status(Status),
    Blocks(BlocksResponse),
    /// Reply to both kinds of announcement. It only confirms receipt.
    Ack,
    Account(AccountInfo),
    /// The transaction is in the node's pool. Contains the transaction id.
    TransactionAccepted(Hash),
    TransactionRejected(RejectReason),
    /// The request could not be served.
    Error(ErrorCode),
    /// At most
    /// [`MAX_RECORDS_PER_RESPONSE`](crate::discovery::MAX_RECORDS_PER_RESPONSE)
    /// records. The receiver verifies each one.
    Peers(Vec<PeerRecord>),
    /// The request id identifies the offset. `total` includes the block and state.
    Checkpoint {
        total: u32,
        bytes: Vec<u8>,
    },
}

/// A node's view of the chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub genesis_hash: Hash,
    pub head_height: u64,
    pub head_hash: Hash,
    pub head_slot: u64,
    /// Height of the newest block the node treats as final.
    pub finalized_height: u64,
    /// Lowest height the node can still serve. Nodes with bounded storage
    /// prune old blocks.
    pub earliest_height: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlocksResponse {
    /// Consecutive canonical blocks starting at the requested height. May be
    /// shorter than requested; empty if the node cannot serve that height.
    pub blocks: Vec<Block>,
    /// The responder's head height, so the requester knows whether to ask
    /// for more.
    pub head_height: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountInfo {
    pub balance: u64,
    /// Sequence number the account's next on-chain transaction must carry.
    pub nonce: u64,
    /// Like `nonce`, but also counting the account's transactions waiting in
    /// this node's pool. Use this when sending several transactions in a row.
    pub pending_nonce: u64,
    pub stake: u64,
    /// Total unstaked funds still locked.
    pub unstaking: u64,
    /// Height of the block these numbers were read at.
    pub height: u64,
}

/// Why a node refused a submitted transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RejectReason {
    InvalidSignature,
    /// The sequence number has already been used.
    StaleSequence,
    /// The sequence number is too far ahead of the account's nonce.
    SequenceTooFar,
    InsufficientBalance,
    /// The node already has this transaction.
    Duplicate,
    /// The pool is full and the fee is too low to displace anything.
    PoolFull,
    /// Rejected by the consensus rules for another reason.
    Invalid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorCode {
    /// The peer does not answer this kind of request.
    Unsupported,
    /// The request was malformed or out of range.
    BadRequest,
}
