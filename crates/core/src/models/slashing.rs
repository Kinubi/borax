//! Evidence that a validator equivocated.

use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

use crate::crypto::VerifyingKey;
use crate::errors::SlashError;
use crate::models::block::SignedHeader;
use crate::traits::ToBytes;

/// Two different headers for the same slot, both signed by the same
/// validator.
///
/// A validator may sign at most one block per slot. Signing two lets it show
/// different histories to different peers, so anyone who sees both headers
/// can submit them in a [`Slash`](crate::models::transaction::TransactionData::Slash)
/// transaction. The headers do not have to be part of any chain; the two
/// signatures are the whole offence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlashProof {
    pub first: SignedHeader,
    pub second: SignedHeader,
}

impl SlashProof {
    /// Checks that the evidence is internally consistent.
    pub fn validate(&self) -> Result<(), SlashError> {
        if self.first.header.slot != self.second.header.slot {
            return Err(SlashError::DifferentSlots);
        }
        if self.first.header.validator != self.second.header.validator {
            return Err(SlashError::DifferentValidators);
        }
        if self.first.header.hash() == self.second.header.hash() {
            return Err(SlashError::IdenticalHeaders);
        }
        self.first
            .verify()
            .map_err(|_| SlashError::InvalidSignature)?;
        self.second
            .verify()
            .map_err(|_| SlashError::InvalidSignature)?;
        Ok(())
    }

    /// The validator the evidence accuses.
    pub fn offender(&self) -> &VerifyingKey {
        &self.first.header.validator
    }
}

impl ToBytes for SlashProof {
    fn write_bytes(&self, out: &mut Vec<u8>) {
        self.first.write_bytes(out);
        self.second.write_bytes(out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{Identity, SoftwareIdentity};
    use crate::models::block::BlockHeader;

    fn signed(validator: &SoftwareIdentity, slot: u64, state_root: [u8; 32]) -> SignedHeader {
        let header = BlockHeader {
            height: 1,
            slot,
            previous_hash: [0; 32],
            validator: validator.verifying_key(),
            body_root: [0; 32],
            state_root,
        };
        let signature = validator.sign(&header.hash()).unwrap();
        SignedHeader { header, signature }
    }

    #[test]
    fn accepts_two_signed_headers_for_one_slot() {
        let validator = SoftwareIdentity::from_bytes(&[6u8; 32]).unwrap();
        let proof = SlashProof {
            first: signed(&validator, 7, [1; 32]),
            second: signed(&validator, 7, [2; 32]),
        };
        assert_eq!(proof.validate(), Ok(()));
    }

    #[test]
    fn rejects_inconsistent_evidence() {
        let validator = SoftwareIdentity::from_bytes(&[6u8; 32]).unwrap();
        let other = SoftwareIdentity::from_bytes(&[7u8; 32]).unwrap();
        let first = signed(&validator, 7, [1; 32]);

        let different_slot = SlashProof {
            first: first.clone(),
            second: signed(&validator, 8, [2; 32]),
        };
        assert_eq!(different_slot.validate(), Err(SlashError::DifferentSlots));

        let identical = SlashProof {
            first: first.clone(),
            second: first.clone(),
        };
        assert_eq!(identical.validate(), Err(SlashError::IdenticalHeaders));

        let different_validator = SlashProof {
            first: first.clone(),
            second: signed(&other, 7, [2; 32]),
        };
        assert_eq!(
            different_validator.validate(),
            Err(SlashError::DifferentValidators)
        );

        let mut forged = signed(&validator, 7, [2; 32]);
        forged.signature = first.signature;
        let bad_signature = SlashProof {
            first,
            second: forged,
        };
        assert_eq!(bad_signature.validate(), Err(SlashError::InvalidSignature));
    }
}
