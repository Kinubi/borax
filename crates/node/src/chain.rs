//! The block tree a node keeps in memory, backed by the durable store.
//!
//! Only the recent, still-reversible part of the chain is held in memory:
//! every block above the finalized block, on every fork, together with its
//! state. Everything older lives in the store and is addressed by height.
//!
//! What is written, and when:
//!
//! - every accepted block, under its hash;
//! - the height index, for blocks on the canonical chain;
//! - a state snapshot, once every `snapshot_interval` finalized blocks.
//!
//! On restart the chain loads the latest snapshot (the *anchor*) and replays
//! the canonical blocks above it. Writing one snapshot per interval rather
//! than one per block is what keeps flash wear acceptable on embedded
//! targets.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;

use borax_core::chain::{apply_block, is_better_head};
use borax_core::crypto::{Hash, Signature};
use borax_core::errors::{BlockError, GenesisError};
use borax_core::genesis::{ChainParams, Genesis};
use borax_core::models::block::{Block, BlockHeader, SignedHeader};
use borax_core::state::State;
use borax_core::traits::{FromBytes, ToBytes};
use borax_network::framing::encoded_len;

use crate::store::{Column, KeyValueStore, StoreError};

const META_GENESIS: &[u8] = b"genesis";
const META_ANCHOR: &[u8] = b"anchor";
const META_BOOTSTRAP: &[u8] = b"bootstrap";
const META_FLOOR: &[u8] = b"floor";
const META_LAST_PROPOSED: &[u8] = b"last_proposed";
const META_PEERS: &[u8] = b"peers_v1";

fn checkpoint_hash(genesis: &Hash, block: &[u8], snapshot: &[u8]) -> Hash {
    borax_core::crypto::tagged_hash("borax/checkpoint/v1", &[genesis, block, snapshot])
}

/// Storage policy for a [`Chain`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChainConfig {
    /// A state snapshot is written each time the finalized height reaches a
    /// multiple of this. Larger values mean fewer writes and a longer replay
    /// on restart.
    pub snapshot_interval: u64,
    /// How many of the most recent canonical blocks to keep. `None` keeps
    /// the full history, which lets the node serve new peers from genesis.
    pub block_retention: Option<u64>,
}

/// Why a chain could not be opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChainError {
    /// A different checkpoint or ordinary replay already initialized the store.
    CheckpointMismatch,
    /// A fresh store was configured to download a checkpoint with no buffer.
    CheckpointDisabled,
    Genesis(GenesisError),
    /// The store holds a chain with a different genesis.
    GenesisMismatch,
    Store(StoreError),
}

impl From<StoreError> for ChainError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

/// Why a block was not added to the tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportError {
    /// The block is already in the tree.
    Duplicate,
    /// The block's parent is not in the tree. Either blocks in between are
    /// missing, or the block belongs to a fork below the finalized block.
    UnknownParent,
    /// The block breaks the consensus rules.
    Invalid(BlockError),
    Store(StoreError),
}

impl From<StoreError> for ImportError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

/// What importing a block changed.
#[derive(Debug, Clone)]
pub struct Imported {
    pub hash: Hash,
    /// Whether the block (or its branch) is now the head.
    pub became_head: bool,
    /// Blocks that just became canonical, oldest first. Contains only the
    /// new block unless the import caused a reorganisation.
    pub connected: Vec<Block>,
    /// Blocks that stopped being canonical, newest first.
    pub reverted: Vec<Block>,
}

struct Entry {
    header: BlockHeader,
    signature: Option<Signature>,
    state: State,
}

/// The node's view of the chain.
pub struct Chain {
    params: ChainParams,
    genesis_hash: Hash,
    config: ChainConfig,
    store: Box<dyn KeyValueStore + Send>,
    /// Every block from the finalized block upwards, on all forks.
    entries: BTreeMap<Hash, Entry>,
    head: Hash,
    finalized: Hash,
    anchor_height: u64,
    floor: u64,
    replaying: bool,
    bootstrap_pin: Option<Hash>,
    checkpoint_pin: Option<Hash>,
    checkpoint_cache: core::cell::OnceCell<(Vec<u8>, Vec<u8>)>,
}

