use crate::models::attestation::Attestation;

pub struct AttestationGuard {
    previous: Attestation,
}

pub enum AttestationDecision {
    Allow,
    Replay,
}

pub enum AttestationError {
    DoubleVote,
    TargetRegression,
    SourceRegression,
}

impl AttestationGuard {
    pub fn try_record(
        &mut self,
        attestation: &Attestation,
    ) -> Result<AttestationDecision, AttestationError> {
        if *attestation == self.previous {
            return Ok(AttestationDecision::Replay);
        }

        if self.previous.is_double_vote(attestation) {
            return Err(AttestationError::DoubleVote);
        }
        if attestation.link().target().epoch() < self.previous.link().target().epoch() {
            return Err(AttestationError::TargetRegression);
        }

        if attestation.link().source().epoch() < self.previous.link().source().epoch() {
            return Err(AttestationError::SourceRegression);
        }

        self.previous = *attestation;

        Ok(AttestationDecision::Allow)
    }

    pub fn previous(&self) -> Attestation {
        self.previous
    }

    pub fn record(attestation: Attestation) -> Self {
        Self {
            previous: attestation,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::checkpoint::{Checkpoint, CheckpointLink};

    fn vote(source: u64, target: u64) -> Attestation {
        let link = CheckpointLink::new(
            Checkpoint::new(source, [1; 32]),
            Checkpoint::new(target, [2; 32]),
        )
        .unwrap();
        Attestation::new(link, target * 32, [3; 32])
    }

    #[test]
    fn advances_across_skipped_epochs_and_replays_latest() {
        let mut guard = AttestationGuard::record(vote(4, 8));
        for next in [vote(4, 9), vote(6, 12)] {
            assert!(matches!(
                guard.try_record(&next),
                Ok(AttestationDecision::Allow)
            ));
            assert!(matches!(
                guard.try_record(&next),
                Ok(AttestationDecision::Replay)
            ));
            assert_eq!(guard.previous(), next);
        }
    }

    #[test]
    fn rejections_preserve_latest_decision() {
        let latest = vote(4, 8);
        let mut guard = AttestationGuard::record(latest);
        let conflicting = Attestation::new(latest.link(), latest.slot(), [9; 32]);
        assert!(matches!(
            guard.try_record(&conflicting),
            Err(AttestationError::DoubleVote)
        ));
        assert_eq!(guard.previous(), latest);
        assert!(matches!(
            guard.try_record(&vote(5, 7)),
            Err(AttestationError::TargetRegression)
        ));
        assert_eq!(guard.previous(), latest);
        assert!(matches!(
            guard.try_record(&vote(3, 9)),
            Err(AttestationError::SourceRegression)
        ));
        assert_eq!(guard.previous(), latest);
    }
}
