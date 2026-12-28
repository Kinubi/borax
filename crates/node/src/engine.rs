//! The node state machine.
//!
//! [`NodeEngine`] holds everything a node knows and decides everything a
//! node does, but performs no I/O of its own apart from the key-value
//! store. It is driven by calling [`NodeEngine::step`] with the current time
//! and one [`NodeInput`]; it answers with a list of [`NodeAction`]s for the
//! caller to carry out. That makes the same engine usable under tokio, on a
//! bare executor on a microcontroller, or in a single-threaded test that
//! simulates a whole network.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;
use core::ops::Bound;

use borax_core::chain::build_block_with_budget;
use borax_core::crypto::{
    Hash, Identity, PeerId, PublicKeyBytes, VerifyingKey, verifying_key_to_bytes,
};
use borax_core::errors::BlockError;
use borax_core::genesis::{ChainParams, Genesis};
use borax_core::models::block::{Block, SignedHeader};
use borax_core::models::slashing::SlashProof;
use borax_core::models::transaction::{Transaction, TransactionData};
use borax_network::discovery::MAX_RECORDS_PER_RESPONSE;
use borax_network::driver::{NetworkCommand, NetworkEvent};
use borax_network::hello::{LocalNode, PeerInfo, PeerRole};
use borax_network::wire::{
    AccountInfo, BlocksResponse, ErrorCode, RejectReason, Request, Response, Status,
};

use crate::chain::{Chain, ChainConfig, ChainError, ImportError};
use crate::config::NodeConfig;
use crate::discovery::AddressBook;
use crate::mempool::Mempool;
use crate::nodestats::{NodeCounters, NodeStats};
use crate::store::KeyValueStore;

mod checkpoint;
use checkpoint::Download;

/// Room left in a frame for everything around the blocks of a response.
const FRAME_OVERHEAD: usize = 64;

/// Something that happened, for the engine to react to.
#[derive(Debug, Clone)]
pub enum NodeInput {
    /// Nothing happened except that time passed. Send this when the deadline
    /// from [`NodeEngine::next_wake_ms`] is reached.
    Tick,
    /// An event from a network transport.
    Network(NetworkEvent),
    /// A transaction created on this device, for example by a built-in
    /// wallet.
    SubmitTransaction(Transaction),
}

/// Something the engine wants done.
#[derive(Debug, Clone)]
pub enum NodeAction {
    /// Pass this command to the network transport.
    Network(NetworkCommand),
    /// Tell whoever is watching. Safe to ignore.
    Notify(Notification),
}

/// Progress reports for logs and user interfaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notification {
    PeerConnected {
        peer: PeerId,
        role: PeerRole,
    },
    PeerDisconnected {
        peer: PeerId,
    },
    /// The canonical chain has a new tip.
    HeadChanged {
        height: u64,
        slot: u64,
        hash: Hash,
        transactions: usize,
        /// Number of previously canonical blocks this replaced.
        reverted: usize,
    },
    /// This node proposed a block.
    BlockProduced {
        height: u64,
        slot: u64,
        hash: Hash,
    },
    /// A transaction entered the pool.
    TransactionPooled {
        id: Hash,
    },
    /// A validator was caught signing two blocks for one slot, and a slash
    /// transaction has been queued.
    EquivocationDetected {
        validator: PublicKeyBytes,
        slot: u64,
    },
    /// A peer was dropped for sending something invalid.
    PeerDropped {
        peer: PeerId,
        reason: DropReason,
    },
    /// The store failed. The node keeps running but may fall behind.
    StorageError,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
    RateLimited,
    InvalidBlock(BlockError),
    /// The peer's chain forks from ours below our finalized block.
    IncompatibleChain,
    WrongGenesis,
}

struct RequestWindow {
    window_start: u64,
    requests_received: u32,
}

