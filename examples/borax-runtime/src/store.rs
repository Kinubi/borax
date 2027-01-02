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
    fn signing_journal_survives_process_exit() {
        use borax_core::{
            consensus::validator_set::ValidatorSet,
            crypto::{Identity, SoftwareIdentity},
            genesis::Genesis,
            models::{
                attestation::{Attestation, AttestationSigningContext},
                checkpoint::{Checkpoint, CheckpointLink},
            },
            state::Validator,
        };
        use borax_node::signing_journal::{Recovered, Reservation, SigningJournal};
        use std::process::Command;

        const CHILD_DIR: &str = "BORAX_TEST_SIGNING_CHILD_DIR";
        let signer = SoftwareIdentity::from_bytes(&[1; 32]).unwrap();
        let set = ValidatorSet::new(vec![Validator {
            key: signer.public_key_bytes(),
            stake: 1,
        }])
        .unwrap_or_else(|_| panic!("valid electorate"));
        let context = AttestationSigningContext::new([4; 32], 1, set.root());
        let params = Genesis::development().params;
        let link =
            CheckpointLink::new(Checkpoint::new(1, [2; 32]), Checkpoint::new(2, [3; 32])).unwrap();
        let vote = Attestation::new(link, 65, [6; 32]);
        let open = |path: &Path| {
            Recovered::open(
                SledJournal::open(path).unwrap(),
                signer.verifying_key(),
                context,
                &set,
                &params,
            )
        };

        if let Some(path) = std::env::var_os(CHILD_DIR) {
            let path = Path::new(&path);
            if std::env::var_os("BORAX_TEST_SIGNING_COMPLETE").is_some() {
                let Ok(Recovered::Pending(pending)) = open(path) else {
                    panic!("missing reservation")
                };
                let Ok(_ready) = pending.sign_and_commit(&signer, &set) else {
                    panic!("commit failed")
                };
                std::process::exit(42);
            }
            let Ok(journal) = SigningJournal::provision(
                SledJournal::open(path).unwrap(),
                signer.verifying_key(),
                context,
            ) else {
                panic!("provision failed")
            };
            let Ok(Reservation::Pending(_pending)) = journal.reserve(vote, &params, &set) else {
                panic!("reserve failed")
            };
            // Bypass Drop, including sled's normal close path.
            std::process::exit(41);
        }

        let dir = tempfile::tempdir().unwrap();
        for code in [41, 42] {
            let mut child = Command::new(std::env::current_exe().unwrap());
            child
                .args([
                    "--exact",
                    "store::tests::signing_journal_survives_process_exit",
                ])
                .env(CHILD_DIR, dir.path());
            if code == 42 {
                child.env("BORAX_TEST_SIGNING_COMPLETE", "1");
            }
            assert_eq!(child.status().unwrap().code(), Some(code));
        }
        let Ok(Recovered::Ready(ready)) = open(dir.path()) else {
            panic!("missing signed vote")
        };
        let signed = ready.latest().unwrap();
        assert_eq!(signed.attestation(), vote);
        assert!(signed.verify(&set, [4; 32], 1).is_ok());
        let conflict = Attestation::new(link, 65, [9; 32]);
        assert!(matches!(
            ready.reserve(conflict, &params, &set),
            Err(borax_node::signing_journal::TransitionError::Rejected(
                _,
                borax_node::signing_journal::Rejection::Guard(
                    borax_core::consensus::attestation_guard::AttestationError::DoubleVote
                )
            ))
        ));
    }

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
