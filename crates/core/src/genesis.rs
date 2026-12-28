//! Chain parameters and the genesis allocation.
//!
//! Two nodes are on the same chain exactly when they start from the same
//! [`Genesis`]. Its hash is the parent hash of block 1, so every later block
//! commits to it.

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

use crate::crypto::{
    Hash, Identity, SigningKey, SoftwareIdentity, VerifyingKey, signing_key_from_bytes,
    tagged_hash, verifying_key_to_bytes,
};
use crate::errors::GenesisError;
use crate::models::block::{Block, BlockHeader, body_root};
use crate::state::{Account, State};
use crate::traits::ToBytes;

/// The rules of one chain. All nodes of a network must use identical values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainParams {
    /// Mixed into every transaction signature so transactions cannot be
    /// replayed on another network.
    pub chain_id: u64,
    /// Unix time in milliseconds at which slot 0 begins.
    pub genesis_time_ms: u64,
    /// Length of one slot. One validator may propose one block per slot.
    pub slot_duration_ms: u64,
    /// Number of slots per epoch. The validator set and the randomness used
    /// to pick proposers are fixed for the length of an epoch.
    pub epoch_length: u64,
    /// How many epochs unstaked funds stay locked before returning to the
    /// balance.
    pub unstake_lock_epochs: u64,
    /// New coins credited to the proposer of each block.
    pub block_reward: u64,
    /// Smallest stake that makes an account a validator.
    pub min_stake: u64,
    /// Upper bound on transactions per block.
    pub max_block_transactions: u32,
    /// Blocks this far below the head are final: a node will not reorganise
    /// past them.
    pub finality_depth: u64,
}

impl ChainParams {
    /// The slot that contains unix time `now_ms`, or `None` before genesis.
    pub fn slot_at(&self, now_ms: u64) -> Option<u64> {
        now_ms
            .checked_sub(self.genesis_time_ms)
            .map(|elapsed| elapsed / self.slot_duration_ms)
    }

    /// Unix time in milliseconds at which `slot` begins.
    pub fn slot_start_ms(&self, slot: u64) -> u64 {
        self.genesis_time_ms
            .saturating_add(slot.saturating_mul(self.slot_duration_ms))
    }

    /// Zero-based epoch containing `slot`. Requires a validated, non-zero epoch length.
    pub fn epoch_of(&self, slot: u64) -> u64 {
        slot / self.epoch_length
    }
}

impl ToBytes for ChainParams {
    fn write_bytes(&self, out: &mut Vec<u8>) {
        self.chain_id.write_bytes(out);
        self.genesis_time_ms.write_bytes(out);
        self.slot_duration_ms.write_bytes(out);
        self.epoch_length.write_bytes(out);
        self.unstake_lock_epochs.write_bytes(out);
        self.block_reward.write_bytes(out);
        self.min_stake.write_bytes(out);
        self.max_block_transactions.write_bytes(out);
        self.finality_depth.write_bytes(out);
    }
}

/// An account that exists before the first block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenesisAccount {
    #[serde(with = "crate::crypto::serde_verifying_key")]
    pub key: VerifyingKey,
    pub balance: u64,
    /// Staked from the start. Accounts with at least
    /// [`ChainParams::min_stake`] here form the initial validator set.
    pub stake: u64,
}

/// Everything that defines a chain before block 1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Genesis {
    pub params: ChainParams,
    pub accounts: Vec<GenesisAccount>,
}

impl Genesis {
    /// Checks that the configuration can produce a live chain.
    pub fn validate(&self) -> Result<(), GenesisError> {
        if self.params.slot_duration_ms == 0 {
            return Err(GenesisError::ZeroSlotDuration);
        }
        if self.params.epoch_length == 0 {
            return Err(GenesisError::ZeroEpochLength);
        }
        if self.params.finality_depth == 0 {
            return Err(GenesisError::ZeroFinalityDepth);
        }

        let mut seen = BTreeMap::new();
        let mut supply = 0u64;
        let mut has_validator = false;
        for account in &self.accounts {
            if seen
                .insert(verifying_key_to_bytes(&account.key), ())
                .is_some()
            {
                return Err(GenesisError::DuplicateAccount);
            }
            supply = supply
                .checked_add(account.balance)
                .and_then(|supply| supply.checked_add(account.stake))
                .ok_or(GenesisError::SupplyOverflow)?;
            has_validator |= account.stake > 0 && account.stake >= self.params.min_stake;
        }

        if !has_validator {
            return Err(GenesisError::NoValidators);
        }
        Ok(())
    }

    /// Hash of the whole configuration. Used as the genesis block's parent
    /// hash, which ties every block of the chain to these parameters.
    pub fn hash(&self) -> Hash {
        tagged_hash("borax/genesis", &[&self.to_bytes()])
    }

