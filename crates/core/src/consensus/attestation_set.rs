use alloc::{
    boxed::Box,
    collections::{BTreeMap, btree_map::Entry},
    sync::Arc,
};

use crate::{
    consensus::{
        quorum::has_quorum,
        validator_set::{ValidatorIndex, ValidatorSet},
    },
    crypto::Hash,
    models::{
        attestation::{AttestationError, SignedAttestation},
        checkpoint::CheckpointLink,
    },
};

pub struct ValidatorAttestations {
    first: SignedAttestation,
    second: Option<Box<SignedAttestation>>,
}

impl ValidatorAttestations {
    fn new(signed_attestation: SignedAttestation) -> Self {
        Self {
            first: signed_attestation,
            second: None,
        }
    }

    fn insert(&mut self, signed: SignedAttestation) -> Result<(), AttestationSetError> {
        let vote = signed.attestation();
        if self.first.attestation() == vote
            || self.second().is_some_and(|s| s.attestation() == vote)
        {
            return Err(AttestationSetError::Duplicate);
        }
        if self.second.is_some() {
            return Err(AttestationSetError::EvidenceFull);
        }
        self.second = Some(Box::new(signed));
        Err(AttestationSetError::Equivocation(signed.validator_index()))
    }

    pub fn first(&self) -> &SignedAttestation {
        &self.first
    }

    pub fn second(&self) -> Option<&SignedAttestation> {
        self.second.as_deref()
    }

    pub fn supports(&self, link: &CheckpointLink) -> bool {
        self.first.attestation().link() == *link
            || self
                .second()
                .is_some_and(|s| s.attestation().link() == *link)
    }
}

pub struct AttestationSet {
    epoch: u64,
    genesis_hash: Hash,
    fork_version: u32,
    validators: Arc<ValidatorSet>,
    attestations: BTreeMap<ValidatorIndex, ValidatorAttestations>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AttestationSetError {
    InvalidTargetEpoch,
    UnknownValidator,
    Duplicate,
    InvalidSignature,
    Equivocation(ValidatorIndex),
    EvidenceFull,
}

impl AttestationSet {
    pub fn new(
        epoch: u64,
        validators: Arc<ValidatorSet>,
        genesis_hash: Hash,
        fork_version: u32,
    ) -> Self {
        Self {
            epoch,
            genesis_hash,
            fork_version,
            validators,
            attestations: BTreeMap::new(),
        }
    }

    pub fn get(&self, validator: ValidatorIndex) -> Option<&ValidatorAttestations> {
        self.attestations.get(&validator)
    }

    /// The caller must validate slot, ancestry and justification before admission.
    /// `Equivocation` retains a signed pair accessible via `get`. `EvidenceFull`
    /// drops further decisions, so support for a third link may be undercounted.
    pub fn insert(
        &mut self,
        signed_attestation: SignedAttestation,
    ) -> Result<(), AttestationSetError> {
        if self.epoch != signed_attestation.attestation().link().target().epoch() {
            return Err(AttestationSetError::InvalidTargetEpoch);
        }
        signed_attestation
            .verify(&self.validators, self.genesis_hash, self.fork_version)
            .map_err(|error| match error {
                AttestationError::InvalidValidatorIndex => AttestationSetError::UnknownValidator,
                _ => AttestationSetError::InvalidSignature,
            })?;
        let validator = signed_attestation.validator_index();
        match self.attestations.entry(validator) {
            Entry::Vacant(entry) => {
                entry.insert(ValidatorAttestations::new(signed_attestation));
                Ok(())
            }
            Entry::Occupied(mut entry) => entry.get_mut().insert(signed_attestation),
        }
    }

    pub fn stake_for_link(&self, checkpoint_link: &CheckpointLink) -> u128 {
        self.attestations
            .iter()
            .filter(|(_, existing)| existing.supports(checkpoint_link))
            .map(|(validator, _)| {
                u128::from(
                    self.validators
                        .validator_at(*validator)
                        .expect("stored votes must belong to authorised validators")
                        .stake,
                )
            })
            .sum()
    }

