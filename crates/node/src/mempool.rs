//! Transactions waiting to be included in a block.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

use rust_proof_core::crypto::{Hash, PublicKeyBytes};
use rust_proof_core::errors::TxError;
use rust_proof_core::genesis::ChainParams;
use rust_proof_core::models::transaction::Transaction;
use rust_proof_core::state::State;
use rust_proof_network::wire::RejectReason;

/// How far ahead of an account's nonce a queued transaction may be.
const MAX_SEQUENCE_GAP: u64 = 16;

/// A bounded pool of valid, not yet included transactions.
///
/// Each account may queue several transactions with consecutive sequence
/// numbers. When the pool is full, a new transaction is admitted only if it
/// pays more than the cheapest one, which is then dropped.
#[derive(Debug, Clone)]
pub struct Mempool {
    transactions: BTreeMap<(PublicKeyBytes, u64), Transaction>,
    ids: BTreeSet<Hash>,
    capacity: usize,
}

impl Mempool {
    pub fn new(capacity: usize) -> Self {
        Self {
            transactions: BTreeMap::new(),
            ids: BTreeSet::new(),
            capacity: capacity.max(1),
        }
    }

    pub fn len(&self) -> usize {
        self.transactions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.transactions.is_empty()
    }

    pub fn contains(&self, id: &Hash) -> bool {
        self.ids.contains(id)
    }

    /// Admits `transaction` if it is valid against `state`, returning its id.
    pub fn add(
        &mut self,
        params: &ChainParams,
        state: &State,
        transaction: Transaction,
    ) -> Result<Hash, RejectReason> {
        let id = transaction.id();
        if self.ids.contains(&id) {
            return Err(RejectReason::Duplicate);
        }

        state
            .check_transaction(params, &transaction)
            .map_err(|error| match error {
                TxError::InvalidSignature => RejectReason::InvalidSignature,
                TxError::BadSequence { .. } => RejectReason::StaleSequence,
                TxError::InsufficientBalance => RejectReason::InsufficientBalance,
                _ => RejectReason::Invalid,
            })?;

        let sender = transaction.sender_bytes();
        let nonce = state.account(&sender).nonce;
        if transaction.sequence > nonce.saturating_add(MAX_SEQUENCE_GAP) {
            return Err(RejectReason::SequenceTooFar);
        }

        let slot = (sender, transaction.sequence);
        if let Some(existing) = self.transactions.get(&slot) {
            // Same account and sequence: only a higher fee replaces it.
            if transaction.fee <= existing.fee {
                return Err(RejectReason::Duplicate);
            }
            self.ids.remove(&existing.id());
        } else if self.transactions.len() >= self.capacity {
            let cheapest = self
                .transactions
                .iter()
                .min_by_key(|(_, tx)| tx.fee)
                .map(|(key, tx)| (*key, tx.fee, tx.id()));
            match cheapest {
                Some((key, fee, cheapest_id)) if transaction.fee > fee => {
                    self.transactions.remove(&key);
                    self.ids.remove(&cheapest_id);
                }
                _ => return Err(RejectReason::PoolFull),
            }
        }

        self.transactions.insert(slot, transaction);
        self.ids.insert(id);
        Ok(id)
    }

    /// Transactions in the order a block should try them: highest fee first,
    /// but never a sender's later transaction before an earlier one.
    pub fn candidates(&self) -> Vec<Transaction> {
        let mut queues: BTreeMap<PublicKeyBytes, Vec<&Transaction>> = BTreeMap::new();
        for ((sender, _), transaction) in &self.transactions {
            queues.entry(*sender).or_default().push(transaction);
        }
        // Each queue is in ascending sequence order; reverse so the next
        // transaction to take is at the end.
        for queue in queues.values_mut() {
            queue.reverse();
        }

        let mut ordered = Vec::with_capacity(self.transactions.len());
        loop {
            let best = queues
                .iter()
                .filter_map(|(sender, queue)| queue.last().map(|tx| (tx.fee, *sender)))
                .max_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
            let Some((_, sender)) = best else {
                break;
            };
            if let Some(transaction) = queues.get_mut(&sender).and_then(Vec::pop) {
                ordered.push(transaction.clone());
            }
        }
        ordered
    }

    /// Drops transactions that `state` has made obsolete: their sequence
    /// number is used up or the sender can no longer pay.
    pub fn prune(&mut self, state: &State) {
        let ids = &mut self.ids;
        self.transactions.retain(|(sender, sequence), transaction| {
            let account = state.account(sender);
            let keep = *sequence >= account.nonce
                && transaction
                    .required_balance()
                    .is_some_and(|required| account.balance >= required);
            if !keep {
                ids.remove(&transaction.id());
            }
            keep
        });
    }

