//! Node storage on disk, using sled.

use std::path::Path;

use rust_proof_node::store::{Column, KeyValueStore, StoreError};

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
