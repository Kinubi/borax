//! The ledger: account balances, stake, and the active validator set.
//!
//! [`State`] is a plain value. Applying a block never mutates the parent
//! state; it produces the next one. That makes forks cheap to reason about:
//! every block has exactly one state, identified by its
//! [`state_root`](State::state_root).

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use crate::crypto::{
    Hash, PUBLIC_KEY_SIZE, PublicKeyBytes, VerifyingKey, tagged_hash, verifying_key_from_bytes,
    verifying_key_to_bytes,
};
use crate::errors::{DecodeError, SlashError, TxError};
use crate::genesis::ChainParams;
use crate::merkle::merkle_root;
use crate::models::transaction::{Transaction, TransactionData};
use crate::traits::{FromBytes, Reader, ToBytes};

/// Stake that has been withdrawn but is still locked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnstakeRequest {
    pub amount: u64,
    /// First slot at which the amount returns to the balance.
    pub unlock_slot: u64,
}

/// One account's entry in the ledger.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Account {
    /// Spendable coins.
    pub balance: u64,
    /// Number of transactions this account has had applied. The next
    /// transaction must carry this value as its sequence number.
    pub nonce: u64,
    /// Coins locked as validator stake.
    pub stake: u64,
    /// Withdrawals waiting out the unbonding period, oldest first.
    pub unstaking: Vec<UnstakeRequest>,
}

impl Account {
    fn is_empty(&self) -> bool {
        self.balance == 0 && self.nonce == 0 && self.stake == 0 && self.unstaking.is_empty()
    }
}

/// A member of the active validator set, with the stake it had when the
/// current epoch began.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Validator {
    pub key: PublicKeyBytes,
    pub stake: u64,
}

impl ToBytes for Validator {
    fn write_bytes(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.key);
        self.stake.write_bytes(out);
    }
}

/// The complete ledger after some block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct State {
    /// Every account that holds anything or has ever sent a transaction.
    pub accounts: BTreeMap<PublicKeyBytes, Account>,
    /// The epoch of the most recently applied block.
    pub epoch: u64,
    /// Randomness for proposer selection during the current epoch.
    pub epoch_seed: Hash,
    /// Validators eligible to propose during the current epoch, sorted by
    /// key. Stake changes take effect when the next epoch begins.
    pub validators: Vec<Validator>,
}

impl State {
    /// An empty ledger at epoch 0. Use [`Genesis::state`] to build the real
    /// starting state.
    ///
    /// [`Genesis::state`]: crate::genesis::Genesis::state
    pub fn new(epoch_seed: Hash) -> Self {
        Self {
            accounts: BTreeMap::new(),
            epoch: 0,
            epoch_seed,
            validators: Vec::new(),
        }
    }

    /// The account stored under `key`, or an empty account.
    pub fn account(&self, key: &PublicKeyBytes) -> Account {
        self.accounts.get(key).cloned().unwrap_or_default()
    }

    pub fn balance(&self, key: &VerifyingKey) -> u64 {
        self.accounts
            .get(&verifying_key_to_bytes(key))
            .map_or(0, |account| account.balance)
    }

    pub fn nonce(&self, key: &VerifyingKey) -> u64 {
        self.accounts
            .get(&verifying_key_to_bytes(key))
            .map_or(0, |account| account.nonce)
    }

    pub fn stake(&self, key: &VerifyingKey) -> u64 {
        self.accounts
            .get(&verifying_key_to_bytes(key))
            .map_or(0, |account| account.stake)
    }

    /// Replaces the active validator set with every account currently staked
    /// at or above the minimum.
    ///
    /// If nobody qualifies the previous set is kept, so a chain whose
    /// validators all unstake keeps producing blocks instead of halting.
    pub fn rotate_validators(&mut self, params: &ChainParams) {
        let next: Vec<Validator> = self
            .accounts
            .iter()
            .filter(|(_, account)| account.stake > 0 && account.stake >= params.min_stake)
            .map(|(key, account)| Validator {
                key: *key,
                stake: account.stake,
            })
            .collect();

        if !next.is_empty() {
            self.validators = next;
        }
    }

