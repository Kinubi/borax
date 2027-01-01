use alloc::vec::Vec;
use p256::ecdsa::Signature;
use serde::{Deserialize, Serialize};

use crate::{
    consensus::validator_set::{ValidatorIndex, ValidatorSet},
    crypto::{Hash, Identity, tagged_hash},
    errors::CryptoError,
    genesis::ChainParams,
    models::checkpoint::CheckpointLink,
    traits::ToBytes,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attestation {
    link: CheckpointLink,
    slot: u64,
    head_hash: Hash,
}

pub enum AttestationError {
    InvalidEpoch,
    UnknownValidator,
    SigningFailed(CryptoError),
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

    pub fn signing_hash(&self, signing_context: &AttestationSigningContext) -> Hash {
        tagged_hash(
            "borax/attestation/v1",
            &[&signing_context.to_bytes(), &self.to_bytes()],
        )
    }

    pub fn validate_params(&self, params: &ChainParams) -> Result<(), AttestationError> {
        if params.epoch_of(self.slot()) != self.link.target().epoch() {
            return Err(AttestationError::InvalidEpoch);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttestationSigningContext {
    genesis_hash: Hash,
    fork_version: u32,
    validator_set_root: Hash,
}

impl AttestationSigningContext {
    pub fn new(genesis_hash: Hash, fork_version: u32, validator_set_root: Hash) -> Self {
        Self {
            genesis_hash,
            fork_version,
            validator_set_root,
        }
    }

    pub fn genesis_hash(&self) -> Hash {
        self.genesis_hash
    }

    pub fn fork_version(&self) -> u32 {
        self.fork_version
    }

    pub fn validator_set_root(&self) -> Hash {
        self.validator_set_root
    }
}

impl ToBytes for AttestationSigningContext {
    fn write_bytes(&self, out: &mut Vec<u8>) {
        self.genesis_hash.write_bytes(out);
        self.fork_version.write_bytes(out);
        self.validator_set_root.write_bytes(out);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedAttestation {
    attestation: Attestation,
    validator_index: ValidatorIndex,
    signature: Signature,
}

impl SignedAttestation {
    pub fn sign(
        attestation: Attestation,
        identity: &dyn Identity,
        validator_set: &ValidatorSet,
        genesis_hash: Hash,
        fork_version: u32,
    ) -> Result<Self, AttestationError> {
        let public_key = identity.public_key_bytes();
        let validator_index = validator_set
            .index_of(&public_key)
            .ok_or(AttestationError::UnknownValidator)?;
        let context =
            AttestationSigningContext::new(genesis_hash, fork_version, validator_set.root());
        let signature = identity
            .sign(&attestation.signing_hash(&context))
            .map_err(AttestationError::SigningFailed)?;
        Ok(Self {
            attestation,
            validator_index,
            signature,
        })
    }

    pub fn attestation(&self) -> Attestation {
        self.attestation
    }

    pub fn validator_index(&self) -> ValidatorIndex {
        self.validator_index
    }

    pub fn signature(&self) -> Signature {
        self.signature
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{genesis::Genesis, models::checkpoint::Checkpoint};

    fn attestation(slot: u64) -> Attestation {
        let source = Checkpoint::new(1, [0x11; 32]);
        let target = Checkpoint::new(2, [0x22; 32]);
        Attestation::new(
            CheckpointLink::new(source, target).unwrap(),
            slot,
            [0x33; 32],
        )
    }

    #[test]
    fn signing_hash_matches_protocol_fixture() {
        let context = AttestationSigningContext::new([0x44; 32], 0x0102_0304, [0x55; 32]);
        let message = attestation(65);
        assert_eq!(context.to_bytes().len() + message.to_bytes().len(), 188);
        assert_eq!(
            crate::hex::encode(&message.signing_hash(&context)),
            "2aa97f96c55edb2b942f9c2e81e6d6bb607554899d81bbbecc5509e159e0e0fa"
        );
    }

    #[test]
    fn accepts_only_slots_in_target_epoch() {
        let mut params = Genesis::development().params;
        params.epoch_length = 4;
        for slot in [8, 11] {
            assert!(attestation(slot).validate_params(&params).is_ok());
        }
        for slot in [7, 12] {
            assert!(matches!(
                attestation(slot).validate_params(&params),
                Err(AttestationError::InvalidEpoch)
            ));
        }
    }

    #[test]
    fn canonical_encoding_places_slot_between_link_and_head() {
        let mut expected = [0; 120];
        expected[7] = 1;
        expected[8..40].fill(0x11);
        expected[47] = 2;
        expected[48..80].fill(0x22);
        expected[80..88].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        expected[88..].fill(0x33);
        assert_eq!(attestation(0x0102_0304_0506_0708).to_bytes(), expected);
    }
}