impl Chain {
    /// Opens the chain defined by `genesis` on top of `store`, restoring any
    /// progress the store already holds.
    pub fn open(
        genesis: &Genesis,
        store: Box<dyn KeyValueStore + Send>,
        config: ChainConfig,
    ) -> Result<Self, ChainError> {
        genesis.validate().map_err(ChainError::Genesis)?;
        let genesis_block = genesis.block();
        let genesis_hash = genesis_block.hash();

        let mut chain = Self {
            params: genesis.params.clone(),
            genesis_hash,
            config: ChainConfig {
                snapshot_interval: config.snapshot_interval.max(1),
                ..config
            },
            store,
            entries: BTreeMap::new(),
            head: genesis_hash,
            finalized: genesis_hash,
            anchor_height: 0,
            floor: 0,
            replaying: false,
            bootstrap_pin: None,
            checkpoint_pin: None,
            checkpoint_cache: core::cell::OnceCell::new(),
        };

        match chain.store.get(Column::Meta, META_GENESIS)? {
            Some(stored) if stored == genesis_hash => {}
            Some(_) => return Err(ChainError::GenesisMismatch),
            None => {
                chain.put_block(&genesis_block)?;
                chain.set_canonical(0, &genesis_hash)?;
                chain.store.put(Column::Meta, META_GENESIS, &genesis_hash)?;
                chain.store.flush()?;
            }
        }
        chain.floor = chain.meta_u64(META_FLOOR)?.unwrap_or(0);
        if let Some(bytes) = chain.store.get(Column::Meta, META_BOOTSTRAP)? {
            let (pin, hash, height): (Hash, Hash, u64) =
                postcard::from_bytes(&bytes).map_err(|_| StoreError::Corrupt)?;
            chain.bootstrap_pin = Some(pin);
            chain.floor = chain.floor.max(height);
            // Finish an interrupted install after the single commit record.
            let anchor = chain.store.get(Column::Meta, META_ANCHOR)?;
            if anchor.is_none()
                || (anchor.as_deref() == Some(hash.as_slice())
                    && chain.canonical_hash(height)? != Some(hash))
            {
                chain.set_canonical(height, &hash)?;
                chain.store.put(Column::Meta, META_ANCHOR, &hash)?;
                chain.store.flush()?;
            }
        }

        let (anchor, anchor_state) = match chain.load_anchor()? {
            Some(anchor) => anchor,
            None => (genesis_block, genesis.state()),
        };
        let anchor_hash = anchor.hash();
        if anchor.header.height > 0 {
            chain.remember_checkpoint(&anchor, &anchor_state.to_bytes())?;
        }
        chain.anchor_height = anchor.header.height;
        chain.head = anchor_hash;
        chain.finalized = anchor_hash;
        chain.entries.insert(
            anchor_hash,
            Entry {
                header: anchor.header,
                signature: anchor.signature,
                state: anchor_state,
            },
        );

        chain.replay()?;
        Ok(chain)
    }

    fn load_anchor(&self) -> Result<Option<(Block, State)>, StoreError> {
        let Some(hash) = self.store.get(Column::Meta, META_ANCHOR)? else {
            return Ok(None);
        };
        let hash: Hash = hash.try_into().map_err(|_| StoreError::Corrupt)?;
        let block = self.block(&hash)?.ok_or(StoreError::Corrupt)?;
        let snapshot = self
            .store
            .get(Column::Snapshots, &hash)?
            .ok_or(StoreError::Corrupt)?;
        let state = State::from_bytes(&snapshot).map_err(|_| StoreError::Corrupt)?;
        if block.hash() != hash || state.state_root() != block.header.state_root {
            return Err(StoreError::Corrupt);
        }
        Ok(Some((block, state)))
    }

