//! Automatic background preparation of every registered Source.
//!
//! The Catalog worker owns all database access: it plans, claims and publishes here between
//! commands. File reads, hashing and feature extraction run on short-lived compute threads that
//! hold only their verified input. Durable readiness rows are the queue, so a restart resumes
//! from the database and an unchanged library plans no work.

use std::hash::{Hash, Hasher};
use std::thread::JoinHandle;

use super::*;
use yield_library::sample_sources::readiness::{
    FeatureArtifactRebuildAdmission, PreparedSourceContentDigest, ReadinessClassification,
    ReadinessDeficit, ReadinessTarget, SourceFeatureInputError,
};
use yield_library::sample_sources::{FeaturePreparationState, SourceRevision};

/// Concurrent feature jobs. Playback and explicit analysis share the same four input permits.
const PARALLEL_JOBS: usize = 2;
const EVENT_INTERVAL: Duration = Duration::from_millis(250);
/// Leave most event capacity to explicit requests; a delayed update merges into the next one.
const EVENT_BUDGET_LIMIT: usize = EVENT_CAPACITY / 4;
const RETRY_DELAY: Duration = Duration::from_secs(30);
const MAX_PAUSE: Duration = Duration::from_secs(60);
const LEASE_SECONDS: i64 = 300;

/// Whether one sample has everything Yield derives from its audio.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SamplePreparation {
    /// Found, with hashing or similarity analysis still outstanding.
    Pending,
    /// Hash and similarity features match the current content.
    Ready,
    /// This content could not be analyzed.
    Failed,
    /// Yield has no similarity analysis for this format or size.
    Unsupported,
}

/// Preparation changes for one Source since the previous update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SamplePreparationUpdate {
    /// Stable owning Source.
    pub source_id: SourceId,
    /// Registration lifecycle the paths belong to.
    pub lifecycle_generation: u64,
    /// Whether `changes` lists every sample, replacing all earlier state.
    pub replaces_all: bool,
    /// Source-relative samples whose state changed.
    pub changes: Vec<(PathBuf, SamplePreparation)>,
    /// Samples currently ready.
    pub ready: usize,
    /// Present audio samples in the Source.
    pub total: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Hash,
    Analyze,
}

enum Computed {
    Hash(Result<PreparedSourceContentDigest, SourceFeatureInputError>),
    Analyze(ComputedFeatureJob),
}

struct Job {
    source_id: SourceId,
    lifecycle_generation: u64,
    path: PathBuf,
    step: Step,
    /// Revision that admitted a hash; its commit must still be based on it.
    revision: u64,
    cancellation: FeatureAnalysisCancellation,
    compute: JoinHandle<Computed>,
}

/// What the owner learned about one sample.
enum Outcome {
    Settled(SamplePreparation),
    /// Continue with the next step for this sample.
    Continue(Step),
    /// The input was unavailable. Retry later and slow down in case the volume went away.
    Unavailable(Step),
    /// Another owner holds this work for now.
    Busy(Step),
    /// The Source moved on; plan again from its committed state.
    Replan,
}

struct Plan {
    lifecycle_generation: u64,
    /// Committed revision last compared with `fingerprint`.
    revision: u64,
    /// Files and contents this plan covers; `None` once they are known to have changed.
    fingerprint: Option<u64>,
    hashes: VecDeque<PathBuf>,
    analyses: VecDeque<PathBuf>,
    retries: Vec<(Instant, PathBuf, Step)>,
    states: HashMap<PathBuf, SamplePreparation>,
    ready: usize,
    changed: Vec<PathBuf>,
    replaces_all: bool,
    next_event: Instant,
    resume_at: Instant,
    failures_in_a_row: u32,
}