struct Peer {
    score: i8,
    retry_at: u64,
    checkpoint_retry: Option<u64>,
    info: PeerInfo,
    /// The highest block the peer is believed to have.
    head_height: u64,
    /// Next height to request while walking the peer's fork from our
    /// finalized block. `None` when simply extending our head.
    fork_cursor: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestKind {
    Checkpoint,
    Status,
    Blocks { from: u64, to: u64 },
    Peers,
}

struct PendingRequest {
    peer: PeerId,
    kind: RequestKind,
    deadline_ms: u64,
}

enum BlockOutcome {
    Imported,
    Known,
    /// The block is for a slot that has not started yet.
    Early,
    UnknownParent,
    Invalid(BlockError),
    Failed,
}

/// A full node: chain, transaction pool, peer bookkeeping and, optionally,
/// block production.
pub struct NodeEngine {
    download: Option<Download>,
    config: NodeConfig,
    chain: Chain,
    mempool: Mempool,
    identity: Box<dyn Identity + Send>,
    peers: BTreeMap<PeerId, Peer>,
    banned_until: BTreeMap<PeerId, u64>,
    windows: BTreeMap<PeerId, RequestWindow>,
    requests: BTreeMap<u64, PendingRequest>,
    next_request_id: u64,
    /// First signed header seen per validator and slot, for spotting a
    /// second, different one.
    seen_headers: BTreeMap<(PublicKeyBytes, u64), SignedHeader>,
    reported: BTreeSet<PublicKeyBytes>,
    last_proposed_slot: Option<u64>,
    /// Slot and parent for which production was last attempted.
    last_attempt: Option<(u64, Hash)>,
    /// Other nodes and where to reach them.
    book: AddressBook,
    /// When to next ask a peer for addresses.
    next_discovery_ms: u64,
    /// The peer asked last, so that each gets a turn.
    last_asked: Option<PeerId>,
    actions: Vec<NodeAction>,
    counters: NodeCounters,
    started_at_ms: Option<u64>,
}

impl NodeEngine {
    /// Opens (or creates) the chain in `store` and builds a node around it.
    ///
    /// `identity` is the node's own key. It signs the network handshake and
    /// any slashing reports, and, if [`NodeConfig::produce_blocks`] is set
    /// and the key is staked, the blocks this node proposes.
    pub fn new(
        genesis: &Genesis,
        store: Box<dyn KeyValueStore + Send>,
        identity: Box<dyn Identity + Send>,
        config: NodeConfig,
    ) -> Result<Self, ChainError> {
        let chain = Chain::open(
            genesis,
            store,
            ChainConfig {
                snapshot_interval: config
                    .snapshot_interval
                    .unwrap_or(genesis.params.finality_depth),
                block_retention: config.block_retention,
            },
        )?;
        let last_proposed_slot = chain.last_proposed_slot()?;
        let mut book = AddressBook::new(identity.peer_id(), config.max_known_peers);
        if config.discovery_interval_ms.is_some() {
            book.restore(&chain)?;
        }
        let download = match config.trusted_checkpoint {
            Some(pin) if chain.needs_checkpoint(pin)? => {
                if config.max_checkpoint_bytes == 0 {
                    return Err(ChainError::CheckpointDisabled);
                }
                Some(Download::new(pin))
            }
            _ => None,
        };

        Ok(Self {
            download,
            mempool: Mempool::new(config.mempool_capacity),
            book,
            banned_until: BTreeMap::new(),
            windows: BTreeMap::new(),
            next_discovery_ms: 0,
            last_asked: None,
            config,
            chain,
            identity,
            peers: BTreeMap::new(),
            requests: BTreeMap::new(),
            next_request_id: 1,
            seen_headers: BTreeMap::new(),
            reported: BTreeSet::new(),
            last_proposed_slot,
            last_attempt: None,
            actions: Vec::new(),
            counters: NodeCounters::new(),
            started_at_ms: None,
        })
    }

    pub fn chain(&self) -> &Chain {
        &self.chain
    }

    /// Shuts the node down and returns its store.
    pub fn into_store(self) -> Box<dyn KeyValueStore + Send> {
        self.chain.into_store()
    }

    pub fn params(&self) -> &ChainParams {
        self.chain.params()
    }

    pub fn mempool(&self) -> &Mempool {
        &self.mempool
    }

    pub fn identity(&self) -> &dyn Identity {
        self.identity.as_ref()
    }

    /// Number of peers that completed the handshake.
    pub fn peer_count(&self) -> usize {
        self.peers.len()
    }

    /// Recent block sync reliability, scoped to this connection.
    pub fn peer_score(&self, peer: &PeerId) -> Option<i8> {
        self.peers.get(peer).map(|p| p.score)
    }

    /// What network transports should announce about this node in the
    /// handshake.
    pub fn local_node(&self) -> LocalNode {
        LocalNode {
            genesis_hash: self.chain.genesis_hash(),
            role: PeerRole::Node,
            max_frame_len: self.config.max_frame_len,
            max_blocks_per_response: self.config.max_blocks_per_response,
        }
    }

    /// This node's view of the chain, as sent to peers.
    pub fn status(&self) -> Status {
        let head = self.chain.head();
        Status {
            genesis_hash: self.chain.genesis_hash(),
            head_height: head.height,
            head_hash: self.chain.head_hash(),
            head_slot: head.slot,
            finalized_height: self.chain.finalized().height,
            earliest_height: self.chain.earliest_height(),
        }
    }

