//! Block validation, block production and fork choice.
//!
//! # Consensus in brief
//!
//! Time is divided into fixed-length slots. For each slot one validator is
//! chosen, with probability proportional to its stake, and only that
//! validator may propose a block in that slot. If it is offline the slot
//! stays empty and the next slot's proposer builds on the same parent, so a
//! missing validator delays the chain by one slot instead of halting it.
//!
//! The validator set and the randomness behind the selection are fixed for
//! an epoch at a time. At each epoch boundary the set is recomputed from the
//! current stakes and the seed is re-derived from the previous seed and the
//! hash of the last block before the boundary.
//!
//! Among competing chains nodes follow the longest one (see
//! [`is_better_head`]). There is no finality gadget: nodes treat blocks more
//! than [`ChainParams::finality_depth`] below their head as final and refuse
//! to reorganise past them.
//!
//! # Known limits
//!
//! - The epoch seed can be biased by the proposer of the last block of an
//!   epoch, who can choose between a few candidate blocks. Removing that
//!   needs a VRF or a commit-reveal scheme.
//! - Finality is a local rule, not a signed agreement. A node that was
//!   offline for longer than the finality window has to trust its peers
//!   about which chain is canonical.

use alloc::vec::Vec;

use crate::crypto::{Identity, verifying_key_to_bytes};
use crate::errors::BlockError;
use crate::genesis::ChainParams;
use crate::models::block::{Block, BlockHeader, body_root};
use crate::models::transaction::Transaction;
use crate::state::State;

/// Validates `block` as a child of `parent` and returns the state after it.
///
/// `parent_state` must be the state after `parent`. The function checks
/// everything that can be checked without a clock: linkage, slot ordering,
/// the proposer, the signature, every transaction and the state root.
/// Whether the block's slot has actually arrived is for the caller to decide.
pub fn apply_block(
    params: &ChainParams,
    parent: &BlockHeader,
    parent_state: &State,
    block: &Block,
) -> Result<State, BlockError> {
    let header = &block.header;
    let parent_hash = parent.hash();

    if header.previous_hash != parent_hash {
        return Err(BlockError::WrongParent);
    }
    if header.height != parent.height.wrapping_add(1) {
        return Err(BlockError::InvalidHeight);
    }
    if header.slot <= parent.slot {
        return Err(BlockError::InvalidSlot);
    }
    if block.transactions.len() > params.max_block_transactions as usize {
        return Err(BlockError::TooManyTransactions);
    }

    let mut state = parent_state.clone();
    state.begin_block(params, header.slot, &parent_hash);

    let proposer = state
        .proposer_for_slot(header.slot)
        .ok_or(BlockError::NoValidators)?;
    if header.validator != proposer {
        return Err(BlockError::WrongProposer);
    }
    block.verify_signature()?;

    if header.body_root != body_root(&block.transactions) {
        return Err(BlockError::BodyRootMismatch);
    }

    let proposer_key = verifying_key_to_bytes(&proposer);
    for (index, transaction) in block.transactions.iter().enumerate() {
        state
            .apply_transaction(params, transaction, header.slot, &proposer_key)
            .map_err(|error| BlockError::Transaction { index, error })?;
    }
    state.end_block(params, &proposer_key);

    if header.state_root != state.state_root() {
        return Err(BlockError::StateRootMismatch);
    }
    Ok(state)
}

/// The result of [`build_block`].
#[derive(Debug, Clone)]
pub struct BuiltBlock {
    pub block: Block,
    /// The state after `block`.
    pub state: State,
}

/// Produces a signed block for `slot` on top of `parent`.
///
/// Transactions are taken from `candidates` in order. Any that do not apply
/// (wrong sequence, insufficient funds, and so on) are skipped, so the
/// caller can pass its whole pool. Fails with [`BlockError::WrongProposer`]
/// if `identity` is not the validator selected for `slot`.
pub fn build_block(
    params: &ChainParams,
    parent: &BlockHeader,
    parent_state: &State,
    slot: u64,
    candidates: impl IntoIterator<Item = Transaction>,
    identity: &dyn Identity,
) -> Result<BuiltBlock, BlockError> {
    build_block_with_budget(
        params,
        parent,
        parent_state,
        slot,
        candidates,
        identity,
        (usize::MAX, |_, _| 0),
    )
}

