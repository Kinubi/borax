//! Local signing history for the checkpoint consensus prototype.
//! Only records are persisted, never the live guard, backend or private key.

use crate::{
    attestation_validation::{Dependency, InvalidVote, Validation},
    chain::Chain,
    store::StoreError,
};
use alloc::{boxed::Box, vec::Vec};
use borax_core::models::checkpoint::Checkpoint;
use borax_core::{
    consensus::{
        attestation_guard::{
            AttestationDecision, AttestationError as GuardError, AttestationGuard,
        },
        validator_set::ValidatorSet,
    },
    crypto::{Identity, VerifyingKey, tagged_hash, verifying_key_to_bytes},
    genesis::ChainParams,
    models::attestation::{
        Attestation, AttestationError, AttestationSigningContext, SignedAttestation,
    },
};
use serde::{Deserialize, Serialize};

/// Exclusive storage for one validator's signing history.
///
/// `load` must return the latest committed record, not a stale fallback.
/// Absence is not permission to initialise an existing validator.
/// `replace` must be atomic across crashes and durable before returning success.
/// An error leaves the outcome unknown: recover before signing again.
pub trait JournalStore {
    fn load(&self) -> Result<Option<Vec<u8>>, StoreError>;
    fn replace(&mut self, record: &[u8]) -> Result<(), StoreError>;
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Decision {
    Reserved(Attestation),
    Signed(SignedAttestation),
}

/// Decoding checks storage integrity, not authority, freshness or signatures.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SigningRecord {
    #[serde(with = "borax_core::crypto::serde_verifying_key")]
    pub validator: VerifyingKey,
    pub context: AttestationSigningContext,
    pub decision: Decision,
}

impl SigningRecord {
    const DOMAIN: &'static str = "borax/signing-journal/v1";

    pub fn encode(&self) -> Result<Vec<u8>, postcard::Error> {
        let mut bytes = postcard::to_allocvec(self)?;
        let checksum = tagged_hash(Self::DOMAIN, &[&bytes]);
        bytes.extend_from_slice(&checksum);
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, StoreError> {
        let (payload, checksum) = bytes.split_last_chunk::<32>().ok_or(StoreError::Corrupt)?;
        if tagged_hash(Self::DOMAIN, &[payload]) != *checksum {
            return Err(StoreError::Corrupt);
        }
        match postcard::take_from_bytes(payload) {
            Ok((record, [])) => Ok(record),
            _ => Err(StoreError::Corrupt),
        }
    }
}

/// A single owner for a fixed signing context. Chain ancestry and justification
/// must be checked by the caller before proposing an attestation.
pub struct SigningJournal<S, B> {
    storage: B,
    validator: VerifyingKey,
    context: AttestationSigningContext,
    state: S,
}

pub struct Ready {
    latest: Option<SignedAttestation>,
}

pub struct Reserved {
    guard: AttestationGuard,
}

pub enum TransitionError<S, B> {
    Rejected(Box<SigningJournal<S, B>>, Rejection),
    Recover(B, StoreError),
}

pub enum Rejection {
    WrongGenesis,
    Invalid(InvalidVote),
    Deferred(Dependency),
    HistoryRead(StoreError),
    Guard(GuardError),
    Attestation(AttestationError),
    WrongIdentity,
    WrongElectorate,
    Encoding(postcard::Error),
}

pub enum Reservation<B> {
    Replay(SigningJournal<Ready, B>),
    Pending(SigningJournal<Reserved, B>),
}

impl<S, B: JournalStore> SigningJournal<S, B> {
    fn persist<T>(
        mut self,
        decision: Decision,
        state: T,
    ) -> Result<SigningJournal<T, B>, TransitionError<S, B>> {
        let record = SigningRecord {
            validator: self.validator,
            context: self.context,
            decision,
        };
        let bytes = match record.encode() {
            Ok(bytes) => bytes,
            Err(e) => {
                return Err(TransitionError::Rejected(
                    Box::new(self),
                    Rejection::Encoding(e),
                ));
            }
        };
        if let Err(e) = self.storage.replace(&bytes) {
            return Err(TransitionError::Recover(self.storage, e));
        }
        Ok(SigningJournal {
            storage: self.storage,
            validator: self.validator,
            context: self.context,
            state,
        })
    }
}

impl<B: JournalStore> SigningJournal<Ready, B> {
    /// Only for a newly provisioned key with no prior signing history.
    /// Never use this to reopen an existing validator after a restart.
    pub fn provision(
        storage: B,
        validator: VerifyingKey,
        context: AttestationSigningContext,
    ) -> Result<Self, (B, ProvisionError)> {
        match storage.load() {
            Ok(None) => Ok(Self {
                storage,
                validator,
                context,
                state: Ready { latest: None },
            }),
            Ok(Some(_)) => Err((storage, ProvisionError::ExistingHistory)),
            Err(e) => Err((storage, ProvisionError::Storage(e))),
        }
    }