    /// Re-applies stored canonical blocks above the anchor.
    fn replay(&mut self) -> Result<(), StoreError> {
        self.replaying = true;
        let mut height = self.anchor_height + 1;
        while let Some(hash) = self.canonical_hash(height)? {
            let Some(block) = self.block(&hash)? else {
                break;
            };
            if self.import(block).is_err() {
                // The index runs ahead of what can be validated, which can
                // only happen after an unclean shutdown. Stop at the last
                // good block; peers will supply the rest.
                break;
            }
            height += 1;
        }
        self.replaying = false;
        Ok(())
    }

    pub fn params(&self) -> &ChainParams {
        &self.params
    }

    /// Hash of the genesis block.
    pub fn genesis_hash(&self) -> Hash {
        self.genesis_hash
    }

    pub fn head_hash(&self) -> Hash {
        self.head
    }

    pub fn head(&self) -> &BlockHeader {
        &self.entries[&self.head].header
    }

    /// The state after the head block.
    pub fn head_state(&self) -> &State {
        &self.entries[&self.head].state
    }

    /// Header of the newest block that can no longer be reorganised away.
    pub fn finalized(&self) -> &BlockHeader {
        &self.entries[&self.finalized].header
    }

    /// Lowest height whose block can still be read from the store.
    pub fn earliest_height(&self) -> u64 {
        self.floor
    }

    /// Whether `hash` is in the in-memory tree.
    pub fn contains(&self, hash: &Hash) -> bool {
        self.entries.contains_key(hash)
    }

    /// Number of blocks held in memory.
    pub fn tree_len(&self) -> usize {
        self.entries.len()
    }

    /// The signed header of a block in the in-memory tree.
    pub fn signed_header(&self, hash: &Hash) -> Option<SignedHeader> {
        let entry = self.entries.get(hash)?;
        Some(SignedHeader {
            header: entry.header.clone(),
            signature: entry.signature?,
        })
    }

    /// Validates `block` and adds it to the tree, switching head if it makes
    /// a better chain.
    pub fn import(&mut self, block: Block) -> Result<Imported, ImportError> {
        let hash = block.hash();
        if self.entries.contains_key(&hash) {
            return Err(ImportError::Duplicate);
        }
        let Some(parent) = self.entries.get(&block.header.previous_hash) else {
            return Err(ImportError::UnknownParent);
        };

        let state = apply_block(&self.params, &parent.header, &parent.state, &block)
            .map_err(ImportError::Invalid)?;

        if !self.replaying {
            self.put_block(&block)?;
        }
        self.entries.insert(
            hash,
            Entry {
                header: block.header.clone(),
                signature: block.signature,
                state,
            },
        );

        let mut imported = Imported {
            hash,
            became_head: false,
            connected: Vec::new(),
            reverted: Vec::new(),
        };

        if is_better_head(&block.header, self.head()) {
            imported.became_head = true;
            let old_head = self.head;
            self.head = hash;

            if block.header.previous_hash == old_head {
                if !self.replaying {
                    self.set_canonical(block.header.height, &hash)?;
                }
                imported.connected = vec![block];
            } else {
                let (connected, reverted) = self.branches(&hash, &old_head);
                for connected_hash in connected.iter().rev() {
                    let height = self.entries[connected_hash].header.height;
                    self.set_canonical(height, connected_hash)?;
                    if let Some(block) = self.block(connected_hash)? {
                        imported.connected.push(block);
                    }
                }
                for reverted_hash in &reverted {
                    if let Some(block) = self.block(reverted_hash)? {
                        imported.reverted.push(block);
                    }
                }
            }
            self.advance_finality()?;
        }

        if !self.replaying {
            self.store.flush()?;
        }
        Ok(imported)
    }

