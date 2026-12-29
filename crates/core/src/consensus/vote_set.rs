use alloc::collections::BTreeMap;
use alloc::sync::Arc;

use crate::consensus::validator_set::ValidatorSet;
use crate::{
    crypto::PublicKeyBytes,
    models::vote::{SignedVote, VotePosition},
};

pub struct VoteSet {
    position: VotePosition,
    votes: BTreeMap<PublicKeyBytes, SignedVote>,
    validators: Arc<ValidatorSet>,
}

impl VoteSet {
    pub fn new(position: VotePosition, validators: Arc<ValidatorSet>) -> Self {
        Self {
            position,
            votes: BTreeMap::new(),
            validators,
        }
    }
}
