//! One bounded source-owned feature job backend. Scheduling/UI remain separate consumers.
use std::sync::atomic::{AtomicBool, Ordering};
use yield_library::sample_sources::readiness::{
    FeatureArtifactClaim, FeatureArtifactPayload, FeatureArtifactPublication,
    ReadinessFailureClassification, ReadinessRetryPolicy, ReadinessTarget, SourceAudioStreamError,
    SourceFeatureInput, SourceFeatureInputError,
};
use yield_library::sample_sources::{SourceWriter, SourceWriterError};

/// Private retained source input and exact work claim; safe to move to a compute thread.
pub struct PreparedFeatureJob {
    claim: FeatureArtifactClaim,
    input: SourceFeatureInput,
}
/// Completed bounded CPU result, retaining source/input custody until owner publication.
pub struct ComputedFeatureJob {
    claim: FeatureArtifactClaim,
    input: SourceFeatureInput,
    result: Result<FeatureArtifactPayload, FeatureJobFailure>,
}

/// Bounded, typed reason why this job did not produce an artifact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeatureJobFailure {
    /// Source input changed, was unavailable or exceeded its admission bound.
    Input(SourceFeatureInputError),
    /// WAV decoding or feature extraction failed for the admitted content.
    Computation,
    /// Cancellation stopped computation before publication.
    Cancelled,
}
/// Observable job completion, with no optimistic ready state.
#[derive(Debug)]
pub enum FeatureJobOutcome {
    /// Exact payload/readiness result from the retained source transaction.
    Published(FeatureArtifactPublication),
    /// Failure was retained through the source readiness owner.
    Failed(FeatureJobFailure),
    /// Current claim was returned to pending with cancellation evidence.
    Cancelled,
    /// The lease/target changed; no completion, failure or cancellation was recorded.
    RejectedStale,
}

/// Claim and prepare exactly one current feature target. No data reads or CPU work occur here.
/// An input admission failure records a bounded retry reason through the same source owner.
pub fn prepare_feature_job(
    writer: &mut SourceWriter,
    target: &ReadinessTarget,
    now: i64,
    lease_seconds: i64,
) -> Result<Option<PreparedFeatureJob>, SourceWriterError> {
    let revision = writer.current_revision()?;
    let Some(claim) = writer.claim_feature_artifact(&revision, target, now, lease_seconds)? else {
        return Ok(None);
    };
    match writer.prepare_feature_input(&revision, &claim) {
        Ok(input) => Ok(Some(PreparedFeatureJob { claim, input })),
        Err(error) => {
            writer.fail_readiness_work(
                &revision,
                claim.readiness_claim(),
                failure_classification(match &error {
                    SourceWriterError::FeatureInput(failure) => {
                        Some(FeatureJobFailure::Input(*failure))
                    }
                    _ => None,
                }),
                match &error {
                    SourceWriterError::FeatureInput(failure) => {
                        diagnostic(FeatureJobFailure::Input(*failure)).0
                    }
                    _ => "feature_input_admission",
                },
                "Feature input unavailable",
                now,
                retry_policy(),
            )?;
            Err(error)
        }
    }
}
impl PreparedFeatureJob {
    /// Read and compute outside the source worker/transaction. No database connection is borrowed.
    pub fn compute(self, cancel: &AtomicBool) -> ComputedFeatureJob {
        let result = if cancel.load(Ordering::Acquire) {
            Err(FeatureJobFailure::Cancelled)
        } else {
            // The decoder stops after its analysis window; the verified reader still consumes and
            // hashes the rest, so features never describe bytes other than the audited ones.
            self.input
                .with_verified_audio_reader(cancel, |reader| {
                    yield_analysis::compute_feature_vector_v1_for_wav(reader, cancel)
                })
                .map_err(|failure| match failure {
                    SourceAudioStreamError::Input(SourceFeatureInputError::Cancelled) => {
                        FeatureJobFailure::Cancelled
                    }
                    SourceAudioStreamError::Input(failure) => FeatureJobFailure::Input(failure),
                    SourceAudioStreamError::Processing(_) => FeatureJobFailure::Computation,
                })
                .and_then(|vector| {
                    FeatureArtifactPayload::from_v1_vector(&vector)
                        .map_err(|_| FeatureJobFailure::Computation)
                })
        };
        ComputedFeatureJob {
            claim: self.claim,
            input: self.input,
            result,
        }
    }
}
impl ComputedFeatureJob {
    /// Revalidate the held input/current owner, then atomically publish or retain failure evidence.
    pub fn finish(
        self,
        writer: &mut SourceWriter,
        now: i64,
        cancel: &AtomicBool,
    ) -> Result<FeatureJobOutcome, SourceWriterError> {
        let revision = writer.current_revision()?;
        writer.validate_feature_artifact_claim(&revision, &self.claim)?;
        if cancel.load(Ordering::Acquire) || self.result == Err(FeatureJobFailure::Cancelled) {
            let outcome = writer.cancel_readiness_work(
                &revision,
                self.claim.readiness_claim(),
                "Feature job cancelled",
                now,
            )?;
            return Ok(if outcome == yield_library::sample_sources::readiness::ReadinessWorkMutationOutcome::Recorded {
                FeatureJobOutcome::Cancelled
            } else { FeatureJobOutcome::RejectedStale });
        }
        let result = self
            .input
            .validate()
            .map_err(FeatureJobFailure::Input)
            .and(self.result);
        match result {
            Ok(payload) => {
                let outcome = writer.publish_feature_artifact(
                    &revision,
                    &self.claim,
                    &payload,
                    now,
                    cancel,
                )?;
                Ok(if outcome == FeatureArtifactPublication::RejectedStale {
                    FeatureJobOutcome::RejectedStale
                } else {
                    FeatureJobOutcome::Published(outcome)
                })
            }
            Err(failure) => {
                let outcome = writer.fail_readiness_work(
                    &revision,
                    self.claim.readiness_claim(),
                    failure_classification(Some(failure)),
                    diagnostic(failure).0,
                    diagnostic(failure).1,
                    now,
                    retry_policy(),
                )?;
                Ok(if outcome == yield_library::sample_sources::readiness::ReadinessFailureOutcome::RejectedStale {
                    FeatureJobOutcome::RejectedStale
                } else { FeatureJobOutcome::Failed(failure) })
            }
        }
    }
}