    /// Balances of `key` at the current head.
    pub fn account(&self, key: &VerifyingKey) -> AccountInfo {
        let key = verifying_key_to_bytes(key);
        let account = self.chain.head_state().account(&key);
        AccountInfo {
            balance: account.balance,
            nonce: account.nonce,
            pending_nonce: self.mempool.pending_nonce(&key, account.nonce),
            stake: account.stake,
            unstaking: account
                .unstaking
                .iter()
                .fold(0u64, |total, request| total.saturating_add(request.amount)),
            height: self.chain.head().height,
        }
    }

    /// The unix time in milliseconds at which [`NodeInput::Tick`] should
    /// next be delivered, if nothing else happens first.
    pub fn next_wake_ms(&self, now_ms: u64) -> Option<u64> {
        let mut wake = self.requests.values().map(|r| r.deadline_ms).min();
        if self.download.is_none() && !self.downloading_blocks() {
            for peer in self.peers.values() {
                if peer.retry_at != 0
                    && (peer.head_height > self.chain.head().height || peer.fork_cursor.is_some())
                {
                    wake = Some(wake.map_or(peer.retry_at, |w| w.min(peer.retry_at)));
                }
            }
        }
        // With nobody to ask and nobody to dial there is nothing to wake for.
        let discovering = !self.peers.is_empty() || self.book.len() > 0;
        if self.config.discovery_interval_ms.is_some() && discovering {
            let next = self.next_discovery_ms;
            wake = Some(wake.map_or(next, |w| w.min(next)));
        }

        if self.download.is_some() {
            if !self
                .requests
                .values()
                .any(|p| p.kind == RequestKind::Checkpoint)
                && let Some(retry) = self.peers.values().filter_map(|p| p.checkpoint_retry).min()
            {
                wake = Some(wake.map_or(retry, |w| w.min(retry)));
            }
        } else if self.config.produce_blocks {
            let params = self.chain.params();
            let next_slot_start = match params.slot_at(now_ms) {
                Some(slot) => params.slot_start_ms(slot + 1),
                None => params.genesis_time_ms,
            };
            wake = Some(wake.map_or(next_slot_start, |w| w.min(next_slot_start)));
        }
        wake
    }

    /// Advances the node. `now_ms` is unix time in milliseconds.
    pub fn step(&mut self, now_ms: u64, input: NodeInput) -> Vec<NodeAction> {
        self.started_at_ms.get_or_insert(now_ms);
        self.banned_until.retain(|peer, until| {
            if *until <= now_ms {
                self.book.unblock(peer);
                return false;
            }
            true
        });
        match input {
            NodeInput::Tick => {}
            NodeInput::Network(event) => self.on_network(now_ms, event),
            NodeInput::SubmitTransaction(transaction) => {
                let _ = self.accept_transaction(None, transaction);
            }
        }

        self.expire_requests(now_ms);
        if self.download.is_some() {
            self.continue_checkpoint(now_ms);
        } else {
            self.continue_sync(now_ms);
        }
        self.discover(now_ms);
        if self.config.discovery_interval_ms.is_some()
            && self.book.persist(&mut self.chain).is_err()
        {
            self.notify(Notification::StorageError);
        }
        if self.download.is_none() {
            self.maybe_produce(now_ms);
        }
        core::mem::take(&mut self.actions)
    }

    pub fn stats(&self, now_ms: u64) -> NodeStats {
        let sync_target = self
            .peers
            .values()
            .filter(|peer| peer.info.role == PeerRole::Node)
            .map(|peer| peer.head_height)
            .max();
        NodeStats {
            head_height: self.chain.head().height,
            finalized_height: self.chain.finalized().height,
            connected_peers: self.peer_count(),
            known_peers: self.known_peer_count(),
            pending_transactions: self.mempool.len(),
            sync_target,
            uptime_ms: now_ms.saturating_sub(self.started_at_ms.unwrap_or(now_ms)),
            node_counters: self.counters,
        }
    }

