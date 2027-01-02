//! Historical checks for the checkpoint prototype. No fork choice or vote counting.

use crate::{chain::Chain, store::StoreError};
use borax_core::{
    crypto::Hash,
    genesis::ChainParams,
    models::{attestation::Attestation, block::BlockHeader, checkpoint::Checkpoint},
};

#[derive(Debug, PartialEq, Eq)]
pub enum InvalidVote {
    TargetEpoch,
    FutureHead,
    WrongBoundary(Checkpoint),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Dependency {
    Slot(u64),
    Block(Hash),
    Justification(Checkpoint),
    LookupBudget,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Validation {
    Valid,
    Invalid(InvalidVote),
    Deferred(Dependency),
}

impl Chain {
    /// Check a proposal or an independently authenticated vote against imported
    /// history. `justified` must consult verified historical proofs, not depth.
    /// A false result means proof unavailable, not proof of misconduct.
    pub fn validate_attestation(
        &self,
        vote: &Attestation,
        current_slot: u64,
        max_headers: usize,
        justified: impl FnOnce(Checkpoint) -> Result<bool, StoreError>,
    ) -> Result<Validation, StoreError> {
        validate(
            vote,
            self.params(),
            current_slot,
            max_headers,
            |hash| Ok(self.block(hash)?.map(|block| block.header)),
            |source| {
                if source.epoch() == 0 {
                    Ok(source.block_hash() == self.genesis_hash())
                } else {
                    justified(source)
                }
            },
        )
    }
}

fn validate(
    vote: &Attestation,
    params: &ChainParams,
    current_slot: u64,
    max_headers: usize,
    mut lookup: impl FnMut(&Hash) -> Result<Option<BlockHeader>, StoreError>,
    justified: impl FnOnce(Checkpoint) -> Result<bool, StoreError>,
) -> Result<Validation, StoreError> {
    if vote.validate_params(params).is_err() {
        return Ok(Validation::Invalid(InvalidVote::TargetEpoch));
    }
    if vote.slot() > current_slot {
        return Ok(Validation::Deferred(Dependency::Slot(vote.slot())));
    }
    let source = vote.link().source();
    let mut hash = vote.head_hash();
    let mut remaining = max_headers;
    let mut header: Option<BlockHeader> = None;
    for checkpoint in [vote.link().target(), source] {
        let Some(boundary) = checkpoint.epoch().checked_mul(params.epoch_length) else {
            return Ok(Validation::Invalid(InvalidVote::TargetEpoch));
        };
        // Keep the target header: empty epochs can share the same boundary block.
        while header.as_ref().is_none_or(|h| h.slot > boundary) {
            if remaining == 0 {
                return Ok(Validation::Deferred(Dependency::LookupBudget));
            }
            remaining -= 1;
            if let Some(child) = &header {
                hash = child.previous_hash;
            }
            let Some(parent) = lookup(&hash)? else {
                return Ok(Validation::Deferred(Dependency::Block(hash)));
            };
            if parent.hash() != hash || header.as_ref().is_some_and(|h| parent.slot >= h.slot) {
                return Err(StoreError::Corrupt);
            }
            if parent.slot > vote.slot() {
                return Ok(Validation::Invalid(InvalidVote::FutureHead));
            }
            header = Some(parent);
        }
        if checkpoint.block_hash() != hash {
            return Ok(Validation::Invalid(InvalidVote::WrongBoundary(checkpoint)));
        }
    }
    if !justified(source)? {
        return Ok(Validation::Deferred(Dependency::Justification(source)));
    }
    Ok(Validation::Valid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use borax_core::{genesis::Genesis, models::checkpoint::CheckpointLink};

    #[test]
    fn follows_the_attested_branch_and_distinguishes_missing_history() {
        let genesis = Genesis::development();
        let mut params = genesis.params.clone();
        params.epoch_length = 4;
        let mut a = genesis.block().header;
        a.slot = 4;
        let mut b = a.clone();
        b.slot = 7;
        b.previous_hash = a.hash();
        let mut c = b.clone();
        c.slot = 10;
        c.previous_hash = b.hash();
        let mut d = c.clone();
        d.slot = 8;
        let source = Checkpoint::new(1, a.hash());
        let make = |target, slot| {
            Attestation::new(
                CheckpointLink::new(source, Checkpoint::new(2, target)).unwrap(),
                slot,
                c.hash(),
            )
        };
        let vote = make(b.hash(), 11);
        let lookup = |hash: &Hash| {
            Ok([&a, &b, &c, &d]
                .into_iter()
                .find(|h| h.hash() == *hash)
                .cloned())
        };
        let proven = |cp| Ok(cp == source);
        assert_eq!(
            validate(&vote, &params, 11, 3, lookup, proven),
            Ok(Validation::Valid)
        );
        assert_eq!(
            validate(&make(d.hash(), 11), &params, 11, 3, lookup, proven),
            Ok(Validation::Invalid(InvalidVote::WrongBoundary(
                Checkpoint::new(2, d.hash())
            )))
        );
        assert_eq!(
            validate(
                &vote,
                &params,
                11,
                3,
                |hash| if *hash == b.hash() {
                    Ok(None)
                } else {
                    lookup(hash)
                },
                proven
            ),
            Ok(Validation::Deferred(Dependency::Block(b.hash())))
        );
        assert_eq!(
            validate(&vote, &params, 11, 3, |_| Err(StoreError::Backend), proven),
            Err(StoreError::Backend)
        );
        assert_eq!(
            validate(&vote, &params, 11, 2, lookup, proven),
            Ok(Validation::Deferred(Dependency::LookupBudget))
        );
        assert_eq!(
            validate(&vote, &params, 11, 3, lookup, |_| Ok(false)),
            Ok(Validation::Deferred(Dependency::Justification(source)))
        );
        assert_eq!(
            validate(&vote, &params, 10, 0, lookup, proven),
            Ok(Validation::Deferred(Dependency::Slot(11)))
        );
        assert_eq!(
            validate(&make(b.hash(), 9), &params, 11, 3, lookup, proven),
            Ok(Validation::Invalid(InvalidVote::FutureHead))
        );
    }

    #[test]
    fn empty_epochs_share_one_header_lookup() {
        let genesis = Genesis::development();
        let head = genesis.block().header;
        let hash = head.hash();
        let link = CheckpointLink::new(Checkpoint::new(0, hash), Checkpoint::new(2, hash)).unwrap();
        let vote = Attestation::new(link, 65, hash);
        assert_eq!(
            validate(
                &vote,
                &genesis.params,
                65,
                1,
                |_| Ok(Some(head.clone())),
                |_| Ok(true)
            ),
            Ok(Validation::Valid)
        );
    }
}