impl Plan {
    fn load(
        source: &RegisteredSource,
        committed: u64,
        fingerprint: u64,
    ) -> Result<Self, SourceWriterError> {
        let revision = source.database.writer.current_revision()?;
        let entries = source.database.writer.feature_preparation_plan(&revision)?;
        let now = Instant::now();
        let mut plan = Self {
            lifecycle_generation: source.lifecycle_generation,
            revision: committed,
            fingerprint: Some(fingerprint),
            hashes: VecDeque::new(),
            analyses: VecDeque::new(),
            retries: Vec::new(),
            states: HashMap::with_capacity(entries.len()),
            ready: 0,
            changed: Vec::new(),
            replaces_all: true,
            next_event: now,
            resume_at: now,
            failures_in_a_row: 0,
        };
        for entry in entries {
            let path = entry.relative_path;
            let state = match entry.state {
                FeaturePreparationState::Ready => SamplePreparation::Ready,
                FeaturePreparationState::Failed => SamplePreparation::Failed,
                FeaturePreparationState::Unsupported => SamplePreparation::Unsupported,
                FeaturePreparationState::NeedsHash => {
                    plan.hashes.push_back(path.clone());
                    SamplePreparation::Pending
                }
                FeaturePreparationState::NeedsFeatures => {
                    plan.analyses.push_back(path.clone());
                    SamplePreparation::Pending
                }
                FeaturePreparationState::RetryAt(at) => {
                    let delay = u64::try_from(at.saturating_sub(unix_now())).unwrap_or(0);
                    plan.retries.push((
                        now + Duration::from_secs(delay),
                        path.clone(),
                        Step::Analyze,
                    ));
                    SamplePreparation::Pending
                }
            };
            plan.ready += usize::from(state == SamplePreparation::Ready);
            plan.states.insert(path, state);
        }
        Ok(plan)
    }

    fn queue(&mut self, step: Step) -> &mut VecDeque<PathBuf> {
        match step {
            Step::Hash => &mut self.hashes,
            Step::Analyze => &mut self.analyses,
        }
    }

    /// Hashes go first: each one advances the Source revision, and analysis then publishes one
    /// readiness generation for all of them.
    fn next(&mut self, now: Instant) -> Option<(PathBuf, Step)> {
        if now < self.resume_at {
            return None;
        }
        let mut index = 0;
        while index < self.retries.len() {
            if self.retries[index].0 <= now {
                let (_, path, step) = self.retries.swap_remove(index);
                self.queue(step).push_back(path);
            } else {
                index += 1;
            }
        }
        self.hashes
            .pop_front()
            .map(|path| (path, Step::Hash))
            .or_else(|| self.analyses.pop_front().map(|path| (path, Step::Analyze)))
    }

    fn apply(&mut self, path: PathBuf, outcome: Outcome) {
        let now = Instant::now();
        match outcome {
            Outcome::Settled(state) => {
                self.failures_in_a_row = 0;
                if let Some(current) = self.states.get_mut(&path)
                    && *current != state
                {
                    self.ready -= usize::from(*current == SamplePreparation::Ready);
                    self.ready += usize::from(state == SamplePreparation::Ready);
                    *current = state;
                    self.changed.push(path);
                }
            }
            Outcome::Continue(step) => {
                self.failures_in_a_row = 0;
                self.queue(step).push_back(path);
            }
            Outcome::Unavailable(step) => {
                self.retries.push((now + RETRY_DELAY, path, step));
                self.resume_at =
                    now + Duration::from_secs(1 << self.failures_in_a_row.min(6)).min(MAX_PAUSE);
                self.failures_in_a_row = self.failures_in_a_row.saturating_add(1);
            }
            Outcome::Busy(step) => self.retries.push((now + RETRY_DELAY, path, step)),
            Outcome::Replan => {
                self.fingerprint = None;
                self.resume_at = now + Duration::from_secs(1);
            }
        }
    }
}