    fn on_network(&mut self, now_ms: u64, event: NetworkEvent) {
        match event {
            NetworkEvent::PeerConnected { info } => {
                let peer = info.peer;
                let role = info.role;
                if self.banned_until.contains_key(&peer)
                    || (!self.peers.contains_key(&peer)
                        && self.peers.len() >= self.config.max_connections)
                {
                    self.actions
                        .push(NodeAction::Network(NetworkCommand::Disconnect { peer }));
                    return;
                }
                self.peers.insert(
                    peer,
                    Peer {
                        score: 0,
                        retry_at: 0,
                        checkpoint_retry: (role == PeerRole::Node)
                            .then(|| now_ms.saturating_add(self.config.request_timeout_ms.max(1))),
                        info,
                        head_height: 0,
                        fork_cursor: None,
                    },
                );
                self.notify(Notification::PeerConnected { peer, role });
                if role == PeerRole::Node {
                    self.book.on_connected(&peer);
                    self.send_request(now_ms, peer, RequestKind::Status, Request::Status);
                    if self.config.discovery_interval_ms.is_some() {
                        self.send_request(now_ms, peer, RequestKind::Peers, Request::Peers);
                    }
                }
            }
            NetworkEvent::LocalAddress { address } => self.book.add_local_address(address),
            NetworkEvent::PeerDisconnected { peer } => {
                let retry = self.config.discovery_interval_ms.unwrap_or(0);
                self.book
                    .on_disconnected(&peer, now_ms.saturating_add(retry));
                self.forget_peer(peer);
            }
            NetworkEvent::Request { peer, id, request } => {
                if self.peers.contains_key(&peer) {
                    self.windows
                        .retain(|_, window| now_ms.saturating_sub(window.window_start) < 1000);
                    // Do not evict a live window to admit a new identity.
                    if self.windows.len() >= self.config.max_connections.saturating_mul(2)
                        && !self.windows.contains_key(&peer)
                    {
                        self.actions
                            .push(NodeAction::Network(NetworkCommand::Disconnect { peer }));
                        return;
                    }
                    let entry = self.windows.entry(peer).or_insert(RequestWindow {
                        window_start: now_ms,
                        requests_received: 0,
                    });
                    if entry.requests_received >= self.config.requests_per_second {
                        self.drop_peer(now_ms, peer, DropReason::RateLimited);
                        return;
                    }
                    entry.requests_received += 1;
                    self.on_request(now_ms, peer, id, request);
                }
            }
            NetworkEvent::Response { peer, id, response } => {
                let known = self
                    .requests
                    .get(&id)
                    .is_some_and(|pending| pending.peer == peer);
                if known && let Some(pending) = self.requests.remove(&id) {
                    self.on_response(now_ms, peer, pending.kind, response);
                }
            }
            NetworkEvent::RequestFailed { peer, id } => {
                if self
                    .requests
                    .get(&id)
                    .is_some_and(|pending| pending.peer == peer)
                    && let Some(request) = self.requests.remove(&id)
                    && matches!(request.kind, RequestKind::Blocks { .. })
                {
                    self.sync_failed(now_ms, peer);
                }
            }
        }
    }

    fn on_request(&mut self, now_ms: u64, peer: PeerId, id: u64, request: Request) {
        let response = match request {
            Request::Checkpoint { pin, offset } => self.serve_checkpoint(peer, pin, offset),
            Request::Status => Response::Status(self.status()),
            Request::Blocks {
                from_height,
                to_height,
            } => self.serve_blocks(&peer, from_height, to_height),
            Request::AnnounceBlock(block) => {
                self.respond(peer, id, Response::Ack);
                self.on_announced_block(now_ms, peer, block);
                return;
            }
            Request::AnnounceTransaction(transaction) => {
                self.respond(peer, id, Response::Ack);
                let _ = self.accept_transaction(Some(peer), transaction);
                return;
            }
            Request::Account { key } => Response::Account(self.account(&key)),
            Request::SubmitTransaction(transaction) => {
                match self.accept_transaction(Some(peer), transaction) {
                    Ok(id) => Response::TransactionAccepted(id),
                    Err(reason) => Response::TransactionRejected(reason),
                }
            }
            Request::Peers => self.serve_peers(now_ms, &peer),
        };
        self.respond(peer, id, response);
    }

    fn serve_blocks(&mut self, peer: &PeerId, from_height: u64, to_height: u64) -> Response {
        if from_height > to_height {
            return Response::Error(ErrorCode::BadRequest);
        }
        let (peer_blocks, peer_frame) = self.peers.get(peer).map_or((u16::MAX, u32::MAX), |peer| {
            (peer.info.max_blocks_per_response, peer.info.max_frame_len)
        });
        let max_blocks = peer_blocks.min(self.config.max_blocks_per_response).max(1) as usize;
        let max_bytes =
            (peer_frame.min(self.config.max_frame_len) as usize).saturating_sub(FRAME_OVERHEAD);

        match self
            .chain
            .canonical_blocks(from_height, to_height, max_blocks, max_bytes)
        {
            Ok(blocks) => Response::Blocks(BlocksResponse {
                blocks,
                head_height: self.chain.head().height,
            }),
            Err(_) => {
                self.notify(Notification::StorageError);
                Response::Blocks(BlocksResponse {
                    blocks: Vec::new(),
                    head_height: self.chain.head().height,
                })
            }
        }
    }