    pub fn has_link_quorum(&self, checkpoint_link: &CheckpointLink) -> bool {
        has_quorum(
            self.stake_for_link(checkpoint_link),
            self.validators.total_stake(),
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        crypto::{Identity, SoftwareIdentity},
        models::{attestation::Attestation, checkpoint::Checkpoint},
        state::Validator,
    };
    use AttestationSetError::*;

    fn signer(seed: u8) -> SoftwareIdentity {
        SoftwareIdentity::from_bytes(&[seed; 32]).unwrap()
    }

    fn fixture() -> AttestationSet {
        let validators = [(1, 40), (2, 30), (3, 20), (4, 10)]
            .into_iter()
            .map(|(seed, stake)| Validator {
                key: signer(seed).public_key_bytes(),
                stake,
            })
            .collect();
        let set = ValidatorSet::new(validators).unwrap_or_else(|_| panic!("valid electorate"));
        AttestationSet::new(2, Arc::new(set), [0; 32], 1)
    }

    fn vote(set: &AttestationSet, seed: u8, target: u8, head: u8) -> SignedAttestation {
        let link = CheckpointLink::new(
            Checkpoint::new(1, [1; 32]),
            Checkpoint::new(2, [target; 32]),
        )
        .unwrap();
        SignedAttestation::sign(
            Attestation::new(link, 65, [head; 32]),
            &signer(seed),
            &set.validators,
            [0; 32],
            1,
        )
        .unwrap_or_else(|_| panic!("authorised signer"))
    }

    #[test]
    fn conflicting_heads_never_multiply_stake() {
        let mut set = fixture();
        let a = vote(&set, 1, 2, 4);
        let b = vote(&set, 1, 2, 5);
        let index = a.validator_index();
        let link = a.attestation().link();
        assert_eq!(set.insert(a), Ok(()));
        assert_eq!(set.insert(b), Err(Equivocation(index)));
        assert_eq!(set.insert(b), Err(Duplicate));
        assert_eq!(set.insert(a), Err(Duplicate));
        assert_eq!(set.insert(vote(&set, 1, 3, 6)), Err(EvidenceFull));
        let pair = set.get(index).unwrap();
        assert_eq!(pair.first(), &a);
        assert_eq!(pair.second(), Some(&b));
        assert_eq!(set.stake_for_link(&link), 40);
        assert!(!set.has_link_quorum(&link));
    }

    #[test]
    fn mixed_heads_and_conflicting_links_count_once_per_link() {
        let mut set = fixture();
        let bob = vote(&set, 2, 2, 5);
        let conflicting = vote(&set, 2, 3, 7);
        for msg in [
            vote(&set, 1, 2, 4),
            bob,
            vote(&set, 3, 2, 6),
            vote(&set, 4, 3, 7),
        ] {
            assert_eq!(set.insert(msg), Ok(()));
        }
        assert_eq!(
            set.insert(conflicting),
            Err(Equivocation(bob.validator_index()))
        );
        let b = bob.attestation().link();
        let c = conflicting.attestation().link();
        assert_eq!(set.stake_for_link(&b), 90);
        assert_eq!(set.stake_for_link(&c), 40);
        assert!(set.has_link_quorum(&b));
        assert!(!set.has_link_quorum(&c));
    }

    #[test]
    fn rejects_wrong_context_and_epoch_before_mutation() {
        let set = fixture();
        let msg = vote(&set, 1, 2, 4);
        for (epoch, genesis, fork, reason) in [
            (3, [0; 32], 1, InvalidTargetEpoch),
            (2, [1; 32], 1, InvalidSignature),
            (2, [0; 32], 2, InvalidSignature),
        ] {
            let mut other = AttestationSet::new(epoch, set.validators.clone(), genesis, fork);
            assert_eq!(other.insert(msg), Err(reason));
            assert!(other.get(msg.validator_index()).is_none());
        }
    }
}
