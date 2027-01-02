//! Local signing history for the checkpoint consensus prototype.
//! Only records are persisted, never the live guard, backend or private key.

use crate::store::StoreError;
use alloc::vec::Vec;
use borax_core::{
    crypto::{VerifyingKey, tagged_hash},
    models::attestation::{Attestation, AttestationSigningContext, SignedAttestation},
};
use serde::{Deserialize, Serialize};

/// Exclusive storage for one validator's signing history.
///
/// `load` must return the latest committed record, not a stale fallback.
/// Absence is not permission to initialise an existing validator.
/// `replace` must be atomic across crashes and durable before returning success.
/// An error leaves the outcome unknown: recover before signing again.
pub trait JournalStore {
    fn load(&self) -> Result<Option<Vec<u8>>, StoreError>;
    fn replace(&mut self, record: &[u8]) -> Result<(), StoreError>;
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Decision {
    Reserved(Attestation),
    Signed(SignedAttestation),
}

/// Decoding checks storage integrity, not authority, freshness or signatures.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SigningRecord {
    #[serde(with = "borax_core::crypto::serde_verifying_key")]
    pub validator: VerifyingKey,
    pub context: AttestationSigningContext,
    pub decision: Decision,
}

impl SigningRecord {
    const DOMAIN: &'static str = "borax/signing-journal/v1";

    pub fn encode(&self) -> Result<Vec<u8>, postcard::Error> {
        let mut bytes = postcard::to_allocvec(self)?;
        let checksum = tagged_hash(Self::DOMAIN, &[&bytes]);
        bytes.extend_from_slice(&checksum);
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, StoreError> {
        let (payload, checksum) = bytes.split_last_chunk::<32>().ok_or(StoreError::Corrupt)?;
        if tagged_hash(Self::DOMAIN, &[payload]) != *checksum {
            return Err(StoreError::Corrupt);
        }
        match postcard::take_from_bytes(payload) {
            Ok((record, [])) => Ok(record),
            _ => Err(StoreError::Corrupt),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use borax_core::{
        crypto::{Identity, SoftwareIdentity},
        models::checkpoint::{Checkpoint, CheckpointLink},
    };

    #[test]
    fn reservation_survives_round_trip_but_not_corruption() {
        let signer = SoftwareIdentity::from_bytes(&[1; 32]).unwrap();
        let link =
            CheckpointLink::new(Checkpoint::new(1, [2; 32]), Checkpoint::new(2, [3; 32])).unwrap();
        let record = SigningRecord {
            validator: signer.verifying_key(),
            context: AttestationSigningContext::new([4; 32], 1, [5; 32]),
            decision: Decision::Reserved(Attestation::new(link, 65, [6; 32])),
        };
        let mut bytes = record.encode().unwrap();
        assert_eq!(SigningRecord::decode(&bytes), Ok(record));
        for end in 0..bytes.len() {
            assert_eq!(
                SigningRecord::decode(&bytes[..end]),
                Err(StoreError::Corrupt)
            );
        }
        bytes[40] ^= 1;
        assert_eq!(SigningRecord::decode(&bytes), Err(StoreError::Corrupt));
    }
}
