use crate::crypto::{Hash, Identity, Signature, Verifier, VerifyingKey, tagged_hash};
use crate::errors::CryptoError;
use crate::traits::ToBytes;
use serde::{Deserialize, Serialize};

use alloc::vec::Vec;

/// Signing order is height, then round, then phase. The target is not part of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct VotePosition {
    pub height: u64,
    pub round: u64,
    pub phase: VotePhase,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Vote {
    pub position: VotePosition,
    pub target: VoteTarget,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedVote {
    pub vote: Vote,
    #[serde(with = "crate::crypto::serde_verifying_key")]
    pub validator: VerifyingKey,
    pub signature: Signature,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum VotePhase {
    Prevote,
    Precommit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VoteTarget {
    Block(Hash),
    Nil,
}

impl Vote {
    pub fn new(height: u64, round: u64, phase: VotePhase, target: VoteTarget) -> Self {
        Self {
            position: VotePosition {
                height,
                round,
                phase,
            },
            target,
        }
    }
}

impl ToBytes for VotePosition {
    fn write_bytes(&self, out: &mut Vec<u8>) {
        self.height.write_bytes(out);
        self.round.write_bytes(out);
        self.phase.write_bytes(out);
    }
}

impl ToBytes for Vote {
    fn write_bytes(&self, out: &mut Vec<u8>) {
        self.position.write_bytes(out);
        self.target.write_bytes(out);
    }
}

impl ToBytes for VotePhase {
    fn write_bytes(&self, out: &mut Vec<u8>) {
        match self {
            Self::Prevote => out.push(0),
            Self::Precommit => out.push(1),
        }
    }
}

impl ToBytes for VoteTarget {
    fn write_bytes(&self, out: &mut Vec<u8>) {
        match self {
            Self::Nil => out.push(0),
            Self::Block(hash) => {
                out.push(1);
                hash.write_bytes(out);
            }
        }
    }
}

impl Vote {
    pub fn signing_hash(&self, genesis_hash: &Hash) -> Hash {
        tagged_hash("borax/vote", &[genesis_hash, &self.to_bytes()])
    }
}

impl SignedVote {
    pub fn sign(
        vote: Vote,
        genesis_hash: &Hash,
        identity: &dyn Identity,
    ) -> Result<Self, CryptoError> {
        let hash = vote.signing_hash(genesis_hash);
        let signature = identity.sign(&hash)?;
        Ok(Self {
            vote,
            validator: identity.verifying_key(),
            signature,
        })
    }

    pub fn verify(&self, genesis_hash: &Hash) -> Result<(), CryptoError> {
        let hash = self.vote.signing_hash(genesis_hash);
        self.validator
            .verify(&hash, &self.signature)
            .map_err(|_| CryptoError::InvalidSignature)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::SoftwareIdentity;

    #[test]
    fn nil_prevote_is_bound_to_chain_and_validator() {
        let signer = SoftwareIdentity::from_bytes(&[6; 32]).unwrap();
        let vote = Vote::new(10, 2, VotePhase::Prevote, VoteTarget::Nil);
        let mut signed = SignedVote::sign(vote, &[1; 32], &signer).unwrap();
        signed.verify(&[1; 32]).unwrap();
        assert!(matches!(
            signed.verify(&[2; 32]),
            Err(CryptoError::InvalidSignature)
        ));
        signed.validator = SoftwareIdentity::from_bytes(&[7; 32])
            .unwrap()
            .verifying_key();
        assert!(matches!(
            signed.verify(&[1; 32]),
            Err(CryptoError::InvalidSignature)
        ));
    }

    #[test]
    fn signature_covers_position_and_target() {
        let signer = SoftwareIdentity::from_bytes(&[6; 32]).unwrap();
        let vote = Vote::new(10, 2, VotePhase::Precommit, VoteTarget::Block([3; 32]));
        let mut signed = SignedVote::sign(vote, &[1; 32], &signer).unwrap();
        signed.verify(&[1; 32]).unwrap();
        for changed in [
            Vote::new(11, 2, VotePhase::Precommit, vote.target),
            Vote::new(10, 3, VotePhase::Precommit, vote.target),
            Vote::new(10, 2, VotePhase::Prevote, vote.target),
            Vote {
                target: VoteTarget::Nil,
                ..vote
            },
            Vote {
                target: VoteTarget::Block([4; 32]),
                ..vote
            },
        ] {
            signed.vote = changed;
            assert!(matches!(
                signed.verify(&[1; 32]),
                Err(CryptoError::InvalidSignature)
            ));
        }
    }

    #[test]
    fn nil_prevote_has_fixed_big_endian_encoding() {
        let vote = Vote::new(
            0x0102_0304_0506_0708,
            0x090a_0b0c_0d0e_0f10,
            VotePhase::Prevote,
            VoteTarget::Nil,
        );
        assert_eq!(
            vote.to_bytes(),
            [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 0, 0]
        );
    }

    #[test]
    fn phase_and_target_are_independent_even_for_a_zero_hash() {
        for (phase, tag) in [(VotePhase::Prevote, 0), (VotePhase::Precommit, 1)] {
            let nil = Vote::new(0, 0, phase, VoteTarget::Nil);
            let mut expected = [0u8; 50];
            expected[16] = tag;
            assert_eq!(nil.to_bytes(), &expected[..18]);

            expected[17] = 1;
            for hash in [[0; 32], core::array::from_fn(|i| i as u8)] {
                let block = Vote::new(0, 0, phase, VoteTarget::Block(hash));
                expected[18..].copy_from_slice(&hash);
                assert_eq!(block.to_bytes(), expected);
            }
        }
    }
}