/// Like [`build_block`], with a local selection budget. The cost function
/// receives the transaction and its proposed zero-based position. Only
/// successfully applied transactions consume budget.
pub fn build_block_with_budget(
    params: &ChainParams,
    parent: &BlockHeader,
    parent_state: &State,
    slot: u64,
    candidates: impl IntoIterator<Item = Transaction>,
    identity: &dyn Identity,
    (mut remaining, cost): (usize, impl Fn(&Transaction, usize) -> usize),
) -> Result<BuiltBlock, BlockError> {
    if slot <= parent.slot {
        return Err(BlockError::InvalidSlot);
    }

    let parent_hash = parent.hash();
    let mut state = parent_state.clone();
    state.begin_block(params, slot, &parent_hash);

    let validator = identity.verifying_key();
    let proposer = state
        .proposer_for_slot(slot)
        .ok_or(BlockError::NoValidators)?;
    if proposer != validator {
        return Err(BlockError::WrongProposer);
    }
    let proposer_key = verifying_key_to_bytes(&proposer);

    let mut transactions = Vec::new();
    for transaction in candidates {
        if transactions.len() >= params.max_block_transactions as usize {
            break;
        }
        let Some(left) = remaining.checked_sub(cost(&transaction, transactions.len())) else {
            continue;
        };
        if state
            .apply_transaction(params, &transaction, slot, &proposer_key)
            .is_ok()
        {
            remaining = left;
            transactions.push(transaction);
        }
    }
    state.end_block(params, &proposer_key);

    let header = BlockHeader {
        height: parent.height + 1,
        slot,
        previous_hash: parent_hash,
        validator,
        body_root: body_root(&transactions),
        state_root: state.state_root(),
    };
    let block = Block::sign(header, transactions, identity)?;

    Ok(BuiltBlock { block, state })
}

