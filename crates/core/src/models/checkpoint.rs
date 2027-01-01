use core::fmt;

use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

use crate::crypto::Hash;
use crate::traits::ToBytes;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    epoch: u64,
    block_hash: Hash,
}

impl ToBytes for Checkpoint {
    fn write_bytes(&self, out: &mut Vec<u8>) {
        self.epoch.write_bytes(out);
        self.block_hash.write_bytes(out);
    }
}

impl Checkpoint {
    pub fn new(epoch: u64, block_hash: Hash) -> Self {
        Self { epoch, block_hash }
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn block_hash(&self) -> Hash {
        self.block_hash
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawCheckpointLink")]
pub struct CheckpointLink {
    source: Checkpoint,
    target: Checkpoint,
}

impl ToBytes for CheckpointLink {
    fn write_bytes(&self, out: &mut Vec<u8>) {
        self.source.write_bytes(out);
        self.target.write_bytes(out);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkError {
    InvalidEpochOrder,
}

impl fmt::Display for LinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

impl core::error::Error for LinkError {}

impl CheckpointLink {
    pub fn new(source: Checkpoint, target: Checkpoint) -> Result<Self, LinkError> {
        if source.epoch >= target.epoch {
            return Err(LinkError::InvalidEpochOrder);
        }
        Ok(Self { source, target })
    }

    pub fn source(&self) -> Checkpoint {
        self.source
    }

    pub fn target(&self) -> Checkpoint {
        self.target
    }

    pub fn surrounds(&self, other: &Self) -> bool {
        self.source.epoch() < other.source.epoch() && self.target.epoch() > other.target.epoch()
    }
}

#[derive(Deserialize)]
struct RawCheckpointLink {
    source: Checkpoint,
    target: Checkpoint,
}

impl TryFrom<RawCheckpointLink> for CheckpointLink {
    type Error = LinkError;

    fn try_from(raw: RawCheckpointLink) -> Result<Self, Self::Error> {
        CheckpointLink::new(raw.source, raw.target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deserialization_rejects_equal_and_reversed_epochs() {
        #[derive(Serialize)]
        struct WireLink {
            source: Checkpoint,
            target: Checkpoint,
        }

        for epoch in [9, 10] {
            let raw = WireLink {
                source: Checkpoint::new(10, [1; 32]),
                target: Checkpoint::new(epoch, [2; 32]),
            };
            let bytes = postcard::to_allocvec(&raw).unwrap();
            assert!(postcard::from_bytes::<CheckpointLink>(&bytes).is_err());
            let json = serde_json::to_string(&raw).unwrap();
            assert!(serde_json::from_str::<CheckpointLink>(&json).is_err());
        }
    }

    #[test]
    fn empty_epoch_can_repeat_the_boundary_hash() {
        let source = Checkpoint::new(10, [7; 32]);
        let target = Checkpoint::new(11, [7; 32]);
        let link = CheckpointLink::new(source, target).unwrap();
        let bytes = postcard::to_allocvec(&link).unwrap();
        assert_eq!(
            postcard::from_bytes::<CheckpointLink>(&bytes).unwrap(),
            link
        );
        let json = serde_json::to_string(&link).unwrap();
        assert_eq!(serde_json::from_str::<CheckpointLink>(&json).unwrap(), link);

        let mut expected = [7; 80];
        expected[..8].copy_from_slice(&10u64.to_be_bytes());
        expected[40..48].copy_from_slice(&11u64.to_be_bytes());
        assert_eq!(link.to_bytes(), expected);
    }
}
