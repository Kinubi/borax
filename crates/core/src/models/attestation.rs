use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

use crate::{crypto::Hash, models::checkpoint::CheckpointLink, traits::ToBytes};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attestation {
    link: CheckpointLink,
    slot: u64,
    head_hash: Hash,
}

pub enum AttestationError {
    InvalidEpoch,
}

impl ToBytes for Attestation {
    fn write_bytes(&self, out: &mut Vec<u8>) {
        self.link.write_bytes(out);
        self.slot.write_bytes(out);
        self.head_hash.write_bytes(out);
    }
}

impl Attestation {
    pub fn new(link: CheckpointLink, slot: u64, head_hash: Hash) -> Self {
        Self {
            link,
            slot,
            head_hash,
        }
    }

    pub fn link(&self) -> CheckpointLink {
        self.link
    }

    pub fn slot(&self) -> u64 {
        self.slot
    }

    pub fn head_hash(&self) -> Hash {
        self.head_hash
    }
}
