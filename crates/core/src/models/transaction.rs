//! Transactions.

use alloc::boxed::Box;
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

use crate::crypto::{
    Hash, Identity, PublicKeyBytes, Signature, Verifier, VerifyingKey, tagged_hash,
    verifying_key_to_bytes,
};
use crate::errors::{CryptoError, TxError};
use crate::models::slashing::SlashProof;
use crate::traits::ToBytes;

/// What a transaction does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransactionData {
    /// Move `amount` from the sender to `receiver`.
    Transfer {
        #[serde(with = "crate::crypto::serde_verifying_key")]
        receiver: VerifyingKey,
        amount: u64,
    },
    /// Lock `amount` of the sender's balance as validator stake. The stake
    /// starts counting towards proposer selection at the next epoch.
    Stake { amount: u64 },
    /// Start withdrawing `amount` of stake. It stops counting at the next
    /// epoch and returns to the balance after the unbonding period.
    Unstake { amount: u64 },
    /// Report a validator that signed two different blocks for one slot.
    /// The offender's stake and unbonding funds are destroyed.
    Slash { proof: Box<SlashProof> },
}

/// A signed instruction from one account.
///
/// Build one with [`Transaction::sign`]. The signature covers the chain id,
/// so a transaction signed for one network is invalid on every other.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transaction {
    /// The account paying for and authorising this transaction.
    #[serde(with = "crate::crypto::serde_verifying_key")]
    pub sender: VerifyingKey,
    pub data: TransactionData,
    /// Must equal the sender's current nonce. Prevents replay and fixes the
    /// order of a sender's transactions.
    pub sequence: u64,
    /// Paid to the proposer of the block that includes the transaction.
    pub fee: u64,
    pub signature: Signature,
}

impl Transaction {
    /// Builds and signs a transaction for the chain identified by `chain_id`.
    pub fn sign(
        identity: &dyn Identity,
        chain_id: u64,
        data: TransactionData,
        sequence: u64,
        fee: u64,
    ) -> Result<Self, CryptoError> {
        let sender = identity.verifying_key();
        let digest = signing_hash(chain_id, &sender, &data, sequence, fee);
        let signature = identity.sign(&digest)?;
        Ok(Self {
            sender,
            data,
            sequence,
            fee,
            signature,
        })
    }

    pub fn sender_bytes(&self) -> PublicKeyBytes {
        verifying_key_to_bytes(&self.sender)
    }

    /// Identifier of the transaction. It does not cover the signature, so it
    /// is stable even though ECDSA signatures are malleable.
    pub fn id(&self) -> Hash {
        tagged_hash("rust-proof/tx-id", &[&self.to_bytes()])
    }

    /// Hash of the transaction including its signature. Blocks commit to
    /// this, so a block's body cannot be altered without changing its header.
    pub fn witness_hash(&self) -> Hash {
        tagged_hash(
            "rust-proof/tx-witness",
            &[&self.to_bytes(), &self.signature.to_bytes()],
        )
    }

    pub fn verify_signature(&self, chain_id: u64) -> Result<(), TxError> {
        let digest = signing_hash(chain_id, &self.sender, &self.data, self.sequence, self.fee);
        self.sender
            .verify(&digest, &self.signature)
            .map_err(|_| TxError::InvalidSignature)
    }

    /// Balance the sender needs for this transaction to apply: the fee, plus
    /// the amount for transfers and stakes.
    pub fn required_balance(&self) -> Option<u64> {
        match &self.data {
            TransactionData::Transfer { amount, .. } | TransactionData::Stake { amount } => {
                self.fee.checked_add(*amount)
            }
            TransactionData::Unstake { .. } | TransactionData::Slash { .. } => Some(self.fee),
        }
    }
}

fn write_payload(
    sender: &VerifyingKey,
    data: &TransactionData,
    sequence: u64,
    fee: u64,
    out: &mut Vec<u8>,
) {
    sender.write_bytes(out);
    match data {
        TransactionData::Transfer { receiver, amount } => {
            out.push(0);
            receiver.write_bytes(out);
            amount.write_bytes(out);
        }
        TransactionData::Stake { amount } => {
            out.push(1);
            amount.write_bytes(out);
        }
        TransactionData::Unstake { amount } => {
            out.push(2);
            amount.write_bytes(out);
        }
        TransactionData::Slash { proof } => {
            out.push(3);
            proof.write_bytes(out);
        }
    }
    sequence.write_bytes(out);
    fee.write_bytes(out);
}

fn signing_hash(
    chain_id: u64,
    sender: &VerifyingKey,
    data: &TransactionData,
    sequence: u64,
    fee: u64,
) -> Hash {
    let mut payload = Vec::new();
    write_payload(sender, data, sequence, fee, &mut payload);
    tagged_hash("rust-proof/tx", &[&chain_id.to_be_bytes(), &payload])
}

/// Canonical bytes of everything except the signature.
impl ToBytes for Transaction {
    fn write_bytes(&self, out: &mut Vec<u8>) {
        write_payload(&self.sender, &self.data, self.sequence, self.fee, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::SoftwareIdentity;

    fn transfer(chain_id: u64) -> Transaction {
        let sender = SoftwareIdentity::from_bytes(&[3u8; 32]).unwrap();
        let receiver = SoftwareIdentity::from_bytes(&[4u8; 32]).unwrap();
        Transaction::sign(
            &sender,
            chain_id,
            TransactionData::Transfer {
                receiver: receiver.verifying_key(),
                amount: 100,
            },
            0,
            10,
        )
        .unwrap()
    }

    #[test]
    fn signature_verifies_only_for_its_chain() {
        let tx = transfer(1);
        assert_eq!(tx.verify_signature(1), Ok(()));
        assert_eq!(tx.verify_signature(2), Err(TxError::InvalidSignature));
    }

    #[test]
    fn tampering_invalidates_the_signature() {
        let mut tx = transfer(1);
        tx.fee = 0;
        assert_eq!(tx.verify_signature(1), Err(TxError::InvalidSignature));
    }

    #[test]
    fn required_balance_includes_the_fee() {
        assert_eq!(transfer(1).required_balance(), Some(110));
    }

    #[test]
    fn postcard_round_trip() {
        let tx = transfer(1);
        let bytes = postcard::to_allocvec(&tx).unwrap();
        let decoded: Transaction = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(decoded, tx);
        assert_eq!(decoded.id(), tx.id());
    }
}