    /// Walks back from two tips to their common ancestor. Returns the hashes
    /// unique to each branch, newest first.
    fn branches(&self, new_tip: &Hash, old_tip: &Hash) -> (Vec<Hash>, Vec<Hash>) {
        let mut new_branch = Vec::new();
        let mut old_branch = Vec::new();
        let mut new_cursor = *new_tip;
        let mut old_cursor = *old_tip;

        while new_cursor != old_cursor {
            let (Some(new_entry), Some(old_entry)) =
                (self.entries.get(&new_cursor), self.entries.get(&old_cursor))
            else {
                break;
            };
            if new_entry.header.height >= old_entry.header.height {
                new_branch.push(new_cursor);
                new_cursor = new_entry.header.previous_hash;
            } else {
                old_branch.push(old_cursor);
                old_cursor = old_entry.header.previous_hash;
            }
        }
        (new_branch, old_branch)
    }

    fn ancestor_at(&self, tip: &Hash, height: u64) -> Option<Hash> {
        let mut cursor = *tip;
        loop {
            let entry = self.entries.get(&cursor)?;
            if entry.header.height == height {
                return Some(cursor);
            }
            if entry.header.height < height {
                return None;
            }
            cursor = entry.header.previous_hash;
        }
    }

    /// Moves the finalized block up behind the head, drops everything that
    /// no longer descends from it, and writes a snapshot when due.
    fn advance_finality(&mut self) -> Result<(), StoreError> {
        let target = self
            .head()
            .height
            .saturating_sub(self.params.finality_depth);
        if target <= self.finalized().height {
            return Ok(());
        }
        let Some(finalized) = self.ancestor_at(&self.head, target) else {
            return Ok(());
        };

        // The anchor must be a block that is, or once was, finalized. Pick
        // the highest multiple of the interval that is still in memory.
        let interval = self.config.snapshot_interval;
        let due = target - target % interval;
        if due > self.anchor_height
            && !self.replaying
            && let Some(anchor) = self.ancestor_at(&finalized, due)
        {
            self.write_anchor(&anchor, due)?;
        }

        let stale: Vec<Hash> = self
            .entries
            .iter()
            .filter(|(hash, entry)| {
                entry.header.height < target || self.ancestor_at(hash, target) != Some(finalized)
            })
            .map(|(hash, _)| *hash)
            .collect();
        for hash in stale {
            let Some(entry) = self.entries.remove(&hash) else {
                continue;
            };
            let canonical = self.canonical_hash(entry.header.height)? == Some(hash);
            if !canonical && !self.replaying {
                self.store.delete(Column::Blocks, &hash)?;
            }
        }
        self.finalized = finalized;

        if !self.replaying {
            self.prune_history()?;
        }
        Ok(())
    }

    fn write_anchor(&mut self, hash: &Hash, height: u64) -> Result<(), StoreError> {
        let previous = self.store.get(Column::Meta, META_ANCHOR)?;
        let snapshot = self.entries[hash].state.to_bytes();
        self.store.put(Column::Snapshots, hash, &snapshot)?;
        self.store.put(Column::Meta, META_ANCHOR, hash)?;
        if let Some(previous) = previous
            && previous != hash
        {
            self.store.delete(Column::Snapshots, &previous)?;
        }
        self.anchor_height = height;
        let block = self.block(hash)?.ok_or(StoreError::Corrupt)?;
        self.remember_checkpoint(&block, &snapshot)?;
        Ok(())
    }

    fn remember_checkpoint(&mut self, block: &Block, snapshot: &[u8]) -> Result<(), StoreError> {
        let encoded = postcard::to_allocvec(block).map_err(|_| StoreError::Corrupt)?;
        let pin = checkpoint_hash(&self.genesis_hash, &encoded, snapshot);
        self.checkpoint_cache.take();
        self.checkpoint_pin = Some(pin);
        log::info!(
            "checkpoint at height {}: {}",
            block.header.height,
            borax_core::hex::encode(&pin)
        );
        Ok(())
    }

    /// The operator pin of the current finalized snapshot, if one exists.
    pub fn checkpoint_pin(&self) -> Option<Hash> {
        self.checkpoint_pin
    }

    pub(crate) fn needs_checkpoint(&self, pin: Hash) -> Result<bool, ChainError> {
        match self.bootstrap_pin {
            Some(existing) if existing == pin => Ok(false),
            None if self.head().height == 0 => Ok(true),
            _ => Err(ChainError::CheckpointMismatch),
        }
    }

