use crate::models::vote::Vote;
use core::cmp::Ordering;

pub struct SigningGuard {
    previous_vote: Option<Vote>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SigningDecision {
    Allow,
    Replay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SigningError {
    Equivocation,
    Regression,
}

impl SigningGuard {
    pub fn check(&self, vote: &Vote) -> Result<SigningDecision, SigningError> {
        let Some(previous) = self.previous_vote else {
            return Ok(SigningDecision::Allow);
        };
        match vote.position().cmp(&previous.position()) {
            Ordering::Greater => Ok(SigningDecision::Allow),
            Ordering::Less => Err(SigningError::Regression),
            Ordering::Equal if vote.target == previous.target => Ok(SigningDecision::Replay),
            Ordering::Equal => Err(SigningError::Equivocation),
        }
    }

    pub fn previous_vote(&self) -> Option<Vote> {
        self.previous_vote
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::vote::{VotePhase::*, VoteTarget::*};

    #[test]
    fn first_nil_vote_is_allowed_without_recording_it() {
        let guard = SigningGuard {
            previous_vote: None,
        };
        let vote = Vote::new(1, 0, Prevote, Nil);
        assert_eq!(guard.check(&vote), Ok(SigningDecision::Allow));
        assert_eq!(guard.previous_vote(), None);
    }

    #[test]
    fn same_position_only_allows_replay_of_the_same_target() {
        for phase in [Prevote, Precommit] {
            for target in [Nil, Block([1; 32])] {
                let vote = Vote::new(10, 2, phase, target);
                let guard = SigningGuard {
                    previous_vote: Some(vote),
                };
                assert_eq!(guard.check(&vote), Ok(SigningDecision::Replay));
                for other in [Nil, Block([1; 32]), Block([2; 32])] {
                    if other != target {
                        assert_eq!(
                            guard.check(&Vote {
                                target: other,
                                ..vote
                            }),
                            Err(SigningError::Equivocation)
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn signing_progress_is_ordered_by_height_then_round_then_phase() {
        let votes = [
            Vote::new(10, 2, Prevote, Block([1; 32])),
            Vote::new(10, 2, Precommit, Nil),
            Vote::new(10, 3, Prevote, Nil),
            Vote::new(10, 3, Precommit, Block([2; 32])),
            Vote::new(11, 0, Prevote, Nil),
        ];
        for pair in votes.windows(2) {
            let earlier = SigningGuard {
                previous_vote: Some(pair[0]),
            };
            let later = SigningGuard {
                previous_vote: Some(pair[1]),
            };
            assert_eq!(earlier.check(&pair[1]), Ok(SigningDecision::Allow));
            assert_eq!(later.check(&pair[0]), Err(SigningError::Regression));
        }
    }
}
