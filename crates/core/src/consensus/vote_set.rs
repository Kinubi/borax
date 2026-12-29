use alloc::collections::BTreeMap;
use alloc::sync::Arc;

use crate::{
    crypto::PublicKeyBytes,
    models::vote::{SignedVote, VotePhase},
};

pub struct VoteSet {
    height: u64,
    round: u64,
    phase: VotePhase,
    votes: BTreeMap<PublicKeyBytes, SignedVote>,
}