    fn on_response(&mut self, now_ms: u64, peer: PeerId, kind: RequestKind, response: Response) {
        match (kind, response) {
            (RequestKind::Status, Response::Status(status)) => {
                if status.genesis_hash != self.chain.genesis_hash() {
                    self.drop_peer(now_ms, peer, DropReason::WrongGenesis);
                    return;
                }
                if let Some(entry) = self.peers.get_mut(&peer) {
                    entry.head_height = status.head_height;
                    entry.checkpoint_retry = Some(now_ms);
                }
            }
            (RequestKind::Checkpoint, Response::Checkpoint { total, bytes }) => {
                self.on_checkpoint(now_ms, peer, total, bytes);
            }
            (RequestKind::Checkpoint, _) => {
                log::warn!(
                    "peer cannot serve the pinned checkpoint; check the pin and snapshot limits"
                );
            }
            (RequestKind::Blocks { from, to }, Response::Blocks(response)) => {
                if response.blocks.iter().enumerate().any(|(i, block)| {
                    block.header.height > to
                        || from.checked_add(i as u64) != Some(block.header.height)
                }) {
                    self.sync_failed(now_ms, peer);
                    return;
                }
                self.on_blocks(now_ms, peer, response);
            }
            (RequestKind::Blocks { .. }, _) => self.sync_failed(now_ms, peer),
            (RequestKind::Peers, Response::Peers(records)) => {
                let peers = &self.peers;
                let mut learned = false;
                for record in records.into_iter().take(MAX_RECORDS_PER_RESPONSE) {
                    learned |= self
                        .book
                        .insert(peer, record, |known| peers.contains_key(known));
                }
                if learned {
                    self.dial_known(now_ms);
                }
            }
            _ => {}
        }
    }

    fn on_blocks(&mut self, now_ms: u64, peer: PeerId, response: BlocksResponse) {
        let Some(entry) = self.peers.get_mut(&peer) else {
            return;
        };
        entry.head_height = response.head_height;
        entry.retry_at = 0;
        let walking_fork = entry.fork_cursor.is_some();

        if response.blocks.is_empty() {
            // The peer cannot serve this range, typically because it pruned
            // it. Stop asking this peer.
            entry.head_height = 0;
            entry.fork_cursor = None;
            return;
        }

        for block in response.blocks {
            let height = block.header.height;
            match self.receive_block(now_ms, Some(peer), block) {
                BlockOutcome::Imported | BlockOutcome::Known => {
                    if let Some(entry) = self.peers.get_mut(&peer)
                        && entry.fork_cursor.is_some()
                    {
                        entry.fork_cursor = Some(height + 1);
                    }
                }
                BlockOutcome::UnknownParent => {
                    if walking_fork {
                        // Even from our finalized block the peer's chain
                        // does not connect.
                        self.drop_peer(now_ms, peer, DropReason::IncompatibleChain);
                    } else if let Some(entry) = self.peers.get_mut(&peer) {
                        entry.fork_cursor = Some(self.chain.finalized().height + 1);
                    }
                    return;
                }
                BlockOutcome::Invalid(error) => {
                    self.drop_peer(now_ms, peer, DropReason::InvalidBlock(error));
                    return;
                }
                BlockOutcome::Early | BlockOutcome::Failed => {
                    if let Some(entry) = self.peers.get_mut(&peer) {
                        entry.head_height = 0;
                        entry.fork_cursor = None;
                    }
                    return;
                }
            }
        }

        if let Some(entry) = self.peers.get_mut(&peer) {
            entry.score = entry.score.saturating_add(1).min(8);
        }
        if let Some(entry) = self.peers.get_mut(&peer)
            && entry
                .fork_cursor
                .is_some_and(|cursor| cursor > entry.head_height)
        {
            entry.fork_cursor = None;
        }
    }

    fn on_announced_block(&mut self, now_ms: u64, peer: PeerId, block: Block) {
        let height = block.header.height;
        if self.download.is_some() {
            if let Some(entry) = self.peers.get_mut(&peer) {
                entry.head_height = entry.head_height.max(height);
            }
            return;
        }
        match self.receive_block(now_ms, Some(peer), block) {
            BlockOutcome::Imported | BlockOutcome::Known => {
                if let Some(entry) = self.peers.get_mut(&peer) {
                    entry.head_height = entry.head_height.max(height);
                }
            }
            BlockOutcome::UnknownParent => {
                let head_height = self.chain.head().height;
                let finalized_height = self.chain.finalized().height;
                if let Some(entry) = self.peers.get_mut(&peer) {
                    entry.head_height = entry.head_height.max(height);
                    // A block at or below our next height with a parent we
                    // do not have is on another fork: fetch that fork.
                    if height <= head_height + 1
                        && height > finalized_height
                        && entry.fork_cursor.is_none()
                    {
                        entry.fork_cursor = Some(finalized_height + 1);
                    }
                }
            }
            BlockOutcome::Invalid(error) => {
                self.drop_peer(now_ms, peer, DropReason::InvalidBlock(error));
            }
            _ => {}
        }
    }