    /// Housekeeping that happens before a block's transactions: starts a new
    /// epoch if `slot` crosses an epoch boundary, and releases unbonded stake.
    ///
    /// `parent_hash` is the hash of the block being built on. It is mixed
    /// into the new epoch's seed.
    pub fn begin_block(&mut self, params: &ChainParams, slot: u64, parent_hash: &Hash) {
        let epoch = params.epoch_of(slot);
        if epoch > self.epoch {
            self.epoch_seed = tagged_hash(
                "borax/epoch-seed",
                &[&self.epoch_seed, parent_hash, &epoch.to_be_bytes()],
            );
            self.epoch = epoch;
            self.rotate_validators(params);
        }

        for account in self.accounts.values_mut() {
            if account.unstaking.is_empty() {
                continue;
            }
            let mut released = 0u64;
            account.unstaking.retain(|request| {
                if request.unlock_slot <= slot {
                    released = released.saturating_add(request.amount);
                    false
                } else {
                    true
                }
            });
            account.balance = account.balance.saturating_add(released);
        }
    }

    /// The validator entitled to propose in `slot`, chosen with probability
    /// proportional to stake. `None` if there are no validators.
    ///
    /// Call this on a state that has already had
    /// [`begin_block`](Self::begin_block) run for `slot`.
    pub fn proposer_for_slot(&self, slot: u64) -> Option<VerifyingKey> {
        let total: u128 = self.validators.iter().map(|v| v.stake as u128).sum();
        if total == 0 {
            return None;
        }

        let draw = tagged_hash("borax/proposer", &[&self.epoch_seed, &slot.to_be_bytes()]);
        let mut ticket_bytes = [0u8; 16];
        ticket_bytes.copy_from_slice(&draw[..16]);
        let ticket = u128::from_be_bytes(ticket_bytes) % total;

        let mut cumulative = 0u128;
        for validator in &self.validators {
            cumulative += validator.stake as u128;
            if ticket < cumulative {
                return verifying_key_from_bytes(&validator.key).ok();
            }
        }
        None
    }

    /// Checks whether `transaction` could be included in some future block:
    /// valid signature, enough funds, and a sequence number that is not
    /// already used. Unlike [`apply_transaction`](Self::apply_transaction)
    /// this accepts sequence numbers ahead of the current nonce, which is
    /// what a transaction pool wants.
    pub fn check_transaction(
        &self,
        params: &ChainParams,
        transaction: &Transaction,
    ) -> Result<(), TxError> {
        transaction.verify_signature(params.chain_id)?;

        let sender = self.account(&transaction.sender_bytes());
        if transaction.sequence < sender.nonce {
            return Err(TxError::BadSequence {
                expected: sender.nonce,
                found: transaction.sequence,
            });
        }

        let required = transaction.required_balance().ok_or(TxError::Overflow)?;
        if sender.balance < required {
            return Err(TxError::InsufficientBalance);
        }

        if let TransactionData::Slash { proof } = &transaction.data {
            proof.validate()?;
        }
        Ok(())
    }

