//! Whole-source similarity scores, computed on the existing catalog owner.
use super::*;
use std::ops::ControlFlow;
use yield_analysis::aspects::{ASPECT_COUNT, AspectDescriptorSet, SimilarityAspect};
use yield_library::operation_journal::StoredRelativePath;

/// Raw cosines in `SimilarityAspect::ORDER`. An aspect is `None` when either sample has no such
/// descriptor; every aspect is `None` for a sample that is not prepared.
pub type AspectScores = [Option<f32>; ASPECT_COUNT];

/// How many vectors are scored between checks that the result is still wanted.
const CHECK_INTERVAL: usize = 256;

/// Immutable admitted request to compare one anchor with its whole source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceSimilarityRequest {
    source_id: SourceId,
    lifecycle: u64,
    revision: u64,
    generation: u64,
    anchor: String,
    entry_count: usize,
}

impl SourceSimilarityRequest {
    /// Validate the anchor and result size before admitting a worker command.
    ///
    /// `entry_count` is the caller's manifest length. Scores are positional, so the worker
    /// rejects the request if its own manifest differs.
    pub fn new(
        source_id: SourceId,
        lifecycle: u64,
        revision: u64,
        generation: u64,
        anchor: String,
        entry_count: usize,
    ) -> Result<Self, SimilarityDispatchFailure> {
        let request = Self {
            source_id,
            lifecycle,
            revision,
            generation,
            anchor,
            entry_count,
        };
        if request.source_id.as_str().is_empty()
            || request.source_id.as_str().len() > 256
            || lifecycle == 0
            || generation == 0
            || request.anchor.len() > 4096
            || StoredRelativePath::new(request.anchor.clone()).is_err()
            || request.result_bytes() > MAX_TAG_FILTER_PAYLOAD_BYTES
        {
            return Err(SimilarityDispatchFailure::InvalidInput);
        }
        Ok(request)
    }

    /// Source selected by the consumer.
    pub fn source_id(&self) -> &SourceId {
        &self.source_id
    }

    /// Registered lifecycle captured by the consumer.
    pub fn lifecycle_generation(&self) -> u64 {
        self.lifecycle
    }

    /// Manifest revision captured by the consumer.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Nonzero consumer query generation.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Source-relative path every other sample is compared with.
    pub fn anchor(&self) -> &str {
        &self.anchor
    }

    /// Manifest length the positional scores must match.
    pub fn entry_count(&self) -> usize {
        self.entry_count
    }

    pub(super) fn input_bytes(&self) -> usize {
        self.source_id.as_str().len() + self.anchor.capacity() + std::mem::size_of::<Self>()
    }

    pub(super) fn result_bytes(&self) -> usize {
        self.entry_count
            .saturating_mul(std::mem::size_of::<AspectScores>())
    }
}

/// Cancellation retained through computation and queued delivery.
#[derive(Clone, Debug, Default)]
pub struct SimilarityCancellation(Arc<AtomicBool>);

impl SimilarityCancellation {
    /// Create one uncancelled query token.
    pub fn new() -> Self {
        Self::default()
    }

    /// Reject computation and any queued projection for this token.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    /// Cheap in-memory check; no SQL or filesystem activity.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// Bounded, non-sensitive failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SimilarityDispatchFailure {
    /// Malformed or over-budget input.
    InvalidInput,
    /// Registered owner, source revision or manifest changed.
    StaleSource,
    /// The anchor has no verified features for its current content.
    AnchorUnavailable,
    /// Stored features could not be read.
    OwnerUnavailable,
    /// The result is no longer wanted.
    Cancelled,
}

fn descriptors(payload: &[u8]) -> Option<AspectDescriptorSet> {
    let (values, rest) = payload.as_chunks::<4>();
    if !rest.is_empty() {
        return None;
    }
    let vector: Vec<f32> = values.iter().copied().map(f32::from_le_bytes).collect();
    AspectDescriptorSet::from_feature_vector_v1(&vector).ok()
}

