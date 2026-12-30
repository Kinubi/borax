use alloc::collections::BTreeMap;
use alloc::collections::btree_map::Entry;
use alloc::sync::Arc;

use crate::consensus::quorum::has_quorum;
use crate::consensus::validator_set::ValidatorSet;

use crate::crypto::{Hash, verifying_key_to_bytes};

use crate::models::vote::VoteTarget;
use crate::{
    crypto::PublicKeyBytes,
    models::vote::{SignedVote, VotePosition},
};

pub struct VoteSet {
    position: VotePosition,
    genesis_hash: Hash,
    votes: BTreeMap<PublicKeyBytes, SignedVote>,
    validators: Arc<ValidatorSet>,
}

pub enum VoteError {
    IncorrectVotingPosition,
    UnknownValidator,
    InvalidSignature,
    Duplicate,
    Equivocation(SignedVote, SignedVote),
}

impl VoteSet {
    /// Verifies every vote against the locally trusted genesis block hash.
    pub fn new(position: VotePosition, validators: Arc<ValidatorSet>, genesis_hash: Hash) -> Self {
        Self {
            position,
            genesis_hash,
            votes: BTreeMap::new(),
            validators,
        }
    }

    pub fn insert(&mut self, signed_vote: SignedVote) -> Result<(), VoteError> {
        if self.position != signed_vote.vote.position {
            return Err(VoteError::IncorrectVotingPosition);
        }
        let key = verifying_key_to_bytes(&signed_vote.validator);
        if self.validators.stake_of(&key).is_none() {
            return Err(VoteError::UnknownValidator);
        }
        if signed_vote.verify(&self.genesis_hash).is_err() {
            return Err(VoteError::InvalidSignature);
        }
        match self.votes.entry(key) {
            Entry::Vacant(entry) => {
                entry.insert(signed_vote);
                Ok(())
            }
            Entry::Occupied(entry) => {
                let existing = entry.get();
                if existing.vote.target == signed_vote.vote.target {
                    Err(VoteError::Duplicate)
                } else {
                    Err(VoteError::Equivocation(existing.clone(), signed_vote))
                }
            }
        }
    }

    pub fn stake_for(&self, target: &VoteTarget) -> u128 {
        self.votes
            .iter()
            .filter(|(_, existing)| existing.vote.target == *target)
            .map(|(validator, _)| {
                u128::from(
                    self.validators
                        .stake_of(validator)
                        .expect("stored votes must belong to authorised validators"),
                )
            })
            .sum()
    }

    pub fn has_quorum(&self, target: &VoteTarget) -> bool {
        has_quorum(self.stake_for(target), self.validators.total_stake())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{Identity, SoftwareIdentity};
    use crate::models::vote::{Vote, VotePhase, VoteTarget};
    use crate::state::Validator;

    fn signed(seed: u8, target: VoteTarget) -> SignedVote {
        let signer = SoftwareIdentity::from_bytes(&[seed; 32]).unwrap();
        let vote = Vote::new(10, 2, VotePhase::Prevote, target);
        SignedVote::sign(vote, &[1; 32], &signer).unwrap()
    }

    fn vote_set() -> VoteSet {
        let validators = [(1, 60), (2, 10), (3, 20)]
            .into_iter()
            .map(|(seed, stake)| Validator {
                key: SoftwareIdentity::from_bytes(&[seed; 32])
                    .unwrap()
                    .public_key_bytes(),
                stake,
            })
            .collect();
        let validators = ValidatorSet::new(validators).unwrap_or_else(|_| panic!("valid set"));
        let position = Vote::new(10, 2, VotePhase::Prevote, VoteTarget::Nil).position;
        VoteSet::new(position, Arc::new(validators), [1; 32])
    }

    #[test]
    fn quorum_counts_only_matching_stake_against_the_full_set() {
        let mut set = vote_set();
        let block = VoteTarget::Block([4; 32]);
        assert_eq!(set.stake_for(&block), 0);
        assert!(set.insert(signed(1, block)).is_ok());
        assert!(!set.has_quorum(&block));
        assert!(set.insert(signed(3, VoteTarget::Nil)).is_ok());
        assert_eq!(set.stake_for(&VoteTarget::Nil), 20);
        assert!(!set.has_quorum(&block));
        assert!(set.insert(signed(2, block)).is_ok());
        assert_eq!(set.stake_for(&block), 70);
        assert!(set.has_quorum(&block));
        assert!(!set.has_quorum(&VoteTarget::Nil));
    }

    #[test]
    fn duplicate_and_equivocation_preserve_the_first_vote() {
        let mut set = vote_set();
        let first = signed(1, VoteTarget::Nil);
        let other = signed(1, VoteTarget::Block([3; 32]));
        assert!(set.insert(first.clone()).is_ok());
        assert!(matches!(
            set.insert(first.clone()),
            Err(VoteError::Duplicate)
        ));
        assert!(matches!(
            set.insert(other.clone()),
            Err(VoteError::Equivocation(a, b)) if a == first && b == other
        ));
        assert_eq!(set.stake_for(&first.vote.target), 60);
        assert_eq!(set.stake_for(&other.vote.target), 0);
    }

    #[test]
    fn unknown_and_out_of_position_votes_do_not_count() {
        let mut set = vote_set();
        assert!(matches!(
            set.insert(signed(4, VoteTarget::Nil)),
            Err(VoteError::UnknownValidator)
        ));
        let signer = SoftwareIdentity::from_bytes(&[1; 32]).unwrap();
        for vote in [
            Vote::new(11, 2, VotePhase::Prevote, VoteTarget::Nil),
            Vote::new(10, 3, VotePhase::Prevote, VoteTarget::Nil),
            Vote::new(10, 2, VotePhase::Precommit, VoteTarget::Nil),
        ] {
            let signed = SignedVote::sign(vote, &[1; 32], &signer).unwrap();
            assert!(matches!(
                set.insert(signed),
                Err(VoteError::IncorrectVotingPosition)
            ));
        }
        assert!(set.votes.is_empty());
    }

    #[test]
    fn wrong_chain_votes_neither_occupy_a_slot_nor_prove_equivocation() {
        let signer = SoftwareIdentity::from_bytes(&[6; 32]).unwrap();
        let validators = ValidatorSet::new(alloc::vec![Validator {
            key: signer.public_key_bytes(),
            stake: 10,
        }])
        .unwrap_or_else(|_| panic!("valid validator"));
        let vote = Vote::new(10, 2, VotePhase::Prevote, VoteTarget::Nil);
        let mut set = VoteSet::new(vote.position, Arc::new(validators), [1; 32]);
        let foreign = SignedVote::sign(vote, &[2; 32], &signer).unwrap();
        assert!(matches!(
            set.insert(foreign),
            Err(VoteError::InvalidSignature)
        ));
        let local = SignedVote::sign(vote, &[1; 32], &signer).unwrap();
        assert!(set.insert(local.clone()).is_ok());
        let other = Vote {
            target: VoteTarget::Block([3; 32]),
            ..vote
        };
        let foreign = SignedVote::sign(other, &[2; 32], &signer).unwrap();
        assert!(matches!(
            set.insert(foreign),
            Err(VoteError::InvalidSignature)
        ));
        assert_eq!(set.votes.get(&signer.public_key_bytes()), Some(&local));
    }
}
