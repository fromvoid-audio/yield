//! Readiness admission from one retained, fully audited source manifest.
use super::{SourceRevision, SourceWriter, SourceWriterError};
use crate::sample_sources::db::SourceReferenceFence;
use crate::sample_sources::readiness::ReadinessTarget;
use crate::sample_sources::reconciliation::RootRelativePath;
use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

/// Elapsed SQLite work admitted for one atomic whole-source publication.
const FEATURE_MANIFEST_MAX_ELAPSED: Duration = Duration::from_secs(10);

fn checkpoint(cancel: &AtomicBool) -> Result<(), SourceWriterError> {
    if cancel.load(Ordering::Acquire) {
        Err(crate::sample_sources::readiness::ReadinessError::Cancelled.into())
    } else {
        Ok(())
    }
}

impl SourceWriter {
    /// Return the current audited feature target for one file, publishing the complete source
    /// generation only when the visible one does not already describe this exact revision.
    ///
    /// Requires a current complete audit. Files still waiting for their full BLAKE3 hash are left
    /// out of the matrix until the hash is committed, so they never block prepared neighbours.
    /// Embeddings, layout and formats without a feature decoder stay explicitly unsupported.
    pub fn prepare_feature_readiness_target(
        &mut self,
        expected: &SourceRevision,
        relative_path: &Path,
        now: i64,
        cancel: &AtomicBool,
    ) -> Result<ReadinessTarget, SourceWriterError> {
        checkpoint(cancel)?;
        let fence = self.feature_manifest_fence(expected, relative_path)?;
        if let Some(target) = self
            .database
            .readiness_store()?
            .current_feature_manifest_target(&fence, relative_path)?
        {
            return Ok(target);
        }
        self.prepare_streamed_feature_readiness_target(expected, relative_path, now, cancel)
    }

    /// Stream a complete source generation from 64-row/128-KiB owner-held pages.
    /// File count and elapsed SQLite work are bounded per atomic attempt;
    /// over-budget/cancelled/stale attempts retain the prior visible generation for retry.
    pub fn prepare_streamed_feature_readiness_target(
        &mut self,
        expected: &SourceRevision,
        relative_path: &Path,
        now: i64,
        cancel: &AtomicBool,
    ) -> Result<ReadinessTarget, SourceWriterError> {
        self.stream_feature_readiness_with_checkpoint(
            expected,
            relative_path,
            now,
            cancel,
            FEATURE_MANIFEST_MAX_ELAPSED,
            &mut |_| {},
        )
    }

    #[cfg(test)]
    pub(crate) fn stream_feature_readiness_with_checkpoint_for_test(
        &mut self,
        expected: &SourceRevision,
        relative_path: &Path,
        now: i64,
        cancel: &AtomicBool,
        max_elapsed: Duration,
        checkpoint_fn: &mut dyn FnMut(usize),
    ) -> Result<ReadinessTarget, SourceWriterError> {
        self.stream_feature_readiness_with_checkpoint(
            expected,
            relative_path,
            now,
            cancel,
            max_elapsed,
            checkpoint_fn,
        )
    }

    fn stream_feature_readiness_with_checkpoint(
        &mut self,
        expected: &SourceRevision,
        relative_path: &Path,
        now: i64,
        cancel: &AtomicBool,
        max_elapsed: Duration,
        checkpoint_fn: &mut dyn FnMut(usize),
    ) -> Result<ReadinessTarget, SourceWriterError> {
        checkpoint(cancel)?;
        let fence = self.feature_manifest_fence(expected, relative_path)?;
        Ok(self
            .database
            .readiness_store()?
            .publish_streamed_feature_manifest(
                &fence,
                relative_path,
                now,
                cancel,
                max_elapsed,
                checkpoint_fn,
            )?)
    }

    fn feature_manifest_fence(
        &self,
        expected: &SourceRevision,
        relative_path: &Path,
    ) -> Result<SourceReferenceFence, SourceWriterError> {
        self.validate_readiness_revision(expected)?;
        let fence = self
            .reference_read_fence()
            .map_err(|_| SourceWriterError::StaleFence)?;
        if fence.source_revision() != expected {
            return Err(SourceWriterError::StaleFence);
        }
        RootRelativePath::try_from_path(relative_path.to_path_buf())
            .map_err(|_| SourceWriterError::InvalidRequest("invalid feature target path"))?;
        if relative_path.to_str().is_none_or(|p| p.len() > 1024) {
            return Err(SourceWriterError::InvalidRequest(
                "feature target path limit",
            ));
        }
        Ok(fence)
    }
}