    /// Applies `transaction`, paying its fee to `proposer`.
    ///
    /// Either the whole transaction applies or the state is left untouched.
    pub fn apply_transaction(
        &mut self,
        params: &ChainParams,
        transaction: &Transaction,
        slot: u64,
        proposer: &PublicKeyBytes,
    ) -> Result<(), TxError> {
        transaction.verify_signature(params.chain_id)?;

        // Changes are staged here and committed only if every step succeeds.
        let mut staged = Staged {
            state: self,
            accounts: BTreeMap::new(),
        };
        let mut slashed = None;
        let sender_key = transaction.sender_bytes();

        {
            let sender = staged.account(&sender_key);
            if transaction.sequence != sender.nonce {
                return Err(TxError::BadSequence {
                    expected: sender.nonce,
                    found: transaction.sequence,
                });
            }
            let required = transaction.required_balance().ok_or(TxError::Overflow)?;
            if sender.balance < required {
                return Err(TxError::InsufficientBalance);
            }
            sender.balance -= transaction.fee;
            sender.nonce = sender.nonce.checked_add(1).ok_or(TxError::Overflow)?;
        }

        match &transaction.data {
            TransactionData::Transfer { receiver, amount } => {
                if *amount == 0 {
                    return Err(TxError::ZeroAmount);
                }
                staged.account(&sender_key).balance -= *amount;
                let receiver = staged.account(&verifying_key_to_bytes(receiver));
                receiver.balance = receiver
                    .balance
                    .checked_add(*amount)
                    .ok_or(TxError::Overflow)?;
            }
            TransactionData::Stake { amount } => {
                if *amount == 0 {
                    return Err(TxError::ZeroAmount);
                }
                let sender = staged.account(&sender_key);
                sender.balance -= *amount;
                sender.stake = sender.stake.checked_add(*amount).ok_or(TxError::Overflow)?;
                if sender.stake < params.min_stake {
                    return Err(TxError::BelowMinimumStake);
                }
            }
            TransactionData::Unstake { amount } => {
                if *amount == 0 {
                    return Err(TxError::ZeroAmount);
                }
                let sender = staged.account(&sender_key);
                if sender.stake < *amount {
                    return Err(TxError::InsufficientStake);
                }
                sender.stake -= *amount;
                let lock_slots = params
                    .unstake_lock_epochs
                    .saturating_mul(params.epoch_length);
                sender.unstaking.push(UnstakeRequest {
                    amount: *amount,
                    unlock_slot: slot.saturating_add(lock_slots),
                });
            }
            TransactionData::Slash { proof } => {
                proof.validate()?;
                let offender_key = verifying_key_to_bytes(proof.offender());
                let offender = staged.account(&offender_key);
                if offender.stake == 0 && offender.unstaking.is_empty() {
                    return Err(SlashError::NothingAtStake.into());
                }
                // The stake is destroyed, not redistributed.
                offender.stake = 0;
                offender.unstaking.clear();
                slashed = Some(offender_key);
            }
        }

        let proposer = staged.account(proposer);
        proposer.balance = proposer
            .balance
            .checked_add(transaction.fee)
            .ok_or(TxError::Overflow)?;

        let accounts = staged.accounts;
        for (key, account) in accounts {
            if account.is_empty() {
                self.accounts.remove(&key);
            } else {
                self.accounts.insert(key, account);
            }
        }
        if let Some(offender) = slashed {
            self.validators
                .retain(|validator| validator.key != offender);
        }
        Ok(())
    }

    /// Housekeeping after a block's transactions: mints the block reward.
    pub fn end_block(&mut self, params: &ChainParams, proposer: &PublicKeyBytes) {
        if params.block_reward == 0 {
            return;
        }
        let account = self.accounts.entry(*proposer).or_default();
        account.balance = account.balance.saturating_add(params.block_reward);
    }

    /// Commitment to the entire state.
    ///
    /// Accounts are committed through a Merkle tree keyed by public key; the
    /// epoch, seed and validator set are hashed alongside its root. Two
    /// states have the same root only if every field is identical.
    pub fn state_root(&self) -> Hash {
        let leaves: Vec<Hash> = self
            .accounts
            .iter()
            .map(|(key, account)| tagged_hash("borax/account", &[key, &account.to_bytes()]))
            .collect();
        let accounts_root = merkle_root(&leaves);

        let mut consensus = Vec::new();
        self.write_consensus_fields(&mut consensus);
        tagged_hash("borax/state", &[&accounts_root, &consensus])
    }

    fn write_consensus_fields(&self, out: &mut Vec<u8>) {
        self.epoch.write_bytes(out);
        self.epoch_seed.write_bytes(out);
        (self.validators.len() as u64).write_bytes(out);
        for validator in &self.validators {
            validator.write_bytes(out);
        }
    }
}

struct Staged<'a> {
    state: &'a State,
    accounts: BTreeMap<PublicKeyBytes, Account>,
}

impl Staged<'_> {
    fn account(&mut self, key: &PublicKeyBytes) -> &mut Account {
        let state = self.state;
        self.accounts
            .entry(*key)
            .or_insert_with(|| state.account(key))
    }
}