    /// Validates a block from the network or from local production and, if
    /// it is new, adds it to the chain and passes it on.
    fn receive_block(&mut self, now_ms: u64, source: Option<PeerId>, block: Block) -> BlockOutcome {
        let hash = block.hash();
        if self.chain.contains(&hash) {
            return BlockOutcome::Known;
        }

        // Allow one slot of clock disagreement between nodes.
        let params = self.chain.params();
        let earliest_acceptable = params
            .slot_start_ms(block.header.slot)
            .saturating_sub(params.slot_duration_ms);
        if now_ms < earliest_acceptable {
            return BlockOutcome::Early;
        }

        if block.verify_signature().is_ok() {
            self.watch_for_equivocation(&block);
        }

        match self.chain.import(block.clone()) {
            Ok(imported) => {
                if imported.became_head {
                    if !imported.reverted.is_empty() {
                        for reverted in &imported.reverted {
                            for transaction in &reverted.transactions {
                                let _ = self.mempool.add(
                                    self.chain.params(),
                                    self.chain.head_state(),
                                    transaction.clone(),
                                );
                            }
                        }
                        self.counters.record_reorg();
                    }
                    self.mempool.prune(self.chain.head_state());
                    self.prune_seen_headers();

                    let head = self.chain.head();
                    let notification = Notification::HeadChanged {
                        height: head.height,
                        slot: head.slot,
                        hash: imported.hash,
                        transactions: block.transactions.len(),
                        reverted: imported.reverted.len(),
                    };
                    self.notify(notification);
                }
                self.counters
                    .record_block_imported(block.transactions.len());
                self.announce(source, Request::AnnounceBlock(block));

                BlockOutcome::Imported
            }
            Err(ImportError::Duplicate) => BlockOutcome::Known,
            Err(ImportError::UnknownParent) => BlockOutcome::UnknownParent,
            Err(ImportError::Invalid(error)) => BlockOutcome::Invalid(error),
            Err(ImportError::Store(_)) => {
                self.notify(Notification::StorageError);

                BlockOutcome::Failed
            }
        }
    }

    fn accept_transaction(
        &mut self,
        source: Option<PeerId>,
        transaction: Transaction,
    ) -> Result<Hash, RejectReason> {
        if self.download.is_some() {
            self.counters.record_transaction_rejected();
            return Err(RejectReason::Invalid);
        }
        match self.mempool.add(
            self.chain.params(),
            self.chain.head_state(),
            transaction.clone(),
        ) {
            Ok(id) => {
                self.notify(Notification::TransactionPooled { id });
                self.announce(source, Request::AnnounceTransaction(transaction));
                self.counters.record_transaction_accepted();
                Ok(id)
            }
            Err(err) => {
                self.counters.record_transaction_rejected();
                Err(err)
            }
        }
    }

    /// Remembers one signed header per active validator and slot. A second,
    /// different header for the same pair is proof of equivocation.
    fn watch_for_equivocation(&mut self, block: &Block) {
        let Some(signed) = block.signed_header() else {
            return;
        };
        let validator = verifying_key_to_bytes(&signed.header.validator);
        let is_validator = self
            .chain
            .head_state()
            .validators
            .iter()
            .any(|v| v.key == validator);
        if !is_validator || self.reported.contains(&validator) {
            return;
        }

        let slot = signed.header.slot;
        let key = (validator, slot);
        let Some(first) = self.seen_headers.get(&key) else {
            self.seen_headers.insert(key, signed);
            return;
        };
        if first.header.hash() == signed.header.hash() {
            return;
        }

        let proof = SlashProof {
            first: first.clone(),
            second: signed,
        };
        self.reported.insert(validator);
        self.notify(Notification::EquivocationDetected { validator, slot });

        let own_key = self.identity.public_key_bytes();
        let nonce = self.chain.head_state().account(&own_key).nonce;
        let sequence = self.mempool.pending_nonce(&own_key, nonce);
        if let Ok(transaction) = Transaction::sign(
            self.identity.as_ref(),
            self.chain.params().chain_id,
            TransactionData::Slash {
                proof: Box::new(proof),
            },
            sequence,
            0,
        ) {
            let _ = self.accept_transaction(None, transaction);
        }
    }

    fn prune_seen_headers(&mut self) {
        let params = self.chain.params();
        let horizon = self
            .chain
            .head()
            .slot
            .saturating_sub(params.epoch_length.saturating_mul(2));
        self.seen_headers.retain(|(_, slot), _| *slot >= horizon);
    }