    pub(crate) fn checkpoint_chunk(
        &self,
        pin: Hash,
        offset: usize,
        limit: usize,
        cap: u32,
    ) -> Result<Option<(u32, Vec<u8>)>, StoreError> {
        if self.checkpoint_pin != Some(pin) || limit == 0 || cap == 0 {
            return Ok(None);
        }
        if self.checkpoint_cache.get().is_none() {
            let hash = self
                .canonical_hash(self.anchor_height)?
                .ok_or(StoreError::Corrupt)?;
            let block = self
                .store
                .get(Column::Blocks, &hash)?
                .ok_or(StoreError::Corrupt)?;
            let snapshot = self
                .store
                .get(Column::Snapshots, &hash)?
                .ok_or(StoreError::Corrupt)?;
            if block.len().saturating_add(snapshot.len()) > cap as usize {
                return Ok(None);
            }
            self.checkpoint_cache
                .set((block, snapshot))
                .expect("empty checkpoint cache");
        }
        let (block, snapshot) = self.checkpoint_cache.get().expect("initialized above");
        let total = block.len().saturating_add(snapshot.len());
        if total > cap as usize || offset >= total {
            return Ok(None);
        }
        let end = offset.saturating_add(limit).min(total);
        let mut bytes = Vec::with_capacity(end - offset);
        if offset < block.len() {
            bytes.extend_from_slice(&block[offset..end.min(block.len())]);
        }
        if end > block.len() {
            bytes.extend_from_slice(
                &snapshot[offset.saturating_sub(block.len())..end - block.len()],
            );
        }
        Ok(Some((total as u32, bytes)))
    }

    /// Authenticate the entire payload before decoding any peer-supplied lengths.
    pub(crate) fn install_checkpoint(
        &mut self,
        pin: Hash,
        bytes: &[u8],
    ) -> Result<Option<usize>, StoreError> {
        if self.head().height != 0 || checkpoint_hash(&self.genesis_hash, bytes, &[]) != pin {
            return Ok(None);
        }
        let Ok((block, snapshot)) = postcard::take_from_bytes::<Block>(bytes) else {
            return Ok(None);
        };
        let Ok(state) = State::from_bytes(snapshot) else {
            return Ok(None);
        };
        let height = block.header.height;
        if height == 0
            || height == u64::MAX
            || block.verify_signature().is_err()
            || block.header.body_root != borax_core::models::block::body_root(&block.transactions)
            || block.header.state_root != state.state_root()
        {
            return Ok(None);
        }
        let hash = block.hash();
        let record =
            postcard::to_allocvec(&(pin, hash, height)).map_err(|_| StoreError::Corrupt)?;
        self.put_block(&block)?;
        self.store.put(Column::Snapshots, &hash, snapshot)?;
        self.store.flush()?;
        self.store.put(Column::Meta, META_BOOTSTRAP, &record)?;
        self.store.flush()?;
        self.set_canonical(height, &hash)?;
        self.store.put(Column::Meta, META_ANCHOR, &hash)?;
        self.store.flush()?;
        self.entries.clear();
        self.entries.insert(
            hash,
            Entry {
                header: block.header,
                signature: block.signature,
                state,
            },
        );
        self.head = hash;
        self.finalized = hash;
        self.anchor_height = height;
        self.floor = height;
        self.bootstrap_pin = Some(pin);
        self.checkpoint_pin = Some(pin);
        Ok(Some(block.transactions.len()))
    }

    fn prune_history(&mut self) -> Result<(), StoreError> {
        let Some(retention) = self.config.block_retention else {
            return Ok(());
        };
        // Never prune the anchor or anything above it: a restart needs them.
        let floor = self
            .head()
            .height
            .saturating_sub(retention)
            .min(self.anchor_height);
        if floor <= self.floor {
            return Ok(());
        }

        // Genesis is kept so the store can always be recognised.
        for height in self.floor.max(1)..floor {
            if let Some(hash) = self.canonical_hash(height)? {
                self.store.delete(Column::Blocks, &hash)?;
            }
            self.store
                .delete(Column::Canonical, &height.to_be_bytes())?;
        }
        self.floor = floor;
        self.store
            .put(Column::Meta, META_FLOOR, &floor.to_be_bytes())
    }

