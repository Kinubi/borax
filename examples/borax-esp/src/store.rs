//! Node storage in the device's NVS flash partition.
//!
//! NVS is a small key-value store with wear levelling, which is what a
//! node on a microcontroller needs, with one restriction: keys are at most
//! 15 characters. The node's keys are longer (block hashes are 32 bytes),
//! so each one is stored under a short digest of itself, and the full key
//! is kept in front of the value to detect the rare collision.

use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

use borax_core::crypto::sha256;
use borax_core::hex;
use borax_node::signing_journal::JournalStore;
use borax_node::store::{Column, KeyValueStore, StoreError};
use esp_idf_svc::nvs::{EspDefaultNvsPartition, EspNvs, NvsDefault};
use esp_idf_svc::{handle::RawHandle, sys};

const NAMESPACE: &str = "borax_chain";

const FREE: u8 = 0;
const OPEN: u8 = 1;
const UNCERTAIN: u8 = 2;
static JOURNAL: AtomicU8 = AtomicU8::new(FREE);

/// One validator per device. Never erase the partition to recover signing history.
/// After an uncertain write, reboot to let NVS reconcile its on-flash blob versions.
pub struct NvsJournal {
    nvs: EspNvs<NvsDefault>,
}

impl NvsJournal {
    const KEY: &std::ffi::CStr = c"record";

    pub fn open(partition: EspDefaultNvsPartition) -> Result<Self, StoreError> {
        JOURNAL
            .compare_exchange(FREE, OPEN, Ordering::Acquire, Ordering::Relaxed)
            .map_err(|_| {
                log::error!("Signing journal already open or awaiting reboot");
                StoreError::Backend
            })?;
        match EspNvs::new(partition, "borax_signing", true) {
            Ok(nvs) => Ok(Self { nvs }),
            Err(error) => {
                JOURNAL.store(FREE, Ordering::Release);
                Err(failed(error))
            }
        }
    }
}

impl Drop for NvsJournal {
    fn drop(&mut self) {
        // Never clear an uncertain write by dropping and reopening the handle.
        let _ = JOURNAL.compare_exchange(OPEN, FREE, Ordering::Release, Ordering::Relaxed);
    }
}

impl JournalStore for NvsJournal {
    fn load(&self) -> Result<Option<Vec<u8>>, StoreError> {
        if JOURNAL.load(Ordering::Acquire) != OPEN {
            return Err(StoreError::Backend);
        }
        let key = Self::KEY.to_str().expect("ASCII journal key");
        let Some(len) = self.nvs.blob_len(key).map_err(failed)? else {
            return Ok(None);
        };
        let mut bytes = vec![0; len];
        let read = self.nvs.get_blob(key, &mut bytes).map_err(failed)?;
        if read.map(|data| data.len()) != Some(len) {
            return Err(StoreError::Corrupt);
        }
        Ok(Some(bytes))
    }

    fn replace(&mut self, record: &[u8]) -> Result<(), StoreError> {
        if JOURNAL.load(Ordering::Acquire) != OPEN {
            return Err(StoreError::Backend);
        }
        // EspNvs::set_blob erases first. Native NVS writes the new blob index
        // before retiring the old version. Keep the lease poisoned on error.
        JOURNAL.store(UNCERTAIN, Ordering::Release);
        let key = Self::KEY;
        let handle = self.nvs.handle();
        // SAFETY: the journal owns the open handle; key and record remain live
        // throughout the synchronous calls and the slice supplies its exact size.
        unsafe {
            sys::esp!(sys::nvs_set_blob(
                handle,
                key.as_ptr(),
                record.as_ptr().cast(),
                record.len()
            ))
            .map_err(failed)?;
            sys::esp!(sys::nvs_commit(handle)).map_err(failed)?;
        }
        JOURNAL.store(OPEN, Ordering::Release);
        Ok(())
    }
}

static WRITTEN_BYTES: AtomicUsize = AtomicUsize::new(0);
static SKIPPED_BYTES: AtomicUsize = AtomicUsize::new(0);

