use crate::crypto::Hash;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Vote {
    pub height: u64,
    pub round: u64,
    pub phase: VotePhase,
    pub target: VoteTarget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum VotePhase {
    Prevote,
    Precommit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VoteTarget {
    Block(Hash),
    Nil,
}

impl Vote {
    pub fn new(height: u64, round: u64, phase: VotePhase, target: VoteTarget) -> Self {
        Self {
            height,
            round,
            phase,
            target,
        }
    }

    pub fn position(&self) -> (u64, u64, VotePhase) {
        (self.height, self.round, self.phase)
    }
}
