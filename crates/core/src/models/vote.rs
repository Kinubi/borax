use crate::crypto::Hash;

pub struct Vote {
    height: u64,
    round: u64,
    phase: VotePhase,
    target: VoteTarget,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub enum VotePhase {
    Prevote,
    Precommit,
}

pub enum VoteTarget {
    Block(Hash),
    Nil,
}