    fn sync_failed(&mut self, now_ms: u64, peer: PeerId) {
        if let Some(entry) = self.peers.get_mut(&peer) {
            entry.score = entry.score.saturating_sub(2).max(-8);
            entry.retry_at = now_ms.saturating_add(self.config.request_timeout_ms.max(1));
        }
    }

    fn downloading_blocks(&self) -> bool {
        self.requests
            .values()
            .any(|p| matches!(p.kind, RequestKind::Blocks { .. }))
    }

    /// Prefer reliable peers, then the furthest ahead.
    fn continue_sync(&mut self, now_ms: u64) {
        if self.downloading_blocks() {
            return;
        }

        let head_height = self.chain.head().height;
        let best = self
            .peers
            .iter()
            .filter(|(_, peer)| peer.info.role == PeerRole::Node && peer.retry_at <= now_ms)
            .filter(|(_, peer)| peer.head_height > head_height || peer.fork_cursor.is_some())
            .max_by_key(|(_, peer)| (peer.score, peer.head_height))
            .map(|(id, peer)| (*id, peer.fork_cursor, peer.info.max_blocks_per_response));
        let Some((peer, fork_cursor, peer_page)) = best else {
            return;
        };

        let page = peer_page.min(self.config.max_blocks_per_response).max(1) as u64;
        let from_height = fork_cursor.unwrap_or(head_height + 1);
        let to_height = from_height.saturating_add(page - 1);
        let request = Request::Blocks {
            from_height,
            to_height,
        };
        self.send_request(
            now_ms,
            peer,
            RequestKind::Blocks {
                from: from_height,
                to: to_height,
            },
            request,
        );
    }

    fn maybe_produce(&mut self, now_ms: u64) {
        if !self.config.produce_blocks {
            return;
        }
        // Do not build on a head that is about to be replaced.
        if self.downloading_blocks() {
            return;
        }

        let Some(slot) = self.chain.params().slot_at(now_ms) else {
            return;
        };
        if slot <= self.chain.head().slot || self.last_proposed_slot.is_some_and(|s| slot <= s) {
            return;
        }
        let attempt = (slot, self.chain.head_hash());
        if self.last_attempt == Some(attempt) {
            return;
        }
        self.last_attempt = Some(attempt);

        let budget = (self.config.max_frame_len as usize).saturating_sub(FRAME_OVERHEAD);
        let built = match build_block_with_budget(
            self.chain.params(),
            self.chain.head(),
            self.chain.head_state(),
            slot,
            self.mempool.candidates(),
            self.identity.as_ref(),
            (
                self.mempool.transaction_budget(budget),
                Mempool::transaction_cost,
            ),
        ) {
            Ok(built) => built,
            // Most of the time it is simply someone else's slot.
            Err(_) => return,
        };

        if borax_network::framing::encoded_len(&built.block) > budget {
            log::warn!("block exceeds the configured frame budget");
            return;
        }
        // Record the slot before the block can leave the node.
        if self.chain.record_proposal(slot).is_err() {
            self.notify(Notification::StorageError);
            return;
        }
        self.last_proposed_slot = Some(slot);

        let block = built.block;
        let (height, hash) = (block.header.height, block.hash());
        if matches!(
            self.receive_block(now_ms, None, block),
            BlockOutcome::Imported
        ) {
            self.notify(Notification::BlockProduced { height, slot, hash });
        }
    }

    /// Once per discovery interval, asks one peer for the nodes it knows
    /// and tries to connect to some of the nodes already known.
    fn discover(&mut self, now_ms: u64) {
        let Some(interval) = self.config.discovery_interval_ms else {
            return;
        };
        if now_ms < self.next_discovery_ms {
            return;
        }
        self.next_discovery_ms = now_ms.saturating_add(interval);

        let is_node = |(_, peer): &(&PeerId, &Peer)| peer.info.role == PeerRole::Node;
        let after = self.last_asked.unwrap_or([0xff; 32]);
        let next = self
            .peers
            .range((Bound::Excluded(after), Bound::Unbounded))
            .find(is_node)
            .or_else(|| self.peers.iter().find(is_node))
            .map(|(peer, _)| *peer);
        if let Some(peer) = next {
            self.last_asked = Some(peer);
            let waiting = self
                .requests
                .values()
                .any(|pending| pending.peer == peer && pending.kind == RequestKind::Peers);
            if !waiting {
                self.send_request(now_ms, peer, RequestKind::Peers, Request::Peers);
            }
        }
        self.dial_known(now_ms);
    }