/// The same bytes always decode the same way, so only input problems are worth retrying.
fn failure_classification(failure: Option<FeatureJobFailure>) -> ReadinessFailureClassification {
    match failure {
        Some(
            FeatureJobFailure::Computation
            | FeatureJobFailure::Input(SourceFeatureInputError::ByteLimit),
        ) => ReadinessFailureClassification::Permanent,
        _ => ReadinessFailureClassification::Retryable,
    }
}

/// Back off from seconds to an hour, so a drive that disappears for an evening does not
/// exhaust every file's attempts.
fn retry_policy() -> ReadinessRetryPolicy {
    ReadinessRetryPolicy::new(2, 3600, 16).expect("bounded retry policy")
}

fn diagnostic(failure: FeatureJobFailure) -> (&'static str, &'static str) {
    match failure {
        FeatureJobFailure::Input(SourceFeatureInputError::ContentChanged) => {
            ("feature_content_changed", "Source content changed")
        }
        FeatureJobFailure::Input(SourceFeatureInputError::ContentPending) => (
            "feature_content_pending",
            "Source content digest is pending",
        ),
        FeatureJobFailure::Input(SourceFeatureInputError::UnsupportedPlatform) => (
            "feature_platform_unavailable",
            "Source input unavailable on this platform",
        ),
        FeatureJobFailure::Input(SourceFeatureInputError::ByteLimit) => {
            ("feature_input_limit", "Source input exceeds feature limit")
        }
        FeatureJobFailure::Input(SourceFeatureInputError::Busy) => {
            ("feature_input_busy", "Feature input busy")
        }
        FeatureJobFailure::Input(SourceFeatureInputError::Changed) => {
            ("feature_input_changed", "Source input changed")
        }
        FeatureJobFailure::Input(SourceFeatureInputError::Cancelled)
        | FeatureJobFailure::Cancelled => ("feature_cancelled", "Feature job cancelled"),
        FeatureJobFailure::Computation => {
            ("feature_computation_failed", "Feature computation failed")
        }
    }
}