/// Identifies the files and contents a plan was made for. Ratings, tags and other curation
/// advance the Source revision without changing it.
fn fingerprint(manifest: &[SourceManifestEntry]) -> u64 {
    let mut hasher = std::hash::DefaultHasher::new();
    for entry in manifest {
        entry.relative_path.hash(&mut hasher);
        entry.file_identity.hash(&mut hasher);
        entry.content_hash.hash(&mut hasher);
        entry.file_size.hash(&mut hasher);
    }
    hasher.finish()
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

/// Background preparation owned by the one Catalog worker thread.
#[derive(Default)]
pub(super) struct Worker {
    jobs: Vec<Job>,
    plans: HashMap<SourceId, Plan>,
    /// Earliest next planning attempt for a Source whose last one failed.
    plan_after: HashMap<SourceId, Instant>,
}

impl Worker {
    /// Collect finished work, report progress and start more. Never waits for a compute thread.
    pub(super) fn poll(
        &mut self,
        events: &EventHub,
        admission: &Arc<Mutex<AdmissionState>>,
        sources: &mut HashMap<SourceId, RegisteredSource>,
    ) {
        let (enabled, first, commands_waiting) = admission_state(admission, |state| {
            (
                state.prepare_samples && !state.shutdown && !state.closed,
                state.prepare_samples_first.clone(),
                state.queued_commands > 0,
            )
        });
        if !enabled {
            for job in self.jobs.drain(..) {
                job.cancellation.cancel();
            }
            return;
        }
        self.retire_stale(sources);
        while let Some(index) = self.jobs.iter().position(|job| job.compute.is_finished()) {
            let job = self.jobs.swap_remove(index);
            self.finish(job, events, admission, sources);
        }
        for (source_id, source) in sources.iter_mut() {
            self.refresh_plan(source_id, source);
            if let Some(plan) = self.plans.get_mut(source_id) {
                report(plan, source_id, source, events, admission);
            }
        }
        // Explicit requests always run before more background work is admitted.
        if !commands_waiting {
            if let Some((source_id, source)) = first
                .as_ref()
                .and_then(|id| Some((id, sources.get_mut(id)?)))
            {
                self.start(source_id, source);
            }
            for (source_id, source) in sources.iter_mut() {
                self.start(source_id, source);
            }
        }
    }

    fn retire_stale(&mut self, sources: &HashMap<SourceId, RegisteredSource>) {
        let current = |source_id: &SourceId, lifecycle_generation: u64| {
            sources
                .get(source_id)
                .is_some_and(|source| source.lifecycle_generation == lifecycle_generation)
        };
        self.plans
            .retain(|source_id, plan| current(source_id, plan.lifecycle_generation));
        self.plan_after
            .retain(|source_id, _| sources.contains_key(source_id));
        self.jobs.retain(|job| {
            let keep = current(&job.source_id, job.lifecycle_generation);
            if !keep {
                job.cancellation.cancel();
            }
            keep
        });
    }

    fn refresh_plan(&mut self, source_id: &SourceId, source: &RegisteredSource) {
        let Some(snapshot) = source.snapshot.as_ref() else {
            return;
        };
        if self.jobs.iter().any(|job| &job.source_id == source_id) {
            return;
        }
        let now = Instant::now();
        if self
            .plan_after
            .get(source_id)
            .is_some_and(|after| now < *after)
        {
            return;
        }
        let committed = snapshot.committed_revision;
        if let Some(plan) = self.plans.get(source_id)
            && match plan.fingerprint {
                Some(_) => plan.revision == committed,
                None => now < plan.resume_at,
            }
        {
            return;
        }
        let fingerprint = fingerprint(&snapshot.manifest);
        if let Some(plan) = self.plans.get_mut(source_id)
            && plan.fingerprint == Some(fingerprint)
        {
            plan.revision = committed;
            return;
        }
        match Plan::load(source, committed, fingerprint) {
            Ok(plan) => {
                self.plan_after.remove(source_id);
                self.plans.insert(source_id.clone(), plan);
            }
            Err(error) => {
                tracing::warn!("Sample preparation could not plan yet: {error}");
                self.plan_after
                    .insert(source_id.clone(), now + Duration::from_secs(1));
            }
        }
    }

    /// Fill the free job slots from one Source.
    fn start(&mut self, source_id: &SourceId, source: &mut RegisteredSource) {
        let Some(plan) = self.plans.get_mut(source_id) else {
            return;
        };
        while plan.fingerprint.is_some() && self.jobs.len() < PARALLEL_JOBS {
            // A committed hash advances the revision, so hashing never overlaps other work on the
            // same Source.
            let mut own_jobs = self.jobs.iter().filter(|job| &job.source_id == source_id);
            let idle = own_jobs.clone().next().is_none();
            if own_jobs.any(|job| job.step == Step::Hash) || !(plan.hashes.is_empty() || idle) {
                return;
            }
            let Some((path, step)) = plan.next(Instant::now()) else {
                return;
            };
            if step == Step::Hash && !idle {
                plan.hashes.push_front(path);
                return;
            }
            match start_job(source_id, source, &path, step) {
                Ok(job) => self.jobs.push(job),
                Err(outcome) => plan.apply(path, outcome),
            }
        }
    }

    fn finish(
        &mut self,
        job: Job,
        events: &EventHub,
        admission: &Arc<Mutex<AdmissionState>>,
        sources: &mut HashMap<SourceId, RegisteredSource>,
    ) {
        let (Some(source), Some(plan)) = (
            sources.get_mut(&job.source_id),
            self.plans.get_mut(&job.source_id),
        ) else {
            return;
        };
        let outcome = match job.compute.join() {
            Ok(Computed::Hash(Ok(digest))) => {
                let committed = commit_hash(
                    &job.source_id,
                    job.lifecycle_generation,
                    job.revision,
                    &job.path,
                    digest,
                    &job.cancellation,
                    source,
                    events,
                    admission,
                );
                if matches!(committed, Outcome::Continue(_))
                    && let Some(snapshot) = source.snapshot.as_ref()
                {
                    // This plan already accounts for the only manifest change just made.
                    plan.fingerprint = Some(fingerprint(&snapshot.manifest));
                    plan.revision = snapshot.committed_revision;
                }
                committed
            }
            Ok(Computed::Hash(Err(_))) => Outcome::Unavailable(Step::Hash),
            Ok(Computed::Analyze(computed)) => {
                match computed.finish(
                    &mut source.database.writer,
                    unix_now(),
                    job.cancellation.flag(),
                ) {
                    Ok(FeatureJobOutcome::Published(_)) => {
                        Outcome::Settled(SamplePreparation::Ready)
                    }
                    Ok(FeatureJobOutcome::Failed(
                        FeatureJobFailure::Computation
                        | FeatureJobFailure::Input(SourceFeatureInputError::ByteLimit),
                    )) => Outcome::Settled(SamplePreparation::Failed),
                    Ok(FeatureJobOutcome::Failed(_)) => Outcome::Unavailable(Step::Analyze),
                    Ok(FeatureJobOutcome::Cancelled | FeatureJobOutcome::RejectedStale)
                    | Err(_) => Outcome::Replan,
                }
            }
            Err(_) => Outcome::Settled(SamplePreparation::Failed),
        };
        plan.apply(job.path, outcome);
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Compute threads own no writer, so shutdown does not wait for a file read.
        for job in &self.jobs {
            job.cancellation.cancel();
        }
    }
}

fn start_job(
    source_id: &SourceId,
    source: &mut RegisteredSource,
    path: &Path,
    step: Step,
) -> Result<Job, Outcome> {
    let writer = &mut source.database.writer;
    let revision = writer.current_revision().map_err(|_| Outcome::Replan)?;
    let cancellation = FeatureAnalysisCancellation::new();
    let compute: Box<dyn FnOnce() -> Computed + Send> = match step {
        Step::Hash => {
            let relative = RootRelativePath::try_from_path(path.to_path_buf())
                .map_err(|_| Outcome::Settled(SamplePreparation::Failed))?;
            let input = writer
                .prepare_pending_content_digest(&revision, &relative)
                .map_err(|_| Outcome::Unavailable(Step::Hash))?;
            let cancellation = cancellation.clone();
            Box::new(move || Computed::Hash(input.compute(cancellation.flag())))
        }
        Step::Analyze => {
            let job = claim_features(writer, &revision, path, cancellation.flag())?;
            let cancellation = cancellation.clone();
            Box::new(move || Computed::Analyze(job.compute(cancellation.flag())))
        }
    };
    let compute = std::thread::Builder::new()
        .name("yield-sample-preparation".into())
        .spawn(compute)
        .map_err(|_| Outcome::Busy(step))?;
    Ok(Job {
        source_id: source_id.clone(),
        lifecycle_generation: source.lifecycle_generation,
        path: path.to_path_buf(),
        step,
        revision: revision.revision(),
        cancellation,
        compute,
    })
}

fn claim_features(
    writer: &mut SourceWriter,
    revision: &SourceRevision,
    path: &Path,
    cancel: &AtomicBool,
) -> Result<PreparedFeatureJob, Outcome> {
    let now = unix_now();
    let target = writer
        .prepare_feature_readiness_target(revision, path, now, cancel)
        .map_err(|error| {
            tracing::debug!("Sample preparation target unavailable: {error}");
            Outcome::Unavailable(Step::Analyze)
        })?;
    if let Some(job) = enqueue_and_claim(writer, revision, &target, now)? {
        return Ok(job);
    }
    // A stored completion or another claim is in the way. Only this slower check may decide that
    // a completion is unusable and clear it.
    match writer.admit_feature_artifact_rebuild(revision, &target, now, cancel) {
        Ok(FeatureArtifactRebuildAdmission::Ready) => {
            Err(Outcome::Settled(SamplePreparation::Ready))
        }
        Ok(
            FeatureArtifactRebuildAdmission::Admitted { .. }
            | FeatureArtifactRebuildAdmission::Unchanged,
        ) => enqueue_and_claim(writer, revision, &target, now)?.ok_or(Outcome::Busy(Step::Analyze)),
        Ok(FeatureArtifactRebuildAdmission::Deferred) => Err(Outcome::Busy(Step::Analyze)),
        Ok(FeatureArtifactRebuildAdmission::Ambiguous) => {
            Err(Outcome::Settled(SamplePreparation::Failed))
        }
        Ok(FeatureArtifactRebuildAdmission::RejectedStale) => Err(Outcome::Replan),
        Err(_) => Err(Outcome::Unavailable(Step::Analyze)),
    }
}

fn enqueue_and_claim(
    writer: &mut SourceWriter,
    revision: &SourceRevision,
    target: &ReadinessTarget,
    now: i64,
) -> Result<Option<PreparedFeatureJob>, Outcome> {
    let deficit = ReadinessDeficit {
        target: target.clone(),
        reason: ReadinessClassification::Pending,
        enqueued_at: None,
    };
    writer
        .enqueue_readiness_jobs(revision, &[deficit], now)
        .map_err(|_| Outcome::Unavailable(Step::Analyze))?;
    prepare_feature_job(writer, target, now, LEASE_SECONDS).map_err(|error| match error {
        SourceWriterError::FeatureInput(SourceFeatureInputError::ByteLimit) => {
            Outcome::Settled(SamplePreparation::Failed)
        }
        _ => Outcome::Unavailable(Step::Analyze),
    })
}

#[allow(clippy::too_many_arguments)]
fn commit_hash(
    source_id: &SourceId,
    lifecycle_generation: u64,
    revision: u64,
    path: &Path,
    digest: PreparedSourceContentDigest,
    cancellation: &FeatureAnalysisCancellation,
    source: &mut RegisteredSource,
    events: &EventHub,
    admission: &Arc<Mutex<AdmissionState>>,
) -> Outcome {
    let Some(scope) =
        SourceContentDigestScope::capture(source_id, lifecycle_generation, revision, 1, path)
    else {
        return Outcome::Settled(SamplePreparation::Unsupported);
    };
    let Some(mut reservation) =
        reserve_event(events, admission, source_content_digest::EVENT_BYTES)
    else {
        return Outcome::Busy(Step::Hash);
    };
    let committed = source_content_digest::commit(
        scope,
        SourceContentDigestOrigin::Preparation,
        digest,
        cancellation.flag(),
        source,
        &mut reservation,
        admission,
    );
    reservation.finish();
    match committed {
        Ok(_) => Outcome::Continue(Step::Analyze),
        // The file or Source moved while hashing; the current manifest decides what is next.
        Err(_) => Outcome::Replan,
    }
}

fn report(
    plan: &mut Plan,
    source_id: &SourceId,
    source: &RegisteredSource,
    events: &EventHub,
    admission: &Arc<Mutex<AdmissionState>>,
) {
    let now = Instant::now();
    if (!plan.replaces_all && plan.changed.is_empty()) || now < plan.next_event {
        return;
    }
    let Some(mut reservation) = reserve_event(events, admission, 0) else {
        return;
    };
    let changes = if plan.replaces_all {
        plan.states
            .iter()
            .map(|(path, state)| (path.clone(), *state))
            .collect()
    } else {
        plan.changed
            .iter()
            .filter_map(|path| Some((path.clone(), *plan.states.get(path)?)))
            .collect()
    };
    let published = publish_source_if_current(
        admission,
        &mut reservation,
        source_id,
        plan.lifecycle_generation,
        None,
        source,
        CatalogEvent::SamplePreparation(SamplePreparationUpdate {
            source_id: source_id.clone(),
            lifecycle_generation: plan.lifecycle_generation,
            replaces_all: plan.replaces_all,
            changes,
            ready: plan.ready,
            total: plan.states.len(),
        }),
    );
    reservation.finish();
    if published {
        plan.replaces_all = false;
        plan.changed.clear();
    }
    plan.next_event = now + EVENT_INTERVAL;
}

/// Admit one unsolicited event without crowding out explicit requests.
fn reserve_event<'a>(
    hub: &'a EventHub,
    admission: &'a Arc<Mutex<AdmissionState>>,
    bytes: usize,
) -> Option<EventReservation<'a>> {
    let mut state = admission.lock().unwrap_or_else(|p| p.into_inner());
    if state.shutdown || state.closed || state.event_budget >= EVENT_BUDGET_LIMIT {
        return None;
    }
    state.event_budget += 1;
    state.tag_read_payload_bytes += bytes;
    Some(EventReservation {
        hub,
        admission,
        remaining: 1,
        curation_payload_bytes: 0,
        curation_update_count: 0,
        tag_read_payload_bytes: bytes,
    })
}