fn execute(
    source: &RegisteredSource,
    request: &SourceSimilarityRequest,
    is_wanted: impl Fn() -> bool,
) -> Result<Vec<AspectScores>, SimilarityDispatchFailure> {
    let writer = &source.database.writer;
    let revision = writer
        .current_revision()
        .map_err(|_| SimilarityDispatchFailure::StaleSource)?;
    let manifest = source
        .snapshot
        .as_ref()
        .filter(|snapshot| {
            revision.lifecycle_generation() == request.lifecycle
                && revision.revision() == request.revision
                && snapshot.committed_revision == request.revision
                && snapshot.manifest.len() == request.entry_count
        })
        .map(|snapshot| &snapshot.manifest)
        .ok_or(SimilarityDispatchFailure::StaleSource)?;

    let mut anchor = None;
    writer
        .visit_feature_vectors(&revision, Some(&request.anchor), |_, payload| {
            anchor = descriptors(payload);
            ControlFlow::Break(())
        })
        .map_err(|_| SimilarityDispatchFailure::OwnerUnavailable)?;
    let anchor = anchor.ok_or(SimilarityDispatchFailure::AnchorUnavailable)?;

    let positions: HashMap<&Path, usize> = manifest
        .iter()
        .enumerate()
        .map(|(index, entry)| (entry.relative_path.as_path(), index))
        .collect();
    let mut scores = vec![[None; ASPECT_COUNT]; manifest.len()];
    let mut visited = 0usize;
    let mut cancelled = false;
    writer
        .visit_feature_vectors(&revision, None, |path, payload| {
            if visited.is_multiple_of(CHECK_INTERVAL) && !is_wanted() {
                cancelled = true;
                return ControlFlow::Break(());
            }
            visited += 1;
            if let Some(&index) = positions.get(Path::new(path))
                && let Some(sample) = descriptors(payload)
            {
                scores[index] = SimilarityAspect::ORDER.map(|aspect| {
                    sample
                        .cosine_with(&anchor, aspect)
                        .filter(|score| score.is_finite())
                });
            }
            ControlFlow::Continue(())
        })
        .map_err(|_| SimilarityDispatchFailure::OwnerUnavailable)?;
    if cancelled {
        return Err(SimilarityDispatchFailure::Cancelled);
    }
    Ok(scores)
}

/// Answer one request without taking the source's attempt slot: this read neither cancels other
/// work on the source nor is dropped when other work starts.
pub(super) fn dispatch(
    request: SourceSimilarityRequest,
    cancellation: SimilarityCancellation,
    reservation: &mut EventReservation<'_>,
    admission: &Arc<Mutex<AdmissionState>>,
    sources: &HashMap<SourceId, RegisteredSource>,
) {
    let is_current =
        || publication_is_current(admission, &request.source_id, request.lifecycle, None);
    let is_wanted = || !cancellation.is_cancelled() && is_current();
    let source = sources.get(&request.source_id).filter(|_| is_current());
    let result = match source {
        _ if cancellation.is_cancelled() => return,
        Some(source) => execute(source, &request, is_wanted),
        None => Err(SimilarityDispatchFailure::StaleSource),
    };
    if cancellation.is_cancelled() {
        return;
    }
    let source_id = request.source_id.clone();
    let lifecycle = request.lifecycle;
    let succeeded = result.is_ok();
    let event = CatalogEvent::SimilarityCompleted {
        request,
        cancellation,
        result,
    };
    match source {
        Some(source) if succeeded => {
            publish_source_if_current(
                admission,
                reservation,
                &source_id,
                lifecycle,
                None,
                source,
                event,
            );
        }
        // A failure is a diagnostic for its exact caller, not a source projection, so it is
        // reported even when the source can no longer publish.
        _ => reservation.publish(event),
    }
}