    /// The ledger before block 1.
    pub fn state(&self) -> State {
        let mut state = State::new(tagged_hash("borax/genesis-seed", &[&self.hash()]));
        for account in &self.accounts {
            state.accounts.insert(
                verifying_key_to_bytes(&account.key),
                Account {
                    balance: account.balance,
                    stake: account.stake,
                    ..Account::default()
                },
            );
        }
        state.rotate_validators(&self.params);
        state
    }

    /// The genesis block: height 0, unsigned, empty.
    pub fn block(&self) -> Block {
        Block {
            header: BlockHeader {
                height: 0,
                slot: 0,
                previous_hash: self.hash(),
                validator: placeholder_key(),
                body_root: body_root(&[]),
                state_root: self.state().state_root(),
            },
            signature: None,
            transactions: vec![],
        }
    }

    /// A single-validator chain for local development and tests.
    ///
    /// The validator's secret key is public (see
    /// [`Genesis::development_signing_key`]), so this chain has no security
    /// whatsoever. Never use it for anything of value.
    pub fn development() -> Self {
        let validator = SoftwareIdentity::new(Self::development_signing_key());
        Self {
            params: ChainParams {
                chain_id: 1337,
                genesis_time_ms: 0,
                slot_duration_ms: 5_000,
                epoch_length: 32,
                unstake_lock_epochs: 2,
                block_reward: 10,
                min_stake: 1_000,
                max_block_transactions: 64,
                finality_depth: 32,
            },
            accounts: vec![GenesisAccount {
                key: validator.verifying_key(),
                balance: 1_000_000,
                stake: 100_000,
            }],
        }
    }

    /// The well-known secret key of the [`Genesis::development`] validator.
    pub fn development_signing_key() -> SigningKey {
        signing_key_from_bytes(&[0x42u8; 32]).expect("fixed development key is a valid scalar")
    }
}

impl ToBytes for Genesis {
    fn write_bytes(&self, out: &mut Vec<u8>) {
        self.params.write_bytes(out);
        (self.accounts.len() as u64).write_bytes(out);
        for account in &self.accounts {
            account.key.write_bytes(out);
            account.balance.write_bytes(out);
            account.stake.write_bytes(out);
        }
    }
}

/// The genesis header needs some validator key, but nobody signs genesis.
/// This is the public key of the secret scalar 1, i.e. the curve generator.
fn placeholder_key() -> VerifyingKey {
    let mut one = [0u8; 32];
    one[31] = 1;
    *signing_key_from_bytes(&one)
        .expect("1 is a valid scalar")
        .verifying_key()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn development_genesis_is_valid_and_deterministic() {
        let genesis = Genesis::development();
        assert_eq!(genesis.validate(), Ok(()));
        assert_eq!(
            genesis.block().hash(),
            Genesis::development().block().hash()
        );
        assert_eq!(genesis.state().validators.len(), 1);
    }

    #[test]
    fn different_parameters_give_a_different_chain() {
        let mut other = Genesis::development();
        other.params.chain_id += 1;
        assert_ne!(other.block().hash(), Genesis::development().block().hash());
    }

    #[test]
    fn validation_catches_unusable_configurations() {
        let mut genesis = Genesis::development();
        genesis.accounts[0].stake = 1;
        assert_eq!(genesis.validate(), Err(GenesisError::NoValidators));

        let mut genesis = Genesis::development();
        genesis.accounts.push(genesis.accounts[0].clone());
        assert_eq!(genesis.validate(), Err(GenesisError::DuplicateAccount));

        let mut genesis = Genesis::development();
        genesis.params.slot_duration_ms = 0;
        assert_eq!(genesis.validate(), Err(GenesisError::ZeroSlotDuration));
    }

    #[test]
    fn slot_arithmetic() {
        let mut params = Genesis::development().params;
        params.genesis_time_ms = 10_000;
        assert_eq!(params.slot_at(9_999), None);
        assert_eq!(params.slot_at(10_000), Some(0));
        assert_eq!(params.slot_at(19_999), Some(1));
        assert_eq!(params.slot_start_ms(2), 20_000);
        assert_eq!(params.epoch_of(64), 2);
    }

    #[test]
    fn postcard_round_trip() {
        let genesis = Genesis::development();
        let bytes = postcard::to_allocvec(&genesis).unwrap();
        let decoded: Genesis = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(decoded, genesis);
    }

    #[test]
    fn genesis_is_readable_as_json_and_compact_as_postcard() {
        let genesis = Genesis::development();

        let json = serde_json::to_string(&genesis).unwrap();
        let key = crate::hex::encode(&crate::crypto::verifying_key_to_bytes(
            &genesis.accounts[0].key,
        ));
        assert!(json.contains(&key), "keys are written as hex: {json}");
        let from_json: Genesis = serde_json::from_str(&json).unwrap();
        assert_eq!(from_json, genesis);

        let binary = postcard::to_allocvec(&genesis).unwrap();
        let from_binary: Genesis = postcard::from_bytes(&binary).unwrap();
        assert_eq!(from_binary, genesis);
        assert!(binary.len() < json.len());
    }
}
