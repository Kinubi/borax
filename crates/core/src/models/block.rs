//! Block headers and blocks.

use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

use crate::crypto::{Hash, Identity, Signature, Verifier, VerifyingKey, tagged_hash};
use crate::errors::{BlockError, CryptoError};
use crate::merkle::merkle_root;
use crate::models::transaction::Transaction;
use crate::traits::{FromBytes, ToBytes};

/// The part of a block that is hashed and signed.
///
/// A header commits to the block's transactions through `body_root` and to
/// the ledger after the block through `state_root`, so a header alone is
/// enough to identify a block and to prove that a validator signed it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockHeader {
    /// Distance from genesis. Genesis is height 0.
    pub height: u64,
    /// The time slot this block was proposed in. Slots may be skipped.
    pub slot: u64,
    /// Hash of the parent block's header.
    pub previous_hash: Hash,
    /// The validator that proposed the block.
    #[serde(with = "crate::crypto::serde_verifying_key")]
    pub validator: VerifyingKey,
    /// Merkle root of the block's transactions, see [`body_root`].
    pub body_root: Hash,
    /// Root of the state after applying this block.
    pub state_root: Hash,
}

impl BlockHeader {
    /// The block hash.
    pub fn hash(&self) -> Hash {
        tagged_hash("borax/block", &[&self.to_bytes()])
    }

    pub fn verify_signature(&self, signature: &Signature) -> Result<(), CryptoError> {
        self.validator
            .verify(&self.hash(), signature)
            .map_err(|_| CryptoError::InvalidSignature)
    }
}

impl ToBytes for BlockHeader {
    fn write_bytes(&self, out: &mut Vec<u8>) {
        self.height.write_bytes(out);
        self.slot.write_bytes(out);
        self.previous_hash.write_bytes(out);
        self.validator.write_bytes(out);
        self.body_root.write_bytes(out);
        self.state_root.write_bytes(out);
    }
}

/// A header together with its proposer's signature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedHeader {
    pub header: BlockHeader,
    pub signature: Signature,
}

impl SignedHeader {
    pub fn verify(&self) -> Result<(), CryptoError> {
        self.header.verify_signature(&self.signature)
    }
}

impl ToBytes for SignedHeader {
    fn write_bytes(&self, out: &mut Vec<u8>) {
        self.header.write_bytes(out);
        out.extend_from_slice(&self.signature.to_bytes());
    }
}

/// A header, its signature and the transactions it commits to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Block {
    pub header: BlockHeader,
    /// `None` only for the genesis block, which nobody proposes.
    pub signature: Option<Signature>,
    pub transactions: Vec<Transaction>,
}

impl Block {
    /// Assembles and signs a block. Does not check that the block is valid;
    /// use [`crate::chain::build_block`] to produce a valid one.
    pub fn sign(
        header: BlockHeader,
        transactions: Vec<Transaction>,
        identity: &dyn Identity,
    ) -> Result<Self, CryptoError> {
        let signature = identity.sign(&header.hash())?;
        Ok(Self {
            header,
            signature: Some(signature),
            transactions,
        })
    }

    pub fn hash(&self) -> Hash {
        self.header.hash()
    }

    pub fn verify_signature(&self) -> Result<(), BlockError> {
        let signature = self
            .signature
            .as_ref()
            .ok_or(BlockError::MissingSignature)?;
        self.header
            .verify_signature(signature)
            .map_err(|_| BlockError::InvalidSignature)
    }

    /// The header and signature without the body, as used in slashing
    /// evidence. `None` for the unsigned genesis block.
    pub fn signed_header(&self) -> Option<SignedHeader> {
        Some(SignedHeader {
            header: self.header.clone(),
            signature: *self.signature.as_ref()?,
        })
    }
}

/// Merkle root over the witness hashes of `transactions`, in block order.
pub fn body_root(transactions: &[Transaction]) -> Hash {
    let leaves: Vec<Hash> = transactions.iter().map(Transaction::witness_hash).collect();
    merkle_root(&leaves)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::SoftwareIdentity;
    use alloc::vec;

    #[test]
    fn signed_block_verifies_and_detects_tampering() {
        let validator = SoftwareIdentity::from_bytes(&[5u8; 32]).unwrap();
        let header = BlockHeader {
            height: 1,
            slot: 1,
            previous_hash: [0; 32],
            validator: validator.verifying_key(),
            body_root: body_root(&[]),
            state_root: [0; 32],
        };

        let mut block = Block::sign(header, vec![], &validator).unwrap();
        assert_eq!(block.verify_signature(), Ok(()));
        assert!(block.signed_header().unwrap().verify().is_ok());

        block.header.slot = 2;
        assert_eq!(block.verify_signature(), Err(BlockError::InvalidSignature));

        block.signature = None;
        assert_eq!(block.verify_signature(), Err(BlockError::MissingSignature));
    }
}