/// Fork choice: should a node whose head is `current` switch to `candidate`?
///
/// The higher block wins. Between blocks of equal height the one in the
/// earlier slot wins, which favours the proposer that was on time over one
/// that ignored its predecessor. Remaining ties go to the lower hash so
/// every node makes the same choice.
pub fn is_better_head(candidate: &BlockHeader, current: &BlockHeader) -> bool {
    if candidate.height != current.height {
        return candidate.height > current.height;
    }
    if candidate.slot != current.slot {
        return candidate.slot < current.slot;
    }
    candidate.hash() < current.hash()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::SoftwareIdentity;
    use crate::errors::TxError;
    use crate::genesis::{Genesis, GenesisAccount};
    use crate::models::transaction::TransactionData;
    use alloc::vec;

    fn dev() -> (Genesis, SoftwareIdentity) {
        (
            Genesis::development(),
            SoftwareIdentity::new(Genesis::development_signing_key()),
        )
    }

    fn transfer(
        genesis: &Genesis,
        sender: &SoftwareIdentity,
        amount: u64,
        sequence: u64,
        fee: u64,
    ) -> Transaction {
        let receiver = SoftwareIdentity::from_bytes(&[8u8; 32]).unwrap();
        Transaction::sign(
            sender,
            genesis.params.chain_id,
            TransactionData::Transfer {
                receiver: receiver.verifying_key(),
                amount,
            },
            sequence,
            fee,
        )
        .unwrap()
    }

    #[test]
    fn built_block_applies_and_pays_reward_and_fees() {
        let (genesis, validator) = dev();
        let parent = genesis.block();
        let state = genesis.state();
        let balance = state.balance(&validator.verifying_key());

        let built = build_block(
            &genesis.params,
            &parent.header,
            &state,
            3,
            vec![transfer(&genesis, &validator, 100, 0, 5)],
            &validator,
        )
        .unwrap();
        assert_eq!(built.block.transactions.len(), 1);

        let next = apply_block(&genesis.params, &parent.header, &state, &built.block).unwrap();
        assert_eq!(next, built.state);
        // The validator pays 100 + 5, and receives the 5 fee and the reward.
        assert_eq!(
            next.balance(&validator.verifying_key()),
            balance - 100 + genesis.params.block_reward
        );
    }

    #[test]
    fn build_skips_transactions_that_do_not_apply() {
        let (genesis, validator) = dev();
        let parent = genesis.block();
        let built = build_block(
            &genesis.params,
            &parent.header,
            &genesis.state(),
            1,
            vec![
                transfer(&genesis, &validator, 100, 5, 1),
                transfer(&genesis, &validator, 100, 0, 1),
                transfer(&genesis, &validator, u64::MAX - 5, 1, 1),
            ],
            &validator,
        )
        .unwrap();
        assert_eq!(built.block.transactions.len(), 1);
        assert_eq!(built.block.transactions[0].sequence, 0);
    }

    #[test]
    fn only_the_selected_proposer_may_build() {
        let (genesis, _) = dev();
        let stranger = SoftwareIdentity::from_bytes(&[77u8; 32]).unwrap();
        let result = build_block(
            &genesis.params,
            &genesis.block().header,
            &genesis.state(),
            1,
            vec![],
            &stranger,
        );
        assert_eq!(result.err(), Some(BlockError::WrongProposer));
    }

    #[test]
    fn apply_rejects_invalid_blocks() {
        let (genesis, validator) = dev();
        let parent = genesis.block();
        let state = genesis.state();
        let good = build_block(
            &genesis.params,
            &parent.header,
            &state,
            2,
            vec![],
            &validator,
        )
        .unwrap()
        .block;
        let resign = |header: BlockHeader, transactions: Vec<Transaction>| {
            Block::sign(header, transactions, &validator).unwrap()
        };
        let check =
            |block: &Block| apply_block(&genesis.params, &parent.header, &state, block).err();

        let mut header = good.header.clone();
        header.previous_hash = [1; 32];
        assert_eq!(
            check(&resign(header, vec![])),
            Some(BlockError::WrongParent)
        );

        let mut header = good.header.clone();
        header.height = 5;
        assert_eq!(
            check(&resign(header, vec![])),
            Some(BlockError::InvalidHeight)
        );

        let mut header = good.header.clone();
        header.slot = 0;
        assert_eq!(
            check(&resign(header, vec![])),
            Some(BlockError::InvalidSlot)
        );

        let mut header = good.header.clone();
        header.state_root = [1; 32];
        assert_eq!(
            check(&resign(header, vec![])),
            Some(BlockError::StateRootMismatch)
        );

        let mut unsigned = good.clone();
        unsigned.signature = None;
        assert_eq!(check(&unsigned), Some(BlockError::MissingSignature));

        // A body that does not match the header's commitment.
        let mut swapped = good.clone();
        swapped.transactions = vec![transfer(&genesis, &validator, 1, 0, 0)];
        assert_eq!(check(&swapped), Some(BlockError::BodyRootMismatch));

        // A committed transaction that does not apply.
        let bad_tx = transfer(&genesis, &validator, 1, 9, 0);
        let mut header = good.header.clone();
        header.body_root = body_root(core::slice::from_ref(&bad_tx));
        assert_eq!(
            check(&resign(header, vec![bad_tx])),
            Some(BlockError::Transaction {
                index: 0,
                error: TxError::BadSequence {
                    expected: 0,
                    found: 9
                }
            })
        );

        let stranger = SoftwareIdentity::from_bytes(&[77u8; 32]).unwrap();
        let mut header = good.header.clone();
        header.validator = crate::crypto::Identity::verifying_key(&stranger);
        let forged = Block::sign(header, vec![], &stranger).unwrap();
        assert_eq!(check(&forged), Some(BlockError::WrongProposer));

        assert!(check(&good).is_none());
    }

    #[test]
    fn a_missed_slot_does_not_halt_the_chain() {
        // Two validators with equal stake: whoever owns a slot, the other
        // can still extend the chain in a later slot that it owns.
        let a = SoftwareIdentity::from_bytes(&[1u8; 32]).unwrap();
        let b = SoftwareIdentity::from_bytes(&[2u8; 32]).unwrap();
        let mut genesis = Genesis::development();
        genesis.accounts = vec![
            GenesisAccount {
                key: crate::crypto::Identity::verifying_key(&a),
                balance: 0,
                stake: 10_000,
            },
            GenesisAccount {
                key: crate::crypto::Identity::verifying_key(&b),
                balance: 0,
                stake: 10_000,
            },
        ];
        let parent = genesis.block();
        let state = genesis.state();

        let mut built_by_a = 0;
        let mut built_by_b = 0;
        for slot in 1..=64 {
            let by_a = build_block(&genesis.params, &parent.header, &state, slot, vec![], &a);
            let by_b = build_block(&genesis.params, &parent.header, &state, slot, vec![], &b);
            assert!(
                by_a.is_ok() != by_b.is_ok(),
                "exactly one proposer per slot"
            );
            built_by_a += by_a.is_ok() as u32;
            built_by_b += by_b.is_ok() as u32;
        }
        assert!(built_by_a > 0 && built_by_b > 0);
    }

    #[test]
    fn fork_choice_prefers_height_then_earlier_slot() {
        let (genesis, validator) = dev();
        let parent = genesis.block();
        let state = genesis.state();
        let build = |slot| {
            build_block(
                &genesis.params,
                &parent.header,
                &state,
                slot,
                vec![],
                &validator,
            )
            .unwrap()
        };

        let early = build(1);
        let late = build(2);
        assert!(is_better_head(&early.block.header, &late.block.header));
        assert!(!is_better_head(&late.block.header, &early.block.header));

        let child = build_block(
            &genesis.params,
            &late.block.header,
            &late.state,
            3,
            vec![],
            &validator,
        )
        .unwrap();
        assert!(is_better_head(&child.block.header, &early.block.header));
        assert!(!is_better_head(&early.block.header, &early.block.header));
    }
}