    pub fn latest(&self) -> Option<&SignedAttestation> {
        self.state.latest.as_ref()
    }

    /// Check the selected local proposal before writing any signing history.
    /// The caller supplies the trusted clock, fork choice and justification view.
    /// Unlike a journal write failure, a history read failure leaves us ready.
    pub fn validate_and_reserve(
        self,
        proposal: Attestation,
        chain: &Chain,
        validators: &ValidatorSet,
        current_slot: u64,
        max_headers: usize,
        justified: impl FnOnce(Checkpoint) -> Result<bool, StoreError>,
    ) -> Result<Reservation<B>, TransitionError<Ready, B>> {
        if chain.genesis_hash() != self.context.genesis_hash() {
            return Err(TransitionError::Rejected(
                Box::new(self),
                Rejection::WrongGenesis,
            ));
        }
        let reason =
            match chain.validate_attestation(&proposal, current_slot, max_headers, justified) {
                Ok(Validation::Valid) => return self.reserve(proposal, chain.params(), validators),
                Ok(Validation::Invalid(reason)) => Rejection::Invalid(reason),
                Ok(Validation::Deferred(dependency)) => Rejection::Deferred(dependency),
                Err(error) => Rejection::HistoryRead(error),
            };
        Err(TransitionError::Rejected(Box::new(self), reason))
    }

