//! Read-only plan of which audited files still need similarity features, and the finished ones.
use std::ops::ControlFlow;
use std::path::PathBuf;

use rusqlite::params;

use super::{SourceRevision, SourceWriter, SourceWriterError, map_sql_error};
use crate::sample_sources::readiness::{
    ReadinessStage, TRANSIENT_STREAM_MAX_BYTES, has_feature_decoder,
};

/// Durable similarity-feature state of one present audio file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeaturePreparationState {
    /// The scanner deferred this file's full content hash.
    NeedsHash,
    /// Features are missing, damaged or belong to earlier content.
    NeedsFeatures,
    /// An earlier attempt failed and may be retried at this Unix time.
    RetryAt(i64),
    /// Verified features exist for the current content.
    Ready,
    /// These exact bytes cannot be prepared.
    Failed,
    /// No feature decoder covers this format or size.
    Unsupported,
}

/// One present audio file and its durable preparation state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeaturePreparationEntry {
    /// Source-relative path.
    pub relative_path: PathBuf,
    /// Current durable state.
    pub state: FeaturePreparationState,
}

impl SourceWriter {
    /// Classify every present audio file of the current audited revision, in path order.
    ///
    /// Stored vectors are checked against their digests, so a damaged one is planned again.
    /// This reads the database only; it neither opens audio nor claims work.
    pub fn feature_preparation_plan(
        &self,
        expected: &SourceRevision,
    ) -> Result<Vec<FeaturePreparationEntry>, SourceWriterError> {
        self.validate_readiness_revision(expected)?;
        let filter = crate::sample_sources::supported_audio_where_clause();
        let mut statement = self
            .database
            .connection
            .prepare(&format!(
                "SELECT w.path, w.file_size, w.content_hash IS NOT NULL, f.payload, f.digest,
                        j.status, j.failure_kind, j.retry_at
                 FROM (SELECT * FROM wav_files WHERE missing=0 AND {filter}) AS w
                 LEFT JOIN source_readiness_artifacts AS a ON a.source_id=?1
                    AND a.scope_kind='file' AND a.scope_id=w.file_identity
                    AND a.stage='analysis_features' AND a.artifact_version='features-v1'
                    AND a.content_generation=w.content_hash
                 LEFT JOIN source_feature_artifacts AS f ON f.artifact_ref=a.artifact_ref
                 LEFT JOIN analysis_jobs AS j ON j.sample_id=w.file_identity AND j.job_type=?2
                    AND j.source_id=?1 AND j.artifact_version='features-v1'
                    AND j.content_generation=w.content_hash
                 ORDER BY w.path"
            ))
            .map_err(map_sql_error)?;
        let rows = statement
            .query_map(
                params![
                    expected.source_id().as_str(),
                    ReadinessStage::AnalysisFeatures.job_type()
                ],
                |row| {
                    let path: String = row.get(0)?;
                    let size: i64 = row.get(1)?;
                    let hashed: bool = row.get(2)?;
                    let payload: Option<Vec<u8>> = row.get(3)?;
                    let digest: Option<Vec<u8>> = row.get(4)?;
                    let status: Option<String> = row.get(5)?;
                    let failure: Option<String> = row.get(6)?;
                    let retry_at: Option<i64> = row.get(7)?;
                    let state = if !has_feature_decoder(path.as_ref())
                        || !u64::try_from(size).is_ok_and(|size| size <= TRANSIENT_STREAM_MAX_BYTES)
                    {
                        FeaturePreparationState::Unsupported
                    } else if !hashed {
                        FeaturePreparationState::NeedsHash
                    } else if payload.zip(digest).is_some_and(|(payload, digest)| {
                        blake3::hash(&payload).as_bytes().as_slice() == digest
                    }) {
                        FeaturePreparationState::Ready
                    } else if status.as_deref() == Some("failed") {
                        match (failure.as_deref(), retry_at) {
                            (Some("permanent" | "unsupported"), _) => {
                                FeaturePreparationState::Failed
                            }
                            (_, Some(at)) => FeaturePreparationState::RetryAt(at),
                            _ => FeaturePreparationState::NeedsFeatures,
                        }
                    } else {
                        FeaturePreparationState::NeedsFeatures
                    };
                    Ok(FeaturePreparationEntry {
                        relative_path: path.into(),
                        state,
                    })
                },
            )
            .map_err(map_sql_error)?;
        Ok(rows.collect::<Result<_, _>>().map_err(map_sql_error)?)
    }

    /// Visit the verified feature vector bytes of present audio files, in path order.
    ///
    /// Files without a vector for their current content are skipped, as are damaged vectors.
    /// `only` limits the read to one path. This reads the database only, holds one vector at a
    /// time and ends early when `visit` breaks.
    pub fn visit_feature_vectors(
        &self,
        expected: &SourceRevision,
        only: Option<&str>,
        mut visit: impl FnMut(&str, &[u8]) -> ControlFlow<()>,
    ) -> Result<(), SourceWriterError> {
        self.validate_readiness_revision(expected)?;
        let filter = crate::sample_sources::supported_audio_where_clause();
        let mut statement = self
            .database
            .connection
            .prepare(&format!(
                "SELECT w.path, f.payload, f.digest
                 FROM (SELECT * FROM wav_files WHERE missing=0 AND {filter}
                    AND (?2 IS NULL OR path=?2)) AS w
                 JOIN source_readiness_artifacts AS a ON a.source_id=?1
                    AND a.scope_kind='file' AND a.scope_id=w.file_identity
                    AND a.stage='analysis_features' AND a.artifact_version='features-v1'
                    AND a.content_generation=w.content_hash
                 JOIN source_feature_artifacts AS f ON f.artifact_ref=a.artifact_ref
                 ORDER BY w.path"
            ))
            .map_err(map_sql_error)?;
        let mut rows = statement
            .query(params![expected.source_id().as_str(), only])
            .map_err(map_sql_error)?;
        while let Some(row) = rows.next().map_err(map_sql_error)? {
            let path = row.get_ref(0).map_err(map_sql_error)?.as_str();
            let payload = row.get_ref(1).map_err(map_sql_error)?.as_blob();
            let digest = row.get_ref(2).map_err(map_sql_error)?.as_blob();
            let (Ok(path), Ok(payload), Ok(digest)) = (path, payload, digest) else {
                continue;
            };
            if blake3::hash(payload).as_bytes().as_slice() == digest
                && visit(path, payload).is_break()
            {
                break;
            }
        }
        Ok(())
    }
}
