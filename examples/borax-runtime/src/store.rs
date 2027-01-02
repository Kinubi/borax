//! Node storage on disk, using sled.

use std::path::Path;

use borax_node::{
    signing_journal::JournalStore,
    store::{Column, KeyValueStore, StoreError},
};

/// One exclusive sled database per validator, separate from disposable chain data.
/// Keep this directory across resyncs. Never restore it from a stale backup.
pub struct SledJournal {
    db: sled::Db,
}

impl SledJournal {
    const KEY: &[u8] = b"signing-record";

    /// Use a dedicated directory, not the node's `db` directory. Opening a
    /// directory is not permission to provision a previously used key.
    pub fn open(directory: &Path) -> Result<Self, sled::Error> {
        Ok(Self {
            db: sled::open(directory)?,
        })
    }
}

impl JournalStore for SledJournal {
    fn load(&self) -> Result<Option<Vec<u8>>, StoreError> {
        // Recovery may reuse this handle after an ambiguous flush failure.
        // Never authorise signing from a reservation visible only in memory.
        self.db.flush().map_err(failed)?;
        self.db
            .get(Self::KEY)
            .map(|value| value.map(|bytes| bytes.to_vec()))
            .map_err(failed)
    }

    fn replace(&mut self, record: &[u8]) -> Result<(), StoreError> {
        // One key makes the replacement atomic; flush supplies durability.
        self.db.insert(Self::KEY, record).map_err(failed)?;
        self.db.flush().map(drop).map_err(failed)
    }
}

/// A [`KeyValueStore`] with one sled tree per column.
pub struct SledStore {
    db: sled::Db,
    trees: Vec<(Column, sled::Tree)>,
}

impl SledStore {
    /// Opens the database in `directory`, creating it if needed.
    pub fn open(directory: &Path) -> Result<Self, sled::Error> {
        let db = sled::open(directory)?;
        let trees = Column::ALL
            .iter()
            .map(|column| Ok((*column, db.open_tree(column.name())?)))
            .collect::<Result<_, sled::Error>>()?;
        Ok(Self { db, trees })
    }

    fn tree(&self, column: Column) -> &sled::Tree {
        &self
            .trees
            .iter()
            .find(|(candidate, _)| *candidate == column)
            .expect("a tree was opened for every column")
            .1
    }
}

fn failed(error: sled::Error) -> StoreError {
    log::error!("storage error: {error}");
    StoreError::Backend
}

impl KeyValueStore for SledStore {
    fn get(&self, column: Column, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        self.tree(column)
            .get(key)
            .map(|value| value.map(|bytes| bytes.to_vec()))
            .map_err(failed)
    }

    fn put(&mut self, column: Column, key: &[u8], value: &[u8]) -> Result<(), StoreError> {
        self.tree(column)
            .insert(key, value)
            .map(drop)
            .map_err(failed)
    }

    fn delete(&mut self, column: Column, key: &[u8]) -> Result<(), StoreError> {
        self.tree(column).remove(key).map(drop).map_err(failed)
    }

    fn flush(&mut self) -> Result<(), StoreError> {
        self.db.flush().map(drop).map_err(failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signing_journal_excludes_other_writers_and_reopens_latest_record() {
        let dir = tempfile::tempdir().unwrap();
        let mut journal = SledJournal::open(dir.path()).unwrap();
        assert_eq!(journal.load().unwrap(), None);
        assert!(SledJournal::open(dir.path()).is_err());
        journal.replace(b"reservation").unwrap();
        drop(journal);
        let mut journal = SledJournal::open(dir.path()).unwrap();
        assert_eq!(journal.load().unwrap().unwrap(), b"reservation");
        journal.replace(b"signed").unwrap();
        drop(journal);
        let journal = SledJournal::open(dir.path()).unwrap();
        assert_eq!(journal.load().unwrap().unwrap(), b"signed");
    }
}