    fn reserve(
        self,
        proposal: Attestation,
        params: &ChainParams,
        validators: &ValidatorSet,
    ) -> Result<Reservation<B>, TransitionError<Ready, B>> {
        if validators.root() != self.context.validator_set_root()
            || validators
                .index_of(&verifying_key_to_bytes(&self.validator))
                .is_none()
        {
            return Err(TransitionError::Rejected(
                Box::new(self),
                Rejection::WrongElectorate,
            ));
        }
        if let Err(e) = proposal.validate_params(params) {
            return Err(TransitionError::Rejected(
                Box::new(self),
                Rejection::Attestation(e),
            ));
        }
        let guard = if let Some(latest) = self.latest() {
            let mut guard = AttestationGuard::record(latest.attestation());
            match guard.try_record(&proposal) {
                Ok(AttestationDecision::Replay) => return Ok(Reservation::Replay(self)),
                Ok(AttestationDecision::Allow) => guard,
                Err(e) => {
                    return Err(TransitionError::Rejected(
                        Box::new(self),
                        Rejection::Guard(e),
                    ));
                }
            }
        } else {
            AttestationGuard::record(proposal)
        };
        self.persist(Decision::Reserved(proposal), Reserved { guard })
            .map(Reservation::Pending)
    }
}

pub enum ProvisionError {
    ExistingHistory,
    Storage(StoreError),
}

pub enum Recovered<B> {
    Pending(SigningJournal<Reserved, B>),
    Ready(SigningJournal<Ready, B>),
}

pub enum RecoveryError {
    Storage(StoreError),
    MissingHistory,
    WrongIdentity,
    WrongContext,
    InvalidDecision(AttestationError),
}

impl<B: JournalStore> Recovered<B> {
    /// Reopen existing history using trusted local inputs and validated parameters.
    /// The backend must exclude rollback: a valid old record is not detectable here.
    pub fn open(
        storage: B,
        validator: VerifyingKey,
        context: AttestationSigningContext,
        validators: &ValidatorSet,
        params: &ChainParams,
    ) -> Result<Self, (B, RecoveryError)> {
        let record =
            match SigningRecord::load_checked(&storage, validator, context, validators, params) {
                Ok(record) => record,
                Err(error) => return Err((storage, error)),
            };
        Ok(match record.decision {
            Decision::Reserved(vote) => Self::Pending(SigningJournal {
                storage,
                validator,
                context,
                state: Reserved {
                    guard: AttestationGuard::record(vote),
                },
            }),
            Decision::Signed(signed) => Self::Ready(SigningJournal {
                storage,
                validator,
                context,
                state: Ready {
                    latest: Some(signed),
                },
            }),
        })
    }
}

impl SigningRecord {
    fn load_checked(
        storage: &impl JournalStore,
        validator: VerifyingKey,
        context: AttestationSigningContext,
        validators: &ValidatorSet,
        params: &ChainParams,
    ) -> Result<Self, RecoveryError> {
        let bytes = storage
            .load()
            .map_err(RecoveryError::Storage)?
            .ok_or(RecoveryError::MissingHistory)?;
        let record = Self::decode(&bytes).map_err(RecoveryError::Storage)?;
        if record.context != context || validators.root() != context.validator_set_root() {
            return Err(RecoveryError::WrongContext);
        }
        if record.validator != validator {
            return Err(RecoveryError::WrongIdentity);
        }
        let index = validators
            .index_of(&verifying_key_to_bytes(&validator))
            .ok_or(RecoveryError::WrongIdentity)?;
        let vote = match &record.decision {
            Decision::Reserved(vote) => *vote,
            Decision::Signed(signed) => {
                if signed.validator_index() != index {
                    return Err(RecoveryError::WrongIdentity);
                }
                signed
                    .verify(validators, context.genesis_hash(), context.fork_version())
                    .map_err(RecoveryError::InvalidDecision)?;
                signed.attestation()
            }
        };
        vote.validate_params(params)
            .map_err(RecoveryError::InvalidDecision)?;
        Ok(record)
    }
}

impl<B: JournalStore> SigningJournal<Reserved, B> {
    /// A failed signer can retry only this reservation. Never expose an
    /// uncommitted signature, even when the storage outcome is uncertain.
    pub fn sign_and_commit(
        self,
        identity: &dyn Identity,
        validators: &ValidatorSet,
    ) -> Result<SigningJournal<Ready, B>, TransitionError<Reserved, B>> {
        if identity.verifying_key() != self.validator {
            return Err(TransitionError::Rejected(
                Box::new(self),
                Rejection::WrongIdentity,
            ));
        }
        if validators.root() != self.context.validator_set_root() {
            return Err(TransitionError::Rejected(
                Box::new(self),
                Rejection::WrongElectorate,
            ));
        }
        let signed = match SignedAttestation::sign(
            self.state.guard.previous(),
            identity,
            validators,
            self.context.genesis_hash(),
            self.context.fork_version(),
        ) {
            Ok(signed) => signed,
            Err(e) => {
                return Err(TransitionError::Rejected(
                    Box::new(self),
                    Rejection::Attestation(e),
                ));
            }
        };
        self.persist(
            Decision::Signed(signed),
            Ready {
                latest: Some(signed),
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use borax_core::{
        crypto::SoftwareIdentity,
        genesis::Genesis,
        models::checkpoint::{Checkpoint, CheckpointLink},
        state::Validator,
    };

    #[derive(Default)]
    struct MemoryJournal {
        bytes: Option<Vec<u8>>,
        writes: usize,
        fail_before: Option<usize>,
        fail_after: Option<usize>,
    }

    impl JournalStore for MemoryJournal {
        fn load(&self) -> Result<Option<Vec<u8>>, StoreError> {
            Ok(self.bytes.clone())
        }

        fn replace(&mut self, record: &[u8]) -> Result<(), StoreError> {
            self.writes += 1;
            if self.fail_before == Some(self.writes) {
                return Err(StoreError::Backend);
            }
            self.bytes = Some(record.to_vec());
            if self.fail_after == Some(self.writes) {
                return Err(StoreError::Backend);
            }
            Ok(())
        }
    }

    fn fixture(
        fail_after: Option<usize>,
    ) -> (
        SigningJournal<Ready, MemoryJournal>,
        SoftwareIdentity,
        ValidatorSet,
        Attestation,
    ) {
        let signer = SoftwareIdentity::from_bytes(&[1; 32]).unwrap();
        let validators = ValidatorSet::new(alloc::vec![Validator {
            key: signer.public_key_bytes(),
            stake: 1
        }])
        .unwrap_or_else(|_| panic!("valid set"));
        let context = AttestationSigningContext::new([4; 32], 1, validators.root());
        let storage = MemoryJournal {
            fail_after,
            ..Default::default()
        };
        let journal = SigningJournal::provision(storage, signer.verifying_key(), context)
            .unwrap_or_else(|_| panic!("fresh storage"));
        let link =
            CheckpointLink::new(Checkpoint::new(1, [2; 32]), Checkpoint::new(2, [3; 32])).unwrap();
        (
            journal,
            signer,
            validators,
            Attestation::new(link, 65, [6; 32]),
        )
    }

    #[test]
    fn contextual_failures_leave_the_journal_unwritten_and_reusable() {
        use crate::{chain::ChainConfig, store::MemoryStore};
        let genesis = Genesis::development();
        let chain = Chain::open(
            &genesis,
            Box::new(MemoryStore::new()),
            ChainConfig {
                snapshot_interval: 32,
                block_retention: None,
            },
        )
        .unwrap();
        let (mut journal, _, set, vote) = fixture(None);
        let hash = chain.genesis_hash();
        journal.context = AttestationSigningContext::new(hash, 1, set.root());
        let Err(TransitionError::Rejected(
            journal,
            Rejection::Deferred(Dependency::Block(missing)),
        )) = journal.validate_and_reserve(vote, &chain, &set, 65, 1, |_| unreachable!())
        else {
            panic!("missing head must defer")
        };
        assert_eq!(missing, vote.head_hash());
        let bad = Attestation::new(vote.link(), 65, hash);
        let Err(TransitionError::Rejected(
            journal,
            Rejection::Invalid(InvalidVote::WrongBoundary(_)),
        )) = journal.validate_and_reserve(bad, &chain, &set, 65, 1, |_| unreachable!())
        else {
            panic!("invalid target must fail")
        };
        let link = CheckpointLink::new(Checkpoint::new(1, hash), Checkpoint::new(2, hash)).unwrap();
        let valid = Attestation::new(link, 65, hash);
        let Err(TransitionError::Rejected(journal, Rejection::HistoryRead(StoreError::Backend))) =
            journal.validate_and_reserve(valid, &chain, &set, 65, 1, |_| Err(StoreError::Backend))
        else {
            panic!("proof lookup failed")
        };
        assert_eq!(journal.storage.writes, 0);
        assert!(matches!(
            journal.validate_and_reserve(valid, &chain, &set, 65, 1, |cp| Ok(cp == link.source())),
            Ok(Reservation::Pending(_))
        ));
    }

    #[test]
    fn failed_completion_keeps_reservation_and_failed_advance_keeps_signed_history() {
        let (mut journal, signer, set, vote) = fixture(None);
        let context = journal.context;
        let params = Genesis::development().params;
        journal.storage.fail_before = Some(2);
        let Ok(Reservation::Pending(pending)) = journal.reserve(vote, &params, &set) else {
            panic!("expected reservation")
        };
        let Err(TransitionError::Recover(storage, StoreError::Backend)) =
            pending.sign_and_commit(&signer, &set)
        else {
            panic!("expected failed completion")
        };
        let Ok(Recovered::Pending(pending)) =
            Recovered::open(storage, signer.verifying_key(), context, &set, &params)
        else {
            panic!("only the reservation should survive")
        };
        let Ok(mut ready) = pending.sign_and_commit(&signer, &set) else {
            panic!("retry failed")
        };
        let signed = *ready.latest().unwrap();
        assert_eq!(signed.attestation(), vote);
        ready.storage.fail_before = Some(4);
        let link = CheckpointLink::new(vote.link().target(), Checkpoint::new(3, [7; 32])).unwrap();
        let next = Attestation::new(link, 97, [8; 32]);
        let Err(TransitionError::Recover(storage, StoreError::Backend)) =
            ready.reserve(next, &params, &set)
        else {
            panic!("expected failed reservation")
        };
        let Ok(Recovered::Ready(ready)) =
            Recovered::open(storage, signer.verifying_key(), context, &set, &params)
        else {
            panic!("expected prior signed history")
        };
        assert_eq!(ready.latest(), Some(&signed));
        assert!(matches!(
            ready.reserve(next, &params, &set),
            Ok(Reservation::Pending(_))
        ));
    }

    #[test]
    fn signer_failure_leaves_only_the_original_reservation() {
        use borax_core::{crypto::Signature, errors::CryptoError};
        struct Offline(VerifyingKey);
        impl Identity for Offline {
            fn verifying_key(&self) -> VerifyingKey {
                self.0
            }
            fn sign(&self, _: &[u8]) -> Result<Signature, CryptoError> {
                Err(CryptoError::SigningFailed)
            }
        }
        let (journal, signer, set, vote) = fixture(None);
        let Ok(Reservation::Pending(pending)) =
            journal.reserve(vote, &Genesis::development().params, &set)
        else {
            panic!("expected reservation")
        };
        let Err(TransitionError::Rejected(
            pending,
            Rejection::Attestation(AttestationError::SigningFailed(CryptoError::SigningFailed)),
        )) = pending.sign_and_commit(&Offline(signer.verifying_key()), &set)
        else {
            panic!("expected signer failure")
        };
        assert_eq!(pending.storage.writes, 1);
        let Ok(ready) = pending.sign_and_commit(&signer, &set) else {
            panic!("retry failed")
        };
        assert_eq!(ready.latest().unwrap().attestation(), vote);
    }

    #[test]
    fn only_committed_votes_replay_and_rejections_preserve_history() {
        let (journal, signer, set, vote) = fixture(None);
        let params = Genesis::development().params;
        let Ok(Reservation::Pending(pending)) = journal.reserve(vote, &params, &set) else {
            panic!()
        };
        let other = SoftwareIdentity::from_bytes(&[2; 32]).unwrap();
        let Err(TransitionError::Rejected(pending, Rejection::WrongIdentity)) =
            pending.sign_and_commit(&other, &set)
        else {
            panic!()
        };
        let Ok(ready) = pending.sign_and_commit(&signer, &set) else {
            panic!()
        };
        let conflict = Attestation::new(vote.link(), vote.slot(), [9; 32]);
        let Err(TransitionError::Rejected(ready, Rejection::Guard(GuardError::DoubleVote))) =
            ready.reserve(conflict, &params, &set)
        else {
            panic!()
        };
        let Ok(Reservation::Replay(ready)) = ready.reserve(vote, &params, &set) else {
            panic!()
        };
        assert!(ready.latest().unwrap().verify(&set, [4; 32], 1).is_ok());
        assert_eq!(ready.storage.writes, 2);
    }

    #[test]
    fn lost_acknowledgement_recovers_only_the_durable_transition() {
        for write in [1, 2] {
            let (journal, signer, set, vote) = fixture(Some(write));
            let result = journal.reserve(vote, &Genesis::development().params, &set);
            let storage = match result {
                Err(TransitionError::Recover(storage, StoreError::Backend)) if write == 1 => {
                    storage
                }
                Ok(Reservation::Pending(pending)) if write == 2 => {
                    let Err(TransitionError::Recover(storage, StoreError::Backend)) =
                        pending.sign_and_commit(&signer, &set)
                    else {
                        panic!()
                    };
                    storage
                }
                _ => panic!("expected uncertain write"),
            };
            let record = SigningRecord::decode(storage.bytes.as_ref().unwrap()).unwrap();
            assert!(matches!(
                (write, record.decision),
                (1, Decision::Reserved(_)) | (2, Decision::Signed(_))
            ));
            let Err((storage, ProvisionError::ExistingHistory)) =
                SigningJournal::provision(storage, signer.verifying_key(), record.context)
            else {
                panic!("must not overwrite history")
            };
            let params = Genesis::development().params;
            let ready = match Recovered::open(
                storage,
                signer.verifying_key(),
                record.context,
                &set,
                &params,
            ) {
                Ok(Recovered::Pending(pending)) if write == 1 => pending
                    .sign_and_commit(&signer, &set)
                    .unwrap_or_else(|_| panic!("complete reserved vote")),
                Ok(Recovered::Ready(ready)) if write == 2 => ready,
                _ => panic!("wrong recovery state"),
            };
            assert_eq!(ready.latest().unwrap().attestation(), vote);
            assert_eq!(ready.storage.writes, 2);
            let conflict = Attestation::new(vote.link(), vote.slot(), [9; 32]);
            assert!(matches!(
                ready.reserve(conflict, &params, &set),
                Err(TransitionError::Rejected(
                    _,
                    Rejection::Guard(GuardError::DoubleVote)
                ))
            ));
        }
    }

    #[test]
    fn recovery_requires_history_and_trusted_identity_and_context() {
        let (journal, signer, set, vote) = fixture(None);
        let params = Genesis::development().params;
        let context = journal.context;
        let key = signer.verifying_key();
        assert!(matches!(
            Recovered::open(MemoryJournal::default(), key, context, &set, &params),
            Err((_, RecoveryError::MissingHistory))
        ));
        let Ok(Reservation::Pending(pending)) = journal.reserve(vote, &params, &set) else {
            panic!()
        };
        let other = SoftwareIdentity::from_bytes(&[2; 32]).unwrap();
        let Err((storage, RecoveryError::WrongIdentity)) = Recovered::open(
            pending.storage,
            other.verifying_key(),
            context,
            &set,
            &params,
        ) else {
            panic!()
        };
        let fork = AttestationSigningContext::new(context.genesis_hash(), 2, set.root());
        let Err((mut storage, RecoveryError::WrongContext)) =
            Recovered::open(storage, key, fork, &set, &params)
        else {
            panic!()
        };
        let wrong_signature =
            SignedAttestation::sign(vote, &signer, &set, context.genesis_hash(), 2)
                .unwrap_or_else(|_| panic!("valid signature on another fork"));
        storage.bytes = Some(
            SigningRecord {
                validator: key,
                context,
                decision: Decision::Signed(wrong_signature),
            }
            .encode()
            .unwrap(),
        );
        assert!(matches!(
            Recovered::open(storage, key, context, &set, &params),
            Err((
                _,
                RecoveryError::InvalidDecision(AttestationError::InvalidSignature(_))
            ))
        ));
    }

    #[test]
    fn reservation_survives_round_trip_but_not_corruption() {
        let signer = SoftwareIdentity::from_bytes(&[1; 32]).unwrap();
        let link =
            CheckpointLink::new(Checkpoint::new(1, [2; 32]), Checkpoint::new(2, [3; 32])).unwrap();
        let record = SigningRecord {
            validator: signer.verifying_key(),
            context: AttestationSigningContext::new([4; 32], 1, [5; 32]),
            decision: Decision::Reserved(Attestation::new(link, 65, [6; 32])),
        };
        let mut bytes = record.encode().unwrap();
        assert_eq!(SigningRecord::decode(&bytes), Ok(record));
        for end in 0..bytes.len() {
            assert_eq!(
                SigningRecord::decode(&bytes[..end]),
                Err(StoreError::Corrupt)
            );
        }
        bytes[40] ^= 1;
        assert_eq!(SigningRecord::decode(&bytes), Err(StoreError::Corrupt));
    }
}