    /// The sequence number `sender` should use next, given that its on-chain
    /// nonce is `nonce` and counting what it already has queued here.
    pub fn pending_nonce(&self, sender: &PublicKeyBytes, nonce: u64) -> u64 {
        let mut next = nonce;
        while self.transactions.contains_key(&(*sender, next)) {
            next += 1;
        }
        next
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_proof_core::crypto::{Identity, SoftwareIdentity};
    use rust_proof_core::genesis::Genesis;
    use rust_proof_core::models::transaction::TransactionData;

    fn setup() -> (ChainParams, State, SoftwareIdentity) {
        let genesis = Genesis::development();
        (
            genesis.params.clone(),
            genesis.state(),
            SoftwareIdentity::new(Genesis::development_signing_key()),
        )
    }

    fn transfer(
        params: &ChainParams,
        sender: &SoftwareIdentity,
        sequence: u64,
        fee: u64,
    ) -> Transaction {
        let receiver = SoftwareIdentity::from_bytes(&[9u8; 32]).unwrap();
        Transaction::sign(
            sender,
            params.chain_id,
            TransactionData::Transfer {
                receiver: receiver.verifying_key(),
                amount: 10,
            },
            sequence,
            fee,
        )
        .unwrap()
    }

    /// Gives `count` fresh accounts a balance so they can send transactions.
    fn funded(state: &mut State, count: u8) -> Vec<SoftwareIdentity> {
        (0..count)
            .map(|i| {
                let identity = SoftwareIdentity::from_bytes(&[100 + i; 32]).unwrap();
                state
                    .accounts
                    .entry(identity.public_key_bytes())
                    .or_default()
                    .balance = 1_000;
                identity
            })
            .collect()
    }

    #[test]
    fn rejects_duplicates_and_invalid_transactions() {
        let (params, state, sender) = setup();
        let mut pool = Mempool::new(10);
        let tx = transfer(&params, &sender, 0, 1);

        assert_eq!(pool.add(&params, &state, tx.clone()), Ok(tx.id()));
        assert_eq!(pool.add(&params, &state, tx), Err(RejectReason::Duplicate));

        let stranger = SoftwareIdentity::from_bytes(&[50u8; 32]).unwrap();
        assert_eq!(
            pool.add(&params, &state, transfer(&params, &stranger, 0, 1)),
            Err(RejectReason::InsufficientBalance)
        );
        assert_eq!(
            pool.add(&params, &state, transfer(&params, &sender, 99, 1)),
            Err(RejectReason::SequenceTooFar)
        );

        let mut other_chain = params.clone();
        other_chain.chain_id += 1;
        assert_eq!(
            pool.add(&params, &state, transfer(&other_chain, &sender, 1, 1)),
            Err(RejectReason::InvalidSignature)
        );
    }

    #[test]
    fn higher_fee_replaces_same_sequence() {
        let (params, state, sender) = setup();
        let mut pool = Mempool::new(10);
        pool.add(&params, &state, transfer(&params, &sender, 0, 1))
            .unwrap();

        assert_eq!(
            pool.add(&params, &state, transfer(&params, &sender, 0, 1)),
            Err(RejectReason::Duplicate)
        );
        pool.add(&params, &state, transfer(&params, &sender, 0, 5))
            .unwrap();
        assert_eq!(pool.len(), 1);
        assert_eq!(pool.candidates()[0].fee, 5);
    }

    #[test]
    fn full_pool_evicts_the_cheapest() {
        let (params, mut state, _) = setup();
        let senders = funded(&mut state, 3);
        let mut pool = Mempool::new(2);
        pool.add(&params, &state, transfer(&params, &senders[0], 0, 5))
            .unwrap();
        pool.add(&params, &state, transfer(&params, &senders[1], 0, 9))
            .unwrap();

        assert_eq!(
            pool.add(&params, &state, transfer(&params, &senders[2], 0, 5)),
            Err(RejectReason::PoolFull)
        );
        pool.add(&params, &state, transfer(&params, &senders[2], 0, 7))
            .unwrap();

        let fees: Vec<u64> = pool.candidates().iter().map(|tx| tx.fee).collect();
        assert_eq!(fees, [9, 7]);
    }

    #[test]
    fn candidates_respect_fee_and_per_sender_order() {
        let (params, mut state, _) = setup();
        let senders = funded(&mut state, 2);
        let mut pool = Mempool::new(10);
        // Sender 0 queues a cheap transaction followed by an expensive one.
        pool.add(&params, &state, transfer(&params, &senders[0], 0, 1))
            .unwrap();
        pool.add(&params, &state, transfer(&params, &senders[0], 1, 50))
            .unwrap();
        pool.add(&params, &state, transfer(&params, &senders[1], 0, 10))
            .unwrap();

        let order: Vec<(u64, u64)> = pool
            .candidates()
            .iter()
            .map(|tx| (tx.fee, tx.sequence))
            .collect();
        assert_eq!(order, [(10, 0), (1, 0), (50, 1)]);
    }

    #[test]
    fn prune_and_pending_nonce() {
        let (params, mut state, sender) = setup();
        let mut pool = Mempool::new(10);
        pool.add(&params, &state, transfer(&params, &sender, 0, 1))
            .unwrap();
        pool.add(&params, &state, transfer(&params, &sender, 1, 1))
            .unwrap();
        let key = sender.public_key_bytes();
        assert_eq!(pool.pending_nonce(&key, 0), 2);

        state.accounts.get_mut(&key).unwrap().nonce = 1;
        pool.prune(&state);
        assert_eq!(pool.len(), 1);
        assert_eq!(pool.pending_nonce(&key, 1), 2);
    }
}