impl ToBytes for Account {
    fn write_bytes(&self, out: &mut Vec<u8>) {
        self.balance.write_bytes(out);
        self.nonce.write_bytes(out);
        self.stake.write_bytes(out);
        (self.unstaking.len() as u64).write_bytes(out);
        for request in &self.unstaking {
            request.amount.write_bytes(out);
            request.unlock_slot.write_bytes(out);
        }
    }
}

/// The snapshot encoding used to persist a state.
impl ToBytes for State {
    fn write_bytes(&self, out: &mut Vec<u8>) {
        self.write_consensus_fields(out);
        (self.accounts.len() as u64).write_bytes(out);
        for (key, account) in &self.accounts {
            out.extend_from_slice(key);
            account.write_bytes(out);
        }
    }
}

impl FromBytes for State {
    fn from_bytes(bytes: &[u8]) -> Result<Self, DecodeError> {
        let mut reader = Reader::new(bytes);

        let epoch = reader.u64()?;
        let epoch_seed = reader.array()?;

        let validator_count = reader.len(PUBLIC_KEY_SIZE + 8)?;
        let mut validators = Vec::with_capacity(validator_count);
        for _ in 0..validator_count {
            let key: PublicKeyBytes = reader.array()?;
            verifying_key_from_bytes(&key).map_err(|_| DecodeError::InvalidValue)?;
            validators.push(Validator {
                key,
                stake: reader.u64()?,
            });
        }

        let account_count = reader.len(PUBLIC_KEY_SIZE + 32)?;
        let mut accounts = BTreeMap::new();
        for _ in 0..account_count {
            let key: PublicKeyBytes = reader.array()?;
            let balance = reader.u64()?;
            let nonce = reader.u64()?;
            let stake = reader.u64()?;
            let request_count = reader.len(16)?;
            let mut unstaking = Vec::with_capacity(request_count);
            for _ in 0..request_count {
                unstaking.push(UnstakeRequest {
                    amount: reader.u64()?,
                    unlock_slot: reader.u64()?,
                });
            }
            accounts.insert(
                key,
                Account {
                    balance,
                    nonce,
                    stake,
                    unstaking,
                },
            );
        }
        reader.finish()?;

        Ok(Self {
            accounts,
            epoch,
            epoch_seed,
            validators,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{Identity, SoftwareIdentity};
    use crate::genesis::Genesis;
    use crate::models::block::{BlockHeader, SignedHeader};
    use crate::models::slashing::SlashProof;
    use alloc::boxed::Box;

    const PROPOSER: PublicKeyBytes = [2u8; PUBLIC_KEY_SIZE];

    fn identity(seed: u8) -> SoftwareIdentity {
        SoftwareIdentity::from_bytes(&[seed; 32]).unwrap()
    }

    fn setup() -> (ChainParams, State, SoftwareIdentity) {
        let genesis = Genesis::development();
        let validator = SoftwareIdentity::new(Genesis::development_signing_key());
        (genesis.params.clone(), genesis.state(), validator)
    }

    fn sign(
        params: &ChainParams,
        sender: &SoftwareIdentity,
        data: TransactionData,
        sequence: u64,
        fee: u64,
    ) -> Transaction {
        Transaction::sign(sender, params.chain_id, data, sequence, fee).unwrap()
    }

    fn transfer_to(receiver: &SoftwareIdentity, amount: u64) -> TransactionData {
        TransactionData::Transfer {
            receiver: receiver.verifying_key(),
            amount,
        }
    }

    #[test]
    fn transfer_moves_amount_and_pays_fee_to_proposer() {
        let (params, mut state, sender) = setup();
        let receiver = identity(10);
        let before = state.balance(&sender.verifying_key());

        let tx = sign(&params, &sender, transfer_to(&receiver, 500), 0, 7);
        state.apply_transaction(&params, &tx, 1, &PROPOSER).unwrap();

        assert_eq!(state.balance(&sender.verifying_key()), before - 507);
        assert_eq!(state.balance(&receiver.verifying_key()), 500);
        assert_eq!(state.account(&PROPOSER).balance, 7);
        assert_eq!(state.nonce(&sender.verifying_key()), 1);
    }

    #[test]
    fn fee_is_part_of_the_balance_check() {
        let (params, mut state, sender) = setup();
        let poor = identity(11);
        let fund = sign(&params, &sender, transfer_to(&poor, 100), 0, 0);
        state
            .apply_transaction(&params, &fund, 1, &PROPOSER)
            .unwrap();

        let tx = sign(&params, &poor, transfer_to(&sender, 100), 0, 1);
        assert_eq!(
            state.apply_transaction(&params, &tx, 1, &PROPOSER),
            Err(TxError::InsufficientBalance)
        );
        assert_eq!(
            state.check_transaction(&params, &tx),
            Err(TxError::InsufficientBalance)
        );
    }

    #[test]
    fn failed_transaction_leaves_state_untouched() {
        let (params, mut state, sender) = setup();
        let before = state.clone();

        let wrong_sequence = sign(&params, &sender, transfer_to(&identity(10), 5), 3, 1);
        assert_eq!(
            state.apply_transaction(&params, &wrong_sequence, 1, &PROPOSER),
            Err(TxError::BadSequence {
                expected: 0,
                found: 3
            })
        );
        // A pool accepts a future sequence number; a block does not.
        assert_eq!(state.check_transaction(&params, &wrong_sequence), Ok(()));

        let too_small_stake = sign(
            &params,
            &identity(12),
            TransactionData::Stake { amount: 1 },
            0,
            0,
        );
        assert!(
            state
                .apply_transaction(&params, &too_small_stake, 1, &PROPOSER)
                .is_err()
        );

        let zero = sign(&params, &sender, transfer_to(&identity(10), 0), 0, 1);
        assert_eq!(
            state.apply_transaction(&params, &zero, 1, &PROPOSER),
            Err(TxError::ZeroAmount)
        );

        assert_eq!(state, before);
    }

    #[test]
    fn wrong_chain_signature_is_rejected() {
        let (params, mut state, sender) = setup();
        let tx = Transaction::sign(
            &sender,
            params.chain_id + 1,
            transfer_to(&identity(10), 5),
            0,
            1,
        )
        .unwrap();
        assert_eq!(
            state.apply_transaction(&params, &tx, 1, &PROPOSER),
            Err(TxError::InvalidSignature)
        );
    }

    #[test]
    fn stake_joins_validator_set_at_next_epoch() {
        let (params, mut state, sender) = setup();
        let newcomer = identity(13);
        let fund = sign(&params, &sender, transfer_to(&newcomer, 50_000), 0, 0);
        state
            .apply_transaction(&params, &fund, 1, &PROPOSER)
            .unwrap();

        let stake = sign(
            &params,
            &newcomer,
            TransactionData::Stake { amount: 40_000 },
            0,
            0,
        );
        state
            .apply_transaction(&params, &stake, 1, &PROPOSER)
            .unwrap();
        assert_eq!(state.stake(&newcomer.verifying_key()), 40_000);
        assert_eq!(state.validators.len(), 1, "set is fixed within an epoch");

        let seed_before = state.epoch_seed;
        state.begin_block(&params, params.epoch_length, &[9u8; 32]);
        assert_eq!(state.epoch, 1);
        assert_eq!(state.validators.len(), 2);
        assert_ne!(state.epoch_seed, seed_before);
    }

    #[test]
    fn unstake_unlocks_after_the_lock_period() {
        let (params, mut state, validator) = setup();
        let key = validator.verifying_key();
        let balance_before = state.balance(&key);

        let unstake = sign(
            &params,
            &validator,
            TransactionData::Unstake { amount: 1_000 },
            0,
            0,
        );
        state
            .apply_transaction(&params, &unstake, 5, &PROPOSER)
            .unwrap();
        assert_eq!(state.stake(&key), 99_000);
        assert_eq!(state.balance(&key), balance_before);

        let unlock_slot = 5 + params.unstake_lock_epochs * params.epoch_length;
        state.begin_block(&params, unlock_slot - 1, &[0u8; 32]);
        assert_eq!(state.balance(&key), balance_before);

        state.begin_block(&params, unlock_slot, &[0u8; 32]);
        assert_eq!(state.balance(&key), balance_before + 1_000);
        assert!(
            state
                .account(&verifying_key_to_bytes(&key))
                .unstaking
                .is_empty()
        );
    }

    #[test]
    fn slash_destroys_stake_and_removes_validator() {
        let (params, mut state, validator) = setup();
        let reporter = identity(14);

        let signed = |state_root: [u8; 32]| {
            let header = BlockHeader {
                height: 1,
                slot: 9,
                previous_hash: [0; 32],
                validator: validator.verifying_key(),
                body_root: [0; 32],
                state_root,
            };
            let signature = validator.sign(&header.hash()).unwrap();
            SignedHeader { header, signature }
        };
        let proof = SlashProof {
            first: signed([1; 32]),
            second: signed([2; 32]),
        };

        let slash = sign(
            &params,
            &reporter,
            TransactionData::Slash {
                proof: Box::new(proof.clone()),
            },
            0,
            0,
        );
        state
            .apply_transaction(&params, &slash, 10, &PROPOSER)
            .unwrap();

        assert_eq!(state.stake(&validator.verifying_key()), 0);
        assert!(state.validators.is_empty());
        assert_eq!(state.proposer_for_slot(11), None);

        // The same evidence cannot be used twice.
        let again = sign(
            &params,
            &reporter,
            TransactionData::Slash {
                proof: Box::new(proof),
            },
            1,
            0,
        );
        assert_eq!(
            state.apply_transaction(&params, &again, 10, &PROPOSER),
            Err(TxError::Slash(SlashError::NothingAtStake))
        );
    }

    #[test]
    fn proposer_selection_is_stake_weighted_and_deterministic() {
        let (_, mut state, _) = setup();
        let small = identity(20);
        let large = identity(21);
        state.validators = alloc::vec![
            Validator {
                key: small.public_key_bytes(),
                stake: 1,
            },
            Validator {
                key: large.public_key_bytes(),
                stake: 99,
            },
        ];

        let mut large_wins = 0;
        for slot in 0..400 {
            let proposer = state.proposer_for_slot(slot).unwrap();
            assert_eq!(state.proposer_for_slot(slot), Some(proposer));
            if proposer == large.verifying_key() {
                large_wins += 1;
            }
        }
        assert!(
            large_wins > 360,
            "large validator won {large_wins} of 400 slots"
        );
        assert!(large_wins < 400, "small validator should win occasionally");
    }

    #[test]
    fn state_root_covers_every_field() {
        let (_, state, _) = setup();
        let root = state.state_root();
        let key = *state.accounts.keys().next().unwrap();

        let mut changed = state.clone();
        changed.accounts.get_mut(&key).unwrap().nonce += 1;
        assert_ne!(changed.state_root(), root);

        let mut changed = state.clone();
        changed.accounts.get_mut(&key).unwrap().stake += 1;
        assert_ne!(changed.state_root(), root);

        let mut changed = state.clone();
        changed
            .accounts
            .get_mut(&key)
            .unwrap()
            .unstaking
            .push(UnstakeRequest {
                amount: 1,
                unlock_slot: 1,
            });
        assert_ne!(changed.state_root(), root);

        let mut changed = state.clone();
        changed.epoch += 1;
        assert_ne!(changed.state_root(), root);

        let mut changed = state.clone();
        changed.validators[0].stake += 1;
        assert_ne!(changed.state_root(), root);
    }

    #[test]
    fn snapshot_round_trip() {
        let (params, mut state, validator) = setup();
        let unstake = sign(
            &params,
            &validator,
            TransactionData::Unstake { amount: 5 },
            0,
            0,
        );
        state
            .apply_transaction(&params, &unstake, 1, &PROPOSER)
            .unwrap();

        let bytes = state.to_bytes();
        let restored = State::from_bytes(&bytes).unwrap();
        assert_eq!(restored, state);
        assert_eq!(restored.state_root(), state.state_root());

        assert!(State::from_bytes(&bytes[..bytes.len() - 1]).is_err());
        let mut trailing = bytes;
        trailing.push(0);
        assert_eq!(
            State::from_bytes(&trailing),
            Err(DecodeError::TrailingBytes)
        );
    }
}
