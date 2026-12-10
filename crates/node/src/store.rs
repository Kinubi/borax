//! The storage a node needs from its host.
//!
//! The engine keeps everything durable in a small key-value store split into
//! a handful of [`Column`]s. A runtime only has to map that onto whatever it
//! has: a database, a directory, a flash partition. All knowledge of what is
//! stored where lives in this crate.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::fmt;

/// A namespace within the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Column {
    /// Small fixed keys: the anchor pointer, the pruning floor and so on.
    Meta,
    /// Block hash to encoded block.
    Blocks,
    /// Big-endian height to the hash of the canonical block at that height.
    Canonical,
    /// Block hash to the encoded state after that block.
    Snapshots,
}

impl Column {
    pub const ALL: [Column; 4] = [
        Column::Meta,
        Column::Blocks,
        Column::Canonical,
        Column::Snapshots,
    ];

    /// A short stable name, usable as a table or file name.
    pub fn name(self) -> &'static str {
        match self {
            Column::Meta => "meta",
            Column::Blocks => "blocks",
            Column::Canonical => "canonical",
            Column::Snapshots => "snapshots",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreError {
    /// The backend failed to read or write.
    Backend,
    /// A stored value could not be decoded.
    Corrupt,
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

impl core::error::Error for StoreError {}

/// A durable map from `(column, key)` to bytes.
///
/// Keys are at most 32 bytes. Calls are synchronous; the engine issues a
/// handful per block.
pub trait KeyValueStore {
    fn get(&self, column: Column, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError>;
    fn put(&mut self, column: Column, key: &[u8], value: &[u8]) -> Result<(), StoreError>;
    fn delete(&mut self, column: Column, key: &[u8]) -> Result<(), StoreError>;

    /// Makes everything written so far durable. Called once per imported
    /// block. Backends that write through can leave the default.
    fn flush(&mut self) -> Result<(), StoreError> {
        Ok(())
    }
}

/// A [`KeyValueStore`] that lives in memory. Useful for tests and for nodes
/// that do not need to survive a restart.
#[derive(Debug, Clone, Default)]
pub struct MemoryStore {
    entries: BTreeMap<(Column, Vec<u8>), Vec<u8>>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of entries in `column`.
    pub fn len(&self, column: Column) -> usize {
        self.entries.keys().filter(|(c, _)| *c == column).count()
    }
}

impl KeyValueStore for MemoryStore {
    fn get(&self, column: Column, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(self.entries.get(&(column, key.to_vec())).cloned())
    }

    fn put(&mut self, column: Column, key: &[u8], value: &[u8]) -> Result<(), StoreError> {
        self.entries.insert((column, key.to_vec()), value.to_vec());
        Ok(())
    }

    fn delete(&mut self, column: Column, key: &[u8]) -> Result<(), StoreError> {
        self.entries.remove(&(column, key.to_vec()));
        Ok(())
    }
}