    /// Reads a block by hash from the store.
    pub fn block(&self, hash: &Hash) -> Result<Option<Block>, StoreError> {
        let Some(bytes) = self.store.get(Column::Blocks, hash)? else {
            return Ok(None);
        };
        postcard::from_bytes(&bytes)
            .map(Some)
            .map_err(|_| StoreError::Corrupt)
    }

    /// Hash of the canonical block at `height`, if the store still has it.
    pub fn canonical_hash(&self, height: u64) -> Result<Option<Hash>, StoreError> {
        let Some(bytes) = self.store.get(Column::Canonical, &height.to_be_bytes())? else {
            return Ok(None);
        };
        bytes.try_into().map(Some).map_err(|_| StoreError::Corrupt)
    }

    /// Consecutive canonical blocks starting at `from_height`, stopping at
    /// `to_height`, after `max_blocks`, or before the encoded total exceeds
    /// `max_bytes`, whichever comes first.
    pub fn canonical_blocks(
        &self,
        from_height: u64,
        to_height: u64,
        max_blocks: usize,
        max_bytes: usize,
    ) -> Result<Vec<Block>, StoreError> {
        let mut blocks = Vec::new();
        let mut bytes = 0usize;
        let to_height = to_height.min(self.head().height);
        if from_height < self.floor {
            return Ok(blocks);
        }

        let mut height = from_height;
        while height <= to_height && blocks.len() < max_blocks {
            let Some(hash) = self.canonical_hash(height)? else {
                break;
            };
            let Some(block) = self.block(&hash)? else {
                break;
            };
            bytes = bytes.saturating_add(encoded_len(&block));
            if bytes > max_bytes && !blocks.is_empty() {
                break;
            }
            blocks.push(block);
            height += 1;
        }
        Ok(blocks)
    }

    pub(crate) fn peer_cache(&self) -> Result<Option<Vec<u8>>, StoreError> {
        self.store.get(Column::Meta, META_PEERS)
    }

    pub(crate) fn save_peer_cache(&mut self, bytes: &[u8]) -> Result<(), StoreError> {
        self.store.put(Column::Meta, META_PEERS, bytes)?;
        self.store.flush()
    }

    /// The highest slot this node has ever proposed a block for.
    pub fn last_proposed_slot(&self) -> Result<Option<u64>, StoreError> {
        self.meta_u64(META_LAST_PROPOSED)
    }

    /// Durably records that the node is about to propose for `slot`.
    ///
    /// This is written before the block leaves the node, so that a crash and
    /// restart can never lead to a second, different block for the same slot.
    pub fn record_proposal(&mut self, slot: u64) -> Result<(), StoreError> {
        self.store
            .put(Column::Meta, META_LAST_PROPOSED, &slot.to_be_bytes())?;
        self.store.flush()
    }

    fn meta_u64(&self, key: &[u8]) -> Result<Option<u64>, StoreError> {
        let Some(bytes) = self.store.get(Column::Meta, key)? else {
            return Ok(None);
        };
        let bytes: [u8; 8] = bytes.try_into().map_err(|_| StoreError::Corrupt)?;
        Ok(Some(u64::from_be_bytes(bytes)))
    }

    fn put_block(&mut self, block: &Block) -> Result<(), StoreError> {
        let bytes = postcard::to_allocvec(block).map_err(|_| StoreError::Corrupt)?;
        self.store.put(Column::Blocks, &block.hash(), &bytes)
    }

    fn set_canonical(&mut self, height: u64, hash: &Hash) -> Result<(), StoreError> {
        self.store
            .put(Column::Canonical, &height.to_be_bytes(), hash)
    }

    /// Gives the store back, for example to reopen the chain in tests.
    pub fn into_store(self) -> Box<dyn KeyValueStore + Send> {
        self.store
    }
}
