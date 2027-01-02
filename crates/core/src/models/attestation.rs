use alloc::vec::Vec;
use p256::ecdsa::{Error, Signature, signature::Verifier};
use serde::{Deserialize, Serialize};

use crate::{
    consensus::validator_set::{ValidatorIndex, ValidatorSet},
    crypto::{Hash, Identity, tagged_hash, verifying_key_from_bytes},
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
    InvalidValidatorIndex,
    SigningFailed(CryptoError),
    InvalidPublicKey(CryptoError),
    InvalidSignature(Error),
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

    pub fn is_double_vote(&self, other: &Self) -> bool {
        self.link.target().epoch() == other.link.target().epoch() && self != other
    }

    pub fn is_surround_vote(&self, other: &Self) -> bool {
        self.link.surrounds(&other.link) || other.link.surrounds(&self.link)
    }
}

/// Reconstructed locally for verification. Serialisation is for signing history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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

    pub fn verify(
        &self,
        validator_set: &ValidatorSet,
        genesis_hash: Hash,
        fork_version: u32,
    ) -> Result<(), AttestationError> {
        let validator = validator_set
            .validator_at(self.validator_index)
            .ok_or(AttestationError::InvalidValidatorIndex)?;
        let verifier_public_key =
            verifying_key_from_bytes(&validator.key).map_err(AttestationError::InvalidPublicKey)?;
        let context =
            AttestationSigningContext::new(genesis_hash, fork_version, validator_set.root());
        let signing_hash = self.attestation.signing_hash(&context);
        verifier_public_key
            .verify(&signing_hash, &self.signature)
            .map_err(AttestationError::InvalidSignature)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        crypto::SoftwareIdentity, genesis::Genesis, models::checkpoint::Checkpoint,
        state::Validator,
    };

    fn identity(seed: u8) -> SoftwareIdentity {
        SoftwareIdentity::from_bytes(&[seed; 32]).unwrap()
    }

    fn electorate(other_stake: u64) -> ValidatorSet {
        ValidatorSet::new(alloc::vec![
            Validator {
                key: identity(1).public_key_bytes(),
                stake: 40,
            },
            Validator {
                key: identity(2).public_key_bytes(),
                stake: other_stake,
            },
        ])
        .unwrap_or_else(|_| panic!("valid validator set"))
    }

    fn signed(set: &ValidatorSet) -> SignedAttestation {
        SignedAttestation::sign(attestation(65), &identity(1), set, [4; 32], 1)
            .unwrap_or_else(|_| panic!("authorised signer"))
    }

    #[test]
    fn verifies_received_message_only_in_original_context() {
        let set = electorate(60);
        let bytes = postcard::to_allocvec(&signed(&set)).unwrap();
        let received: SignedAttestation = postcard::from_bytes(&bytes).unwrap();
        assert!(received.verify(&set, [4; 32], 1).is_ok());
        for result in [
            received.verify(&set, [5; 32], 1),
            received.verify(&set, [4; 32], 2),
            received.verify(&electorate(61), [4; 32], 1),
        ] {
            assert!(matches!(result, Err(AttestationError::InvalidSignature(_))));
        }
    }

    #[test]
    fn rejects_unknown_signer_and_wrong_claimed_indices() {
        let set = electorate(60);
        assert!(matches!(
            SignedAttestation::sign(attestation(65), &identity(3), &set, [4; 32], 1),
            Err(AttestationError::UnknownValidator)
        ));
        let mut message = signed(&set);
        message.validator_index = set.index_of(&identity(2).public_key_bytes()).unwrap();
        assert!(matches!(
            message.verify(&set, [4; 32], 1),
            Err(AttestationError::InvalidSignature(_))
        ));
        message.validator_index = ValidatorIndex(2);
        assert!(matches!(
            message.verify(&set, [4; 32], 1),
            Err(AttestationError::InvalidValidatorIndex)
        ));
    }

    #[test]
    fn rejects_changes_to_each_attestation_field() {
        let set = electorate(60);
        let original = signed(&set);
        let message = original.attestation;
        for changed in [
            Attestation {
                link: CheckpointLink::new(Checkpoint::new(1, [9; 32]), message.link.target())
                    .unwrap(),
                ..message
            },
            Attestation {
                link: CheckpointLink::new(message.link.source(), Checkpoint::new(2, [9; 32]))
                    .unwrap(),
                ..message
            },
            attestation(66),
            Attestation {
                head_hash: [9; 32],
                ..message
            },
        ] {
            let received = SignedAttestation {
                attestation: changed,
                ..original
            };
            assert!(matches!(
                received.verify(&set, [4; 32], 1),
                Err(AttestationError::InvalidSignature(_))
            ));
        }
    }

    #[test]
    fn double_vote_requires_a_distinct_decision_in_the_same_target_epoch() {
        let a = attestation(65);
        assert!(!a.is_double_vote(&a));
        for b in [
            attestation(66),
            Attestation {
                head_hash: [9; 32],
                ..a
            },
            Attestation {
                link: CheckpointLink::new(a.link.source(), Checkpoint::new(2, [9; 32])).unwrap(),
                ..a
            },
            Attestation {
                link: CheckpointLink::new(Checkpoint::new(1, [9; 32]), a.link.target()).unwrap(),
                ..a
            },
        ] {
            assert!(a.is_double_vote(&b));
            assert!(!a.is_surround_vote(&b));
        }
    }

    #[test]
    fn surround_requires_strict_containment_in_either_direction() {
        let vote = |s, t| {
            let link =
                CheckpointLink::new(Checkpoint::new(s, [1; 32]), Checkpoint::new(t, [2; 32]))
                    .unwrap();
            Attestation::new(link, t * 32, [3; 32])
        };
        let outer = vote(1, 4);
        let inner = vote(2, 3);
        assert!(outer.link.surrounds(&inner.link));
        assert!(!inner.link.surrounds(&outer.link));
        assert!(outer.is_surround_vote(&inner));
        assert!(inner.is_surround_vote(&outer));
        assert!(!outer.is_double_vote(&inner));

        let a = vote(1, 3);
        for b in [outer, vote(2, 4), vote(3, 4)] {
            assert!(!a.is_surround_vote(&b));
            assert!(!a.is_double_vote(&b));
        }
        assert!(!a.is_surround_vote(&inner));
        assert!(a.is_double_vote(&inner));
    }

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