    /// Dials known nodes if fewer than the target number are connected.
    fn dial_known(&mut self, now_ms: u64) {
        let Some(interval) = self.config.discovery_interval_ms else {
            return;
        };
        let connected = self
            .peers
            .values()
            .filter(|peer| peer.info.role == PeerRole::Node)
            .count();
        let wanted = self
            .config
            .target_peers
            .saturating_sub(connected)
            .min(self.config.max_connections.saturating_sub(self.peers.len()));
        if wanted == 0 {
            return;
        }
        let peers = &self.peers;
        let addresses = self
            .book
            .dial_candidates(now_ms, interval, wanted, |peer| peers.contains_key(peer));
        for address in addresses {
            self.actions
                .push(NodeAction::Network(NetworkCommand::Dial { address }));
        }
    }

    /// Answers `Request::Peers`.
    fn serve_peers(&mut self, now_ms: u64, requester: &PeerId) -> Response {
        if self.config.discovery_interval_ms.is_none() {
            return Response::Peers(Vec::new());
        }
        // Half the requester's frame limit leaves ample room for encoding.
        let max_bytes = self
            .peers
            .get(requester)
            .map_or(0, |peer| peer.info.max_frame_len as usize / 2);
        let peers = &self.peers;
        Response::Peers(self.book.records_for(
            now_ms,
            self.identity.as_ref(),
            requester,
            max_bytes,
            |peer| peers.contains_key(peer),
        ))
    }

    /// How many other nodes' addresses the node knows.
    pub fn known_peer_count(&self) -> usize {
        self.book.len()
    }

    fn expire_requests(&mut self, now_ms: u64) {
        let expired = self
            .requests
            .values()
            .find(|p| matches!(p.kind, RequestKind::Blocks { .. }) && p.deadline_ms <= now_ms)
            .map(|p| p.peer);
        self.requests
            .retain(|_, pending| pending.deadline_ms > now_ms);
        if let Some(peer) = expired {
            self.sync_failed(now_ms, peer);
        }
    }

    fn send_request(&mut self, now_ms: u64, peer: PeerId, kind: RequestKind, request: Request) {
        let id = self.allocate_request_id();
        self.requests.insert(
            id,
            PendingRequest {
                peer,
                kind,
                deadline_ms: now_ms.saturating_add(self.config.request_timeout_ms),
            },
        );
        self.actions
            .push(NodeAction::Network(NetworkCommand::Request {
                peer,
                id,
                request,
            }));
    }

    /// Sends `request` to every node peer except `source`. Replies are not
    /// tracked.
    fn announce(&mut self, source: Option<PeerId>, request: Request) {
        let targets: Vec<PeerId> = self
            .peers
            .iter()
            .filter(|(id, peer)| peer.info.role == PeerRole::Node && Some(**id) != source)
            .map(|(id, _)| *id)
            .collect();
        for peer in targets {
            let id = self.allocate_request_id();
            self.actions
                .push(NodeAction::Network(NetworkCommand::Request {
                    peer,
                    id,
                    request: request.clone(),
                }));
        }
    }

    fn allocate_request_id(&mut self) -> u64 {
        let id = self.next_request_id;
        self.next_request_id = self.next_request_id.wrapping_add(1);
        id
    }

    fn respond(&mut self, peer: PeerId, id: u64, response: Response) {
        self.actions
            .push(NodeAction::Network(NetworkCommand::Respond {
                peer,
                id,
                response,
            }));
    }

    fn drop_peer(&mut self, now_ms: u64, peer: PeerId, reason: DropReason) {
        if self.banned_until.len() >= self.config.max_connections
            && let Some(oldest) = self
                .banned_until
                .iter()
                .min_by_key(|(_, at)| **at)
                .map(|(id, _)| *id)
        {
            self.banned_until.remove(&oldest);
            self.book.unblock(&oldest);
        }
        self.banned_until
            .insert(peer, now_ms.saturating_add(self.config.ban_duration_ms));
        self.book.block(peer);
        self.notify(Notification::PeerDropped { peer, reason });
        self.actions
            .push(NodeAction::Network(NetworkCommand::Disconnect { peer }));
        self.peers.remove(&peer);
        self.requests.retain(|_, pending| pending.peer != peer);
    }

    fn forget_peer(&mut self, peer: PeerId) {
        if self.peers.remove(&peer).is_some() {
            self.requests.retain(|_, pending| pending.peer != peer);
            self.notify(Notification::PeerDisconnected { peer });
        }
    }

    fn notify(&mut self, notification: Notification) {
        match notification {
            Notification::StorageError => self.counters.record_storage_error(),
            Notification::BlockProduced { .. } => self.counters.record_block_produced(),
            _ => {}
        }
        self.actions.push(NodeAction::Notify(notification));
    }
}