/// Logical chain blob bytes since the previous sample, not physical flash wear.
pub(crate) fn take_write_sample() -> (usize, usize) {
    (
        WRITTEN_BYTES.swap(0, Ordering::Relaxed),
        SKIPPED_BYTES.swap(0, Ordering::Relaxed),
    )
}

/// Hex characters of digest in each NVS key; with the column letter that
/// makes the 15 characters NVS allows.
const DIGEST_HEX_LEN: usize = 14;

/// A [`KeyValueStore`] backed by NVS.
pub struct NvsStore {
    nvs: EspNvs<NvsDefault>,
}

impl NvsStore {
    pub fn open(partition: EspDefaultNvsPartition) -> Result<Self, esp_idf_svc::sys::EspError> {
        Ok(Self {
            nvs: EspNvs::new(partition, NAMESPACE, true)?,
        })
    }

    fn nvs_key(column: Column, key: &[u8]) -> String {
        let letter = match column {
            Column::Meta => 'm',
            Column::Blocks => 'b',
            Column::Canonical => 'c',
            Column::Snapshots => 's',
        };
        let digest = hex::encode(&sha256(key));
        format!("{letter}{}", &digest[..DIGEST_HEX_LEN])
    }

    /// Reads the raw record stored under `name`: one length byte, the
    /// original key, then the value.
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, StoreError> {
        let Some(len) = self.nvs.blob_len(name).map_err(failed)? else {
            return Ok(None);
        };
        let mut buffer = vec![0u8; len];
        let Some(read) = self.nvs.get_blob(name, &mut buffer).map_err(failed)? else {
            return Ok(None);
        };
        let len = read.len();
        buffer.truncate(len);
        Ok(Some(buffer))
    }
}

fn failed(error: esp_idf_svc::sys::EspError) -> StoreError {
    log::error!("NVS error: {error}");
    StoreError::Backend
}

/// Splits a record into the key it was stored for and its value.
fn split(record: &[u8]) -> Result<(&[u8], &[u8]), StoreError> {
    let (len, rest) = record.split_first().ok_or(StoreError::Corrupt)?;
    if rest.len() < *len as usize {
        return Err(StoreError::Corrupt);
    }
    Ok(rest.split_at(*len as usize))
}

impl KeyValueStore for NvsStore {
    fn get(&self, column: Column, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        let Some(record) = self.read(&Self::nvs_key(column, key))? else {
            return Ok(None);
        };
        let (stored_key, value) = split(&record)?;
        // Another key with the same digest: this one is not stored.
        Ok((stored_key == key).then(|| value.to_vec()))
    }

    fn put(&mut self, column: Column, key: &[u8], value: &[u8]) -> Result<(), StoreError> {
        let name = Self::nvs_key(column, key);
        if let Some(existing) = self.read(&name)? {
            let (stored_key, stored_value) = split(&existing)?;
            if stored_key != key {
                log::error!("NVS key collision in column {}", column.name());
                return Err(StoreError::Backend);
            }
            if stored_value == value {
                SKIPPED_BYTES.fetch_add(existing.len(), Ordering::Relaxed);
                return Ok(());
            }
        }

        let key_len = u8::try_from(key.len()).map_err(|_| StoreError::Backend)?;
        let mut record = Vec::with_capacity(1 + key.len() + value.len());
        record.push(key_len);
        record.extend_from_slice(key);
        record.extend_from_slice(value);
        self.nvs.set_blob(&name, &record).map_err(failed)?;
        WRITTEN_BYTES.fetch_add(record.len(), Ordering::Relaxed);
        Ok(())
    }

    fn delete(&mut self, column: Column, key: &[u8]) -> Result<(), StoreError> {
        let name = Self::nvs_key(column, key);
        match self.read(&name)? {
            Some(existing) if split(&existing)?.0 == key => {
                self.nvs.remove(&name).map(drop).map_err(failed)
            }
            _ => Ok(()),
        }
    }
}
