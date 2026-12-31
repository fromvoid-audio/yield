#![deny(missing_docs)]
#![deny(warnings)]

//! Profile-owned durable source catalogs.
//!
//! This crate owns one bounded worker and one app-profile database per registered source. It
//! deliberately accepts only scanner-produced authoritative audits; filesystem watcher evidence
//! is not a catalog publication mechanism.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs;
use std::ops::Deref;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use thiserror::Error;
use yield_library::app_dirs::{ProfileOwnershipError, WritableProfileGuard};
use yield_library::filesystem_identity::stable_filesystem_identity;
use yield_library::operation_journal::{
    OperationJournalClient, OperationJournalOwnerError, OperationJournalRequest,
    OperationJournalRequestError,
};
use yield_library::sample_sources::db::{
    ManifestCommitResult, SOURCE_DIRECTORY_TRUTH_BATCH_LIMIT, SOURCE_DIRECTORY_TRUTH_CLEANUP_LIMIT,
    SourceAuthorityError, SourceAuthorityRegistration, SourceAuthorityRegistrationReceipt,
    SourceAuthorityRetirementAck, SourceDirectoryEntry, SourceDirectoryTruthPage,
    SourceDirectoryTruthState, SourceLeaseError, SourceManifestEntry, SourceWriteBatch,
};
#[cfg(target_os = "macos")]
use yield_library::sample_sources::reconciliation::WatcherGeneration;
use yield_library::sample_sources::reconciliation::{
    RootIdentity, RootRelativePath, SourceAuditCommit, SourceAuditRequest,
};
pub use yield_library::sample_sources::{
    BrowserFileMetadata, BrowserMetadataCursor, SOURCE_CURATION_TAG_FACTS_MAX_PATHS,
    SOURCE_DISPLAY_LABEL_MAX_OUTPUT_BYTES, SOURCE_DISPLAY_LABEL_MAX_PATH_BYTES,
    SOURCE_DISPLAY_LABEL_MAX_PATHS, SOURCE_TAG_PAGE_MAX_PAGE_SIZE, SOURCE_TAG_PAGE_MAX_PATH_BYTES,
    SOURCE_TAG_PAGE_MAX_PATHS, SOURCE_TAG_PAGE_MAX_PREFIX_BYTES, SOURCE_TAG_PAGE_MAX_TAG_IDS,
    SourceCurationCommitReceipt, SourceCurationTagFacts, SourceCurationUpdate,
    SourceDisplayLabelEntry, SourceTagAssignmentCursor, SourceTagAssignmentPage, SourceTagPage,
    SourceTagPageCursor, SourceTagPageEntry,
};
use yield_library::sample_sources::{
    SourceDatabase, SourceDbError, SourceId, SourcePublicationFence, SourceWriter,
    SourceWriterError,
};
use yield_scan::sample_sources::scanner::{
    ScanError, ScanWritePhase, ScanWriter,
    audit_manifest_for_catalog_with_budget_and_progress_and_writer,
    read_audio_display_metadata_for_manifest,
};
#[cfg(test)]
use yield_source_watcher::WatchHintEvidence;
#[cfg(target_os = "macos")]
use yield_source_watcher::replay::macos::BootstrapCapture;
use yield_source_watcher::{SourceWatchSpec, SourceWatcher, WatcherSignal};

mod source_wal_preparation;
pub use source_wal_preparation::{
    CATALOG_WAL_MAX_CONTEXT_BYTES, CATALOG_WAL_MAX_SLOTS, CatalogSourceWalCorrelation,
    CatalogSourceWalObservation, CatalogSourceWalPreparation, CatalogSourceWalRejection,
    CatalogSourceWalRequest, CatalogSourceWalStatus,
};
mod command_metrics;
mod idle_maintenance;
#[cfg(test)]
#[path = "tests/idle_wal_maintenance.rs"]
mod idle_wal_maintenance_tests;
mod shutdown;
pub use command_metrics::{CatalogCommandMetrics, CatalogDurationMetrics};
use shutdown::WorkerJoinState;
pub use shutdown::{CatalogThreadJoinOutcome, CatalogThreadShutdownReport};

mod curation;
mod curation_tag_facts;
mod harvest_facts;
#[cfg(feature = "test-support")]
pub mod test_support;
pub use harvest_facts::{
    CatalogHarvestFacts, HARVEST_FACTS_MAX_BYTES, HARVEST_FACTS_MAX_PATH_BYTES,
    HARVEST_FACTS_MAX_PATHS, HarvestFactsCancellation, HarvestFactsEntry, HarvestFactsFailure,
    HarvestState, SourceHarvestFactsRequest,
};
pub use harvest_facts::{CatalogHarvestFilter, HarvestFilterChoice, SourceHarvestFilterRequest};
use yield_library::sample_sources::library::HarvestFactsClient;
mod display_labels;
mod feature_analysis_metrics;
mod feature_job;
mod feature_progress;
mod feature_request;
mod history_selection;
mod sample_preparation;
pub use feature_analysis_metrics::FeatureAnalysisMetrics;
pub use history_selection::{
    CatalogCollectionHistoryGroup, CollectionHistoryCancellation, CollectionHistoryFailure,
    CollectionHistoryGroupRequest, CollectionHistoryRequest, PreparedCollectionOperation,
    SourceCollectionHistorySelection,
};
pub use sample_preparation::{SamplePreparation, SamplePreparationUpdate};
mod playmark_tempo_dispatch;
mod similarity_dispatch;
mod similarity_query;
mod source_content_digest;
mod transient_dispatch;
mod transient_job;
pub use feature_job::{
    ComputedFeatureJob, FeatureJobFailure, FeatureJobOutcome, PreparedFeatureJob,
    prepare_feature_job,
};
pub use feature_progress::{FeatureAnalysisPhase, FeaturePhaseMeasurement};
pub use feature_request::{
    FeatureAnalysisBlocker, FeatureAnalysisCancellation, FeatureAnalysisState,
};
pub use playmark_tempo_dispatch::{
    PlaymarkGridTempoOperation, PlaymarkTempoFailure, PlaymarkTempoOperation,
    SourcePlaymarkGridTempo, SourcePlaymarkGridTempoRequest, SourcePlaymarkTempo,
    SourcePlaymarkTempoRequest,
};
pub use similarity_dispatch::{
    SimilarityCancellation, SimilarityDispatchFailure, SourceSimilarityRequest,
};
pub use similarity_query::{
    SimilarityCandidateOutcome, SimilarityQueryError, SourceSimilarityQuery,
    SourceSimilarityResult, SourceSimilarityRow, query_source_similarity,
};
pub use source_content_digest::{
    SourceContentDigestFailure, SourceContentDigestOrigin, SourceContentDigestRequest,
    SourceContentDigestScope,
};
pub use transient_dispatch::{SourceTransientRequest, TransientRequestFailure};
pub use transient_job::{
    ComputedTransientJob, PreparedTransientJob, TransientCacheUse, TransientJobError,
    TransientJobOutcome, prepare_transient_job,
};
pub use yield_analysis::aspects::SimilarityAspect;
pub use yield_analysis::transients::{TransientMarkers, TransientPreset};
mod index_pages;
mod index_reveal;
mod index_reveal_contract;
mod rating_decay;
mod replay;
mod root;
mod tags;
mod watcher;
mod wav_metadata;

pub use index_pages::{
    CatalogIndexPage, CatalogIndexPageCursor, CatalogIndexPageError, MAX_INDEX_PAGE_PAYLOAD_BYTES,
    RetainedIndexCompleteness,
};
pub use yield_library::sample_sources::db::SOURCE_INDEX_PAGE_MAX_ENTRIES;

pub use index_reveal::{
    CatalogIndexEntryHandle, CatalogIndexInspection, IndexInspectionCancellation,
};
pub use yield_library::sample_sources::db::{
    MAX_HELD_INDEX_INSPECTIONS, SourceIndexInspectionError,
};

pub use index_reveal_contract::{
    INDEX_REVEAL_MAX_BINDING_BYTES, INDEX_REVEAL_MAX_OBJECT_BYTES, INDEX_REVEAL_MAX_PATH_BYTES,
    IndexRevealPageIdentity, IndexRevealProposal, IndexRevealRejection, propose_index_reveal,
};

pub use replay::{
    CatalogReplayDelta, CatalogReplayError, CatalogReplayOutcome, CatalogReplayRequest,
    CatalogReplaySubmission, CatalogReplaySubmitError, MAX_CATALOG_REPLAY_DELTA_ENTRIES,
    MAX_CATALOG_REPLAY_REQUESTS,
};
pub use root::{VerifiedSourceRoot, resolve_source_root};

use watcher::{
    AuditDisposition, AuditTrigger, WatcherMode, WatcherSchedule, run_watcher_idle_work,
    start_local_watcher,
};

const COMMAND_CAPACITY: usize = 32;
const EVENT_CAPACITY: usize = 64;
const WORKER_IDLE_POLL: Duration = Duration::from_millis(25);
const DIRECTORY_PAGE_LIMIT: usize = 256;
const CATALOG_CHILD_PREFIX: &str = "yield-catalog-";
const SOURCE_AUTHORITY_HANDOFF_TIMEOUT: Duration = Duration::from_secs(2);

/// Default number of elapsed weeks between positive unlocked-rating decay steps.
pub const DEFAULT_RATING_DECAY_WEEKS: u16 = rating_decay::DEFAULT_RATING_DECAY_WEEKS;

/// Smallest rating-decay interval accepted by the catalog owner.
pub const MIN_RATING_DECAY_WEEKS: u16 = rating_decay::MIN_RATING_DECAY_WEEKS;

/// Largest rating-decay interval accepted by the catalog owner.
pub const MAX_RATING_DECAY_WEEKS: u16 = rating_decay::MAX_RATING_DECAY_WEEKS;

#[cfg(test)]
struct CatalogTestGate {
    state: Mutex<CatalogTestGateState>,
    wake: Condvar,
    audit_state: Mutex<CatalogTestAuditState>,
    feature_terminal_state: Mutex<CatalogTestAuditState>,
    feature_terminal_wake: Condvar,
    transient_compute: Mutex<Option<(mpsc::SyncSender<()>, mpsc::Receiver<()>)>>,
    watcher_signals: Mutex<HashMap<(SourceId, u64), WatcherSignal>>,
    watcher_install_counts: Mutex<HashMap<(SourceId, u64), usize>>,
    cancel_on_audit_progress: AtomicBool,
}

#[cfg(test)]
struct CatalogTestGateState {
    paused: bool,
    at_boundary: bool,
}

#[cfg(test)]
struct CatalogTestAuditState {
    paused: bool,
    at_boundary: bool,
}

#[cfg(not(test))]
struct CatalogTestGate;

#[cfg(test)]
impl CatalogTestGate {
    fn new() -> Self {
        Self {
            state: Mutex::new(CatalogTestGateState {
                paused: false,
                at_boundary: false,
            }),
            wake: Condvar::new(),
            audit_state: Mutex::new(CatalogTestAuditState {
                paused: false,
                at_boundary: false,
            }),
            feature_terminal_state: Mutex::new(CatalogTestAuditState {
                paused: false,
                at_boundary: false,
            }),
            feature_terminal_wake: Condvar::new(),
            transient_compute: Mutex::new(None),
            watcher_signals: Mutex::new(HashMap::new()),
            watcher_install_counts: Mutex::new(HashMap::new()),
            cancel_on_audit_progress: AtomicBool::new(false),
        }
    }

    fn before_feature_terminal(&self) {
        let mut state = self
            .feature_terminal_state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        state.at_boundary = true;
        self.feature_terminal_wake.notify_all();
        while state.paused {
            state = self
                .feature_terminal_wake
                .wait(state)
                .unwrap_or_else(|p| p.into_inner());
        }
        state.at_boundary = false;
    }

    fn before_transient_compute(&self) {
        let signal = self.transient_compute.lock().unwrap().take();
        if let Some((entered, release)) = signal {
            let _ = entered.send(());
            let _ = release.recv_timeout(Duration::from_secs(5));
        }
    }
    #[cfg(target_os = "linux")]
    fn arm_feature_terminal(&self) -> CatalogTestFeatureTerminalPause<'_> {
        self.feature_terminal_state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .paused = true;
        CatalogTestFeatureTerminalPause { gate: self }
    }

    fn before_receive(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.at_boundary = true;
        self.wake.notify_all();
        while state.paused {
            state = self
                .wake
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        state.at_boundary = false;
        self.wake.notify_all();
    }

    fn pause_next(&self) -> CatalogTestGatePause<'_> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.paused = true;
        while !state.at_boundary {
            state = self
                .wake
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        CatalogTestGatePause {
            gate: self,
            released: false,
        }
    }

    fn release(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.paused = false;
        self.wake.notify_all();
    }

    fn before_audit(&self) {
        let mut state = self
            .audit_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.at_boundary = true;
        self.wake.notify_all();
        while state.paused {
            state = self
                .wake
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        state.at_boundary = false;
        self.wake.notify_all();
    }

    fn audit_progress(&self, token: &AtomicBool) {
        if self.cancel_on_audit_progress.load(Ordering::Acquire) {
            token.store(true, Ordering::Release);
        }
    }

    fn arm_next_audit(&self) -> CatalogTestAuditPause<'_> {
        let mut state = self
            .audit_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.paused = true;
        CatalogTestAuditPause {
            gate: self,
            released: false,
        }
    }

    fn wait_until_audit_entered(&self) {
        let mut state = self
            .audit_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while !state.at_boundary {
            state = self
                .wake
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    fn release_audit(&self) {
        let mut state = self
            .audit_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.paused = false;
        self.wake.notify_all();
    }

    fn install_watcher_signal(
        &self,
        source_id: SourceId,
        lifecycle_generation: u64,
        signal: WatcherSignal,
    ) {
        *self
            .watcher_install_counts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry((source_id.clone(), lifecycle_generation))
            .or_default() += 1;
        let mut signals = self
            .watcher_signals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        signals.retain(|(existing_source_id, _), _| existing_source_id != &source_id);
        signals.insert((source_id, lifecycle_generation), signal);
    }

    fn remove_watcher_signals(&self, source_id: &SourceId) {
        let mut signals = self
            .watcher_signals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        signals.retain(|(existing_source_id, _), _| existing_source_id != source_id);
    }

    fn clear_watcher_signals(&self) {
        self.watcher_signals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    #[cfg(test)]
    fn record_watcher_evidence(
        &self,
        source_id: &SourceId,
        lifecycle_generation: u64,
        evidence: WatchHintEvidence,
    ) -> bool {
        let signal = self
            .watcher_signals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&(source_id.clone(), lifecycle_generation))
            .cloned();
        signal.is_some_and(|signal| signal.record_evidence(evidence, Instant::now()))
    }

    #[cfg(target_os = "macos")]
    fn watcher_install_count(&self, source_id: &SourceId, lifecycle_generation: u64) -> usize {
        self.watcher_install_counts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&(source_id.clone(), lifecycle_generation))
            .copied()
            .unwrap_or_default()
    }
}

#[cfg(all(test, target_os = "linux"))]
struct CatalogTestFeatureTerminalPause<'a> {
    gate: &'a CatalogTestGate,
}
#[cfg(all(test, target_os = "linux"))]
impl CatalogTestFeatureTerminalPause<'_> {
    fn wait_until_entered(&self) {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut state = self
            .gate
            .feature_terminal_state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        while !state.at_boundary {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "actual feature terminal did not arrive"
            );
            let (next, _) = self
                .gate
                .feature_terminal_wake
                .wait_timeout(state, remaining)
                .unwrap_or_else(|p| p.into_inner());
            state = next;
        }
    }
}
#[cfg(all(test, target_os = "linux"))]
impl Drop for CatalogTestFeatureTerminalPause<'_> {
    fn drop(&mut self) {
        self.gate
            .feature_terminal_state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .paused = false;
        self.gate.feature_terminal_wake.notify_all();
    }
}

#[cfg(test)]
struct CatalogTestGatePause<'a> {
    gate: &'a CatalogTestGate,
    released: bool,
}

#[cfg(test)]
struct CatalogTestAuditPause<'a> {
    gate: &'a CatalogTestGate,
    released: bool,
}

#[cfg(test)]
impl CatalogTestAuditPause<'_> {
    fn wait_until_entered(&self) {
        self.gate.wait_until_audit_entered();
    }

    fn release(mut self) {
        self.released = true;
        self.gate.release_audit();
    }
}

#[cfg(test)]
impl Drop for CatalogTestAuditPause<'_> {
    fn drop(&mut self) {
        if !self.released {
            self.gate.release_audit();
        }
    }
}

#[cfg(test)]
impl CatalogTestGatePause<'_> {
    fn release(mut self) {
        self.released = true;
        self.gate.release();
    }
}

#[cfg(test)]
impl Drop for CatalogTestGatePause<'_> {
    fn drop(&mut self) {
        if !self.released {
            self.gate.release();
        }
    }
}

#[cfg(not(test))]
impl CatalogTestGate {
    fn before_receive(&self) {}

    fn before_audit(&self) {}
    fn audit_progress(&self, _token: &AtomicBool) {}

    fn install_watcher_signal(
        &self,
        _source_id: SourceId,
        _lifecycle_generation: u64,
        _signal: WatcherSignal,
    ) {
    }

    fn remove_watcher_signals(&self, _source_id: &SourceId) {}

    fn clear_watcher_signals(&self) {}
}

/// Maximum number of exact source paths admitted by one lazy WAV metadata request.
///
/// The scanner performs two bounded one-megabyte header passes per entry. Keeping the request
/// below the scanner's aggregate 64 MiB budget guarantees that every admitted path is attempted
/// in one operation and that an omitted result is terminal for the request.
pub const MAX_WAV_METADATA_REQUEST_PATHS: usize = 16;

/// Maximum number of metadata updates admitted by one durable curation command.
pub const MAX_CURATION_UPDATES: usize = curation::MAX_CURATION_UPDATES;

/// Maximum number of library-sized batches admitted by one curation operation.
pub const MAX_CURATION_OPERATION_BATCHES: usize = curation::MAX_CURATION_OPERATION_BATCHES;

/// Maximum number of updates admitted by one curation operation.
pub const MAX_CURATION_OPERATION_UPDATES: usize = curation::MAX_CURATION_OPERATION_UPDATES;

/// Maximum aggregate source-relative path bytes admitted by one curation operation.
pub const MAX_CURATION_OPERATION_PATH_BYTES: usize = curation::MAX_CURATION_OPERATION_PATH_BYTES;

/// Maximum estimated curation operation payload retained across queued outcomes.
pub const MAX_CURATION_OPERATION_RECEIPT_BYTES: usize =
    curation::MAX_CURATION_OPERATION_RECEIPT_BYTES;

/// Maximum UTF-8 byte length of a curation tag label before identity normalization.
pub const MAX_CURATION_TAG_LABEL_BYTES: usize = curation::MAX_CURATION_TAG_LABEL_BYTES;

/// Maximum estimated tag-query input retained by admitted catalog commands.
///
/// The estimate includes selected paths' encoded bytes and in-memory `PathBuf` containers, or
/// required tag tokens' raw bytes and in-memory `String` containers. It is borrowed while a
/// command remains queued or is being processed, then released when processing ends so tag-query
/// input retention is independent of event and durable-curation credits.
pub const MAX_TAG_PAGE_INPUT_BYTES: usize = 32 * 1024 * 1024;

/// Maximum mask storage admitted for one source tag-filter result.
pub const MAX_TAG_FILTER_MASK_BYTES: usize = 4 * 1024 * 1024;

/// Maximum aggregate bounded tag-read result payload retained across queued outcomes.
pub const MAX_TAG_FILTER_PAYLOAD_BYTES: usize = 32 * 1024 * 1024;

/// Maximum number of profile sources in one immutable tag-assignment preview.
pub const MAX_TAG_ASSIGNMENT_PREVIEW_SOURCES: usize = 64;
/// Maximum number of affected paths in one immutable tag-assignment preview.
pub const MAX_TAG_ASSIGNMENT_PREVIEW_PATHS: usize = 512;
/// Maximum aggregate source-relative path bytes in one preview.
pub const MAX_TAG_ASSIGNMENT_PREVIEW_BYTES: usize = 64 * 1024;

const TAG_FILTER_PAYLOAD_METADATA_BYTES: usize = 1024;
const DISPLAY_LABEL_PAYLOAD_METADATA_BYTES: usize = 4096;
const MAX_DISPLAY_LABEL_PAYLOAD_BYTES: usize = SOURCE_DISPLAY_LABEL_MAX_PATH_BYTES * 2
    + SOURCE_DISPLAY_LABEL_MAX_PATHS * SOURCE_DISPLAY_LABEL_MAX_OUTPUT_BYTES
    + SOURCE_DISPLAY_LABEL_MAX_PATHS * std::mem::size_of::<SourceDisplayLabelEntry>()
    + std::mem::size_of::<Vec<PathBuf>>()
    + std::mem::size_of::<Vec<SourceDisplayLabelEntry>>()
    + DISPLAY_LABEL_PAYLOAD_METADATA_BYTES;
/// Maximum aggregate raw plus normalized path bytes in a Curation tag-facts request.
pub const MAX_CURATION_TAG_FACTS_PATH_BYTES: usize = 256 * 1024;
const MAX_CURATION_TAG_FACTS_PAYLOAD_BYTES: usize = MAX_CURATION_TAG_FACTS_PATH_BYTES * 2
    + SOURCE_CURATION_TAG_FACTS_MAX_PATHS * std::mem::size_of::<SourceCurationTagFacts>()
    + std::mem::size_of::<Vec<PathBuf>>()
    + std::mem::size_of::<Vec<SourceCurationTagFacts>>()
    + DISPLAY_LABEL_PAYLOAD_METADATA_BYTES;

pub use curation::{
    CatalogCurationRequestError, SourceCurationOperationFailure, SourceCurationOperationFence,
    SourceCurationOperationOutcome,
};

/// A typed operation accepted by the catalog worker.
#[derive(Debug)]
pub enum CatalogCommand {
    /// Compute a bounded, coherent Harvest mask over the exact retained manifest.
    RequestHarvestFilter {
        /// Immutable bounded source/profile projection context.
        request: SourceHarvestFilterRequest,
        /// One-way cancellation retained through cached mask publication.
        cancellation: HarvestFactsCancellation,
    },
    /// Read bounded exact Harvest state/count facts through the retained global owner.
    RequestHarvestFacts {
        /// Validated immutable profile/source/browser/path context.
        request: SourceHarvestFactsRequest,
        /// One-way cancellation retained through queued delivery and cached facts.
        cancellation: HarvestFactsCancellation,
    },
    /// Capture confirmed collection before-state on the registered owner.
    RequestCollectionHistory {
        /// Immutable bounded selection and caller context.
        request: CollectionHistoryRequest,
        /// Cancellation retained through queued delivery.
        cancellation: CollectionHistoryCancellation,
    },
    /// Capture one bounded compound collection group at an exact original owner revision.
    RequestCollectionHistoryGroup {
        /// Immutable bounded complete selection and original queue deadline.
        request: CollectionHistoryGroupRequest,
        /// Preparation cancellation retained through delivery and owner handoff.
        cancellation: CollectionHistoryCancellation,
    },
    /// Execute the genuine prepared collection group with exact original-owner progression.
    ApplyPreparedCollectionOperation {
        /// Genuine privately produced observation and exact command correlation.
        operation: PreparedCollectionOperation,
    },
    /// Read one bounded explicit anchor/aspect set on the retained owner.
    RequestSimilarity {
        /// Immutable validated source/path/query binding.
        request: SourceSimilarityRequest,
        /// Cancellation retained through queued delivery.
        cancellation: SimilarityCancellation,
    },
    /// Compute one bounded native-frame transient result for an audited audio entry.
    RequestTransientMarkers {
        /// Exact Source and detector request.
        request: SourceTransientRequest,
        /// Retained cancellation through compute and queued delivery.
        cancellation: FeatureAnalysisCancellation,
    },
    /// Verify and acquire the digest for an exact pending Source entry.
    RequestSourceContentDigest {
        /// Captured Source generation, file and request identity.
        request: SourceContentDigestRequest,
        /// Cancellation through held verification and owner settlement.
        cancellation: FeatureAnalysisCancellation,
    },
    /// Read or atomically replace the authored tempo of one exact Source entry.
    PlaymarkTempo {
        /// Exact audited file and bounded operation.
        request: SourcePlaymarkTempoRequest,
        /// Stop before committing when the caller or Source lifecycle retires.
        cancellation: Arc<AtomicBool>,
    },
    /// Read or replace the explicit BPM for one exact Source playmark grid.
    PlaymarkGridTempo {
        /// Exact audited file and bounded operation.
        request: SourcePlaymarkGridTempoRequest,
        /// Stop before committing when the caller or Source lifecycle retires.
        cancellation: Arc<AtomicBool>,
    },
    /// Compute one bounded WAV feature job at an exact retained source revision.
    RequestFeatureAnalysis {
        /// Stable registered source.
        source_id: SourceId,
        /// Required registered lifecycle.
        lifecycle_generation: u64,
        /// Current authoritative manifest revision captured by the caller.
        expected_revision: u64,
        /// Caller query identity for late result rejection.
        request_id: u64,
        /// One bounded source-relative WAV path, resolved by the retained owner.
        relative_path: PathBuf,
        /// Per-request cancellation; the owner also binds it to source retirement.
        cancellation: FeatureAnalysisCancellation,
    },
    /// Consume one bounded genuine replay envelope on the retained catalog worker.
    ConsumeReplay {
        /// Private request/reply/cancellation binding minted by `CatalogService::submit_replay`.
        submission: CatalogReplaySubmission,
    },
    /// Register or replace one source lifecycle generation.
    Register {
        /// Stable source identifier.
        source_id: SourceId,
        /// Scanner-canonicalized absolute source root.
        canonical_root: PathBuf,
        /// Monotonic source lifecycle generation.
        lifecycle_generation: u64,
    },
    /// Register or replace one source lifecycle generation using a verified root proof.
    ///
    /// The proof is revalidated by the catalog before and after opening the profile database, so
    /// a physical-root or lexical symlink-target replacement fails closed. A rejected command
    /// still consumes its admitted lifecycle generation; callers must retry with a fresh one.
    RegisterVerified {
        /// Stable source identifier.
        source_id: SourceId,
        /// Canonical source root and physical identity captured by [`resolve_source_root`].
        root: VerifiedSourceRoot,
        /// Monotonic source lifecycle generation.
        lifecycle_generation: u64,
    },
    /// Run an authoritative scanner audit for one registered generation.
    RequestAudit {
        /// Stable source identifier.
        source_id: SourceId,
        /// Generation that must still own the source when the audit publishes.
        lifecycle_generation: u64,
    },
    /// Read bounded WAV header metadata for exact paths in the retained source snapshot.
    ///
    /// A request whose lifecycle has no current admission, including a superseded, removed, or
    /// never-registered source, is discarded by the worker's fence without a completion event.
    RequestWavMetadata {
        /// Stable source identifier.
        source_id: SourceId,
        /// Generation that must still own the source when the request publishes.
        lifecycle_generation: u64,
        /// Retained catalog revision required by the request.
        expected_revision: u64,
        /// Caller-assigned request identifier.
        request_id: u64,
        /// Source-relative paths to attempt. The worker admits at most
        /// [`MAX_WAV_METADATA_REQUEST_PATHS`] paths per request.
        relative_paths: Vec<PathBuf>,
    },
    /// Read retained index-only facts. This grants no completeness or filesystem authority.
    RequestIndexPage {
        /// Stable registered source.
        source_id: SourceId,
        /// Required registered lifecycle.
        lifecycle_generation: u64,
        /// Independent index revision, or none for the first discovery page.
        expected_index_revision: Option<u64>,
        /// Query identity. A different identity supersedes this source's earlier index query.
        query_id: u64,
        /// Connection/revision-bound continuation from the previous page.
        after_cursor: Option<CatalogIndexPageCursor>,
        /// One through SOURCE_INDEX_PAGE_MAX_ENTRIES.
        page_limit: usize,
    },
    /// Inspect one opaque owner-delivered index entry; no native reveal is dispatched.
    RequestIndexInspection {
        /// Opaque source/query/page/connection/row binding.
        handle: CatalogIndexEntryHandle,
        /// Caller request identity for late result rejection.
        request_id: u64,
        /// Per-request cancellation, separate from the owner query fence.
        cancellation: IndexInspectionCancellation,
    },
    /// Read one bounded page of source tags at an exact retained revision.
    ///
    /// Tag pages are ephemeral reads. A superseded, removed, or canceled lifecycle may discard
    /// the request without publishing a completion event.
    RequestTagPage {
        /// Stable source identifier.
        source_id: SourceId,
        /// Generation that must still own the source when the request publishes.
        lifecycle_generation: u64,
        /// Retained catalog revision required by the request.
        expected_revision: u64,
        /// Caller-assigned query identifier.
        request_id: u64,
        /// Bounded tag query.
        query: CatalogTagPageQuery,
        /// Opaque cursor returned by the preceding page, if any.
        after_cursor: Option<SourceTagPageCursor>,
        /// Requested page size. Values outside the library bound are rejected at admission.
        page_limit: usize,
    },
    /// Read one bounded page of live assignments for a canonical source tag.
    ///
    /// A superseded or canceled source lifecycle may discard this ephemeral read.
    RequestTagAssignments {
        /// Stable source identifier.
        source_id: SourceId,
        /// Generation that must still own the source when the result publishes.
        lifecycle_generation: u64,
        /// Retained catalog revision required by the request.
        expected_revision: u64,
        /// Caller-assigned query identifier.
        request_id: u64,
        /// Tag label normalized by the source database query.
        label: String,
        /// Opaque continuation returned by the preceding assignment page.
        after_cursor: Option<SourceTagAssignmentCursor>,
        /// Requested page size in 1..=64.
        page_limit: usize,
    },
    /// Capture one bounded immutable affected-assignment set across all profile sources.
    RequestTagAssignmentPreview {
        /// Caller-assigned query identifier.
        request_id: u64,
        /// Tag label normalized by each source database query.
        label: String,
        /// Complete source set visible in the profile registry at request time.
        expected_source_ids: Vec<SourceId>,
    },
    /// Read a compact positional mask of source paths carrying every required tag.
    ///
    /// Tag filters are ephemeral reads. A superseded, removed, or canceled lifecycle may discard
    /// the request without publishing a completion event. The expected manifest length binds the
    /// returned words to one retained snapshot. The mask allocation bound is checked before
    /// admission; the retained manifest length and source identity are fenced by the worker.
    RequestTagFilter {
        /// Stable source identifier.
        source_id: SourceId,
        /// Generation that must still own the source when the request publishes.
        lifecycle_generation: u64,
        /// Retained catalog revision required by the request.
        expected_revision: u64,
        /// Caller-assigned query identifier.
        request_id: u64,
        /// Exact retained manifest length addressed by the result mask.
        expected_manifest_len: usize,
        /// Required source-tag identities before library normalization.
        required_tags: Vec<String>,
    },
    /// Read bounded ordered display labels for exact paths in the retained source snapshot.
    ///
    /// Display-label reads are ephemeral. A superseded, removed, or canceled lifecycle may
    /// discard the request without publishing a completion event.
    RequestDisplayLabels {
        /// Stable source identifier.
        source_id: SourceId,
        /// Generation that must still own the source when the request publishes.
        lifecycle_generation: u64,
        /// Retained catalog revision required by the request.
        expected_revision: u64,
        /// Caller-assigned query identifier.
        request_id: u64,
        /// Exact source-relative paths to project.
        relative_paths: Vec<PathBuf>,
    },
    /// Read exact per-file Curation tag facts for bounded live source paths.
    ///
    /// This ephemeral read may be discarded after cancellation or source replacement.
    RequestCurationTagFacts {
        /// Stable source identifier.
        source_id: SourceId,
        /// Generation that must still own the source when the request publishes.
        lifecycle_generation: u64,
        /// Retained catalog revision required by the request.
        expected_revision: u64,
        /// Caller-assigned query identifier.
        request_id: u64,
        /// Exact source-relative paths to project.
        relative_paths: Vec<PathBuf>,
    },
    /// Apply one durable, revision-fenced source curation batch.
    ///
    /// Once admitted, this command is drained to a terminal completion even when a later remove,
    /// replacement, cancellation, or worker shutdown invalidates ephemeral catalog work. An
    /// accepted command submitted before its first complete snapshot may still complete with
    /// [`CatalogError::NotRegistered`] or [`CatalogError::SnapshotUnavailable`].
    ApplyCuration {
        /// Stable source identifier.
        source_id: SourceId,
        /// Source lifecycle generation that must still own the retained database.
        lifecycle_generation: u64,
        /// Exact source revision expected by the curation transaction.
        expected_revision: u64,
        /// Physical source-root identity expected by the curation transaction.
        root_identity: RootIdentity,
        /// Caller-assigned request identifier.
        request_id: u64,
        /// Bounded typed metadata updates.
        updates: Vec<SourceCurationUpdate>,
    },
    /// Apply a bounded sequence of durable, revision-fenced curation batches as one operation.
    ///
    /// Each inner batch is committed through the library's metadata-continuity transaction. The
    /// worker executes batches in order without interleaving another command and emits exactly one
    /// aggregate terminal event containing the committed prefix and, when needed, the failed batch.
    /// An operation remains durable while the worker drains during shutdown.
    ApplyCurationOperation {
        /// Stable source identifier.
        source_id: SourceId,
        /// Source lifecycle generation that must still own the retained database.
        lifecycle_generation: u64,
        /// Exact revision or exact predecessor operation required before the first batch.
        fence: SourceCurationOperationFence,
        /// Physical source-root identity expected by every curation transaction.
        root_identity: RootIdentity,
        /// Monotonic caller-assigned operation identifier for this source lifecycle.
        request_id: u64,
        /// Bounded library-sized curation batches.
        batches: Vec<Vec<SourceCurationUpdate>>,
    },
    /// Apply one bounded page of positive unlocked-rating decay.
    ///
    /// The command reads at most one catalog-owned metadata page, then conditionally commits one
    /// revision-fenced curation batch. Submit the returned progress event's `next_cursor` to
    /// continue. `now_epoch_seconds` is supplied by the caller so one maintenance run can use a
    /// single captured clock value across all pages.
    ApplyRatingDecay {
        /// Stable source identifier.
        source_id: SourceId,
        /// Source lifecycle generation that must still own the retained database.
        lifecycle_generation: u64,
        /// Exact source revision expected by the page read and optional curation transaction.
        expected_revision: u64,
        /// Physical source-root identity expected by the page and optional commit.
        root_identity: RootIdentity,
        /// Caller-assigned maintenance request identifier.
        request_id: u64,
        /// Number of elapsed weeks required for one rating step, from 1 through 52.
        rating_decay_weeks: u16,
        /// Epoch seconds captured once by the maintenance run.
        now_epoch_seconds: i64,
        /// Opaque cursor returned by the preceding page, if any.
        after_cursor: Option<BrowserMetadataCursor>,
    },
    /// Read the last coherent persisted snapshot for one source.
    ReadSnapshot {
        /// Stable source identifier.
        source_id: SourceId,
        /// Optional revision fence required by the caller.
        expected_revision: Option<u64>,
    },
    /// Remove one registered source lifecycle generation from the worker projection.
    Remove {
        /// Stable source identifier.
        source_id: SourceId,
        /// Generation that must still own the source.
        lifecycle_generation: u64,
    },
    /// Close the worker after canceling active audits.
    Shutdown,
}

/// Bounded source-tag query accepted by [`CatalogCommand::RequestTagPage`].
#[derive(Debug)]
pub enum CatalogTagPageQuery {
    /// Return tags assigned to this exact set of source-relative paths.
    ///
    /// An empty set is valid and returns an empty page. Each supplied path is validated for safe
    /// source-relative use before the command enters the worker queue.
    SelectedPaths {
        /// Source-relative paths to inspect.
        relative_paths: Vec<PathBuf>,
    },
    /// Return requested source tags and their assignment counts for this exact set of paths.
    ///
    /// Existing requested ids with no selected-path assignments are returned with count zero;
    /// unknown positive ids are omitted. Paths and ids are canonicalized by the library query
    /// inside one revision-fenced read transaction.
    SelectedTagIds {
        /// Source-relative paths to inspect.
        relative_paths: Vec<PathBuf>,
        /// Positive source-local tag ids to return.
        tag_ids: Vec<i64>,
    },
    /// Return vocabulary tags whose normalized identity starts with this literal prefix.
    VocabularyPrefix {
        /// Literal UTF-8 prefix to match.
        prefix: String,
    },
}

/// Why a lazy tag-page request could not be admitted.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum CatalogTagPageRequestError {
    /// A profile-wide assignment preview exceeded its source-count admission bound.
    #[error("tag-assignment preview contains {actual} sources; maximum is {max}")]
    TooManyPreviewSources {
        /// Maximum admitted source count.
        max: usize,
        /// Supplied source count.
        actual: usize,
    },
    /// The selected-path query exceeded the bounded path-count admission limit.
    #[error("tag-page request contains {actual} paths; maximum is {max}")]
    TooManyPaths {
        /// Maximum admitted path count.
        max: usize,
        /// Supplied path count.
        actual: usize,
    },
    /// The selected-path query exceeded its aggregate raw path-byte limit.
    #[error("tag-page request paths contain {actual} bytes; maximum is {max}")]
    PathBytesTooLarge {
        /// Maximum aggregate raw path bytes.
        max: usize,
        /// Supplied aggregate raw path bytes.
        actual: usize,
    },
    /// The selected-tag query exceeded the bounded tag-id count limit.
    #[error("tag-page request contains {actual} tag ids; maximum is {max}")]
    TooManyTagIds {
        /// Maximum admitted tag-id count.
        max: usize,
        /// Supplied tag-id count.
        actual: usize,
    },
    /// A selected-tag query contained a non-positive source-local tag id.
    #[error("tag-page request tag id {tag_id} is invalid; ids must be positive")]
    InvalidTagId {
        /// Rejected source-local tag id.
        tag_id: i64,
    },
    /// One selected path could not be represented as a safe source-relative path.
    #[error("invalid tag-page path {path}: {reason}")]
    InvalidPath {
        /// Rejected path spelling.
        path: PathBuf,
        /// Validation failure reported by the shared root-relative path type.
        reason: yield_library::sample_sources::reconciliation::RootRelativePathError,
    },
    /// The vocabulary prefix exceeded the bounded UTF-8 byte limit.
    #[error("tag-page prefix is {actual} UTF-8 bytes; maximum is {max}")]
    PrefixTooLong {
        /// Maximum accepted UTF-8 prefix bytes.
        max: usize,
        /// Supplied UTF-8 prefix bytes.
        actual: usize,
    },
    /// The vocabulary prefix contained an embedded NUL.
    #[error("tag-page prefix contains an embedded NUL byte")]
    PrefixContainsNul,
    /// The requested page size was outside the bounded library range.
    #[error("tag-page limit {actual} is outside 1..={max}")]
    InvalidPageLimit {
        /// Maximum accepted page size.
        max: usize,
        /// Supplied page size.
        actual: usize,
    },
}

/// Why a source tag-filter request could not be admitted.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum CatalogTagFilterRequestError {
    /// The request contained more required tags than the bounded library query accepts.
    #[error("tag-filter request contains {actual} tokens; maximum is {max}")]
    TooManyTokens {
        /// Maximum admitted required-token count.
        max: usize,
        /// Supplied required-token count.
        actual: usize,
    },
    /// One required tag exceeded the bounded raw UTF-8 byte limit.
    #[error("tag-filter token is {actual} UTF-8 bytes; maximum is {max}")]
    TokenTooLong {
        /// Maximum admitted raw token bytes.
        max: usize,
        /// Supplied raw token bytes.
        actual: usize,
    },
    /// Aggregate raw required-tag input exceeded the bounded byte limit.
    #[error("tag-filter input is {actual} UTF-8 bytes; maximum is {max}")]
    InputBytesTooLarge {
        /// Maximum aggregate raw input bytes.
        max: usize,
        /// Supplied aggregate raw input bytes.
        actual: usize,
    },
    /// The result mask for the requested manifest would exceed its per-request allocation bound.
    #[error(
        "tag-filter mask for {manifest_len} manifest entries uses {actual_bytes} bytes; maximum is {max_bytes}"
    )]
    MaskTooLarge {
        /// Manifest length used to derive the mask size.
        manifest_len: usize,
        /// Checked mask byte size.
        actual_bytes: usize,
        /// Maximum admitted mask bytes.
        max_bytes: usize,
    },
    /// The requested manifest length could not be converted to a checked mask word count.
    #[error("tag-filter manifest length {manifest_len} cannot be represented safely")]
    ManifestLengthOverflow {
        /// Unrepresentable manifest length supplied by the caller.
        manifest_len: usize,
    },
}

/// Why a bounded source display-label request could not be admitted.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum CatalogDisplayLabelsRequestError {
    /// No source-relative paths were supplied.
    #[error("display-label request is empty")]
    Empty,
    /// The request exceeded the bounded exact-path admission limit.
    #[error("display-label request contains {actual} paths; maximum is {max}")]
    TooManyPaths {
        /// Maximum admitted path count.
        max: usize,
        /// Supplied path count.
        actual: usize,
    },
    /// The request exceeded its aggregate raw plus normalized source-relative path-byte limit.
    #[error("display-label request paths contain {actual} bytes; maximum is {max}")]
    PathBytesTooLarge {
        /// Maximum aggregate raw plus normalized path bytes.
        max: usize,
        /// Supplied aggregate raw plus normalized path bytes.
        actual: usize,
    },
    /// One path could not be represented as a safe source-relative path.
    #[error("invalid display-label path {path}: {reason}")]
    InvalidPath {
        /// Rejected path spelling.
        path: PathBuf,
        /// Validation failure reported by the shared root-relative path type.
        reason: yield_library::sample_sources::reconciliation::RootRelativePathError,
    },
}

/// Why a bounded per-file Curation tag-facts request could not be admitted.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum CatalogCurationTagFactsRequestError {
    /// No source-relative paths were supplied.
    #[error("Curation tag-facts request is empty")]
    Empty,
    /// The request exceeded the bounded exact-path admission limit.
    #[error("Curation tag-facts request contains {actual} paths; maximum is {max}")]
    TooManyPaths {
        /// Maximum admitted path count.
        max: usize,
        /// Supplied path count.
        actual: usize,
    },
    /// The request exceeded its aggregate raw plus normalized path-byte limit.
    #[error("Curation tag-facts paths contain {actual} bytes; maximum is {max}")]
    PathBytesTooLarge {
        /// Maximum aggregate path bytes.
        max: usize,
        /// Supplied aggregate path bytes.
        actual: usize,
    },
    /// One path could not be represented as a safe source-relative path.
    #[error("invalid Curation tag-facts path {path}: {reason}")]
    InvalidPath {
        /// Rejected path spelling.
        path: PathBuf,
        /// Validation failure reported by the shared root-relative path type.
        reason: yield_library::sample_sources::reconciliation::RootRelativePathError,
    },
}

/// Why a lazy WAV metadata request could not be admitted.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum CatalogWavMetadataRequestError {
    /// No source-relative paths were supplied.
    #[error("WAV metadata request is empty")]
    Empty,
    /// The request exceeded the bounded exact-path admission limit.
    #[error("WAV metadata request contains {actual} paths; maximum is {max}")]
    TooManyPaths {
        /// Maximum admitted path count.
        max: usize,
        /// Supplied path count.
        actual: usize,
    },
    /// One path could not be represented as a safe source-relative path.
    #[error("invalid WAV metadata path {path}: {reason}")]
    InvalidPath {
        /// Rejected path spelling.
        path: PathBuf,
        /// Validation failure reported by the shared root-relative path type.
        reason: yield_library::sample_sources::reconciliation::RootRelativePathError,
    },
}

/// Why a rating-decay command could not be admitted.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum CatalogRatingDecayRequestError {
    /// The requested interval is outside the bounded maintenance range.
    #[error("rating-decay interval is {actual} weeks; expected {min}..={max}")]
    InvalidWeeks {
        /// Smallest accepted interval in weeks.
        min: u16,
        /// Largest accepted interval in weeks.
        max: u16,
        /// Supplied interval in weeks.
        actual: u16,
    },
}

/// A bounded admission failure from the catalog command queue.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum CatalogSubmitError {
    /// A feature request exceeds the source/path bounds or has an invalid relative path.
    #[error("invalid bounded feature request")]
    InvalidFeatureRequest,
    /// The worker command queue is full.
    #[error("catalog command queue is full")]
    Full,
    /// The catalog worker has closed or is shutting down.
    #[error("catalog worker is closed")]
    Closed,
    /// A lazy WAV metadata request failed input admission.
    #[error("invalid WAV metadata request: {0}")]
    InvalidWavMetadataRequest(#[from] CatalogWavMetadataRequestError),
    /// A lazy tag-page request failed bounded input admission.
    #[error("invalid tag-page request: {0}")]
    InvalidTagPageRequest(#[from] CatalogTagPageRequestError),
    /// An index page exceeds bounded input admission.
    #[error("invalid index page request: {0}")]
    InvalidIndexPageRequest(#[from] CatalogIndexPageError),
    /// A source tag-filter request failed bounded input admission.
    #[error("invalid tag-filter request: {0}")]
    InvalidTagFilterRequest(#[from] CatalogTagFilterRequestError),
    /// A source display-label request failed bounded input admission.
    #[error("invalid display-label request: {0}")]
    InvalidDisplayLabelsRequest(#[from] CatalogDisplayLabelsRequestError),
    /// A per-file Curation tag-facts request failed bounded input admission.
    #[error("invalid Curation tag-facts request: {0}")]
    InvalidCurationTagFactsRequest(#[from] CatalogCurationTagFactsRequestError),
    /// A durable curation request failed bounded or lifecycle admission.
    #[error("invalid source curation request: {0}")]
    InvalidCurationRequest(#[from] CatalogCurationRequestError),
    /// A rating-decay request failed bounded admission.
    #[error("invalid rating-decay request: {0}")]
    InvalidRatingDecayRequest(#[from] CatalogRatingDecayRequestError),
}

/// Result of trying to cancel one currently executing source audit.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum CatalogAuditCancelError {
    /// The worker has closed or is shutting down.
    #[error("catalog worker is closed")]
    Closed,
    /// The source or lifecycle generation is no longer current.
    #[error("source audit lifecycle is stale")]
    Stale,
    /// No audit is currently executing for this source.
    #[error("source audit is not running")]
    NotRunning,
    /// Cancellation has already been requested for this audit.
    #[error("source audit cancellation is already requested")]
    AlreadyRequested,
}

/// Startup failures for the profile-owned catalog worker.
#[derive(Debug, Error)]
pub enum CatalogStartError {
    /// The global read client belongs to a different profile acquisition.
    #[error("Harvest read client belongs to a different profile owner")]
    HarvestOwnerMismatch,
    /// The supplied profile capability could not be cloned for the worker.
    #[error("could not clone profile ownership for catalog worker: {0}")]
    ProfileOwnership(#[from] ProfileOwnershipError),
    /// The operating system rejected the worker thread.
    #[error("could not start catalog worker: {0}")]
    ThreadSpawn(#[source] std::io::Error),
}

/// A failure emitted for one catalog operation.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum CatalogError {
    /// The profile root or its retained ownership identity failed validation.
    #[error("profile ownership unavailable: {0}")]
    ProfileUnavailable(String),
    /// The physical source root is unavailable for the requested operation.
    #[error("source is unavailable; check the source path: {0}")]
    SourceUnavailable(String),
    /// A source writer or retained source lease currently prevents the operation.
    #[error("source writer conflict: {0}")]
    SourceWriterConflict(String),
    /// The source or lease identity could not be established safely.
    #[error("automatic updates paused; verify the source identity: {0}")]
    SourceIdentityUncertain(String),
    /// The source database namespace or its durable integrity state is uncertain.
    #[error("automatic updates paused; verify the catalog database: {0}")]
    DatabaseIntegrityUncertain(String),
    /// The catalog database reported a bounded busy/locked outcome.
    #[error("catalog database is busy; try again")]
    Busy,
    /// The source root was not a canonical absolute directory.
    #[error("invalid source root {0}")]
    InvalidRoot(PathBuf),
    /// The source root changed identity while an audit was running.
    #[error("source root generation changed for {source_id}: {detail}")]
    StaleRootGeneration {
        /// Source whose root changed.
        source_id: SourceId,
        /// Stable diagnostic from the scanner or identity check.
        detail: String,
    },
    /// A command named a generation that no longer owns the source.
    #[error("stale lifecycle generation for {source_id}: expected {expected}, received {received}")]
    StaleLifecycleGeneration {
        /// Source whose generation was stale.
        source_id: SourceId,
        /// Current registered generation.
        expected: u64,
        /// Generation supplied by the command.
        received: u64,
    },
    /// The source was not registered.
    #[error("source is not registered: {0}")]
    NotRegistered(SourceId),
    /// The requested snapshot revision was not current.
    #[error("catalog snapshot revision mismatch: expected {expected}, actual {actual}")]
    StaleRevision {
        /// Revision required by the caller.
        expected: u64,
        /// Revision observed in the database.
        actual: u64,
    },
    /// The database has no complete authoritative catalog snapshot.
    #[error("catalog snapshot is unavailable until a complete audit commits")]
    SnapshotUnavailable,
    /// An affected-assignment preview has more profile sources than its bounded contract.
    #[error("tag-assignment preview has {actual} sources; maximum is {max}")]
    TagAssignmentPreviewTooManySources {
        /// Maximum registered source count.
        max: usize,
        /// Observed registered source count.
        actual: usize,
    },
    /// The catalog worker does not hold every source in the requested profile set.
    #[error(
        "tag-assignment preview source set changed: {available} catalog sources, {expected} profile sources; refresh and try again"
    )]
    TagAssignmentPreviewIncomplete {
        /// Number of sources in the requested profile set.
        expected: usize,
        /// Number of sources currently registered in the catalog worker.
        available: usize,
    },
    /// An affected-assignment preview exceeded its complete-result bound.
    #[error("tag-assignment preview exceeded its {limit} limit of {max}")]
    TagAssignmentPreviewTooLarge {
        /// Bound that was exceeded.
        limit: &'static str,
        /// Maximum allowed count or byte length.
        max: usize,
    },
    /// A selected-path tag query named a path outside the retained live manifest.
    #[error("tag-page path is not a live source member for {source_id}: {path}")]
    TagPagePathMissing {
        /// Source whose retained manifest was queried.
        source_id: SourceId,
        /// Missing source-relative path.
        path: PathBuf,
    },
    /// A display-label request named a path outside the retained live manifest.
    #[error("display-label path is not a live source member for {source_id}: {path}")]
    DisplayLabelPathMissing {
        /// Source whose retained manifest was queried.
        source_id: SourceId,
        /// Missing source-relative path.
        path: PathBuf,
    },
    /// A Curation tag-facts request named a path outside the retained live manifest.
    #[error("Curation tag-facts path is not a live source member for {source_id}: {path}")]
    CurationTagFactsPathMissing {
        /// Source whose retained manifest was queried.
        source_id: SourceId,
        /// Missing source-relative path.
        path: PathBuf,
    },
    /// A tag-filter result contained a live source path outside the retained manifest snapshot.
    #[error("tag-filter result is not coherent with the retained snapshot for {source_id}")]
    TagFilterSnapshotMismatch {
        /// Source whose retained manifest was queried.
        source_id: SourceId,
        /// Manifest length captured by the request.
        expected_manifest_len: usize,
    },
    /// A source tag-filter request named a manifest length different from the retained snapshot.
    #[error(
        "tag-filter manifest length mismatch: expected {expected}, retained snapshot has {actual}"
    )]
    TagFilterManifestLengthMismatch {
        /// Manifest length supplied by the caller.
        expected: usize,
        /// Manifest length retained by the catalog worker.
        actual: usize,
    },
    /// A compound curation operation named a predecessor that is not the latest full success.
    #[error("curation predecessor operation {request_id} is unavailable for {source_id}")]
    CurationPredecessorUnavailable {
        /// Source whose curation lineage was queried.
        source_id: SourceId,
        /// Predecessor operation identifier supplied by the caller.
        request_id: u64,
    },
    /// A source revision could not advance because it reached the integer limit.
    #[error("source revision cannot advance beyond {0}")]
    CurationRevisionOverflow(u64),
    /// A source-local tag row identifier was not positive.
    #[error("source tag id {tag_id} is invalid; ids must be positive")]
    InvalidTagId {
        /// Invalid source-local tag row identifier.
        tag_id: i64,
    },
    /// A positive source-local tag row identifier was absent from the source dictionary.
    #[error("source tag id {tag_id} does not exist")]
    TagIdNotFound {
        /// Missing source-local tag row identifier.
        tag_id: i64,
    },
    /// The directory-truth projection is not coherent with the manifest revision.
    #[error("catalog directory truth is unavailable or not revision-coherent: {0}")]
    DirectoryTruthUnavailable(String),
    /// A source database operation failed.
    #[error("catalog database operation failed: {0}")]
    Database(String),
    /// The scanner could not complete its authoritative audit.
    #[error("catalog audit failed: {0}")]
    Audit(String),
    /// The scanner committed safe work but did not establish complete source coverage.
    #[error("catalog audit incomplete after source revision {committed_revision}: {detail}")]
    AuditIncomplete {
        /// Last committed source revision, which is not authoritative audit coverage.
        committed_revision: u64,
        /// Diagnostic describing the coverage gap or interrupted checkpoint.
        detail: String,
    },
    /// An audit was canceled before it could publish.
    #[error("catalog audit canceled")]
    Canceled,
}

/// WAV header metadata captured while auditing a catalog manifest.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CatalogWavMetadata {
    /// Number of audio frames in the audited WAV data chunk.
    pub frames: u32,
    /// WAV sample rate in samples per second.
    pub sample_rate: u32,
}

/// One affected source captured at a fixed tag-assignment preview fence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CatalogTagAssignmentPreviewSource {
    /// Stable source identifier.
    pub source_id: SourceId,
    /// Source lifecycle generation at capture, or zero for an inactive read-only source.
    pub lifecycle_generation: u64,
    /// Physical source-root identity at capture.
    pub root_identity: RootIdentity,
    /// Source metadata revision at capture.
    pub revision: u64,
    /// All affected live supported source-relative paths, in binary order.
    pub paths: Vec<PathBuf>,
}

/// Immutable, complete bounded affected-assignment set for one canonical tag label.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CatalogTagAssignmentPreview {
    /// Requested display label.
    pub label: String,
    /// Number of profile sources checked, including those without this tag.
    pub checked_sources: usize,
    /// Affected sources and their exact paths.
    pub affected_sources: Vec<CatalogTagAssignmentPreviewSource>,
    /// Total affected assignments across every checked source.
    pub total_assignments: usize,
}

/// A revision-fenced, authoritative source snapshot.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CatalogSnapshot {
    /// Stable source identifier.
    pub source_id: SourceId,
    /// Physical source-root identity captured by the committed audit.
    pub root_identity: RootIdentity,
    /// Source lifecycle generation that owns this snapshot.
    pub lifecycle_generation: u64,
    /// Generic source revision shared by the manifest and directory truth.
    pub committed_revision: u64,
    /// Active source-directory generation.
    pub directory_generation: u64,
    /// Manifest rows visible at `committed_revision`.
    pub manifest: Vec<SourceManifestEntry>,
    /// Directory rows visible at `committed_revision`.
    pub directories: Vec<SourceDirectoryEntry>,
    /// Optional WAV header metadata keyed by source-relative manifest path.
    pub wav_metadata: BTreeMap<PathBuf, CatalogWavMetadata>,
    /// Revision-fenced browser curation metadata keyed by source-relative manifest path.
    pub curation_metadata: BTreeMap<PathBuf, BrowserFileMetadata>,
}

/// The operation associated with a failed catalog event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CatalogOperation {
    /// Registration or replacement failed.
    Register,
    /// An authoritative audit failed.
    Audit,
    /// A revision-fenced snapshot read failed.
    ReadSnapshot,
    /// Removal failed.
    Remove,
}

/// Describes whether a successful source result can update the current projection.
///
/// Durable curation receipts are still delivered when the source lease becomes stale after a
/// commit, so consumers can account for work that already happened. Such an event is explicitly
/// [`Self::NonProjectable`] and must not be applied as current source projection data.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CatalogPublicationStatus {
    /// The source lease and immutable publication fence were current at publication time.
    Current,
    /// The durable result remains available for terminal accounting but cannot update projection.
    NonProjectable,
}

/// Worker output carrying source identity, lifecycle generation, and revision fences.
#[derive(Debug)]
pub enum CatalogEvent {
    /// One bounded replay transaction and its opaque persisted checkpoint.
    /// No whole-source manifest or metadata hydration accompanies this event.
    ReplayCommitted {
        /// Stable registered source.
        source_id: SourceId,
        /// Retained source lifecycle.
        lifecycle_generation: u64,
        /// Physical root validated by the committing owner.
        root_identity: RootIdentity,
        /// Exact prior projection revision required before applying the delta.
        expected_revision: u64,
        /// Persisted acknowledgement, never a native qualification grant.
        receipt: yield_library::sample_sources::db::DurableReplayReceipt,
        /// Bounded manifest, index and directory changes committed atomically.
        delta: CatalogReplayDelta,
    },
    /// Completion of one source-scoped coherent Harvest mask.
    HarvestFilterCompleted {
        /// Exact pending request and projection binding.
        request: SourceHarvestFilterRequest,
        /// Retained caller cancellation.
        cancellation: HarvestFactsCancellation,
        /// Actual owner-produced mask or bounded fail-closed diagnostic.
        result: Result<CatalogHarvestFilter, HarvestFactsFailure>,
    },
    /// Completion of one bounded exact Harvest query; no mutation or filtering.
    HarvestFactsCompleted {
        /// Exact request and caller projection context.
        request: SourceHarvestFactsRequest,
        /// Explicit cancellation retained through delivery.
        cancellation: HarvestFactsCancellation,
        /// Privately produced facts or a bounded fail-closed diagnostic.
        result: Result<CatalogHarvestFacts, HarvestFactsFailure>,
    },
    /// Collection observation or exact-caller diagnostic; no history admission authority.
    CollectionHistoryCompleted {
        /// Original immutable caller context.
        request: CollectionHistoryRequest,
        /// Retained cancellation context.
        cancellation: CollectionHistoryCancellation,
        /// Sole-owner observation moved without reconstruction.
        result: Result<SourceCollectionHistorySelection, CollectionHistoryFailure>,
    },
    /// Actual complete-owner compound observation; no mutation/admission permission.
    CollectionHistoryGroupCompleted {
        /// Exact original frozen caller context.
        request: CollectionHistoryGroupRequest,
        /// Retained preparation cancellation.
        cancellation: CollectionHistoryCancellation,
        /// Privately constructed owner/delivery observation or truthful refusal.
        result: Result<Arc<CatalogCollectionHistoryGroup>, CollectionHistoryFailure>,
    },
    /// Exact bounded similarity result or truthful failure; no readiness mutation.
    SimilarityCompleted {
        /// Exact captured request, required to match before rendering.
        request: SourceSimilarityRequest,
        /// Cheap delivery/render cancellation fence.
        cancellation: SimilarityCancellation,
        /// Owner-validated existing descriptor result.
        result: Result<SourceSimilarityResult, SimilarityDispatchFailure>,
    },
    /// Automatic background preparation changed how many samples are ready.
    SamplePreparation(SamplePreparationUpdate),
    /// One audited manifest entry acquired its previously deferred scanner digest.
    SourceContentDigestCommitted {
        /// Source lifecycle and previous revision that admitted the write.
        scope: SourceContentDigestScope,
        /// The request that caused the digest to be computed.
        origin: SourceContentDigestOrigin,
        /// New authoritative revision. The directory generation is unchanged.
        committed_revision: u64,
        /// Exact manifest entry with its digest filled in.
        entry: SourceManifestEntry,
    },
    /// A standalone digest request could not enrich the exact Source entry.
    SourceContentDigestFailed {
        /// Original request and correlation.
        request: SourceContentDigestRequest,
        /// Cancellation retained through queued delivery.
        cancellation: FeatureAnalysisCancellation,
        /// Observed refusal.
        error: SourceContentDigestFailure,
    },
    /// Exact owner-validated transient markers or a bounded failure.
    TransientMarkersCompleted {
        /// Original immutable request and caller correlation.
        request: SourceTransientRequest,
        /// Retained cancellation through queued delivery.
        cancellation: FeatureAnalysisCancellation,
        /// Frame-domain result or refusal from the retained Source.
        result: Result<TransientJobOutcome, TransientRequestFailure>,
    },
    /// A tempo read, durable replacement receipt, or truthful refusal.
    PlaymarkTempoCompleted {
        /// Exact request and correlation identity.
        request: SourcePlaymarkTempoRequest,
        /// Retained cancellation can retire the projection while preserving the receipt.
        cancellation: Arc<AtomicBool>,
        /// Whether the result still belongs to a live projection.
        publication: CatalogPublicationStatus,
        /// Read or committed value, with `None` representing an absent record.
        result: Result<Option<SourcePlaymarkTempo>, PlaymarkTempoFailure>,
    },
    /// A grid tempo read, durable replacement receipt, or truthful refusal.
    PlaymarkGridTempoCompleted {
        /// Exact request and correlation identity.
        request: SourcePlaymarkGridTempoRequest,
        /// Retained cancellation can retire the projection while preserving the receipt.
        cancellation: Arc<AtomicBool>,
        /// Whether the result still belongs to a live projection.
        publication: CatalogPublicationStatus,
        /// Read or committed value, with `None` representing an absent record.
        result: Result<Option<SourcePlaymarkGridTempo>, PlaymarkTempoFailure>,
    },
    /// One request's truthful state; ready requires validated durable feature bytes.
    FeatureAnalysisState {
        /// Stable source.
        source_id: SourceId,
        /// Registered source lifecycle.
        lifecycle_generation: u64,
        /// Exact authoritative manifest revision required by this request.
        expected_revision: u64,
        /// Caller identity for late result rejection.
        request_id: u64,
        /// Requested source-relative file.
        relative_path: PathBuf,
        /// Actual owner/job state, without an optimistic feature completion.
        state: FeatureAnalysisState,
    },
    /// Registration completed; a persisted snapshot may follow immediately.
    Registered {
        /// Stable source identifier.
        source_id: SourceId,
        /// Registered lifecycle generation.
        lifecycle_generation: u64,
    },
    /// A coherent snapshot was loaded from the catalog database.
    SnapshotReady {
        /// Revision-fenced catalog snapshot.
        snapshot: CatalogSnapshot,
    },
    /// A complete authoritative audit committed and produced a coherent snapshot.
    AuditCommitted {
        /// Revision-fenced catalog snapshot.
        snapshot: CatalogSnapshot,
    },
    /// An explicit cancellation stopped the current audit before publication.
    AuditCanceled {
        /// Stable source identifier.
        source_id: SourceId,
        /// Source lifecycle generation whose audit was canceled.
        lifecycle_generation: u64,
    },
    /// A bounded exact-path WAV metadata request completed.
    ///
    /// `requested_paths` is the terminal set for this request. Paths absent from `metadata`
    /// were attempted and intentionally omitted by the scanner because they were missing,
    /// malformed, changed, or not WAV files.
    WavMetadataReady {
        /// Stable source identifier.
        source_id: SourceId,
        /// Source lifecycle generation that produced the patch.
        lifecycle_generation: u64,
        /// Physical source-root identity checked by the metadata read.
        root_identity: RootIdentity,
        /// Catalog revision represented by the patch.
        revision: u64,
        /// Caller-assigned request identifier.
        request_id: u64,
        /// Exact paths that reached terminal completion, including omitted paths.
        requested_paths: Vec<PathBuf>,
        /// Successfully parsed WAV metadata keyed by source-relative path.
        metadata: BTreeMap<PathBuf, CatalogWavMetadata>,
    },
    /// A bounded exact-path WAV metadata request failed after admission.
    WavMetadataFailed {
        /// Stable source identifier.
        source_id: SourceId,
        /// Source lifecycle generation associated with the request.
        lifecycle_generation: u64,
        /// Revision required by the request.
        expected_revision: u64,
        /// Caller-assigned request identifier.
        request_id: u64,
        /// Typed failure.
        error: CatalogError,
    },
    /// Bounded retained index facts; no current-scan or reveal authority.
    IndexPageReady {
        /// Stable source identifier.
        source_id: SourceId,
        /// Registered lifecycle.
        lifecycle_generation: u64,
        /// Caller query identity.
        query_id: u64,
        /// Explicit retained/unknown scan completeness.
        completeness: RetainedIndexCompleteness,
        /// Independent revision and lossless retained rows.
        page: CatalogIndexPage,
    },
    /// A bounded index query failed visibly.
    IndexPageFailed {
        /// Stable source identifier.
        source_id: SourceId,
        /// Registered lifecycle.
        lifecycle_generation: u64,
        /// Caller query identity.
        query_id: u64,
        /// Typed failure, without unbounded database diagnostic text.
        error: CatalogIndexPageError,
    },
    /// Held-object inspection or typed failure. Never a qualified native reveal grant.
    IndexInspectionCompleted {
        /// Stable source.
        source_id: SourceId,
        /// Registered lifecycle.
        lifecycle_generation: u64,
        /// Page query identity.
        query_id: u64,
        /// Caller request identity.
        request_id: u64,
        /// Request cancellation fence, also checked at queued delivery.
        cancellation: IndexInspectionCancellation,
        /// Held descriptor custody on success; no target/path dispatch API.
        result: Result<CatalogIndexInspection, SourceIndexInspectionError>,
    },
    /// A bounded source-tag page completed.
    TagPageReady {
        /// Stable source identifier.
        source_id: SourceId,
        /// Source lifecycle generation that produced the page.
        lifecycle_generation: u64,
        /// Physical source-root identity checked by the tag read.
        root_identity: RootIdentity,
        /// Catalog revision represented by the page.
        revision: u64,
        /// Caller-assigned query identifier.
        request_id: u64,
        /// Bounded page of tag rows.
        page: SourceTagPage,
    },
    /// A bounded source-tag page failed after admission.
    TagPageFailed {
        /// Stable source identifier.
        source_id: SourceId,
        /// Source lifecycle generation associated with the request.
        lifecycle_generation: u64,
        /// Revision required by the request.
        expected_revision: u64,
        /// Revision observed before a typed failure, when available.
        observed_revision: Option<u64>,
        /// Caller-assigned query identifier.
        request_id: u64,
        /// Typed failure.
        error: CatalogError,
    },
    /// A bounded source-wide tag-assignment page completed.
    TagAssignmentsReady {
        /// Stable source identifier.
        source_id: SourceId,
        /// Source lifecycle generation that produced the page.
        lifecycle_generation: u64,
        /// Physical source-root identity checked by the read.
        root_identity: RootIdentity,
        /// Catalog revision represented by the page.
        revision: u64,
        /// Caller-assigned query identifier.
        request_id: u64,
        /// Bounded live source-relative paths carrying the tag.
        page: SourceTagAssignmentPage,
    },
    /// A source-wide tag-assignment page failed after admission.
    TagAssignmentsFailed {
        /// Stable source identifier.
        source_id: SourceId,
        /// Source lifecycle generation associated with the request.
        lifecycle_generation: u64,
        /// Revision required by the request.
        expected_revision: u64,
        /// Revision observed before a typed failure, when available.
        observed_revision: Option<u64>,
        /// Caller-assigned query identifier.
        request_id: u64,
        /// Typed failure.
        error: CatalogError,
    },
    /// A complete bounded affected-assignment preview was captured across registered sources.
    TagAssignmentPreviewReady {
        /// Caller-assigned query identifier.
        request_id: u64,
        /// Immutable affected set.
        preview: CatalogTagAssignmentPreview,
    },
    /// An affected-assignment preview could not be completed safely.
    TagAssignmentPreviewFailed {
        /// Caller-assigned query identifier.
        request_id: u64,
        /// Typed failure.
        error: CatalogError,
    },
    /// A bounded source-tag filter completed with a positional match mask.
    TagFilterReady {
        /// Stable source identifier.
        source_id: SourceId,
        /// Source lifecycle generation that produced the mask.
        lifecycle_generation: u64,
        /// Physical source-root identity checked by the tag read.
        root_identity: RootIdentity,
        /// Active directory generation represented by the retained snapshot.
        directory_generation: u64,
        /// Catalog revision represented by the mask.
        revision: u64,
        /// Exact manifest length addressed by `mask`.
        manifest_len: usize,
        /// Caller-assigned query identifier.
        request_id: u64,
        /// One bit per manifest entry, in retained manifest order.
        mask: Vec<u64>,
    },
    /// A bounded source-tag filter failed after admission.
    TagFilterFailed {
        /// Stable source identifier.
        source_id: SourceId,
        /// Source lifecycle generation associated with the request.
        lifecycle_generation: u64,
        /// Revision required by the request.
        expected_revision: u64,
        /// Revision observed before a typed failure, when available.
        observed_revision: Option<u64>,
        /// Caller-assigned query identifier.
        request_id: u64,
        /// Typed failure.
        error: CatalogError,
    },
    /// A bounded source display-label read completed.
    DisplayLabelsReady {
        /// Stable source identifier.
        source_id: SourceId,
        /// Source lifecycle generation that produced the labels.
        lifecycle_generation: u64,
        /// Physical source-root identity checked by the display-label read.
        root_identity: RootIdentity,
        /// Active directory generation represented by the retained snapshot.
        directory_generation: u64,
        /// Catalog revision represented by the labels.
        revision: u64,
        /// Caller-assigned query identifier.
        request_id: u64,
        /// Original exact paths requested by the caller.
        requested_paths: Vec<PathBuf>,
        /// Bounded ordered display-label entries.
        entries: Vec<SourceDisplayLabelEntry>,
    },
    /// A bounded source display-label read failed after admission.
    DisplayLabelsFailed {
        /// Stable source identifier.
        source_id: SourceId,
        /// Source lifecycle generation associated with the request.
        lifecycle_generation: u64,
        /// Revision required by the request.
        expected_revision: u64,
        /// Revision observed before a typed failure, when available.
        observed_revision: Option<u64>,
        /// Caller-assigned query identifier.
        request_id: u64,
        /// Typed failure.
        error: CatalogError,
    },
    /// A bounded per-file Curation tag-facts read completed.
    CurationTagFactsReady {
        /// Stable source identifier.
        source_id: SourceId,
        /// Source lifecycle generation that produced the facts.
        lifecycle_generation: u64,
        /// Physical source-root identity checked by the read.
        root_identity: RootIdentity,
        /// Active directory generation represented by the retained snapshot.
        directory_generation: u64,
        /// Catalog revision represented by the facts.
        revision: u64,
        /// Caller-assigned query identifier.
        request_id: u64,
        /// Original exact paths requested by the caller.
        requested_paths: Vec<PathBuf>,
        /// Bounded ordered facts for each distinct requested path.
        entries: Vec<SourceCurationTagFacts>,
    },
    /// A bounded per-file Curation tag-facts read failed after admission.
    CurationTagFactsFailed {
        /// Stable source identifier.
        source_id: SourceId,
        /// Source lifecycle generation associated with the request.
        lifecycle_generation: u64,
        /// Revision required by the request.
        expected_revision: u64,
        /// Revision observed before a typed failure, when available.
        observed_revision: Option<u64>,
        /// Caller-assigned query identifier.
        request_id: u64,
        /// Typed failure.
        error: CatalogError,
    },
    /// A durable curation batch committed and returned its bounded metadata patch.
    CurationCommitted {
        /// Stable source identifier.
        source_id: SourceId,
        /// Source lifecycle generation that produced the commit.
        lifecycle_generation: u64,
        /// Caller-assigned request identifier.
        request_id: u64,
        /// Opaque library receipt for the exact committed revision and root.
        receipt: SourceCurationCommitReceipt,
        /// Whether the receipt can update the current source projection.
        publication: CatalogPublicationStatus,
    },
    /// A durable curation batch reached a terminal failure without mutating the source.
    CurationFailed {
        /// Stable source identifier.
        source_id: SourceId,
        /// Source lifecycle generation associated with the request.
        lifecycle_generation: u64,
        /// Exact source revision requested by the command.
        expected_revision: u64,
        /// Caller-assigned request identifier.
        request_id: u64,
        /// Typed failure.
        error: CatalogError,
    },
    /// One bounded rating-decay page completed.
    ///
    /// `updated_count` is the number of rows changed in the optional curation commit. A
    /// non-`None` receipt advances `revision` by one; an empty page or a page with no eligible
    /// rows retains `expected_revision`. Continue with `next_cursor` while it is present.
    RatingDecayProgress {
        /// Stable source identifier.
        source_id: SourceId,
        /// Source lifecycle generation that produced the page.
        lifecycle_generation: u64,
        /// Physical source-root identity checked by the page and optional commit.
        root_identity: RootIdentity,
        /// Revision represented by this page outcome.
        revision: u64,
        /// Caller-assigned maintenance request identifier.
        request_id: u64,
        /// Number of metadata rows consumed from this bounded page.
        processed_count: usize,
        /// Number of positive unlocked ratings decayed in this page.
        updated_count: usize,
        /// Cursor for the next bounded page, if more rows remain.
        next_cursor: Option<BrowserMetadataCursor>,
        /// Durable metadata patch when this page committed updates.
        receipt: Option<SourceCurationCommitReceipt>,
        /// Whether this page can update the current source projection.
        publication: CatalogPublicationStatus,
    },
    /// One bounded rating-decay page failed after admission.
    RatingDecayFailed {
        /// Stable source identifier.
        source_id: SourceId,
        /// Source lifecycle generation associated with the request.
        lifecycle_generation: u64,
        /// Exact source revision required by the command.
        expected_revision: u64,
        /// Caller-assigned maintenance request identifier.
        request_id: u64,
        /// Typed failure.
        error: CatalogError,
    },
    /// A bounded compound curation operation reached its one terminal outcome.
    CurationOperationCompleted {
        /// Stable source identifier.
        source_id: SourceId,
        /// Source lifecycle generation associated with the operation.
        lifecycle_generation: u64,
        /// Caller-assigned operation identifier.
        request_id: u64,
        /// Committed prefix and optional failed batch detail.
        outcome: SourceCurationOperationOutcome,
        /// Whether committed receipts can update the current source projection.
        publication: CatalogPublicationStatus,
    },
    /// One source was removed from the active worker projection.
    Removed {
        /// Stable source identifier.
        source_id: SourceId,
        /// Removed lifecycle generation.
        lifecycle_generation: u64,
    },
    /// One command failed while the prior in-memory snapshot remained retained.
    Failed {
        /// Source associated with the operation, when known.
        source_id: Option<SourceId>,
        /// Lifecycle generation associated with the operation, when known.
        lifecycle_generation: Option<u64>,
        /// Failed operation.
        operation: CatalogOperation,
        /// Typed failure.
        error: CatalogError,
    },
    /// The worker has canceled active work and closed.
    Closed,
}

/// One catalog event together with the source-publication fence retained at worker admission.
///
/// Source-scoped successful results carry a fence through queueing and asynchronous browser
/// projection. Consumers may use [`Self::into_parts_if_live`] at a delivery boundary; stale
/// projections are discarded while terminal receipt outcomes are downgraded to
/// [`CatalogPublicationStatus::NonProjectable`] so accounting is preserved.
#[derive(Debug)]
pub struct CatalogDelivery {
    index_query_token: Option<Arc<AtomicBool>>,
    event: CatalogEvent,
    publication_fence: Option<SourcePublicationFence>,
}

impl CatalogDelivery {
    fn new(event: CatalogEvent, publication_fence: Option<SourcePublicationFence>) -> Self {
        Self {
            event,
            publication_fence,
            index_query_token: None,
        }
    }

    fn with_index_query(mut self, token: Option<Arc<AtomicBool>>) -> Self {
        self.index_query_token = token;
        self
    }

    /// Return the event and retained fence when the source generation is still live.
    ///
    /// This performs only the fence's cheap in-memory liveness check. A stale source projection
    /// returns `None`; a stale terminal receipt remains available with its publication status
    /// downgraded to [`CatalogPublicationStatus::NonProjectable`]. The returned fence is useful
    /// to asynchronous background projection, where callers must still run [`SourcePublicationFence::validate`]
    /// before and after slow work.
    pub fn into_parts_if_live(self) -> Option<(CatalogEvent, Option<SourcePublicationFence>)> {
        let CatalogDelivery {
            mut event,
            mut publication_fence,
            index_query_token,
        } = self;
        if index_query_token.is_some_and(|token| token.load(Ordering::Acquire)) {
            return None;
        }
        if let CatalogEvent::HarvestFilterCompleted {
            cancellation,
            result,
            ..
        } = &event
        {
            if cancellation.is_canceled() || result.as_ref().is_ok_and(|mask| !mask.is_live()) {
                return None;
            }
        }
        if let CatalogEvent::HarvestFactsCompleted {
            cancellation,
            result,
            ..
        } = &event
        {
            if cancellation.is_canceled() || result.as_ref().is_ok_and(|facts| !facts.is_live()) {
                return None;
            }
        }
        if let CatalogEvent::IndexInspectionCompleted {
            cancellation,
            result,
            ..
        } = &event
        {
            if cancellation.is_canceled()
                || result
                    .as_ref()
                    .is_ok_and(|inspection| !inspection.is_live())
            {
                return None;
            }
        }
        if matches!(&event, CatalogEvent::SimilarityCompleted { cancellation, .. } if cancellation.is_cancelled())
        {
            return None;
        }
        if matches!(&event,
            CatalogEvent::TransientMarkersCompleted { cancellation, .. }
            | CatalogEvent::SourceContentDigestFailed { cancellation, .. }
            if cancellation.is_cancelled()
        ) {
            return None;
        }
        if let CatalogEvent::PlaymarkTempoCompleted {
            cancellation,
            publication,
            ..
        }
        | CatalogEvent::PlaymarkGridTempoCompleted {
            cancellation,
            publication,
            ..
        } = &mut event
            && cancellation.load(Ordering::Acquire)
        {
            *publication = CatalogPublicationStatus::NonProjectable;
        }
        if let CatalogEvent::CollectionHistoryCompleted {
            cancellation,
            result,
            ..
        } = &mut event
        {
            if cancellation.is_cancelled()
                || publication_fence.as_ref().is_some_and(|f| !f.is_live())
            {
                return None;
            }
            if result
                .as_ref()
                .is_ok_and(|selection| !selection.within_observation_window())
            {
                *result = Err(CollectionHistoryFailure::ObservationExpired);
                publication_fence = None;
            }
        }
        if let CatalogEvent::CollectionHistoryGroupCompleted {
            cancellation,
            result,
            ..
        } = &mut event
        {
            if cancellation.is_cancelled()
                || publication_fence.as_ref().is_some_and(|f| !f.is_live())
            {
                return None;
            }
            if result
                .as_ref()
                .is_ok_and(|group| !group.within_observation_window())
            {
                *result = Err(CollectionHistoryFailure::ObservationExpired);
                publication_fence = None;
            }
        }
        if publication_fence
            .as_ref()
            .is_none_or(SourcePublicationFence::is_live)
        {
            return Some((event, publication_fence));
        }

        let terminal = match &mut event {
            CatalogEvent::CurationCommitted { publication, .. }
            | CatalogEvent::RatingDecayProgress { publication, .. }
            | CatalogEvent::PlaymarkTempoCompleted { publication, .. }
            | CatalogEvent::PlaymarkGridTempoCompleted { publication, .. }
            | CatalogEvent::CurationOperationCompleted { publication, .. } => {
                *publication = CatalogPublicationStatus::NonProjectable;
                true
            }
            _ => false,
        };
        terminal.then_some((event, publication_fence))
    }

    /// Return the event when it can be exposed through the legacy raw-event API.
    ///
    /// This uses the same cheap delivery-boundary check as [`Self::into_parts_if_live`], dropping
    /// stale projections and retaining stale terminal receipts as non-projectable outcomes.
    pub fn into_event_if_live(self) -> Option<CatalogEvent> {
        self.into_parts_if_live().map(|(event, _)| event)
    }
}

struct RegisteredSource<D = CatalogSourceDatabase> {
    collection_history_token: Option<std::sync::Weak<AtomicBool>>,
    replay: Option<replay::ReplayState>,
    root: PathBuf,
    lifecycle_generation: u64,
    database: D,
    publication_fence: SourcePublicationFence,
    known_root_identity: Option<RootIdentity>,
    snapshot: Option<CatalogSnapshot>,
    attempt_token: Option<Arc<AtomicBool>>,
    curation_lineage: Option<CurationLineage>,
    watcher: Option<SourceWatcher>,
    watcher_schedule: WatcherSchedule,
    source_authority: Option<SourceAuthorityRegistration>,
    source_authority_receipt: Option<SourceAuthorityRegistrationReceipt>,
    source_authority_pending: Option<PendingSourceAuthority>,
}

impl<D> RegisteredSource<D> {
    // Move every existing watcher, snapshot, registration and lineage field with the SQL owner.
    // A parked entry has a distinct database type and cannot dereference or call ordinary SQL.
    fn try_map_database<T, E>(
        self,
        convert: impl FnOnce(D) -> Result<T, E>,
    ) -> Result<RegisteredSource<T>, RegisteredSource<E>> {
        let RegisteredSource {
            database,
            collection_history_token,
            replay,
            root,
            lifecycle_generation,
            publication_fence,
            known_root_identity,
            snapshot,
            attempt_token,
            curation_lineage,
            watcher,
            watcher_schedule,
            source_authority,
            source_authority_receipt,
            source_authority_pending,
        } = self;
        match convert(database) {
            Ok(database) => Ok(RegisteredSource {
                database,
                collection_history_token,
                replay,
                root,
                lifecycle_generation,
                publication_fence,
                known_root_identity,
                snapshot,
                attempt_token,
                curation_lineage,
                watcher,
                watcher_schedule,
                source_authority,
                source_authority_receipt,
                source_authority_pending,
            }),
            Err(database) => Err(RegisteredSource {
                database,
                collection_history_token,
                replay,
                root,
                lifecycle_generation,
                publication_fence,
                known_root_identity,
                snapshot,
                attempt_token,
                curation_lineage,
                watcher,
                watcher_schedule,
                source_authority,
                source_authority_receipt,
                source_authority_pending,
            }),
        }
    }
}

/// Transitional catalog adapter that retains the one writable source owner.
/// Existing catalog reads and unrelated mutation routes continue to borrow its
/// database; full-scan admission validates through the writer itself.
struct CatalogSourceDatabase {
    writer: SourceWriter,
}

impl CatalogSourceDatabase {
    fn new(
        database: SourceDatabase,
        source_id: SourceId,
        lifecycle_generation: u64,
    ) -> Result<Self, SourceWriterError> {
        Ok(Self {
            writer: SourceWriter::new_for_scan(database, source_id, lifecycle_generation)?,
        })
    }

    fn into_database(self) -> SourceDatabase {
        self.writer.into_catalog_database()
    }
}

impl Deref for CatalogSourceDatabase {
    type Target = SourceDatabase;

    fn deref(&self) -> &Self::Target {
        self.writer.catalog_database()
    }
}

struct PendingSourceAuthority {
    authority: SourceAuthorityRegistration,
    result: Option<OperationJournalRequest<SourceAuthorityRegistrationReceipt>>,
    reason: String,
}

/// A catalog-owned retry capsule for a source lease that has already retired.
///
/// This deliberately retains only the journal receipt, the sealed source-owner acknowledgement,
/// and one bounded journal result handle. It never retains a source database, source guard, root
/// descriptor, or other physical authority after the source lease has been consumed.
struct PendingSourceFinalization {
    receipt: SourceAuthorityRegistrationReceipt,
    acknowledgement: SourceAuthorityRetirementAck,
    result: Option<OperationJournalRequest<()>>,
    reason: String,
}

enum RetireSourceOutcome<D = CatalogSourceDatabase> {
    Removed,
    Retained {
        source: RegisteredSource<D>,
        reason: String,
    },
    FinalizationPending {
        reason: String,
    },
    Unresolved {
        reason: String,
    },
}

struct DesiredSource {
    lifecycle_generation: u64,
    active: bool,
    attempt_token: Option<Arc<AtomicBool>>,
    last_curation_request_id: Option<u64>,
}

#[derive(Clone, Copy)]
struct CurationLineage {
    last_terminal_request_id: u64,
    last_success_revision: Option<u64>,
}

struct AdmissionState {
    retained_harvest: harvest_facts::filter::lifetime::RetainedMasks,
    source_wal: source_wal_preparation::Control,
    source_wal_inbox: Option<yield_library::sample_sources::wal_transport::SourceWalTransportInbox>,
    queued_commands: usize,
    #[cfg(feature = "test-support")]
    compound_batch_fault: Option<test_support::CompoundBatchFault>,
    #[cfg(feature = "test-support")]
    worker_panic: Option<Arc<test_support::WorkerPanicState>>,
    feature_analysis_metrics: FeatureAnalysisMetrics,
    command_metrics: command_metrics::CommandMetrics,
    prepare_samples: bool,
    prepare_samples_first: Option<SourceId>,
    shutdown: bool,
    closed: bool,
    event_budget: usize,
    curation_payload_bytes: usize,
    curation_update_count: usize,
    tag_page_input_bytes: usize,
    tag_read_payload_bytes: usize,
    sources: HashMap<SourceId, DesiredSource>,
    active_audits: HashMap<SourceId, (u64, Arc<AtomicBool>)>,
    active_transient: Option<(SourceId, FeatureAnalysisCancellation)>,
    active_playmark_tempo: Option<(SourceId, Arc<AtomicBool>)>,
    index_queries: HashMap<SourceId, (u64, u64, Arc<AtomicBool>)>,
    index_inspections: HashMap<SourceId, IndexInspectionCancellation>,
}

impl AdmissionState {
    fn new() -> Self {
        let (source_wal, source_wal_inbox) = source_wal_preparation::Control::channel();
        Self {
            #[cfg(feature = "test-support")]
            compound_batch_fault: None,
            #[cfg(feature = "test-support")]
            worker_panic: None,
            retained_harvest: Default::default(),
            source_wal,
            source_wal_inbox: Some(source_wal_inbox),
            queued_commands: 0,
            command_metrics: command_metrics::CommandMetrics::new(),
            feature_analysis_metrics: FeatureAnalysisMetrics::default(),
            prepare_samples: false,
            prepare_samples_first: None,
            shutdown: false,
            closed: false,
            event_budget: 1,
            curation_payload_bytes: 0,
            curation_update_count: 0,
            tag_page_input_bytes: 0,
            tag_read_payload_bytes: 0,
            sources: HashMap::new(),
            active_audits: HashMap::new(),
            active_transient: None,
            active_playmark_tempo: None,
            index_queries: HashMap::new(),
            index_inspections: HashMap::new(),
        }
    }

    fn cancel_active_file_requests(&mut self, source: &SourceId) {
        if self
            .active_transient
            .as_ref()
            .is_some_and(|(id, _)| id == source)
            && let Some((_, cancellation)) = self.active_transient.take()
        {
            cancellation.cancel();
        }
        if self
            .active_playmark_tempo
            .as_ref()
            .is_some_and(|(id, _)| id == source)
            && let Some((_, cancellation)) = self.active_playmark_tempo.take()
        {
            cancellation.store(true, Ordering::Release);
        }
    }

    fn invalidate_all(&mut self) {
        self.retained_harvest.cancel_all();
        if let Some((_, cancellation)) = self.active_transient.take() {
            cancellation.cancel();
        }
        if let Some((_, cancellation)) = self.active_playmark_tempo.take() {
            cancellation.store(true, Ordering::Release);
        }
        #[cfg(feature = "test-support")]
        {
            self.compound_batch_fault = None;
        }
        for (_, cancellation) in self.index_inspections.drain() {
            cancellation.cancel();
        }
        self.active_audits.clear();
        for (_, _, token) in self.index_queries.drain().map(|(_, query)| query) {
            token.store(true, Ordering::Release);
        }
        for source in self.sources.values_mut() {
            if let Some(token) = source.attempt_token.take() {
                token.store(true, Ordering::Release);
            }
            source.active = false;
        }
    }
}

struct EventQueue {
    events: VecDeque<QueuedEvent>,
    closed: bool,
}

struct QueuedEvent {
    index_query_token: Option<Arc<AtomicBool>>,
    event: CatalogEvent,
    publication_fence: Option<SourcePublicationFence>,
    curation_payload_bytes: usize,
    curation_update_count: usize,
    tag_read_payload_bytes: usize,
}

struct CommandInputReservation<'a> {
    admission: &'a Arc<Mutex<AdmissionState>>,
    bytes: usize,
}

impl Drop for CommandInputReservation<'_> {
    fn drop(&mut self) {
        if self.bytes == 0 {
            return;
        }
        let mut admission = self
            .admission
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        admission.tag_page_input_bytes = admission.tag_page_input_bytes.saturating_sub(self.bytes);
    }
}

struct EventHub {
    queue: Mutex<EventQueue>,
    wake: Condvar,
}

impl EventHub {
    fn new() -> Self {
        Self {
            queue: Mutex::new(EventQueue {
                events: VecDeque::new(),
                closed: false,
            }),
            wake: Condvar::new(),
        }
    }

    #[cfg(test)]
    fn send(
        &self,
        event: CatalogEvent,
        curation_payload_bytes: usize,
        curation_update_count: usize,
        tag_read_payload_bytes: usize,
    ) -> bool {
        self.send_with_fence(
            event,
            None,
            curation_payload_bytes,
            curation_update_count,
            tag_read_payload_bytes,
        )
    }

    fn send_with_fence(
        &self,
        event: CatalogEvent,
        publication_fence: Option<SourcePublicationFence>,
        curation_payload_bytes: usize,
        curation_update_count: usize,
        tag_read_payload_bytes: usize,
    ) -> bool {
        let mut queue = self
            .queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if queue.closed || queue.events.len() >= EVENT_CAPACITY {
            return false;
        }
        queue.events.push_back(QueuedEvent {
            index_query_token: None,
            event,
            publication_fence,
            curation_payload_bytes,
            curation_update_count,
            tag_read_payload_bytes,
        });
        self.wake.notify_one();
        true
    }

    fn send_index_page(
        &self,
        event: CatalogEvent,
        fence: SourcePublicationFence,
        query_token: Arc<AtomicBool>,
        payload_bytes: usize,
    ) -> bool {
        let mut queue = self
            .queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if queue.closed || queue.events.len() >= EVENT_CAPACITY {
            return false;
        }
        queue.events.push_back(QueuedEvent {
            event,
            publication_fence: Some(fence),
            index_query_token: Some(query_token),
            curation_payload_bytes: 0,
            curation_update_count: 0,
            tag_read_payload_bytes: payload_bytes,
        });
        self.wake.notify_one();
        true
    }

    fn send_closed(&self) -> bool {
        let mut queue = self
            .queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if queue.closed || queue.events.len() >= EVENT_CAPACITY {
            return false;
        }
        queue.events.push_back(QueuedEvent {
            index_query_token: None,
            event: CatalogEvent::Closed,
            publication_fence: None,
            curation_payload_bytes: 0,
            curation_update_count: 0,
            tag_read_payload_bytes: 0,
        });
        queue.closed = true;
        self.wake.notify_all();
        true
    }

    #[cfg(test)]
    fn try_recv(&self) -> Result<(CatalogEvent, usize, usize, usize), TryRecvError> {
        loop {
            let (delivery, curation_payload_bytes, curation_update_count, tag_read_payload_bytes) =
                self.try_recv_delivery()?;
            if let Some(event) = delivery.into_event_if_live() {
                return Ok((
                    event,
                    curation_payload_bytes,
                    curation_update_count,
                    tag_read_payload_bytes,
                ));
            }
        }
    }

    fn try_recv_delivery(&self) -> Result<(CatalogDelivery, usize, usize, usize), TryRecvError> {
        let mut queue = self
            .queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(event) = queue.events.pop_front() {
            return Ok((
                CatalogDelivery::new(event.event, event.publication_fence)
                    .with_index_query(event.index_query_token),
                event.curation_payload_bytes,
                event.curation_update_count,
                event.tag_read_payload_bytes,
            ));
        }
        if queue.closed {
            Err(TryRecvError::Disconnected)
        } else {
            Err(TryRecvError::Empty)
        }
    }

    fn recv_delivery_timeout(
        &self,
        timeout: Duration,
    ) -> Result<(CatalogDelivery, usize, usize, usize), mpsc::RecvTimeoutError> {
        let mut queue = self
            .queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(event) = queue.events.pop_front() {
            return Ok((
                CatalogDelivery::new(event.event, event.publication_fence)
                    .with_index_query(event.index_query_token),
                event.curation_payload_bytes,
                event.curation_update_count,
                event.tag_read_payload_bytes,
            ));
        }
        if queue.closed {
            return Err(mpsc::RecvTimeoutError::Disconnected);
        }
        let (mut queue, wait) = self
            .wake
            .wait_timeout(queue, timeout)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(event) = queue.events.pop_front() {
            return Ok((
                CatalogDelivery::new(event.event, event.publication_fence)
                    .with_index_query(event.index_query_token),
                event.curation_payload_bytes,
                event.curation_update_count,
                event.tag_read_payload_bytes,
            ));
        }
        if queue.closed {
            Err(mpsc::RecvTimeoutError::Disconnected)
        } else if wait.timed_out() {
            Err(mpsc::RecvTimeoutError::Timeout)
        } else {
            // A spurious wakeup is reported as a bounded timeout; callers already poll again.
            Err(mpsc::RecvTimeoutError::Timeout)
        }
    }
}

struct EventReservation<'a> {
    hub: &'a EventHub,
    admission: &'a Arc<Mutex<AdmissionState>>,
    remaining: usize,
    curation_payload_bytes: usize,
    curation_update_count: usize,
    tag_read_payload_bytes: usize,
}

impl EventReservation<'_> {
    fn publish(&mut self, event: CatalogEvent) {
        self.publish_with_fence(event, None);
    }

    fn publish_with_fence(
        &mut self,
        event: CatalogEvent,
        publication_fence: Option<SourcePublicationFence>,
    ) {
        assert!(
            self.hub.send_with_fence(
                event,
                publication_fence,
                self.curation_payload_bytes,
                self.curation_update_count,
                self.tag_read_payload_bytes,
            ),
            "catalog event capacity accounting invariant violated"
        );
        self.remaining = self.remaining.saturating_sub(1);
        self.curation_payload_bytes = 0;
        self.curation_update_count = 0;
        self.tag_read_payload_bytes = 0;
    }

    fn finish(self) {
        if self.remaining == 0
            && self.curation_payload_bytes == 0
            && self.curation_update_count == 0
            && self.tag_read_payload_bytes == 0
        {
            return;
        }
        let mut state = self
            .admission
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.event_budget = state.event_budget.saturating_sub(self.remaining);
        state.curation_payload_bytes = state
            .curation_payload_bytes
            .saturating_sub(self.curation_payload_bytes);
        state.curation_update_count = state
            .curation_update_count
            .saturating_sub(self.curation_update_count);
        state.tag_read_payload_bytes = state
            .tag_read_payload_bytes
            .saturating_sub(self.tag_read_payload_bytes);
    }
}

impl<'a> EventReservation<'a> {
    fn split_read_event(&mut self, bytes: usize) -> Self {
        assert!(self.remaining > 0 && self.tag_read_payload_bytes >= bytes);
        self.remaining -= 1;
        self.tag_read_payload_bytes -= bytes;
        Self {
            hub: self.hub,
            admission: self.admission,
            remaining: 1,
            curation_payload_bytes: 0,
            curation_update_count: 0,
            tag_read_payload_bytes: bytes,
        }
    }
}

fn validate_command(command: &CatalogCommand) -> Result<(), CatalogSubmitError> {
    match command {
        CatalogCommand::RequestSimilarity { .. }
        | CatalogCommand::RequestTransientMarkers { .. }
        | CatalogCommand::RequestSourceContentDigest { .. }
        | CatalogCommand::PlaymarkTempo { .. }
        | CatalogCommand::PlaymarkGridTempo { .. }
        | CatalogCommand::RequestCollectionHistory { .. }
        | CatalogCommand::RequestCollectionHistoryGroup { .. } => {}
        CatalogCommand::RequestFeatureAnalysis {
            source_id,
            relative_path,
            ..
        } => {
            if source_id.as_str().len() > 256
                || relative_path.to_str().is_none_or(|p| p.len() > 1024)
                || RootRelativePath::try_from_path(relative_path.clone()).is_err()
            {
                return Err(CatalogSubmitError::InvalidFeatureRequest);
            }
        }
        CatalogCommand::RequestIndexInspection { handle, .. } => {
            if handle.input_bytes() > SOURCE_INDEX_PAGE_MAX_ENTRIES * 1024 {
                return Err(CatalogIndexPageError::InputTooLarge.into());
            }
        }
        CatalogCommand::RequestIndexPage {
            source_id,
            after_cursor,
            page_limit,
            ..
        } => {
            index_pages::validate_request(source_id, after_cursor.as_ref(), *page_limit)?;
        }
        CatalogCommand::RequestWavMetadata { relative_paths, .. } => {
            if relative_paths.is_empty() {
                return Err(CatalogSubmitError::InvalidWavMetadataRequest(
                    CatalogWavMetadataRequestError::Empty,
                ));
            }
            if relative_paths.len() > MAX_WAV_METADATA_REQUEST_PATHS {
                return Err(CatalogSubmitError::InvalidWavMetadataRequest(
                    CatalogWavMetadataRequestError::TooManyPaths {
                        max: MAX_WAV_METADATA_REQUEST_PATHS,
                        actual: relative_paths.len(),
                    },
                ));
            }
            for path in relative_paths {
                if let Err(reason) = RootRelativePath::try_from_path(path.clone()) {
                    return Err(CatalogSubmitError::InvalidWavMetadataRequest(
                        CatalogWavMetadataRequestError::InvalidPath {
                            path: path.clone(),
                            reason,
                        },
                    ));
                }
            }
        }
        CatalogCommand::RequestTagPage {
            query, page_limit, ..
        } => validate_tag_page_request(query, *page_limit)?,
        CatalogCommand::RequestTagAssignments {
            label, page_limit, ..
        } => validate_tag_assignment_request(label, *page_limit)?,
        CatalogCommand::RequestTagAssignmentPreview {
            label,
            expected_source_ids,
            ..
        } => {
            validate_tag_assignment_request(label, SOURCE_TAG_PAGE_MAX_PAGE_SIZE)?;
            if expected_source_ids.len() > MAX_TAG_ASSIGNMENT_PREVIEW_SOURCES {
                return Err(CatalogSubmitError::InvalidTagPageRequest(
                    CatalogTagPageRequestError::TooManyPreviewSources {
                        max: MAX_TAG_ASSIGNMENT_PREVIEW_SOURCES,
                        actual: expected_source_ids.len(),
                    },
                ));
            }
        }
        CatalogCommand::RequestTagFilter {
            expected_manifest_len,
            required_tags,
            ..
        } => validate_tag_filter_request(*expected_manifest_len, required_tags)?,
        CatalogCommand::RequestDisplayLabels { relative_paths, .. } => {
            validate_display_labels_request(relative_paths)?
        }
        CatalogCommand::RequestCurationTagFacts { relative_paths, .. } => {
            validate_curation_tag_facts_request(relative_paths)?
        }
        CatalogCommand::ApplyRatingDecay {
            rating_decay_weeks, ..
        } => rating_decay::validate_request(*rating_decay_weeks)
            .map_err(CatalogSubmitError::InvalidRatingDecayRequest)?,
        _ => {}
    }
    Ok(())
}

fn validate_tag_filter_request(
    expected_manifest_len: usize,
    required_tags: &[String],
) -> Result<(), CatalogSubmitError> {
    if required_tags.len() > yield_library::sample_sources::SOURCE_TAG_FILTER_MAX_TAGS {
        return Err(CatalogSubmitError::InvalidTagFilterRequest(
            CatalogTagFilterRequestError::TooManyTokens {
                max: yield_library::sample_sources::SOURCE_TAG_FILTER_MAX_TAGS,
                actual: required_tags.len(),
            },
        ));
    }
    let mut input_bytes = 0usize;
    for required_tag in required_tags {
        let actual = required_tag.len();
        if actual > yield_library::sample_sources::SOURCE_TAG_FILTER_MAX_TOKEN_BYTES {
            return Err(CatalogSubmitError::InvalidTagFilterRequest(
                CatalogTagFilterRequestError::TokenTooLong {
                    max: yield_library::sample_sources::SOURCE_TAG_FILTER_MAX_TOKEN_BYTES,
                    actual,
                },
            ));
        }
        input_bytes = input_bytes.saturating_add(actual);
        if input_bytes > yield_library::sample_sources::SOURCE_TAG_FILTER_MAX_INPUT_BYTES {
            return Err(CatalogSubmitError::InvalidTagFilterRequest(
                CatalogTagFilterRequestError::InputBytesTooLarge {
                    max: yield_library::sample_sources::SOURCE_TAG_FILTER_MAX_INPUT_BYTES,
                    actual: input_bytes,
                },
            ));
        }
    }
    checked_tag_filter_mask_words(expected_manifest_len)
        .map(|_| ())
        .map_err(CatalogSubmitError::InvalidTagFilterRequest)
}

fn validate_display_labels_request(relative_paths: &[PathBuf]) -> Result<(), CatalogSubmitError> {
    if relative_paths.is_empty() {
        return Err(CatalogSubmitError::InvalidDisplayLabelsRequest(
            CatalogDisplayLabelsRequestError::Empty,
        ));
    }
    if relative_paths.len() > yield_library::sample_sources::SOURCE_DISPLAY_LABEL_MAX_PATHS {
        return Err(CatalogSubmitError::InvalidDisplayLabelsRequest(
            CatalogDisplayLabelsRequestError::TooManyPaths {
                max: yield_library::sample_sources::SOURCE_DISPLAY_LABEL_MAX_PATHS,
                actual: relative_paths.len(),
            },
        ));
    }
    let raw_path_bytes = relative_paths.iter().fold(0usize, |total, path| {
        total.saturating_add(encoded_path_len(path))
    });
    if raw_path_bytes > yield_library::sample_sources::SOURCE_DISPLAY_LABEL_MAX_PATH_BYTES {
        return Err(CatalogSubmitError::InvalidDisplayLabelsRequest(
            CatalogDisplayLabelsRequestError::PathBytesTooLarge {
                max: yield_library::sample_sources::SOURCE_DISPLAY_LABEL_MAX_PATH_BYTES,
                actual: raw_path_bytes,
            },
        ));
    }
    for path in relative_paths {
        if let Err(reason) = RootRelativePath::try_from_path(path.clone()) {
            return Err(CatalogSubmitError::InvalidDisplayLabelsRequest(
                CatalogDisplayLabelsRequestError::InvalidPath {
                    path: path.clone(),
                    reason,
                },
            ));
        }
    }
    let normalized_path_bytes = relative_paths.iter().fold(0usize, |total, path| {
        total.saturating_add(normalized_relative_path_len(path))
    });
    let path_bytes = raw_path_bytes.saturating_add(normalized_path_bytes);
    if path_bytes > yield_library::sample_sources::SOURCE_DISPLAY_LABEL_MAX_PATH_BYTES {
        return Err(CatalogSubmitError::InvalidDisplayLabelsRequest(
            CatalogDisplayLabelsRequestError::PathBytesTooLarge {
                max: yield_library::sample_sources::SOURCE_DISPLAY_LABEL_MAX_PATH_BYTES,
                actual: path_bytes,
            },
        ));
    }
    Ok(())
}

fn validate_curation_tag_facts_request(
    relative_paths: &[PathBuf],
) -> Result<(), CatalogSubmitError> {
    if relative_paths.is_empty() {
        return Err(CatalogSubmitError::InvalidCurationTagFactsRequest(
            CatalogCurationTagFactsRequestError::Empty,
        ));
    }
    if relative_paths.len() > yield_library::sample_sources::SOURCE_CURATION_TAG_FACTS_MAX_PATHS {
        return Err(CatalogSubmitError::InvalidCurationTagFactsRequest(
            CatalogCurationTagFactsRequestError::TooManyPaths {
                max: yield_library::sample_sources::SOURCE_CURATION_TAG_FACTS_MAX_PATHS,
                actual: relative_paths.len(),
            },
        ));
    }
    let raw_path_bytes = relative_paths.iter().fold(0usize, |total, path| {
        total.saturating_add(encoded_path_len(path))
    });
    if raw_path_bytes > MAX_CURATION_TAG_FACTS_PATH_BYTES {
        return Err(CatalogSubmitError::InvalidCurationTagFactsRequest(
            CatalogCurationTagFactsRequestError::PathBytesTooLarge {
                max: MAX_CURATION_TAG_FACTS_PATH_BYTES,
                actual: raw_path_bytes,
            },
        ));
    }
    for path in relative_paths {
        if let Err(reason) = RootRelativePath::try_from_path(path.clone()) {
            return Err(CatalogSubmitError::InvalidCurationTagFactsRequest(
                CatalogCurationTagFactsRequestError::InvalidPath {
                    path: path.clone(),
                    reason,
                },
            ));
        }
    }
    let normalized_path_bytes = relative_paths.iter().fold(0usize, |total, path| {
        total.saturating_add(normalized_relative_path_len(path))
    });
    let path_bytes = raw_path_bytes.saturating_add(normalized_path_bytes);
    if path_bytes > MAX_CURATION_TAG_FACTS_PATH_BYTES {
        return Err(CatalogSubmitError::InvalidCurationTagFactsRequest(
            CatalogCurationTagFactsRequestError::PathBytesTooLarge {
                max: MAX_CURATION_TAG_FACTS_PATH_BYTES,
                actual: path_bytes,
            },
        ));
    }
    Ok(())
}

fn normalized_relative_path_len(path: &Path) -> usize {
    let mut bytes = 0usize;
    let mut has_component = false;
    for component in path.components() {
        let Component::Normal(part) = component else {
            continue;
        };
        if has_component {
            bytes = bytes.saturating_add(1);
        }
        bytes = bytes.saturating_add(part.as_encoded_bytes().len());
        has_component = true;
    }
    bytes
}

fn checked_tag_filter_mask_words(
    expected_manifest_len: usize,
) -> Result<usize, CatalogTagFilterRequestError> {
    let words = expected_manifest_len
        .checked_add(63)
        .map(|rounded| rounded / 64)
        .ok_or_else(|| CatalogTagFilterRequestError::ManifestLengthOverflow {
            manifest_len: expected_manifest_len,
        })?;
    let actual_bytes = words.checked_mul(std::mem::size_of::<u64>()).ok_or(
        CatalogTagFilterRequestError::ManifestLengthOverflow {
            manifest_len: expected_manifest_len,
        },
    )?;
    if actual_bytes > MAX_TAG_FILTER_MASK_BYTES {
        return Err(CatalogTagFilterRequestError::MaskTooLarge {
            manifest_len: expected_manifest_len,
            actual_bytes,
            max_bytes: MAX_TAG_FILTER_MASK_BYTES,
        });
    }
    Ok(words)
}

fn validate_tag_page_request(
    query: &CatalogTagPageQuery,
    page_limit: usize,
) -> Result<(), CatalogSubmitError> {
    if !(1..=SOURCE_TAG_PAGE_MAX_PAGE_SIZE).contains(&page_limit) {
        return Err(CatalogSubmitError::InvalidTagPageRequest(
            CatalogTagPageRequestError::InvalidPageLimit {
                max: SOURCE_TAG_PAGE_MAX_PAGE_SIZE,
                actual: page_limit,
            },
        ));
    }
    match query {
        CatalogTagPageQuery::SelectedPaths { relative_paths } => {
            validate_tag_page_paths(relative_paths)?;
        }
        CatalogTagPageQuery::SelectedTagIds {
            relative_paths,
            tag_ids,
        } => {
            if tag_ids.len() > yield_library::sample_sources::SOURCE_TAG_PAGE_MAX_TAG_IDS {
                return Err(CatalogSubmitError::InvalidTagPageRequest(
                    CatalogTagPageRequestError::TooManyTagIds {
                        max: yield_library::sample_sources::SOURCE_TAG_PAGE_MAX_TAG_IDS,
                        actual: tag_ids.len(),
                    },
                ));
            }
            if let Some(tag_id) = tag_ids.iter().copied().find(|tag_id| *tag_id <= 0) {
                return Err(CatalogSubmitError::InvalidTagPageRequest(
                    CatalogTagPageRequestError::InvalidTagId { tag_id },
                ));
            }
            validate_tag_page_paths(relative_paths)?;
        }
        CatalogTagPageQuery::VocabularyPrefix { prefix } => {
            if prefix.len() > SOURCE_TAG_PAGE_MAX_PREFIX_BYTES {
                return Err(CatalogSubmitError::InvalidTagPageRequest(
                    CatalogTagPageRequestError::PrefixTooLong {
                        max: SOURCE_TAG_PAGE_MAX_PREFIX_BYTES,
                        actual: prefix.len(),
                    },
                ));
            }
            if prefix.contains('\0') {
                return Err(CatalogSubmitError::InvalidTagPageRequest(
                    CatalogTagPageRequestError::PrefixContainsNul,
                ));
            }
        }
    }
    Ok(())
}

fn validate_tag_assignment_request(
    label: &str,
    page_limit: usize,
) -> Result<(), CatalogSubmitError> {
    if !(1..=SOURCE_TAG_PAGE_MAX_PAGE_SIZE).contains(&page_limit) {
        return Err(CatalogSubmitError::InvalidTagPageRequest(
            CatalogTagPageRequestError::InvalidPageLimit {
                max: SOURCE_TAG_PAGE_MAX_PAGE_SIZE,
                actual: page_limit,
            },
        ));
    }
    if label.len() > SOURCE_TAG_PAGE_MAX_PREFIX_BYTES {
        return Err(CatalogSubmitError::InvalidTagPageRequest(
            CatalogTagPageRequestError::PrefixTooLong {
                max: SOURCE_TAG_PAGE_MAX_PREFIX_BYTES,
                actual: label.len(),
            },
        ));
    }
    if label.contains('\0') {
        return Err(CatalogSubmitError::InvalidTagPageRequest(
            CatalogTagPageRequestError::PrefixContainsNul,
        ));
    }
    Ok(())
}

fn validate_tag_page_paths(relative_paths: &[PathBuf]) -> Result<(), CatalogSubmitError> {
    if relative_paths.len() > SOURCE_TAG_PAGE_MAX_PATHS {
        return Err(CatalogSubmitError::InvalidTagPageRequest(
            CatalogTagPageRequestError::TooManyPaths {
                max: SOURCE_TAG_PAGE_MAX_PATHS,
                actual: relative_paths.len(),
            },
        ));
    }
    let path_bytes = relative_paths.iter().fold(0usize, |total, path| {
        total.saturating_add(encoded_path_len(path))
    });
    if path_bytes > SOURCE_TAG_PAGE_MAX_PATH_BYTES {
        return Err(CatalogSubmitError::InvalidTagPageRequest(
            CatalogTagPageRequestError::PathBytesTooLarge {
                max: SOURCE_TAG_PAGE_MAX_PATH_BYTES,
                actual: path_bytes,
            },
        ));
    }
    for path in relative_paths {
        if let Err(reason) = RootRelativePath::try_from_path(path.clone()) {
            return Err(CatalogSubmitError::InvalidTagPageRequest(
                CatalogTagPageRequestError::InvalidPath {
                    path: path.clone(),
                    reason,
                },
            ));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn encoded_path_len(path: &Path) -> usize {
    use std::os::unix::ffi::OsStrExt;

    path.as_os_str().as_bytes().len()
}

#[cfg(not(unix))]
fn encoded_path_len(path: &Path) -> usize {
    path.to_string_lossy().len()
}

fn command_event_budget(command: &CatalogCommand) -> usize {
    match command {
        CatalogCommand::RequestFeatureAnalysis { .. } => 6,
        CatalogCommand::RequestTransientMarkers { request, .. } => request.event_budget(),
        CatalogCommand::ConsumeReplay { .. } => 0,

        CatalogCommand::Register { .. } | CatalogCommand::RegisterVerified { .. } => 2,
        CatalogCommand::RequestAudit { .. }
        | CatalogCommand::RequestCollectionHistory { .. }
        | CatalogCommand::RequestCollectionHistoryGroup { .. }
        | CatalogCommand::RequestSimilarity { .. }
        | CatalogCommand::RequestSourceContentDigest { .. }
        | CatalogCommand::PlaymarkTempo { .. }
        | CatalogCommand::PlaymarkGridTempo { .. }
        | CatalogCommand::RequestWavMetadata { .. }
        | CatalogCommand::RequestIndexPage { .. }
        | CatalogCommand::RequestIndexInspection { .. }
        | CatalogCommand::RequestTagPage { .. }
        | CatalogCommand::RequestTagAssignments { .. }
        | CatalogCommand::RequestTagAssignmentPreview { .. }
        | CatalogCommand::RequestTagFilter { .. }
        | CatalogCommand::RequestDisplayLabels { .. }
        | CatalogCommand::RequestCurationTagFacts { .. }
        | CatalogCommand::RequestHarvestFilter { .. }
        | CatalogCommand::RequestHarvestFacts { .. }
        | CatalogCommand::ApplyCuration { .. }
        | CatalogCommand::ApplyCurationOperation { .. }
        | CatalogCommand::ApplyPreparedCollectionOperation { .. }
        | CatalogCommand::ApplyRatingDecay { .. }
        | CatalogCommand::ReadSnapshot { .. }
        | CatalogCommand::Remove { .. }
        | CatalogCommand::Shutdown => 1,
    }
}

fn command_curation_payload_bytes(command: &CatalogCommand) -> usize {
    match command {
        CatalogCommand::ApplyCuration {
            root_identity,
            updates,
            ..
        } => curation::operation_payload_bytes(root_identity, std::slice::from_ref(updates)),
        CatalogCommand::ApplyCurationOperation {
            root_identity,
            batches,
            ..
        } => curation::operation_payload_bytes(root_identity, batches),
        CatalogCommand::ApplyPreparedCollectionOperation { operation } => operation
            .group()
            .source_observation()
            .charged_bytes()
            .saturating_mul(2),
        CatalogCommand::ApplyRatingDecay { root_identity, .. } => {
            rating_decay::command_payload_bytes(root_identity)
        }
        _ => 0,
    }
}

fn command_curation_update_count(command: &CatalogCommand) -> usize {
    match command {
        CatalogCommand::ApplyCurationOperation { batches, .. } => {
            batches.iter().map(Vec::len).sum()
        }
        CatalogCommand::ApplyPreparedCollectionOperation { operation } => {
            operation.group().source_observation().changes().len()
        }
        CatalogCommand::ApplyRatingDecay { .. } => rating_decay::PAGE_SIZE,
        _ => 0,
    }
}

fn command_tag_page_input_bytes(command: &CatalogCommand) -> usize {
    match command {
        CatalogCommand::RequestHarvestFilter { request, .. } => request.input_bytes(),
        CatalogCommand::RequestHarvestFacts { request, .. } => request.input_bytes(),
        CatalogCommand::RequestCollectionHistory { request, .. } => request.input_bytes(),
        CatalogCommand::RequestCollectionHistoryGroup { request, .. } => request.input_bytes(),
        CatalogCommand::RequestSimilarity { request, .. } => request.input_bytes(),
        CatalogCommand::RequestTransientMarkers { request, .. } => request.input_bytes(),
        CatalogCommand::RequestSourceContentDigest { request, .. } => request.input_bytes(),
        CatalogCommand::PlaymarkTempo { request, .. } => request.input_bytes(),
        CatalogCommand::PlaymarkGridTempo { request, .. } => request.input_bytes(),
        CatalogCommand::ConsumeReplay { submission } => submission.input_bytes(),
        CatalogCommand::RequestIndexInspection { handle, .. } => handle.input_bytes(),
        CatalogCommand::RequestIndexPage {
            source_id,
            after_cursor,
            ..
        } => source_id.as_str().len().saturating_add(
            after_cursor
                .as_ref()
                .map_or(0, CatalogIndexPageCursor::input_bytes),
        ),
        CatalogCommand::RequestTagPage { query, .. } => match query {
            CatalogTagPageQuery::SelectedPaths { relative_paths } => {
                selected_paths_input_bytes(relative_paths)
            }
            CatalogTagPageQuery::SelectedTagIds {
                relative_paths,
                tag_ids,
            } => selected_paths_input_bytes(relative_paths)
                .saturating_add(tag_ids.len().saturating_mul(std::mem::size_of::<i64>())),
            CatalogTagPageQuery::VocabularyPrefix { .. } => 0,
        },
        CatalogCommand::RequestTagAssignments { label, .. } => label.len(),
        CatalogCommand::RequestTagAssignmentPreview {
            label,
            expected_source_ids,
            ..
        } => label
            .len()
            .saturating_add(
                expected_source_ids
                    .len()
                    .saturating_mul(std::mem::size_of::<SourceId>()),
            )
            .saturating_add(
                expected_source_ids
                    .iter()
                    .map(|id| id.as_str().len())
                    .sum::<usize>(),
            ),
        CatalogCommand::RequestTagFilter { required_tags, .. } => {
            let raw_bytes = required_tags
                .iter()
                .fold(0usize, |total, tag| total.saturating_add(tag.len()));
            raw_bytes.saturating_add(
                required_tags
                    .len()
                    .saturating_mul(std::mem::size_of::<String>()),
            )
        }
        CatalogCommand::RequestDisplayLabels { relative_paths, .. } => {
            selected_paths_input_bytes(relative_paths)
        }
        CatalogCommand::RequestCurationTagFacts { relative_paths, .. } => {
            selected_paths_input_bytes(relative_paths)
        }
        _ => 0,
    }
}

fn selected_paths_input_bytes(relative_paths: &[PathBuf]) -> usize {
    let raw_bytes = relative_paths.iter().fold(0usize, |total, path| {
        total.saturating_add(encoded_path_len(path))
    });
    raw_bytes.saturating_add(
        relative_paths
            .len()
            .saturating_mul(std::mem::size_of::<PathBuf>()),
    )
}

fn command_tag_read_payload_bytes(command: &CatalogCommand) -> Result<usize, CatalogSubmitError> {
    match command {
        CatalogCommand::RequestHarvestFilter { request, .. } => {
            Ok(request.entry_count().div_ceil(64) * 8 + harvest_facts::MAX_RESULT_BYTES)
        }
        CatalogCommand::RequestHarvestFacts { .. } => Ok(harvest_facts::MAX_RESULT_BYTES),
        CatalogCommand::RequestCollectionHistory { .. } => Ok(history_selection::MAX_RESULT_BYTES),
        CatalogCommand::RequestCollectionHistoryGroup { request, .. } => {
            Ok(request.charged_bytes())
        }
        CatalogCommand::RequestSimilarity { .. } => Ok(similarity_dispatch::MAX_RESULT_BYTES),
        CatalogCommand::RequestTransientMarkers { request, .. } => Ok(request.result_bytes()),
        CatalogCommand::RequestSourceContentDigest { .. } => Ok(source_content_digest::EVENT_BYTES),
        CatalogCommand::PlaymarkTempo { request, .. } => {
            Ok(request.input_bytes() + std::mem::size_of::<CatalogEvent>())
        }
        CatalogCommand::PlaymarkGridTempo { request, .. } => {
            Ok(request.input_bytes() + std::mem::size_of::<CatalogEvent>())
        }
        CatalogCommand::RequestIndexPage { .. } | CatalogCommand::RequestIndexInspection { .. } => {
            Ok(MAX_INDEX_PAGE_PAYLOAD_BYTES)
        }
        CatalogCommand::RequestTagFilter {
            expected_manifest_len,
            ..
        } => {
            let words = checked_tag_filter_mask_words(*expected_manifest_len)
                .map_err(CatalogSubmitError::InvalidTagFilterRequest)?;
            Ok(words
                .saturating_mul(std::mem::size_of::<u64>())
                .saturating_add(TAG_FILTER_PAYLOAD_METADATA_BYTES))
        }
        CatalogCommand::RequestTagAssignments { .. } => Ok(
            yield_library::sample_sources::SOURCE_TAG_ASSIGNMENT_MAX_PAGE_BYTES
                .saturating_add(SOURCE_TAG_PAGE_MAX_PAGE_SIZE * std::mem::size_of::<PathBuf>()),
        ),
        CatalogCommand::RequestTagAssignmentPreview { .. } => Ok(MAX_TAG_ASSIGNMENT_PREVIEW_BYTES
            .saturating_add(MAX_TAG_ASSIGNMENT_PREVIEW_PATHS * std::mem::size_of::<PathBuf>())
            .saturating_add(MAX_TAG_ASSIGNMENT_PREVIEW_SOURCES * 1024)),
        CatalogCommand::RequestDisplayLabels { .. } => Ok(MAX_DISPLAY_LABEL_PAYLOAD_BYTES),
        CatalogCommand::RequestCurationTagFacts { .. } => Ok(MAX_CURATION_TAG_FACTS_PAYLOAD_BYTES),
        _ => Ok(0),
    }
}

#[derive(Clone)]
enum AdmissionAction {
    Register {
        source_id: SourceId,
        lifecycle_generation: u64,
    },
    RequestAudit {
        source_id: SourceId,
    },
    RequestWavMetadata,
    RequestIndexInspection {
        handle: CatalogIndexEntryHandle,
        cancellation: IndexInspectionCancellation,
    },
    RequestTagPage,
    RequestIndexPage {
        source_id: SourceId,
        lifecycle_generation: u64,
        query_id: u64,
    },
    RequestTagFilter,
    RequestDisplayLabels,
    RequestCurationTagFacts,
    ApplyCuration,
    ApplyCurationOperation {
        source_id: SourceId,
        request_id: u64,
    },
    ApplyRatingDecay,
    ReadSnapshot,
    Remove {
        source_id: SourceId,
        lifecycle_generation: u64,
    },
    Shutdown,
}

fn admission_action(command: &CatalogCommand) -> AdmissionAction {
    match command {
        CatalogCommand::ConsumeReplay { .. } => AdmissionAction::ReadSnapshot,
        CatalogCommand::Register {
            source_id,
            lifecycle_generation,
            ..
        }
        | CatalogCommand::RegisterVerified {
            source_id,
            lifecycle_generation,
            ..
        } => AdmissionAction::Register {
            source_id: source_id.clone(),
            lifecycle_generation: *lifecycle_generation,
        },
        CatalogCommand::RequestAudit { source_id, .. } => AdmissionAction::RequestAudit {
            source_id: source_id.clone(),
        },
        CatalogCommand::RequestIndexInspection {
            handle,
            cancellation,
            ..
        } => AdmissionAction::RequestIndexInspection {
            handle: handle.clone(),
            cancellation: cancellation.clone(),
        },
        CatalogCommand::RequestWavMetadata { .. }
        | CatalogCommand::RequestFeatureAnalysis { .. }
        | CatalogCommand::RequestTransientMarkers { .. }
        | CatalogCommand::RequestSourceContentDigest { .. }
        | CatalogCommand::PlaymarkTempo { .. }
        | CatalogCommand::PlaymarkGridTempo { .. }
        | CatalogCommand::RequestCollectionHistory { .. }
        | CatalogCommand::RequestCollectionHistoryGroup { .. }
        | CatalogCommand::RequestSimilarity { .. } => AdmissionAction::RequestWavMetadata,
        CatalogCommand::RequestIndexPage {
            source_id,
            lifecycle_generation,
            query_id,
            ..
        } => AdmissionAction::RequestIndexPage {
            source_id: source_id.clone(),
            lifecycle_generation: *lifecycle_generation,
            query_id: *query_id,
        },
        CatalogCommand::RequestTagPage { .. } => AdmissionAction::RequestTagPage,
        CatalogCommand::RequestTagAssignments { .. } => AdmissionAction::RequestTagPage,
        CatalogCommand::RequestTagAssignmentPreview { .. } => AdmissionAction::RequestTagPage,
        CatalogCommand::RequestTagFilter { .. } => AdmissionAction::RequestTagFilter,
        CatalogCommand::RequestDisplayLabels { .. } => AdmissionAction::RequestDisplayLabels,
        CatalogCommand::RequestCurationTagFacts { .. }
        | CatalogCommand::RequestHarvestFilter { .. }
        | CatalogCommand::RequestHarvestFacts { .. } => AdmissionAction::RequestCurationTagFacts,
        CatalogCommand::ApplyPreparedCollectionOperation { operation } => {
            AdmissionAction::ApplyCurationOperation {
                source_id: operation
                    .group()
                    .source_observation()
                    .revision()
                    .source_id()
                    .clone(),
                request_id: operation.request_id(),
            }
        }
        CatalogCommand::ApplyCuration { .. } => AdmissionAction::ApplyCuration,
        CatalogCommand::ApplyCurationOperation {
            source_id,
            request_id,
            ..
        } => AdmissionAction::ApplyCurationOperation {
            source_id: source_id.clone(),
            request_id: *request_id,
        },
        CatalogCommand::ApplyRatingDecay { .. } => AdmissionAction::ApplyRatingDecay,
        CatalogCommand::ReadSnapshot { .. } => AdmissionAction::ReadSnapshot,
        CatalogCommand::Remove {
            source_id,
            lifecycle_generation,
        } => AdmissionAction::Remove {
            source_id: source_id.clone(),
            lifecycle_generation: *lifecycle_generation,
        },
        CatalogCommand::Shutdown => AdmissionAction::Shutdown,
    }
}

fn apply_admission_action(state: &mut AdmissionState, action: AdmissionAction) {
    match action {
        AdmissionAction::RequestIndexInspection {
            handle,
            cancellation,
        } => {
            let current =
                state
                    .index_queries
                    .get(&handle.source_id)
                    .is_some_and(|(g, q, token)| {
                        *g == handle.lifecycle_generation
                            && *q == handle.query_id
                            && Arc::ptr_eq(token, &handle.query_token)
                            && !token.load(Ordering::Acquire)
                    });
            if current {
                if let Some(old) = state
                    .index_inspections
                    .insert(handle.source_id, cancellation)
                {
                    old.cancel();
                }
            } else {
                cancellation.cancel();
            }
        }
        AdmissionAction::RequestIndexPage {
            source_id,
            lifecycle_generation,
            query_id,
        } => {
            if state.sources.get(&source_id).is_some_and(|source| {
                source.active && source.lifecycle_generation == lifecycle_generation
            }) {
                let same =
                    state
                        .index_queries
                        .get(&source_id)
                        .is_some_and(|(generation, id, _)| {
                            *generation == lifecycle_generation && *id == query_id
                        });
                if !same {
                    if let Some(cancellation) = state.index_inspections.remove(&source_id) {
                        cancellation.cancel();
                    }
                    if let Some((_, _, token)) = state.index_queries.remove(&source_id) {
                        token.store(true, Ordering::Release);
                    }
                    state.index_queries.insert(
                        source_id,
                        (
                            lifecycle_generation,
                            query_id,
                            Arc::new(AtomicBool::new(false)),
                        ),
                    );
                }
            }
        }
        AdmissionAction::Register {
            source_id,
            lifecycle_generation,
        } => {
            let replace = state
                .sources
                .get(&source_id)
                .is_none_or(|source| lifecycle_generation > source.lifecycle_generation);
            if replace {
                state.retained_harvest.cancel_source(&source_id);
                state.cancel_active_file_requests(&source_id);
                #[cfg(feature = "test-support")]
                test_support::clear_source(state, &source_id);
                state.active_audits.remove(&source_id);
                if let Some(cancellation) = state.index_inspections.remove(&source_id) {
                    cancellation.cancel();
                }
                if let Some((_, _, token)) = state.index_queries.remove(&source_id) {
                    token.store(true, Ordering::Release);
                }
                if let Some(previous) = state.sources.get_mut(&source_id)
                    && let Some(token) = previous.attempt_token.take()
                {
                    token.store(true, Ordering::Release);
                }
                state.sources.insert(
                    source_id,
                    DesiredSource {
                        lifecycle_generation,
                        active: true,
                        attempt_token: None,
                        last_curation_request_id: None,
                    },
                );
            }
        }
        AdmissionAction::Remove {
            source_id,
            lifecycle_generation,
        } => {
            let replace = state
                .sources
                .get(&source_id)
                .is_none_or(|source| lifecycle_generation >= source.lifecycle_generation);
            if replace {
                state.retained_harvest.cancel_source(&source_id);
                state.cancel_active_file_requests(&source_id);
                #[cfg(feature = "test-support")]
                test_support::clear_source(state, &source_id);
                state.active_audits.remove(&source_id);
                if let Some(cancellation) = state.index_inspections.remove(&source_id) {
                    cancellation.cancel();
                }
                if let Some((_, _, token)) = state.index_queries.remove(&source_id) {
                    token.store(true, Ordering::Release);
                }
                if let Some(previous) = state.sources.get_mut(&source_id)
                    && let Some(token) = previous.attempt_token.take()
                {
                    token.store(true, Ordering::Release);
                }
                state.sources.insert(
                    source_id,
                    DesiredSource {
                        lifecycle_generation,
                        active: false,
                        attempt_token: None,
                        last_curation_request_id: None,
                    },
                );
            }
        }
        AdmissionAction::Shutdown => {
            state.shutdown = true;
            state.invalidate_all();
        }
        AdmissionAction::RequestAudit { source_id } => {
            state.retained_harvest.cancel_source(&source_id);
            state.cancel_active_file_requests(&source_id);
            if let Some(cancellation) = state.index_inspections.remove(&source_id) {
                cancellation.cancel();
            }
            if let Some((_, _, token)) = state.index_queries.remove(&source_id) {
                token.store(true, Ordering::Release);
            }
        }
        AdmissionAction::RequestWavMetadata
        | AdmissionAction::RequestTagPage
        | AdmissionAction::RequestTagFilter
        | AdmissionAction::RequestDisplayLabels
        | AdmissionAction::RequestCurationTagFacts
        | AdmissionAction::ApplyCuration
        | AdmissionAction::ApplyRatingDecay
        | AdmissionAction::ReadSnapshot => {}
        AdmissionAction::ApplyCurationOperation {
            source_id,
            request_id,
        } => {
            if let Some(source) = state.sources.get_mut(&source_id) {
                source.last_curation_request_id = Some(request_id);
            }
        }
    }
}

fn admission_state<T>(
    admission: &Arc<Mutex<AdmissionState>>,
    read: impl FnOnce(&AdmissionState) -> T,
) -> T {
    let state = admission
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    read(&state)
}

fn begin_source_attempt(
    admission: &Arc<Mutex<AdmissionState>>,
    source_id: &SourceId,
    lifecycle_generation: u64,
) -> Option<Arc<AtomicBool>> {
    begin_attempt(admission, source_id, lifecycle_generation, false)
}

// Ordinary read attempts still supersede one another. Only the explicitly retained Harvest
// mask survives a different read: it remains fenced to its real source and global generation.
fn begin_source_read_attempt(
    admission: &Arc<Mutex<AdmissionState>>,
    source_id: &SourceId,
    lifecycle_generation: u64,
) -> Option<Arc<AtomicBool>> {
    begin_attempt(admission, source_id, lifecycle_generation, true)
}

fn begin_attempt(
    admission: &Arc<Mutex<AdmissionState>>,
    source_id: &SourceId,
    lifecycle_generation: u64,
    read_only: bool,
) -> Option<Arc<AtomicBool>> {
    let mut state = admission.lock().unwrap_or_else(|p| p.into_inner());
    if state.shutdown || state.closed {
        return None;
    }
    let source = state.sources.get(source_id)?;
    if !source.active || source.lifecycle_generation != lifecycle_generation {
        return None;
    }
    let preserve_previous = read_only
        && source.attempt_token.as_ref().is_some_and(|token| {
            state
                .retained_harvest
                .owns(source_id, lifecycle_generation, token)
        });
    if !read_only {
        state.retained_harvest.cancel_source(source_id);
    }
    let source = state.sources.get_mut(source_id)?;
    if let Some(previous) = source.attempt_token.take()
        && !preserve_previous
    {
        previous.store(true, Ordering::Release);
    }
    let token = Arc::new(AtomicBool::new(false));
    source.attempt_token = Some(Arc::clone(&token));
    Some(token)
}

fn finish_audit_attempt(
    admission: &Arc<Mutex<AdmissionState>>,
    source_id: &SourceId,
    token: &Arc<AtomicBool>,
) -> bool {
    let mut state = admission
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if state
        .active_audits
        .get(source_id)
        .is_some_and(|(_, active)| Arc::ptr_eq(active, token))
    {
        state.active_audits.remove(source_id);
        token.load(Ordering::Acquire)
    } else {
        false
    }
}

fn publication_is_current(
    admission: &Arc<Mutex<AdmissionState>>,
    source_id: &SourceId,
    lifecycle_generation: u64,
    token: Option<&Arc<AtomicBool>>,
) -> bool {
    admission_state(admission, |state| {
        publication_is_current_state(state, source_id, lifecycle_generation, token)
    })
}

fn publication_is_current_state(
    state: &AdmissionState,
    source_id: &SourceId,
    lifecycle_generation: u64,
    token: Option<&Arc<AtomicBool>>,
) -> bool {
    if state.shutdown || state.closed {
        return false;
    }
    let Some(source) = state.sources.get(source_id) else {
        return false;
    };
    if !source.active || source.lifecycle_generation != lifecycle_generation {
        return false;
    }
    match token {
        Some(expected) => source.attempt_token.as_ref().is_some_and(|current| {
            Arc::ptr_eq(expected, current) && !expected.load(Ordering::Acquire)
        }),
        None => true,
    }
}

fn publish_if_current(
    admission: &Arc<Mutex<AdmissionState>>,
    reservation: &mut EventReservation<'_>,
    source_id: &SourceId,
    lifecycle_generation: u64,
    token: Option<&Arc<AtomicBool>>,
    event: CatalogEvent,
) -> bool {
    let state = admission
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !publication_is_current_state(&state, source_id, lifecycle_generation, token) {
        return false;
    }
    reservation.publish(event);
    true
}

pub(crate) fn publish_source_if_current(
    admission: &Arc<Mutex<AdmissionState>>,
    reservation: &mut EventReservation<'_>,
    source_id: &SourceId,
    lifecycle_generation: u64,
    token: Option<&Arc<AtomicBool>>,
    source: &RegisteredSource,
    event: CatalogEvent,
) -> bool {
    if !publication_is_current(admission, source_id, lifecycle_generation, token) {
        return false;
    }
    // The fence validation intentionally happens outside the admission mutex: it may borrow the
    // retained lease control connection. Recheck lifecycle admission immediately before sending
    // so a source switch or cancellation cannot turn the validated result into current output.
    if source.publication_fence.validate().is_err() {
        return false;
    }
    let state = admission
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !publication_is_current_state(&state, source_id, lifecycle_generation, token) {
        return false;
    }
    reservation.publish_with_fence(event, Some(source.publication_fence.clone()));
    true
}

pub(crate) fn publish_source_receipt(
    admission: &Arc<Mutex<AdmissionState>>,
    reservation: &mut EventReservation<'_>,
    source_id: &SourceId,
    lifecycle_generation: u64,
    token: Option<&Arc<AtomicBool>>,
    source: Option<&RegisteredSource>,
    event: impl FnOnce(CatalogPublicationStatus) -> CatalogEvent,
) -> bool {
    let mut publication = CatalogPublicationStatus::NonProjectable;
    let publication_fence = source.map(|source| source.publication_fence.clone());
    if let Some(source) = source.filter(|source| {
        source.lifecycle_generation == lifecycle_generation
            && publication_is_current(admission, source_id, lifecycle_generation, token)
    }) {
        if source.publication_fence.validate().is_ok() {
            publication = CatalogPublicationStatus::Current;
        }
    }
    let state = admission
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !publication_is_current_state(&state, source_id, lifecycle_generation, token) {
        publication = CatalogPublicationStatus::NonProjectable;
    }
    reservation.publish_with_fence(event(publication), publication_fence);
    true
}

fn publish_removal_if_current(
    admission: &Arc<Mutex<AdmissionState>>,
    reservation: &mut EventReservation<'_>,
    source_id: &SourceId,
    lifecycle_generation: u64,
) -> bool {
    let state = admission
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let current = !state.shutdown
        && !state.closed
        && state.sources.get(source_id).is_some_and(|source| {
            !source.active && source.lifecycle_generation == lifecycle_generation
        });
    if !current {
        return false;
    }
    reservation.publish(CatalogEvent::Removed {
        source_id: source_id.clone(),
        lifecycle_generation,
    });
    true
}

struct QueuedCatalogCommand {
    command: CatalogCommand,
    sent_at: Instant,
}

/// Profile-owned catalog worker handle.
pub struct CatalogService {
    commands: SyncSender<QueuedCatalogCommand>,
    events: Arc<EventHub>,
    admission: Arc<Mutex<AdmissionState>>,
    worker: Mutex<WorkerJoinState>,
}

impl CatalogService {
    /// Start a catalog worker using a clone of an already-acquired profile capability.
    pub fn start(profile_guard: &WritableProfileGuard) -> Result<Self, CatalogStartError> {
        #[cfg(test)]
        {
            Self::start_inner(profile_guard, None, None, WatcherMode::Detached)
        }
        #[cfg(not(test))]
        {
            Self::start_inner(profile_guard, None, None, WatcherMode::runtime())
        }
    }

    /// Start a catalog worker with the profile-owned journal client used for source capacity
    /// registration and explicit source retirement. The journal client is cloneable state only;
    /// its worker retains the SQLite owner and never receives a source connection or lease.
    pub fn start_with_journal(
        profile_guard: &WritableProfileGuard,
        journal: OperationJournalClient,
    ) -> Result<Self, CatalogStartError> {
        #[cfg(test)]
        {
            Self::start_inner(profile_guard, None, Some(journal), WatcherMode::Detached)
        }
        #[cfg(not(test))]
        {
            Self::start_inner(profile_guard, None, Some(journal), WatcherMode::runtime())
        }
    }

    #[cfg(test)]
    fn start_with_test_gate(
        profile_guard: &WritableProfileGuard,
    ) -> Result<(Self, Arc<CatalogTestGate>), CatalogStartError> {
        let test_gate = Arc::new(CatalogTestGate::new());
        let service = Self::start_inner(
            profile_guard,
            Some(Arc::clone(&test_gate)),
            None,
            WatcherMode::Detached,
        )?;
        Ok((service, test_gate))
    }

    fn start_inner(
        profile_guard: &WritableProfileGuard,
        test_gate: Option<Arc<CatalogTestGate>>,
        journal: Option<OperationJournalClient>,
        watcher_mode: WatcherMode,
    ) -> Result<Self, CatalogStartError> {
        Self::start_inner_with_harvest(profile_guard, test_gate, journal, watcher_mode, None)
    }

    /// Start the catalog with the actual profile global read client and optional journal owner.
    /// The cloneable client owns no SQLite connection, writer or profile lock.
    pub fn start_with_profile_owners(
        profile_guard: &WritableProfileGuard,
        journal: Option<OperationJournalClient>,
        harvest: HarvestFactsClient,
    ) -> Result<Self, CatalogStartError> {
        if harvest.acquisition_id().as_str() != profile_guard.owner_identity() {
            return Err(CatalogStartError::HarvestOwnerMismatch);
        }
        #[cfg(test)]
        let mode = WatcherMode::Detached;
        #[cfg(not(test))]
        let mode = WatcherMode::runtime();
        Self::start_inner_with_harvest(profile_guard, None, journal, mode, Some(harvest))
    }

    fn start_inner_with_harvest(
        profile_guard: &WritableProfileGuard,
        test_gate: Option<Arc<CatalogTestGate>>,
        journal: Option<OperationJournalClient>,
        watcher_mode: WatcherMode,
        harvest: Option<HarvestFactsClient>,
    ) -> Result<Self, CatalogStartError> {
        Self::start_configured(
            profile_guard,
            test_gate,
            journal,
            watcher_mode,
            harvest,
            None,
        )
    }

    fn start_configured(
        profile_guard: &WritableProfileGuard,
        test_gate: Option<Arc<CatalogTestGate>>,
        journal: Option<OperationJournalClient>,
        watcher_mode: WatcherMode,
        harvest: Option<HarvestFactsClient>,
        watcher_executable: Option<PathBuf>,
    ) -> Result<Self, CatalogStartError> {
        let worker_profile_guard = profile_guard.try_clone()?;
        let (commands, command_rx) = mpsc::sync_channel(COMMAND_CAPACITY);
        let events = Arc::new(EventHub::new());
        let worker_events = Arc::clone(&events);
        let admission = Arc::new(Mutex::new(AdmissionState::new()));
        let worker_admission = Arc::clone(&admission);
        let worker_test_gate = test_gate;
        let worker_journal = journal;
        let worker = thread::Builder::new()
            .name(String::from("yield-catalog"))
            .spawn(move || {
                run_worker(
                    worker_profile_guard,
                    command_rx,
                    worker_events,
                    worker_admission,
                    worker_test_gate,
                    worker_journal,
                    watcher_mode,
                    harvest,
                    watcher_executable,
                )
            })
            .map_err(CatalogStartError::ThreadSpawn)?;

        Ok(Self {
            commands,
            events,
            admission,
            worker: Mutex::new(WorkerJoinState::new(Some(worker))),
        })
    }

    /// Keep every registered Source prepared in the background: hash and analyze whatever its
    /// audited files still lack, now and after each later change. Progress arrives as
    /// [`CatalogEvent::SamplePreparation`]. Other Sources use only capacity that `first` leaves
    /// free.
    pub fn enable_sample_preparation(&self, first: Option<SourceId>) {
        let mut state = self
            .admission
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.prepare_samples = true;
        state.prepare_samples_first = first;
    }

    /// Submit one typed operation without waiting for the worker.
    pub fn submit(&self, command: CatalogCommand) -> Result<(), CatalogSubmitError> {
        let started = Instant::now();
        let mut admission = self
            .admission
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let gate_wait = started.elapsed();
        let result = self.submit_locked(command, &mut admission);
        admission.command_metrics.submission(&result, gate_wait);
        result
    }

    /// Observe fixed-size command metrics without waiting for an admission lock.
    ///
    /// Returns `None` while admission is busy. The snapshot grants no source/effect authority and
    /// reports boundary crossings, not successful work or exact channel occupancy.
    pub fn try_command_metrics(&self) -> Option<CatalogCommandMetrics> {
        match self.admission.try_lock() {
            Ok(state) => Some(state.command_metrics.snapshot()),
            Err(std::sync::TryLockError::Poisoned(error)) => {
                Some(error.into_inner().command_metrics.snapshot())
            }
            Err(std::sync::TryLockError::WouldBlock) => None,
        }
    }

    /// Copy fixed feature worker diagnostics without waiting, SQL or lease renewal.
    /// Returns None while admission is busy; producer enqueue is not UI confirmation.
    pub fn try_feature_analysis_metrics(&self) -> Option<FeatureAnalysisMetrics> {
        match self.admission.try_lock() {
            Ok(state) => Some(state.feature_analysis_metrics),
            Err(std::sync::TryLockError::Poisoned(error)) => {
                Some(error.into_inner().feature_analysis_metrics)
            }
            Err(std::sync::TryLockError::WouldBlock) => None,
        }
    }

    fn submit_locked(
        &self,
        command: CatalogCommand,
        admission: &mut AdmissionState,
    ) -> Result<(), CatalogSubmitError> {
        if admission.closed || admission.shutdown {
            return Err(CatalogSubmitError::Closed);
        }
        validate_command(&command)?;
        if admission.queued_commands >= COMMAND_CAPACITY {
            return Err(CatalogSubmitError::Full);
        }
        // Validate variable inputs before cloning identifiers into admission actions.
        let action = admission_action(&command);
        curation::validate_submission(&command, &admission)
            .map_err(CatalogSubmitError::InvalidCurationRequest)?;
        let event_budget = command_event_budget(&command);
        if admission.event_budget.saturating_add(event_budget) > EVENT_CAPACITY {
            return Err(CatalogSubmitError::Full);
        }
        let curation_payload_bytes = command_curation_payload_bytes(&command);
        let curation_update_count = command_curation_update_count(&command);
        let tag_page_input_bytes = command_tag_page_input_bytes(&command);
        let tag_read_payload_bytes = command_tag_read_payload_bytes(&command)?;
        if admission
            .tag_page_input_bytes
            .saturating_add(tag_page_input_bytes)
            > MAX_TAG_PAGE_INPUT_BYTES
        {
            return Err(CatalogSubmitError::Full);
        }
        if admission
            .curation_update_count
            .saturating_add(curation_update_count)
            > MAX_CURATION_OPERATION_UPDATES
        {
            return Err(CatalogSubmitError::Full);
        }
        if admission
            .curation_payload_bytes
            .saturating_add(curation_payload_bytes)
            > MAX_CURATION_OPERATION_RECEIPT_BYTES
        {
            return Err(CatalogSubmitError::Full);
        }
        if admission
            .tag_read_payload_bytes
            .saturating_add(tag_read_payload_bytes)
            > MAX_TAG_FILTER_PAYLOAD_BYTES
        {
            return Err(CatalogSubmitError::Full);
        }
        admission.tag_page_input_bytes = admission
            .tag_page_input_bytes
            .saturating_add(tag_page_input_bytes);
        admission.tag_read_payload_bytes = admission
            .tag_read_payload_bytes
            .saturating_add(tag_read_payload_bytes);
        let sent_at = Instant::now();
        match self
            .commands
            .try_send(QueuedCatalogCommand { command, sent_at })
        {
            Ok(()) => {
                admission.queued_commands += 1;
                admission.command_metrics.accepted(sent_at);
                admission.event_budget += event_budget;
                admission.curation_payload_bytes += curation_payload_bytes;
                admission.curation_update_count += curation_update_count;
                apply_admission_action(admission, action);
                Ok(())
            }
            Err(TrySendError::Full(_)) => {
                admission.tag_page_input_bytes = admission
                    .tag_page_input_bytes
                    .saturating_sub(tag_page_input_bytes);
                admission.tag_read_payload_bytes = admission
                    .tag_read_payload_bytes
                    .saturating_sub(tag_read_payload_bytes);
                Err(CatalogSubmitError::Full)
            }
            Err(TrySendError::Disconnected(_)) => {
                admission.tag_page_input_bytes = admission
                    .tag_page_input_bytes
                    .saturating_sub(tag_page_input_bytes);
                admission.tag_read_payload_bytes = admission
                    .tag_read_payload_bytes
                    .saturating_sub(tag_read_payload_bytes);
                admission.closed = true;
                Err(CatalogSubmitError::Closed)
            }
        }
    }

    /// Cancel a retained-index query and all its delivered handles, without filesystem work.
    pub fn cancel_index_query(&self, source_id: &SourceId, generation: u64, query_id: u64) {
        let mut state = self.admission.lock().unwrap_or_else(|p| p.into_inner());
        if state
            .index_queries
            .get(source_id)
            .is_some_and(|(g, q, _)| *g == generation && *q == query_id)
        {
            if let Some((_, _, token)) = state.index_queries.remove(source_id) {
                token.store(true, Ordering::Release);
            }
            if let Some(cancellation) = state.index_inspections.remove(source_id) {
                cancellation.cancel();
            }
        }
    }

    /// Request cancellation of only the currently executing audit for this lifecycle.
    /// Acceptance flips the worker-owned token; `AuditCanceled` is the terminal acknowledgment.
    pub fn cancel_audit(
        &self,
        source_id: &SourceId,
        lifecycle_generation: u64,
    ) -> Result<(), CatalogAuditCancelError> {
        let state = self
            .admission
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.shutdown || state.closed {
            return Err(CatalogAuditCancelError::Closed);
        }
        if !state.sources.get(source_id).is_some_and(|source| {
            source.active && source.lifecycle_generation == lifecycle_generation
        }) {
            return Err(CatalogAuditCancelError::Stale);
        }
        let Some((generation, token)) = state.active_audits.get(source_id) else {
            return Err(CatalogAuditCancelError::NotRunning);
        };
        if *generation != lifecycle_generation {
            return Err(CatalogAuditCancelError::Stale);
        }
        if token.swap(true, Ordering::AcqRel) {
            return Err(CatalogAuditCancelError::AlreadyRequested);
        }
        Ok(())
    }

    /// Report whether this exact source lifecycle currently owns a cancelable audit token.
    pub fn audit_is_running(&self, source_id: &SourceId, lifecycle_generation: u64) -> bool {
        let state = self
            .admission
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        !state.shutdown
            && !state.closed
            && state.sources.get(source_id).is_some_and(|source| {
                source.active && source.lifecycle_generation == lifecycle_generation
            })
            && state
                .active_audits
                .get(source_id)
                .is_some_and(|(generation, token)| {
                    *generation == lifecycle_generation && !token.load(Ordering::Acquire)
                })
    }

    /// Read the next queued worker delivery without blocking.
    pub fn try_recv_delivery(&self) -> Result<CatalogDelivery, TryRecvError> {
        let (delivery, curation_payload_bytes, curation_update_count, tag_read_payload_bytes) =
            self.events.try_recv_delivery()?;
        self.release_event_credit(
            curation_payload_bytes,
            curation_update_count,
            tag_read_payload_bytes,
        );
        Ok(delivery)
    }

    /// Read the next worker event without blocking.
    pub fn try_recv_event(&self) -> Result<CatalogEvent, TryRecvError> {
        loop {
            let delivery = self.try_recv_delivery()?;
            if let Some(event) = delivery.into_event_if_live() {
                return Ok(event);
            }
        }
    }

    /// Read the next queued worker delivery with a bounded wait.
    pub fn recv_delivery_timeout(
        &self,
        timeout: Duration,
    ) -> Result<CatalogDelivery, mpsc::RecvTimeoutError> {
        let (delivery, curation_payload_bytes, curation_update_count, tag_read_payload_bytes) =
            self.events.recv_delivery_timeout(timeout)?;
        self.release_event_credit(
            curation_payload_bytes,
            curation_update_count,
            tag_read_payload_bytes,
        );
        Ok(delivery)
    }

    /// Read the next worker event with a bounded wait.
    pub fn recv_event_timeout(
        &self,
        timeout: Duration,
    ) -> Result<CatalogEvent, mpsc::RecvTimeoutError> {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let delivery = self.recv_delivery_timeout(remaining)?;
            if let Some(event) = delivery.into_event_if_live() {
                return Ok(event);
            }
            if Instant::now() >= deadline {
                return Err(mpsc::RecvTimeoutError::Timeout);
            }
        }
    }

    fn release_event_credit(
        &self,
        curation_payload_bytes: usize,
        curation_update_count: usize,
        tag_read_payload_bytes: usize,
    ) {
        let mut admission = self
            .admission
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        admission.event_budget = admission.event_budget.saturating_sub(1);
        admission.curation_payload_bytes = admission
            .curation_payload_bytes
            .saturating_sub(curation_payload_bytes);
        admission.curation_update_count = admission
            .curation_update_count
            .saturating_sub(curation_update_count);
        admission.tag_read_payload_bytes = admission
            .tag_read_payload_bytes
            .saturating_sub(tag_read_payload_bytes);
    }
}

impl Drop for CatalogService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_worker(
    profile_guard: WritableProfileGuard,
    command_rx: Receiver<QueuedCatalogCommand>,
    events: Arc<EventHub>,
    admission: Arc<Mutex<AdmissionState>>,
    test_gate: Option<Arc<CatalogTestGate>>,
    journal: Option<OperationJournalClient>,
    watcher_mode: WatcherMode,
    harvest: Option<HarvestFactsClient>,
    watcher_executable: Option<PathBuf>,
) {
    run_worker_with_sources(
        profile_guard,
        command_rx,
        events,
        admission,
        test_gate,
        journal,
        watcher_mode,
        harvest,
        HashMap::new(),
        watcher_executable,
    );
}

fn run_worker_with_sources(
    profile_guard: WritableProfileGuard,
    command_rx: Receiver<QueuedCatalogCommand>,
    events: Arc<EventHub>,
    admission: Arc<Mutex<AdmissionState>>,
    test_gate: Option<Arc<CatalogTestGate>>,
    journal: Option<OperationJournalClient>,
    watcher_mode: WatcherMode,
    harvest: Option<HarvestFactsClient>,
    mut sources: HashMap<SourceId, RegisteredSource>,
    watcher_executable: Option<PathBuf>,
) {
    let control = admission
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .source_wal_inbox
        .take()
        .expect("single original source worker inbox");
    let mut preparations = source_wal_preparation::WorkerReservations::new(control);
    let mut transients = transient_dispatch::Worker::default();
    let mut sample_preparation = sample_preparation::Worker::default();
    let mut deferred = VecDeque::<QueuedCatalogCommand>::new();
    let mut pending_finalizations = HashMap::<SourceId, PendingSourceFinalization>::new();
    let mut idle = idle_maintenance::Pacing::new(Instant::now());
    #[cfg(target_os = "macos")]
    let mut watchers = watcher_mode
        .uses_helper()
        .then(|| watcher::supervised::Supervisor::new(watcher_executable));
    #[cfg(not(target_os = "macos"))]
    let _ = watcher_executable;
    loop {
        #[cfg(feature = "test-support")]
        test_support::original_worker_failure(&admission);
        preparations.poll(&admission, &mut sources);
        let closing = admission_state(&admission, |state| state.shutdown || state.closed);
        #[cfg(target_os = "macos")]
        if let Some(watchers) = watchers.as_mut() {
            watchers.poll(
                &admission,
                &mut sources,
                test_gate.as_ref(),
                closing,
                !preparations.has_slots(),
            );
        }
        if closing {
            preparations.close(&mut sources);
        }
        if !preparations.has_slots() {
            transients.poll(&admission, &mut sources, test_gate.as_ref());
            sample_preparation.poll(&events, &admission, &mut sources);
        }
        // Do not enter journal-facing commands or teardown while its original settlement
        // still owns any native reservation. Keep accepted packets/credits in existing bounds.
        if preparations.has_settling() {
            idle.activity(Instant::now());
            std::thread::sleep(WORKER_IDLE_POLL);
            continue;
        }
        let ready = deferred.iter().position(|packet| {
            closing || !source_wal_preparation::deferred(&packet.command, &preparations)
        });
        let packet = if let Some(index) = ready {
            deferred.remove(index)
        } else {
            if let Some(test_gate) = test_gate.as_ref() {
                test_gate.before_receive();
            }
            if closing {
                match command_rx.try_recv() {
                    Ok(command) => Some(command),
                    Err(TryRecvError::Empty | TryRecvError::Disconnected) => None,
                }
            } else {
                match command_rx.recv_timeout(WORKER_IDLE_POLL) {
                    Ok(command) => Some(command),
                    Err(RecvTimeoutError::Timeout) => {
                        match idle.poll(
                            Instant::now(),
                            &command_rx,
                            &admission,
                            &sources,
                            preparations.has_slots(),
                        ) {
                            idle_maintenance::Poll::Command(command) => Some(command),
                            idle_maintenance::Poll::Source(index) => {
                                let (_, source) =
                                    sources.iter().nth(index).expect("original idle source");
                                // Best-effort only: ownership refusal skips this opportunity,
                                // without reporting a write failure or retiring held evidence.
                                let _ = source.database.writer.maintain_idle_wal();
                                idle.activity(Instant::now());
                                continue;
                            }
                            idle_maintenance::Poll::Disconnected => {
                                let mut state = admission.lock().unwrap_or_else(|p| p.into_inner());
                                state.shutdown = true;
                                state.invalidate_all();
                                continue;
                            }
                            idle_maintenance::Poll::Wait => {
                                // No callback may rediscover a parked SQL owner. Defer native watcher
                                // idle scanning while any preparation is held; other-source commands
                                // continue through the finite normal queue.
                                if !preparations.has_slots() {
                                    run_watcher_idle_work(
                                        &profile_guard,
                                        &events,
                                        &admission,
                                        &mut sources,
                                        test_gate.as_ref(),
                                        watcher_mode,
                                    );
                                }
                                continue;
                            }
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        let mut state = admission.lock().unwrap_or_else(|p| p.into_inner());
                        state.shutdown = true;
                        state.invalidate_all();
                        continue;
                    }
                }
            }
        };
        let Some(packet) = packet else {
            break;
        };
        idle.activity(Instant::now());
        if source_wal_preparation::lifecycle(&packet.command) {
            // Existing drain/finalization may await the journal. No successful pre-intent
            // reservation may remain held across that wait.
            preparations.abort_all(&mut sources);
            preparations.retire_failed(journal.as_ref(), &mut pending_finalizations);
            if ready.is_none() && !deferred.is_empty() {
                // Earlier accepted source work regains its place before a later lifecycle
                // command after successful abort. Lifecycle cannot jump its own source FIFO.
                deferred.push_back(packet);
                continue;
            }
        }
        if !closing && source_wal_preparation::deferred(&packet.command, &preparations) {
            assert!(
                deferred.len() < COMMAND_CAPACITY,
                "normal channel plus deferrals stays bounded"
            );
            deferred.push_back(packet);
            continue;
        }
        if source_wal_preparation::interrupts_preparation(&packet.command) {
            // The command targets an unparked source, or closing is draining accepted
            // work. Never carry successful pre-intent locks through broad SQL/DSP/IO or
            // another owner's response wait. This is an honest abort, never settlement.
            preparations.abort_all(&mut sources);
        }
        let QueuedCatalogCommand { command, sent_at } = packet;
        let _tag_page_input_reservation = CommandInputReservation {
            admission: &admission,
            bytes: command_tag_page_input_bytes(&command),
        };
        let closing = {
            let mut state = admission.lock().unwrap_or_else(|p| p.into_inner());
            state.queued_commands = state
                .queued_commands
                .checked_sub(1)
                .expect("normal command credit");
            state.command_metrics.received_at(Instant::now(), sent_at);
            state.shutdown || state.closed
        };
        let mut reservation = EventReservation {
            hub: &events,
            admission: &admission,
            remaining: command_event_budget(&command),
            curation_payload_bytes: command_curation_payload_bytes(&command),
            curation_update_count: command_curation_update_count(&command),
            tag_read_payload_bytes: command_tag_read_payload_bytes(&command)
                .expect("validated tag-read command has bounded output"),
        };
        if closing && !curation::is_durable(&command) {
            reservation.finish();
            continue;
        }
        if let Some((source_id, lifecycle_generation, operation)) =
            preparations.blocked_lifecycle(&command)
        {
            reservation.publish(CatalogEvent::Failed {
                source_id: Some(source_id),
                lifecycle_generation: Some(lifecycle_generation),
                operation,
                error: CatalogError::SourceWriterConflict(String::from(
                    "original source owner remains unavailable; retirement is unconfirmed",
                )),
            });
            reservation.finish();
            continue;
        }
        if source_wal_preparation::deferred(&command, &preparations)
            && curation::reject_unavailable_command(&command, &mut reservation, &mut sources)
        {
            reservation.finish();
            continue;
        }
        let command = match command {
            CatalogCommand::RequestTransientMarkers {
                request,
                cancellation,
            } => {
                transients.submit(
                    transient_dispatch::Submission {
                        request: transient_dispatch::Demand::Transients(request),
                        cancellation,
                        reservation,
                    },
                    &admission,
                    &sources,
                    test_gate.as_ref(),
                );
                continue;
            }
            CatalogCommand::RequestSourceContentDigest {
                request,
                cancellation,
            } => {
                transients.submit(
                    transient_dispatch::Submission {
                        request: transient_dispatch::Demand::DigestOnly(request),
                        cancellation,
                        reservation,
                    },
                    &admission,
                    &sources,
                    test_gate.as_ref(),
                );
                continue;
            }
            command => command,
        };
        if handle_command(
            command,
            &profile_guard,
            &mut reservation,
            &admission,
            &mut sources,
            &mut pending_finalizations,
            test_gate.as_ref(),
            journal.as_ref(),
            watcher_mode,
            harvest.as_ref(),
        ) {
            reservation.finish();
            break;
        }
        reservation.finish();
        idle.activity(Instant::now());
    }
    #[cfg(target_os = "macos")]
    drop(watchers);
    drop(transients);
    preparations.close(&mut sources);
    preparations.retire_failed(journal.as_ref(), &mut pending_finalizations);
    if let Some(journal) = journal.as_ref() {
        for (source_id, source) in sources.drain() {
            match retire_source(
                source_id.clone(),
                source,
                journal,
                &mut pending_finalizations,
            ) {
                RetireSourceOutcome::Removed => {}
                RetireSourceOutcome::Retained { reason, .. }
                | RetireSourceOutcome::FinalizationPending { reason }
                | RetireSourceOutcome::Unresolved { reason } => {
                    report_source_authority_issue_for_source(
                        &source_id,
                        "source retirement remained uncertain during shutdown",
                        reason,
                    );
                }
            }
        }
        let completed_source_finalizations: Vec<_> = pending_finalizations
            .iter_mut()
            .filter_map(|(source_id, pending)| {
                if poll_pending_source_finalization(pending, journal) {
                    Some(source_id.clone())
                } else {
                    report_source_authority_issue_for_source(
                        source_id,
                        "source retirement finalization remains uncertain during shutdown",
                        &pending.reason,
                    );
                    None
                }
            })
            .collect();
        for source_id in completed_source_finalizations {
            pending_finalizations.remove(&source_id);
        }
    } else {
        sources.clear();
    }
    if let Some(test_gate) = test_gate.as_ref() {
        test_gate.clear_watcher_signals();
    }
    {
        let mut state = admission
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.invalidate_all();
        state.closed = true;
    }
    assert!(
        events.send_closed(),
        "catalog event capacity accounting invariant violated while closing"
    );
}

fn handle_command(
    command: CatalogCommand,
    profile_guard: &WritableProfileGuard,
    reservation: &mut EventReservation<'_>,
    admission: &Arc<Mutex<AdmissionState>>,
    sources: &mut HashMap<SourceId, RegisteredSource>,
    pending_finalizations: &mut HashMap<SourceId, PendingSourceFinalization>,
    test_gate: Option<&Arc<CatalogTestGate>>,
    journal: Option<&OperationJournalClient>,
    watcher_mode: WatcherMode,
    harvest: Option<&HarvestFactsClient>,
) -> bool {
    harvest_facts::filter::lifetime::invalidate_before_write(&command, admission);
    history_selection::invalidate_before_write(&command, admission, sources);
    match command {
        CatalogCommand::RequestHarvestFilter {
            request,
            cancellation,
        } => {
            harvest_facts::dispatch_filter(
                request,
                cancellation,
                profile_guard,
                harvest,
                reservation,
                admission,
                sources,
            );
            false
        }
        CatalogCommand::RequestHarvestFacts {
            request,
            cancellation,
        } => {
            harvest_facts::dispatch(
                request,
                cancellation,
                profile_guard,
                harvest,
                reservation,
                admission,
                sources,
            );
            false
        }
        CatalogCommand::ConsumeReplay { submission } => {
            replay::consume(submission, profile_guard, admission, sources);
            false
        }
        CatalogCommand::Register {
            source_id,
            canonical_root,
            lifecycle_generation,
        } => {
            register_source(
                source_id,
                canonical_root,
                lifecycle_generation,
                None,
                profile_guard,
                reservation,
                admission,
                sources,
                pending_finalizations,
                test_gate,
                journal,
                watcher_mode,
            );
            false
        }
        CatalogCommand::RequestTagAssignmentPreview {
            request_id,
            label,
            expected_source_ids,
        } => {
            let result = tags::read_assignment_preview(
                &label,
                &expected_source_ids,
                profile_guard,
                admission,
                sources,
            );
            let state = admission
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.shutdown || state.closed {
                return false;
            }
            match result {
                Ok(preview) => reservation.publish(CatalogEvent::TagAssignmentPreviewReady {
                    request_id,
                    preview,
                }),
                Err(error) => reservation
                    .publish(CatalogEvent::TagAssignmentPreviewFailed { request_id, error }),
            }
            false
        }
        CatalogCommand::RegisterVerified {
            source_id,
            root,
            lifecycle_generation,
        } => {
            let canonical_root = root.canonical_root().to_path_buf();
            register_source(
                source_id,
                canonical_root,
                lifecycle_generation,
                Some(root),
                profile_guard,
                reservation,
                admission,
                sources,
                pending_finalizations,
                test_gate,
                journal,
                watcher_mode,
            );
            false
        }
        CatalogCommand::RequestAudit {
            source_id,
            lifecycle_generation,
        } => {
            request_audit(
                source_id,
                lifecycle_generation,
                profile_guard,
                reservation,
                admission,
                sources,
                AuditTrigger::Explicit,
                test_gate,
                watcher_mode,
            );
            false
        }
        CatalogCommand::RequestCollectionHistoryGroup {
            request,
            cancellation,
        } => {
            history_selection::dispatch_group(
                request,
                cancellation,
                reservation,
                admission,
                sources,
            );
            false
        }
        CatalogCommand::ApplyPreparedCollectionOperation { operation } => {
            history_selection::dispatch_prepared(
                operation,
                profile_guard,
                reservation,
                admission,
                sources,
            );
            false
        }
        CatalogCommand::RequestCollectionHistory {
            request,
            cancellation,
        } => {
            history_selection::dispatch(request, cancellation, reservation, admission, sources);
            false
        }
        CatalogCommand::RequestSimilarity {
            request,
            cancellation,
        } => {
            similarity_dispatch::dispatch(request, cancellation, reservation, admission, sources);
            false
        }
        CatalogCommand::RequestTransientMarkers { .. }
        | CatalogCommand::RequestSourceContentDigest { .. } => {
            unreachable!("audio read requests are handled by the compute slot");
        }
        CatalogCommand::PlaymarkTempo {
            request,
            cancellation,
        } => {
            playmark_tempo_dispatch::dispatch(
                request,
                cancellation,
                reservation,
                admission,
                sources,
            );
            false
        }
        CatalogCommand::PlaymarkGridTempo {
            request,
            cancellation,
        } => {
            playmark_tempo_dispatch::dispatch(
                request,
                cancellation,
                reservation,
                admission,
                sources,
            );
            false
        }
        CatalogCommand::RequestFeatureAnalysis {
            source_id,
            lifecycle_generation,
            expected_revision,
            request_id,
            relative_path,
            cancellation,
        } => {
            feature_request::request(
                source_id,
                lifecycle_generation,
                expected_revision,
                request_id,
                relative_path,
                cancellation,
                reservation,
                admission,
                sources,
                test_gate,
            );
            false
        }
        CatalogCommand::RequestWavMetadata {
            source_id,
            lifecycle_generation,
            expected_revision,
            request_id,
            relative_paths,
        } => {
            request_wav_metadata(
                source_id,
                lifecycle_generation,
                expected_revision,
                request_id,
                relative_paths,
                profile_guard,
                reservation,
                admission,
                sources,
            );
            false
        }
        CatalogCommand::RequestIndexPage {
            source_id,
            lifecycle_generation,
            expected_index_revision,
            query_id,
            after_cursor,
            page_limit,
        } => {
            index_pages::request(
                source_id,
                lifecycle_generation,
                expected_index_revision,
                query_id,
                after_cursor,
                page_limit,
                profile_guard,
                reservation,
                admission,
                sources,
            );
            false
        }
        CatalogCommand::RequestIndexInspection {
            handle,
            request_id,
            cancellation,
        } => {
            index_reveal::request(
                handle,
                request_id,
                cancellation,
                profile_guard,
                reservation,
                admission,
                sources,
            );
            false
        }
        CatalogCommand::RequestTagPage {
            source_id,
            lifecycle_generation,
            expected_revision,
            request_id,
            query,
            after_cursor,
            page_limit,
        } => {
            request_tag_page(
                source_id,
                lifecycle_generation,
                expected_revision,
                request_id,
                query,
                after_cursor,
                page_limit,
                profile_guard,
                reservation,
                admission,
                sources,
            );
            false
        }
        CatalogCommand::RequestTagAssignments {
            source_id,
            lifecycle_generation,
            expected_revision,
            request_id,
            label,
            after_cursor,
            page_limit,
        } => {
            request_tag_assignments(
                source_id,
                lifecycle_generation,
                expected_revision,
                request_id,
                label,
                after_cursor,
                page_limit,
                profile_guard,
                reservation,
                admission,
                sources,
            );
            false
        }
        CatalogCommand::RequestTagFilter {
            source_id,
            lifecycle_generation,
            expected_revision,
            request_id,
            expected_manifest_len,
            required_tags,
        } => {
            request_tag_filter(
                source_id,
                lifecycle_generation,
                expected_revision,
                request_id,
                expected_manifest_len,
                required_tags,
                profile_guard,
                reservation,
                admission,
                sources,
            );
            false
        }
        CatalogCommand::RequestDisplayLabels {
            source_id,
            lifecycle_generation,
            expected_revision,
            request_id,
            relative_paths,
        } => {
            request_display_labels(
                source_id,
                lifecycle_generation,
                expected_revision,
                request_id,
                relative_paths,
                profile_guard,
                reservation,
                admission,
                sources,
            );
            false
        }
        CatalogCommand::RequestCurationTagFacts {
            source_id,
            lifecycle_generation,
            expected_revision,
            request_id,
            relative_paths,
        } => {
            request_curation_tag_facts(
                source_id,
                lifecycle_generation,
                expected_revision,
                request_id,
                relative_paths,
                profile_guard,
                reservation,
                admission,
                sources,
            );
            false
        }
        CatalogCommand::ApplyCuration {
            source_id,
            lifecycle_generation,
            expected_revision,
            root_identity,
            request_id,
            updates,
        } => {
            curation::execute(
                source_id,
                lifecycle_generation,
                expected_revision,
                root_identity,
                request_id,
                updates,
                profile_guard,
                reservation,
                sources,
            );
            false
        }
        CatalogCommand::ApplyCurationOperation {
            source_id,
            lifecycle_generation,
            fence,
            root_identity,
            request_id,
            batches,
        } => {
            curation::execute_operation(
                source_id,
                lifecycle_generation,
                fence,
                root_identity,
                request_id,
                batches,
                profile_guard,
                reservation,
                sources,
            );
            false
        }
        CatalogCommand::ApplyRatingDecay {
            source_id,
            lifecycle_generation,
            expected_revision,
            root_identity,
            request_id,
            rating_decay_weeks,
            now_epoch_seconds,
            after_cursor,
        } => {
            rating_decay::execute(
                source_id,
                lifecycle_generation,
                expected_revision,
                root_identity,
                request_id,
                rating_decay_weeks,
                now_epoch_seconds,
                after_cursor,
                profile_guard,
                reservation,
                sources,
            );
            false
        }
        CatalogCommand::ReadSnapshot {
            source_id,
            expected_revision,
        } => {
            read_snapshot(
                source_id,
                expected_revision,
                profile_guard,
                reservation,
                admission,
                sources,
            );
            false
        }
        CatalogCommand::Remove {
            source_id,
            lifecycle_generation,
        } => {
            remove_source(
                source_id,
                lifecycle_generation,
                reservation,
                admission,
                sources,
                pending_finalizations,
                test_gate,
                journal,
            );
            false
        }
        CatalogCommand::Shutdown => {
            let mut state = admission
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.shutdown = true;
            state.invalidate_all();
            true
        }
    }
}

fn request_tag_page(
    source_id: SourceId,
    lifecycle_generation: u64,
    expected_revision: u64,
    request_id: u64,
    query: CatalogTagPageQuery,
    after_cursor: Option<SourceTagPageCursor>,
    page_limit: usize,
    profile_guard: &WritableProfileGuard,
    reservation: &mut EventReservation<'_>,
    admission: &Arc<Mutex<AdmissionState>>,
    sources: &mut HashMap<SourceId, RegisteredSource>,
) {
    let Some(current_generation) = sources
        .get(&source_id)
        .map(|source| source.lifecycle_generation)
    else {
        let error = CatalogError::NotRegistered(source_id.clone());
        emit_tag_page_failure(
            reservation,
            admission,
            source_id,
            lifecycle_generation,
            expected_revision,
            request_id,
            None,
            error,
        );
        return;
    };
    if let Err(error) = ensure_generation(&source_id, current_generation, lifecycle_generation) {
        emit_tag_page_failure(
            reservation,
            admission,
            source_id,
            lifecycle_generation,
            expected_revision,
            request_id,
            None,
            error,
        );
        return;
    }
    let Some(token) = begin_source_read_attempt(admission, &source_id, lifecycle_generation) else {
        return;
    };
    let Some(source) = sources.get_mut(&source_id) else {
        return;
    };
    source.attempt_token = Some(Arc::clone(&token));
    let result = tags::read_page(
        source,
        &source_id,
        lifecycle_generation,
        expected_revision,
        &query,
        after_cursor.as_ref(),
        page_limit,
        &token,
        admission,
        profile_guard,
    );
    match result {
        Ok(patch) => {
            let _ = publish_source_if_current(
                admission,
                reservation,
                &source_id,
                lifecycle_generation,
                Some(&token),
                source,
                CatalogEvent::TagPageReady {
                    source_id: source_id.clone(),
                    lifecycle_generation,
                    root_identity: patch.root_identity,
                    revision: patch.revision,
                    request_id,
                    page: patch.page,
                },
            );
        }
        Err(error) => emit_tag_page_failure(
            reservation,
            admission,
            source_id,
            lifecycle_generation,
            expected_revision,
            request_id,
            Some(&token),
            error,
        ),
    }
}

fn request_tag_assignments(
    source_id: SourceId,
    lifecycle_generation: u64,
    expected_revision: u64,
    request_id: u64,
    label: String,
    after_cursor: Option<SourceTagAssignmentCursor>,
    page_limit: usize,
    profile_guard: &WritableProfileGuard,
    reservation: &mut EventReservation<'_>,
    admission: &Arc<Mutex<AdmissionState>>,
    sources: &mut HashMap<SourceId, RegisteredSource>,
) {
    let Some(current_generation) = sources
        .get(&source_id)
        .map(|source| source.lifecycle_generation)
    else {
        emit_tag_assignments_failure(
            reservation,
            admission,
            source_id.clone(),
            lifecycle_generation,
            expected_revision,
            request_id,
            None,
            CatalogError::NotRegistered(source_id),
        );
        return;
    };
    if let Err(error) = ensure_generation(&source_id, current_generation, lifecycle_generation) {
        emit_tag_assignments_failure(
            reservation,
            admission,
            source_id,
            lifecycle_generation,
            expected_revision,
            request_id,
            None,
            error,
        );
        return;
    }
    let Some(token) = begin_source_read_attempt(admission, &source_id, lifecycle_generation) else {
        return;
    };
    let Some(source) = sources.get_mut(&source_id) else {
        return;
    };
    source.attempt_token = Some(Arc::clone(&token));
    let result = tags::read_assignment_page(
        source,
        &source_id,
        lifecycle_generation,
        expected_revision,
        &label,
        after_cursor.as_ref(),
        page_limit,
        &token,
        admission,
        profile_guard,
    );
    match result {
        Ok(patch) => {
            let _ = publish_source_if_current(
                admission,
                reservation,
                &source_id,
                lifecycle_generation,
                Some(&token),
                source,
                CatalogEvent::TagAssignmentsReady {
                    source_id: source_id.clone(),
                    lifecycle_generation,
                    root_identity: patch.root_identity,
                    revision: patch.revision,
                    request_id,
                    page: patch.page,
                },
            );
        }
        Err(error) => emit_tag_assignments_failure(
            reservation,
            admission,
            source_id,
            lifecycle_generation,
            expected_revision,
            request_id,
            Some(&token),
            error,
        ),
    }
}

fn request_tag_filter(
    source_id: SourceId,
    lifecycle_generation: u64,
    expected_revision: u64,
    request_id: u64,
    expected_manifest_len: usize,
    required_tags: Vec<String>,
    profile_guard: &WritableProfileGuard,
    reservation: &mut EventReservation<'_>,
    admission: &Arc<Mutex<AdmissionState>>,
    sources: &mut HashMap<SourceId, RegisteredSource>,
) {
    let Some(current_generation) = sources
        .get(&source_id)
        .map(|source| source.lifecycle_generation)
    else {
        emit_tag_filter_failure(
            reservation,
            admission,
            source_id.clone(),
            lifecycle_generation,
            expected_revision,
            request_id,
            None,
            CatalogError::NotRegistered(source_id.clone()),
        );
        return;
    };
    if let Err(error) = ensure_generation(&source_id, current_generation, lifecycle_generation) {
        emit_tag_filter_failure(
            reservation,
            admission,
            source_id,
            lifecycle_generation,
            expected_revision,
            request_id,
            None,
            error,
        );
        return;
    }
    let Some(token) = begin_source_read_attempt(admission, &source_id, lifecycle_generation) else {
        return;
    };
    let Some(source) = sources.get_mut(&source_id) else {
        return;
    };
    source.attempt_token = Some(Arc::clone(&token));
    let result = tags::read_filter(
        source,
        &source_id,
        lifecycle_generation,
        expected_revision,
        expected_manifest_len,
        &required_tags,
        &token,
        admission,
        profile_guard,
    );
    match result {
        Ok(patch) => {
            let _ = publish_source_if_current(
                admission,
                reservation,
                &source_id,
                lifecycle_generation,
                Some(&token),
                source,
                CatalogEvent::TagFilterReady {
                    source_id: source_id.clone(),
                    lifecycle_generation,
                    root_identity: patch.root_identity,
                    directory_generation: patch.directory_generation,
                    revision: patch.revision,
                    manifest_len: patch.manifest_len,
                    request_id,
                    mask: patch.mask,
                },
            );
        }
        Err(error) => emit_tag_filter_failure(
            reservation,
            admission,
            source_id,
            lifecycle_generation,
            expected_revision,
            request_id,
            Some(&token),
            error,
        ),
    }
}

fn request_display_labels(
    source_id: SourceId,
    lifecycle_generation: u64,
    expected_revision: u64,
    request_id: u64,
    relative_paths: Vec<PathBuf>,
    profile_guard: &WritableProfileGuard,
    reservation: &mut EventReservation<'_>,
    admission: &Arc<Mutex<AdmissionState>>,
    sources: &mut HashMap<SourceId, RegisteredSource>,
) {
    let Some(current_generation) = sources
        .get(&source_id)
        .map(|source| source.lifecycle_generation)
    else {
        emit_display_labels_failure(
            reservation,
            admission,
            source_id.clone(),
            lifecycle_generation,
            expected_revision,
            request_id,
            None,
            CatalogError::NotRegistered(source_id),
        );
        return;
    };
    if let Err(error) = ensure_generation(&source_id, current_generation, lifecycle_generation) {
        emit_display_labels_failure(
            reservation,
            admission,
            source_id,
            lifecycle_generation,
            expected_revision,
            request_id,
            None,
            error,
        );
        return;
    }
    let Some(token) = begin_source_read_attempt(admission, &source_id, lifecycle_generation) else {
        return;
    };
    let Some(source) = sources.get_mut(&source_id) else {
        return;
    };
    source.attempt_token = Some(Arc::clone(&token));
    let result = display_labels::read(
        source,
        &source_id,
        lifecycle_generation,
        expected_revision,
        relative_paths,
        &token,
        admission,
        profile_guard,
    );
    match result {
        Ok(patch) => {
            let _ = publish_source_if_current(
                admission,
                reservation,
                &source_id,
                lifecycle_generation,
                Some(&token),
                source,
                CatalogEvent::DisplayLabelsReady {
                    source_id: source_id.clone(),
                    lifecycle_generation,
                    root_identity: patch.root_identity,
                    directory_generation: patch.directory_generation,
                    revision: patch.revision,
                    request_id,
                    requested_paths: patch.requested_paths,
                    entries: patch.entries,
                },
            );
        }
        Err(error) => emit_display_labels_failure(
            reservation,
            admission,
            source_id,
            lifecycle_generation,
            expected_revision,
            request_id,
            Some(&token),
            error,
        ),
    }
}

fn request_curation_tag_facts(
    source_id: SourceId,
    lifecycle_generation: u64,
    expected_revision: u64,
    request_id: u64,
    relative_paths: Vec<PathBuf>,
    profile_guard: &WritableProfileGuard,
    reservation: &mut EventReservation<'_>,
    admission: &Arc<Mutex<AdmissionState>>,
    sources: &mut HashMap<SourceId, RegisteredSource>,
) {
    let Some(current_generation) = sources
        .get(&source_id)
        .map(|source| source.lifecycle_generation)
    else {
        emit_curation_tag_facts_failure(
            reservation,
            admission,
            source_id.clone(),
            lifecycle_generation,
            expected_revision,
            request_id,
            None,
            CatalogError::NotRegistered(source_id),
        );
        return;
    };
    if let Err(error) = ensure_generation(&source_id, current_generation, lifecycle_generation) {
        emit_curation_tag_facts_failure(
            reservation,
            admission,
            source_id,
            lifecycle_generation,
            expected_revision,
            request_id,
            None,
            error,
        );
        return;
    }
    let Some(token) = begin_source_read_attempt(admission, &source_id, lifecycle_generation) else {
        return;
    };
    let Some(source) = sources.get_mut(&source_id) else {
        return;
    };
    source.attempt_token = Some(Arc::clone(&token));
    let result = curation_tag_facts::read(
        source,
        &source_id,
        lifecycle_generation,
        expected_revision,
        relative_paths,
        &token,
        admission,
        profile_guard,
    );
    match result {
        Ok(patch) => {
            let _ = publish_source_if_current(
                admission,
                reservation,
                &source_id,
                lifecycle_generation,
                Some(&token),
                source,
                CatalogEvent::CurationTagFactsReady {
                    source_id: source_id.clone(),
                    lifecycle_generation,
                    root_identity: patch.root_identity,
                    directory_generation: patch.directory_generation,
                    revision: patch.revision,
                    request_id,
                    requested_paths: patch.requested_paths,
                    entries: patch.entries,
                },
            );
        }
        Err(error) => emit_curation_tag_facts_failure(
            reservation,
            admission,
            source_id,
            lifecycle_generation,
            expected_revision,
            request_id,
            Some(&token),
            error,
        ),
    }
}

fn register_source(
    source_id: SourceId,
    canonical_root: PathBuf,
    lifecycle_generation: u64,
    verified_root: Option<VerifiedSourceRoot>,
    profile_guard: &WritableProfileGuard,
    reservation: &mut EventReservation<'_>,
    admission: &Arc<Mutex<AdmissionState>>,
    sources: &mut HashMap<SourceId, RegisteredSource>,
    pending_finalizations: &mut HashMap<SourceId, PendingSourceFinalization>,
    test_gate: Option<&Arc<CatalogTestGate>>,
    journal: Option<&OperationJournalClient>,
    watcher_mode: WatcherMode,
) {
    if let Err(error) = validate_canonical_root(&canonical_root) {
        emit_failure(
            reservation,
            admission,
            Some(source_id),
            Some(lifecycle_generation),
            CatalogOperation::Register,
            error,
        );
        return;
    }
    if !publication_is_current(admission, &source_id, lifecycle_generation, None) {
        return;
    }
    if let Some(current) = sources.get(&source_id)
        && lifecycle_generation <= current.lifecycle_generation
    {
        emit_failure(
            reservation,
            admission,
            Some(source_id.clone()),
            Some(lifecycle_generation),
            CatalogOperation::Register,
            CatalogError::StaleLifecycleGeneration {
                source_id,
                expected: current.lifecycle_generation,
                received: lifecycle_generation,
            },
        );
        return;
    }
    let expected_root = match root::capture_registration_root(
        &source_id,
        &canonical_root,
        verified_root.as_ref(),
    ) {
        Ok(identity) => identity,
        Err(error) => {
            emit_failure(
                reservation,
                admission,
                Some(source_id.clone()),
                Some(lifecycle_generation),
                CatalogOperation::Register,
                error,
            );
            return;
        }
    };
    if let Err(error) = profile_guard.validate_current() {
        emit_failure(
            reservation,
            admission,
            Some(source_id.clone()),
            Some(lifecycle_generation),
            CatalogOperation::Register,
            CatalogError::ProfileUnavailable(error.to_string()),
        );
        return;
    }
    if let Some(mut pending) = pending_finalizations.remove(&source_id) {
        let Some(journal) = journal else {
            pending_finalizations.insert(source_id.clone(), pending);
            emit_failure(
                reservation,
                admission,
                Some(source_id.clone()),
                Some(lifecycle_generation),
                CatalogOperation::Register,
                CatalogError::DatabaseIntegrityUncertain(String::from(
                    "source retirement finalization cannot be retried without the journal owner",
                )),
            );
            return;
        };
        if !poll_pending_source_finalization(&mut pending, journal) {
            let reason = pending.reason.clone();
            pending_finalizations.insert(source_id.clone(), pending);
            report_source_authority_issue_for_source(
                &source_id,
                "prior source retirement finalization remains unresolved before replacement",
                &reason,
            );
            emit_failure(
                reservation,
                admission,
                Some(source_id.clone()),
                Some(lifecycle_generation),
                CatalogOperation::Register,
                CatalogError::DatabaseIntegrityUncertain(format!(
                    "prior source retirement finalization remains unresolved before replacement: {reason}"
                )),
            );
            return;
        }
    }
    // The profile child lease is retained by the previous database connection. A different root
    // is an explicit catalog handoff: stop its watcher, consume the old connection, and advance
    // the retained lease while keeping the catalog database and its data in place. Same-root
    // registrations retain the existing close-and-reopen behavior, including its strict identity
    // checks for an in-place replacement.
    let previous = sources.remove(&source_id);
    if let Some(test_gate) = test_gate {
        test_gate.remove_watcher_signals(&source_id);
    }
    let profile_child = catalog_profile_child(&source_id);
    let database_result = match previous {
        Some(mut previous) if previous.root != canonical_root => {
            if let Some(mut watcher) = previous.watcher.take() {
                watcher.close();
            }
            retarget_previous_source(
                source_id.clone(),
                previous,
                &canonical_root,
                profile_guard,
                journal,
                pending_finalizations,
            )
        }
        Some(previous) => {
            if let Some(journal) = journal {
                match retire_source(source_id.clone(), previous, journal, pending_finalizations) {
                    RetireSourceOutcome::Removed => {}
                    RetireSourceOutcome::FinalizationPending { reason } => {
                        report_source_authority_issue_for_source(
                            &source_id,
                            "same-root replacement could not finalize prior source retirement",
                            &reason,
                        );
                        emit_failure(
                            reservation,
                            admission,
                            Some(source_id.clone()),
                            Some(lifecycle_generation),
                            CatalogOperation::Register,
                            CatalogError::DatabaseIntegrityUncertain(format!(
                                "same-root replacement could not finalize prior source retirement: {reason}"
                            )),
                        );
                        return;
                    }
                    RetireSourceOutcome::Unresolved { reason } => {
                        report_source_authority_issue_for_source(
                            &source_id,
                            "source lease retirement remains unresolved without a sealed acknowledgement",
                            &reason,
                        );
                        emit_failure(
                            reservation,
                            admission,
                            Some(source_id.clone()),
                            Some(lifecycle_generation),
                            CatalogOperation::Register,
                            CatalogError::DatabaseIntegrityUncertain(format!(
                                "source lease retirement remains unresolved without a sealed acknowledgement: {reason}"
                            )),
                        );
                        return;
                    }
                    RetireSourceOutcome::Retained { source, reason } => {
                        report_source_authority_issue_for_source(
                            &source_id,
                            "same-root replacement retained prior source for retirement",
                            &reason,
                        );
                        sources.insert(source_id.clone(), source);
                        emit_failure(
                            reservation,
                            admission,
                            Some(source_id.clone()),
                            Some(lifecycle_generation),
                            CatalogOperation::Register,
                            CatalogError::SourceIdentityUncertain(format!(
                                "same-root replacement retained prior source for retirement: {reason}"
                            )),
                        );
                        return;
                    }
                }
            } else {
                drop(previous);
            }
            SourceDatabase::open_for_catalog_with_profile_guard(
                &canonical_root,
                profile_guard,
                &profile_child,
            )
        }
        None => SourceDatabase::open_for_catalog_with_profile_guard(
            &canonical_root,
            profile_guard,
            &profile_child,
        ),
    };
    let database = match database_result {
        Ok(database) => database,
        Err(error) => {
            emit_failure(
                reservation,
                admission,
                Some(source_id.clone()),
                Some(lifecycle_generation),
                CatalogOperation::Register,
                catalog_error_from_db_for_source(&source_id, error),
            );
            return;
        }
    };
    if let Err(error) = database.validate_profile_guard(profile_guard) {
        emit_failure(
            reservation,
            admission,
            Some(source_id.clone()),
            Some(lifecycle_generation),
            CatalogOperation::Register,
            catalog_error_from_db_for_source(&source_id, error),
        );
        return;
    }
    let publication_fence = match database.source_publication_fence() {
        Ok(fence) => fence,
        Err(error) => {
            emit_failure(
                reservation,
                admission,
                Some(source_id.clone()),
                Some(lifecycle_generation),
                CatalogOperation::Register,
                catalog_error_from_db_for_source(&source_id, error),
            );
            return;
        }
    };
    if let Err(error) = root::revalidate_registration_root(
        &source_id,
        &canonical_root,
        verified_root.as_ref(),
        Some(&expected_root),
    ) {
        emit_failure(
            reservation,
            admission,
            Some(source_id.clone()),
            Some(lifecycle_generation),
            CatalogOperation::Register,
            error,
        );
        return;
    }
    if !publication_is_current(admission, &source_id, lifecycle_generation, None) {
        return;
    }
    let database =
        match CatalogSourceDatabase::new(database, source_id.clone(), lifecycle_generation) {
            Ok(database) => database,
            Err(error) => {
                let error = match error {
                    SourceWriterError::Database(error) => {
                        catalog_error_from_db_for_source(&source_id, error)
                    }
                    error => CatalogError::Database(error.to_string()),
                };
                emit_failure(
                    reservation,
                    admission,
                    Some(source_id),
                    Some(lifecycle_generation),
                    CatalogOperation::Register,
                    error,
                );
                return;
            }
        };
    let mut source = RegisteredSource {
        collection_history_token: None,
        replay: None,
        root: canonical_root,
        lifecycle_generation,
        database,
        publication_fence,
        known_root_identity: Some(expected_root.identity().clone()),
        snapshot: None,
        attempt_token: None,
        curation_lineage: None,
        watcher: None,
        watcher_schedule: WatcherSchedule::new(true),
        source_authority: None,
        source_authority_receipt: None,
        source_authority_pending: None,
    };
    if let Err(error) = maintain_catalog_database(
        &source.database,
        profile_guard,
        None,
        Some(&source.database.writer),
        || !publication_is_current(admission, &source_id, lifecycle_generation, None),
    ) {
        emit_failure(
            reservation,
            admission,
            Some(source_id),
            Some(lifecycle_generation),
            CatalogOperation::Register,
            error,
        );
        return;
    }
    if let Some(identity) = source.known_root_identity.as_ref()
        && let Ok(mut snapshot) = read_snapshot_from_database(
            &source.database,
            profile_guard,
            &source_id,
            lifecycle_generation,
            identity,
            || !publication_is_current(admission, &source_id, lifecycle_generation, None),
        )
        && attach_wav_metadata(
            &mut snapshot,
            &source.root,
            &source.database,
            profile_guard,
            &source_id,
            identity,
            || !publication_is_current(admission, &source_id, lifecycle_generation, None),
        )
        .is_ok()
    {
        source.snapshot = Some(snapshot);
    }
    start_local_watcher(
        &source_id,
        &mut source,
        test_gate,
        watcher_mode,
        Instant::now(),
    );
    if let Err(error) = root::revalidate_registration_root(
        &source_id,
        &source.root,
        verified_root.as_ref(),
        Some(&expected_root),
    ) {
        if let Some(test_gate) = test_gate {
            test_gate.remove_watcher_signals(&source_id);
        }
        emit_failure(
            reservation,
            admission,
            Some(source_id),
            Some(lifecycle_generation),
            CatalogOperation::Register,
            error,
        );
        return;
    }
    if let Some(journal) = journal {
        match source.database.prepare_source_authority() {
            Ok(authority) => match authority.journal_request() {
                Ok(request) => match journal.register_source_authority(request) {
                    Ok(mut pending) => match pending.recv_timeout(SOURCE_AUTHORITY_HANDOFF_TIMEOUT)
                    {
                        Ok(Ok(receipt)) => {
                            source.source_authority = Some(authority);
                            source.source_authority_receipt = Some(receipt);
                        }
                        Ok(Err(error)) => {
                            handle_source_authority_error(&mut source, authority, error, &source_id)
                        }
                        Err(error) => retain_pending_source_authority(
                            &mut source,
                            authority,
                            Some(pending),
                            format!(
                                "source-capacity registration acknowledgement was not observed: {error}"
                            ),
                            &source_id,
                        ),
                    },
                    Err(error) => {
                        report_source_authority_issue_for_source(
                            &source_id,
                            "source-capacity registration was not admitted; no owner effect was acknowledged",
                            error,
                        );
                        drop(authority);
                    }
                },
                Err(error) => {
                    report_source_authority_issue_for_source(
                        &source_id,
                        "source-capacity confirmation could not be prepared; no owner effect was attempted",
                        error,
                    );
                    drop(authority);
                }
            },
            Err(error) => report_source_authority_issue_for_source(
                &source_id,
                "source attached without a validated capacity handoff",
                error,
            ),
        }
    }
    sources.insert(source_id.clone(), source);
    if !publication_is_current(admission, &source_id, lifecycle_generation, None) {
        if let Some(source) = sources.remove(&source_id) {
            if let Some(journal) = journal {
                match retire_source(source_id.clone(), source, journal, pending_finalizations) {
                    RetireSourceOutcome::Removed
                    | RetireSourceOutcome::FinalizationPending { .. }
                    | RetireSourceOutcome::Unresolved { .. } => {}
                    RetireSourceOutcome::Retained { source, reason } => {
                        report_source_authority_issue_for_source(
                            &source_id,
                            "stale registration retained source retirement evidence",
                            reason,
                        );
                        sources.insert(source_id.clone(), source);
                    }
                }
            }
        }
        if let Some(test_gate) = test_gate {
            test_gate.remove_watcher_signals(&source_id);
        }
        return;
    }
    if let Some(source) = sources.get(&source_id) {
        let _ = publish_source_if_current(
            admission,
            reservation,
            &source_id,
            lifecycle_generation,
            None,
            source,
            CatalogEvent::Registered {
                source_id: source_id.clone(),
                lifecycle_generation,
            },
        );
    }
    if let Some(snapshot) = sources
        .get(&source_id)
        .and_then(|source| source.snapshot.clone())
    {
        if let Some(source) = sources.get(&source_id) {
            let _ = publish_source_if_current(
                admission,
                reservation,
                &source_id,
                lifecycle_generation,
                None,
                source,
                CatalogEvent::SnapshotReady { snapshot },
            );
        }
    }
}

fn request_audit(
    source_id: SourceId,
    lifecycle_generation: u64,
    profile_guard: &WritableProfileGuard,
    reservation: &mut EventReservation<'_>,
    admission: &Arc<Mutex<AdmissionState>>,
    sources: &mut HashMap<SourceId, RegisteredSource>,
    trigger: AuditTrigger,
    test_gate: Option<&Arc<CatalogTestGate>>,
    watcher_mode: WatcherMode,
) -> AuditDisposition {
    let Some(current_generation) = sources
        .get(&source_id)
        .map(|source| source.lifecycle_generation)
    else {
        emit_failure(
            reservation,
            admission,
            Some(source_id.clone()),
            Some(lifecycle_generation),
            CatalogOperation::Audit,
            CatalogError::NotRegistered(source_id),
        );
        return AuditDisposition::Failed {
            retryable: false,
            root_stale: false,
        };
    };
    if let Err(error) = ensure_generation(&source_id, current_generation, lifecycle_generation) {
        emit_failure(
            reservation,
            admission,
            Some(source_id),
            Some(lifecycle_generation),
            CatalogOperation::Audit,
            error,
        );
        return AuditDisposition::Failed {
            retryable: false,
            root_stale: false,
        };
    }
    // Watcher-triggered audits invalidate query and inspection generations before writes.
    {
        let mut state = admission.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((_, _, token)) = state.index_queries.remove(&source_id) {
            token.store(true, Ordering::Release);
        }
        if let Some(cancellation) = state.index_inspections.remove(&source_id) {
            cancellation.cancel();
        }
    }
    if let Some(source) = sources.get_mut(&source_id) {
        // An audit is an independent revision authority. A later compound command must not
        // implicitly chain across it, even if this audit ultimately gets canceled or fails.
        source.curation_lineage = None;
    }
    let Some(token) = begin_source_attempt(admission, &source_id, lifecycle_generation) else {
        return AuditDisposition::Canceled;
    };
    admission
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .active_audits
        .insert(
            source_id.clone(),
            (lifecycle_generation, Arc::clone(&token)),
        );
    let Some(source) = sources.get_mut(&source_id) else {
        finish_audit_attempt(admission, &source_id, &token);
        return AuditDisposition::Canceled;
    };
    source.attempt_token = Some(Arc::clone(&token));
    if let Some(test_gate) = test_gate {
        test_gate.before_audit();
    }
    let result = preflight_audit_root(source, &source_id)
        .and_then(|()| {
            maintain_catalog_database(
                &source.database,
                profile_guard,
                Some(&token),
                Some(&source.database.writer),
                || token.load(Ordering::Acquire),
            )
        })
        .and_then(|()| {
            audit_source(
                source,
                profile_guard,
                &source_id,
                &token,
                admission,
                watcher_mode,
                test_gate.map(Arc::as_ref),
            )
        });
    let disposition = match result {
        Ok(snapshot) => {
            source.known_root_identity = Some(snapshot.root_identity.clone());
            source.snapshot = Some(snapshot.clone());
            let published = publish_source_if_current(
                admission,
                reservation,
                &source_id,
                lifecycle_generation,
                Some(&token),
                source,
                CatalogEvent::AuditCommitted { snapshot },
            );
            if published {
                if matches!(trigger, AuditTrigger::Explicit) {
                    source.watcher_schedule.initial_audit_complete();
                    source
                        .watcher_schedule
                        .audit_succeeded(source.watcher.is_some(), Instant::now());
                }
                AuditDisposition::Committed
            } else {
                AuditDisposition::Canceled
            }
        }
        Err(error) => {
            let incomplete = matches!(error, CatalogError::AuditIncomplete { .. });
            let (retryable, root_stale) = audit_error_policy(&error);
            let published = publish_if_current(
                admission,
                reservation,
                &source_id,
                lifecycle_generation,
                Some(&token),
                CatalogEvent::Failed {
                    source_id: Some(source_id.clone()),
                    lifecycle_generation: Some(lifecycle_generation),
                    operation: CatalogOperation::Audit,
                    error,
                },
            );
            if published {
                if incomplete {
                    AuditDisposition::Incomplete
                } else {
                    AuditDisposition::Failed {
                        retryable,
                        root_stale,
                    }
                }
            } else {
                AuditDisposition::Canceled
            }
        }
    };
    if finish_audit_attempt(admission, &source_id, &token)
        && matches!(disposition, AuditDisposition::Canceled)
    {
        let _ = publish_if_current(
            admission,
            reservation,
            &source_id,
            lifecycle_generation,
            None,
            CatalogEvent::AuditCanceled {
                source_id: source_id.clone(),
                lifecycle_generation,
            },
        );
    }
    disposition
}

fn audit_error_policy(error: &CatalogError) -> (bool, bool) {
    let root_stale = matches!(
        error,
        CatalogError::StaleRootGeneration { .. }
            | CatalogError::InvalidRoot(_)
            | CatalogError::SourceUnavailable(_)
    );
    let retryable = !root_stale
        && !matches!(
            error,
            CatalogError::ProfileUnavailable(_)
                | CatalogError::SourceIdentityUncertain(_)
                | CatalogError::DatabaseIntegrityUncertain(_)
                | CatalogError::StaleLifecycleGeneration { .. }
        );
    (retryable, root_stale)
}

impl CatalogError {
    /// Whether an audit failure can be retried against the current source owner.
    pub fn audit_retryable(&self) -> bool {
        audit_error_policy(self).0
    }
}

fn request_wav_metadata(
    source_id: SourceId,
    lifecycle_generation: u64,
    expected_revision: u64,
    request_id: u64,
    requested_paths: Vec<PathBuf>,
    profile_guard: &WritableProfileGuard,
    reservation: &mut EventReservation<'_>,
    admission: &Arc<Mutex<AdmissionState>>,
    sources: &mut HashMap<SourceId, RegisteredSource>,
) {
    let Some(current_generation) = sources
        .get(&source_id)
        .map(|source| source.lifecycle_generation)
    else {
        let error = CatalogError::NotRegistered(source_id.clone());
        emit_metadata_failure(
            reservation,
            admission,
            source_id,
            lifecycle_generation,
            expected_revision,
            request_id,
            error,
        );
        return;
    };
    if let Err(error) = ensure_generation(&source_id, current_generation, lifecycle_generation) {
        emit_metadata_failure(
            reservation,
            admission,
            source_id,
            lifecycle_generation,
            expected_revision,
            request_id,
            error,
        );
        return;
    }
    let Some(token) = begin_source_read_attempt(admission, &source_id, lifecycle_generation) else {
        return;
    };
    let Some(source) = sources.get_mut(&source_id) else {
        return;
    };
    source.attempt_token = Some(Arc::clone(&token));
    let result = wav_metadata::read_patch(
        source,
        &source_id,
        lifecycle_generation,
        expected_revision,
        requested_paths,
        &token,
        admission,
        profile_guard,
    );
    match result {
        Ok(patch) => {
            if !publication_is_current(admission, &source_id, lifecycle_generation, Some(&token)) {
                return;
            }
            let Some(snapshot) = source.snapshot.as_mut() else {
                emit_metadata_failure(
                    reservation,
                    admission,
                    source_id,
                    lifecycle_generation,
                    expected_revision,
                    request_id,
                    CatalogError::SnapshotUnavailable,
                );
                return;
            };
            for path in &patch.requested_paths {
                snapshot.wav_metadata.remove(path);
            }
            for path in &patch.manifest_paths {
                snapshot.wav_metadata.remove(path);
            }
            snapshot.wav_metadata.extend(patch.metadata.clone());
            let _ = publish_source_if_current(
                admission,
                reservation,
                &source_id,
                lifecycle_generation,
                Some(&token),
                source,
                CatalogEvent::WavMetadataReady {
                    source_id: source_id.clone(),
                    lifecycle_generation,
                    root_identity: patch.root_identity,
                    revision: patch.revision,
                    request_id,
                    requested_paths: patch.requested_paths,
                    metadata: patch.metadata,
                },
            );
        }
        Err(error) => {
            emit_metadata_failure(
                reservation,
                admission,
                source_id,
                lifecycle_generation,
                expected_revision,
                request_id,
                error,
            );
        }
    }
}

fn read_snapshot(
    source_id: SourceId,
    expected_revision: Option<u64>,
    profile_guard: &WritableProfileGuard,
    reservation: &mut EventReservation<'_>,
    admission: &Arc<Mutex<AdmissionState>>,
    sources: &mut HashMap<SourceId, RegisteredSource>,
) {
    let Some(source) = sources.get_mut(&source_id) else {
        emit_failure(
            reservation,
            admission,
            Some(source_id.clone()),
            None,
            CatalogOperation::ReadSnapshot,
            CatalogError::NotRegistered(source_id),
        );
        return;
    };
    let lifecycle_generation = source.lifecycle_generation;
    if let Err(error) = profile_guard.validate_current() {
        emit_failure(
            reservation,
            admission,
            Some(source_id.clone()),
            Some(source.lifecycle_generation),
            CatalogOperation::ReadSnapshot,
            catalog_error_from_db_for_source(&source_id, SourceDbError::ProfileOwnership(error)),
        );
        return;
    }
    if let Err(error) = source
        .database
        .validate_profile_guard(profile_guard)
        .map_err(|error| catalog_error_from_db_for_source(&source_id, error))
    {
        emit_failure(
            reservation,
            admission,
            Some(source_id),
            Some(source.lifecycle_generation),
            CatalogOperation::ReadSnapshot,
            error,
        );
        return;
    }
    let identity = match source_root_identity(&source.root) {
        Ok(identity) => identity,
        Err(error) => {
            emit_failure(
                reservation,
                admission,
                Some(source_id),
                Some(source.lifecycle_generation),
                CatalogOperation::ReadSnapshot,
                error,
            );
            return;
        }
    };
    let result = read_snapshot_from_database(
        &source.database,
        profile_guard,
        &source_id,
        source.lifecycle_generation,
        &identity,
        || !publication_is_current(admission, &source_id, lifecycle_generation, None),
    );
    match result {
        Ok(mut snapshot) => {
            if let Some(expected) = expected_revision
                && expected != snapshot.committed_revision
            {
                emit_failure(
                    reservation,
                    admission,
                    Some(source_id),
                    Some(source.lifecycle_generation),
                    CatalogOperation::ReadSnapshot,
                    CatalogError::StaleRevision {
                        expected,
                        actual: snapshot.committed_revision,
                    },
                );
                return;
            }
            if let Err(error) = attach_wav_metadata(
                &mut snapshot,
                &source.root,
                &source.database,
                profile_guard,
                &source_id,
                &identity,
                || !publication_is_current(admission, &source_id, lifecycle_generation, None),
            ) {
                emit_failure(
                    reservation,
                    admission,
                    Some(source_id),
                    Some(source.lifecycle_generation),
                    CatalogOperation::ReadSnapshot,
                    error,
                );
                return;
            }
            source.known_root_identity = Some(snapshot.root_identity.clone());
            source.snapshot = Some(snapshot.clone());
            let _ = publish_source_if_current(
                admission,
                reservation,
                &source_id,
                lifecycle_generation,
                None,
                source,
                CatalogEvent::SnapshotReady { snapshot },
            );
        }
        Err(error) => emit_failure(
            reservation,
            admission,
            Some(source_id),
            Some(source.lifecycle_generation),
            CatalogOperation::ReadSnapshot,
            error,
        ),
    }
}

fn remove_source(
    source_id: SourceId,
    lifecycle_generation: u64,
    reservation: &mut EventReservation<'_>,
    admission: &Arc<Mutex<AdmissionState>>,
    sources: &mut HashMap<SourceId, RegisteredSource>,
    pending_finalizations: &mut HashMap<SourceId, PendingSourceFinalization>,
    test_gate: Option<&Arc<CatalogTestGate>>,
    journal: Option<&OperationJournalClient>,
) {
    if let Some(mut pending) = pending_finalizations.remove(&source_id) {
        let Some(journal) = journal else {
            pending_finalizations.insert(source_id.clone(), pending);
            emit_failure(
                reservation,
                admission,
                Some(source_id.clone()),
                Some(lifecycle_generation),
                CatalogOperation::Remove,
                CatalogError::DatabaseIntegrityUncertain(String::from(
                    "source retirement finalization cannot be retried without the journal owner",
                )),
            );
            return;
        };
        if !poll_pending_source_finalization(&mut pending, journal) {
            let reason = pending.reason.clone();
            pending_finalizations.insert(source_id.clone(), pending);
            report_source_authority_issue_for_source(
                &source_id,
                "source retirement finalization remains unresolved before removal retry",
                &reason,
            );
            emit_failure(
                reservation,
                admission,
                Some(source_id.clone()),
                Some(lifecycle_generation),
                CatalogOperation::Remove,
                CatalogError::DatabaseIntegrityUncertain(format!(
                    "source retirement finalization remains unresolved before removal retry: {reason}"
                )),
            );
            return;
        }
    }
    let Some(source) = sources.get(&source_id) else {
        let _ =
            publish_removal_if_current(admission, reservation, &source_id, lifecycle_generation);
        return;
    };
    if let Err(error) = ensure_generation(
        &source_id,
        source.lifecycle_generation,
        lifecycle_generation,
    ) {
        emit_failure(
            reservation,
            admission,
            Some(source_id),
            Some(lifecycle_generation),
            CatalogOperation::Remove,
            error,
        );
        return;
    }
    let source = sources
        .remove(&source_id)
        .expect("source was checked immediately above");
    if let Some(journal) = journal {
        match retire_source(source_id.clone(), source, journal, pending_finalizations) {
            RetireSourceOutcome::Removed => {}
            RetireSourceOutcome::FinalizationPending { reason } => {
                if let Some(test_gate) = test_gate {
                    test_gate.remove_watcher_signals(&source_id);
                }
                report_source_authority_issue_for_source(
                    &source_id,
                    "source lease retired but finalization remains pending",
                    &reason,
                );
                emit_failure(
                    reservation,
                    admission,
                    Some(source_id.clone()),
                    Some(lifecycle_generation),
                    CatalogOperation::Remove,
                    CatalogError::DatabaseIntegrityUncertain(format!(
                        "source lease retired but finalization remains pending: {reason}"
                    )),
                );
                return;
            }
            RetireSourceOutcome::Unresolved { reason } => {
                if let Some(test_gate) = test_gate {
                    test_gate.remove_watcher_signals(&source_id);
                }
                report_source_authority_issue_for_source(
                    &source_id,
                    "source lease retirement remains unresolved without a sealed acknowledgement",
                    &reason,
                );
                emit_failure(
                    reservation,
                    admission,
                    Some(source_id.clone()),
                    Some(lifecycle_generation),
                    CatalogOperation::Remove,
                    CatalogError::DatabaseIntegrityUncertain(format!(
                        "source lease retirement remains unresolved without a sealed acknowledgement: {reason}"
                    )),
                );
                return;
            }
            RetireSourceOutcome::Retained { source, reason } => {
                report_source_authority_issue_for_source(
                    &source_id,
                    "source retirement remains pending; keeping the source registered",
                    &reason,
                );
                sources.insert(source_id.clone(), source);
                emit_failure(
                    reservation,
                    admission,
                    Some(source_id.clone()),
                    Some(lifecycle_generation),
                    CatalogOperation::Remove,
                    CatalogError::SourceIdentityUncertain(format!(
                        "source retirement remains pending; keeping the source registered: {reason}"
                    )),
                );
                return;
            }
        }
    } else {
        drop(source);
    }
    if let Some(test_gate) = test_gate {
        test_gate.remove_watcher_signals(&source_id);
    }
    let _ = publish_removal_if_current(admission, reservation, &source_id, lifecycle_generation);
}

fn retarget_previous_source(
    source_id: SourceId,
    mut previous: RegisteredSource,
    canonical_root: &Path,
    profile_guard: &WritableProfileGuard,
    journal: Option<&OperationJournalClient>,
    pending_finalizations: &mut HashMap<SourceId, PendingSourceFinalization>,
) -> Result<SourceDatabase, SourceDbError> {
    if pending_finalizations.contains_key(&source_id) {
        let Some(journal) = journal else {
            return Err(SourceDbError::SourceLease(
                SourceLeaseError::ControlUnavailable,
            ));
        };
        let resolved = pending_finalizations
            .get_mut(&source_id)
            .is_some_and(|pending| poll_pending_source_finalization(pending, journal));
        if !resolved {
            return Err(SourceDbError::SourceLease(
                SourceLeaseError::ControlUnavailable,
            ));
        }
        pending_finalizations.remove(&source_id);
    }
    if previous.source_authority_pending.is_some() {
        return Err(SourceDbError::SourceLease(
            SourceLeaseError::ControlUnavailable,
        ));
    }
    let mut retarget_context = None;
    let mut old_receipt = None;
    if let (Some(authority), Some(receipt), Some(journal)) = (
        previous.source_authority.take(),
        previous.source_authority_receipt.take(),
        journal,
    ) {
        let mut drain = journal
            .begin_source_drain(receipt.clone())
            .map_err(|_| SourceDbError::SourceLease(SourceLeaseError::ControlUnavailable))?;
        match drain.recv_timeout(SOURCE_AUTHORITY_HANDOFF_TIMEOUT) {
            Ok(Ok(())) => {}
            Ok(Err(_)) | Err(_) => {
                return Err(SourceDbError::SourceLease(
                    SourceLeaseError::ControlUnavailable,
                ));
            }
        }
        let context = authority
            .detach_for_retarget()
            .map_err(|_| SourceDbError::SourceLease(SourceLeaseError::ControlUnavailable))?;
        retarget_context = Some(context);
        old_receipt = Some((receipt, journal));
    }

    let database = previous.database.into_database();
    let result = if let Some(context) = retarget_context.as_mut() {
        database.retarget_catalog_root_with_source_authority(canonical_root, profile_guard, context)
    } else {
        database.retarget_catalog_root(canonical_root, profile_guard)
    };

    if let (Some(context), Some((receipt, journal))) = (retarget_context, old_receipt) {
        match context.acknowledgement_after_retarget_commit() {
            Ok(acknowledgement) => {
                let pending = PendingSourceFinalization {
                    receipt,
                    acknowledgement,
                    result: None,
                    reason: String::from(
                        "retarget old-generation retirement finalization is pending",
                    ),
                };
                pending_finalizations.insert(source_id.clone(), pending);
                if let Some(pending) = pending_finalizations.get_mut(&source_id)
                    && poll_pending_source_finalization(pending, journal)
                {
                    pending_finalizations.remove(&source_id);
                } else if let Some(pending) = pending_finalizations.get(&source_id) {
                    report_source_authority_issue_for_source(
                        &source_id,
                        "retarget old-generation retirement finalization remains pending",
                        &pending.reason,
                    );
                }
            }
            Err(error) => report_source_authority_issue_for_source(
                &source_id,
                "retarget did not produce a committed old-generation acknowledgement",
                error,
            ),
        }
    }
    result
}

fn report_source_authority_issue(detail: &str, error: impl std::fmt::Display) {
    eprintln!("yield source-capacity handoff: {detail}: {error}");
}

fn report_source_authority_issue_for_source(
    source_id: &SourceId,
    detail: &str,
    error: impl std::fmt::Display,
) {
    eprintln!("yield source-capacity handoff for {source_id:?}: {detail}: {error}");
}

fn retain_pending_source_authority(
    source: &mut RegisteredSource,
    authority: SourceAuthorityRegistration,
    result: Option<OperationJournalRequest<SourceAuthorityRegistrationReceipt>>,
    reason: String,
    source_id: &SourceId,
) {
    eprintln!(
        "yield source-capacity handoff for {source_id:?}: {reason}; retaining opaque retirement evidence"
    );
    source.source_authority_pending = Some(PendingSourceAuthority {
        authority,
        result,
        reason,
    });
}

fn handle_source_authority_error(
    source: &mut RegisteredSource,
    authority: SourceAuthorityRegistration,
    error: OperationJournalOwnerError,
    source_id: &SourceId,
) {
    match error {
        OperationJournalOwnerError::SourceAuthorityRecoveryRequired {
            reason,
            receipt: Some(receipt),
        } => {
            eprintln!(
                "yield source-capacity handoff for {source_id:?}: partial registration retained: {reason}"
            );
            source.source_authority = Some(authority);
            source.source_authority_receipt = Some(receipt);
        }
        error => {
            report_source_authority_issue_for_source(
                source_id,
                "source-capacity registration was rejected before durable owner effects",
                error,
            );
            drop(authority);
        }
    }
}

fn poll_pending_source_authority<D>(source: &mut RegisteredSource<D>) -> Result<(), String> {
    let Some(mut pending) = source.source_authority_pending.take() else {
        return Ok(());
    };
    let Some(result) = pending.result.as_mut() else {
        let reason = pending.reason.clone();
        source.source_authority_pending = Some(pending);
        return Err(reason);
    };
    match result.try_result() {
        Ok(Ok(receipt)) => {
            source.source_authority = Some(pending.authority);
            source.source_authority_receipt = Some(receipt);
            Ok(())
        }
        Ok(Err(error)) => match error {
            OperationJournalOwnerError::SourceAuthorityRecoveryRequired {
                reason,
                receipt: Some(receipt),
            } => {
                source.source_authority = Some(pending.authority);
                source.source_authority_receipt = Some(receipt);
                eprintln!(
                    "yield source-capacity handoff: late partial registration retained: {reason}"
                );
                Ok(())
            }
            error => {
                report_source_authority_issue(
                    "late source registration was rejected before durable owner effects",
                    error,
                );
                drop(pending.authority);
                Ok(())
            }
        },
        Err(OperationJournalRequestError::Empty) => {
            let reason = format!("source registration remains pending: {}", pending.reason);
            source.source_authority_pending = Some(pending);
            Err(reason)
        }
        Err(OperationJournalRequestError::Disconnected) => {
            pending.result = None;
            pending.reason = format!(
                "source registration result disconnected: {}",
                pending.reason
            );
            let reason = pending.reason.clone();
            source.source_authority_pending = Some(pending);
            Err(reason)
        }
    }
}

/// Poll or submit one bounded source-retirement finalization.
///
/// The caller stores the carrier before entering this function. A live request is always polled
/// first, so a timeout never causes a duplicate command. Known rejection/disconnection clears
/// only the request handle; the receipt and sealed acknowledgement remain for a later explicit
/// retry boundary.
fn poll_pending_source_finalization(
    pending: &mut PendingSourceFinalization,
    journal: &OperationJournalClient,
) -> bool {
    let request = if let Some(request) = pending.result.take() {
        request
    } else {
        match journal
            .finalize_source_retirement(pending.receipt.clone(), pending.acknowledgement.clone())
        {
            Ok(request) => request,
            Err(error) => {
                pending.reason = format!(
                    "source retirement finalization was not admitted; sealed acknowledgement retained: {error}"
                );
                return false;
            }
        }
    };
    let mut request = request;
    match request.recv_timeout(SOURCE_AUTHORITY_HANDOFF_TIMEOUT) {
        Ok(Ok(())) => true,
        Ok(Err(error)) => {
            pending.reason = format!(
                "source retirement finalization failed; sealed acknowledgement retained: {error}"
            );
            false
        }
        Err(OperationJournalRequestError::Empty) => {
            pending.result = Some(request);
            pending.reason = String::from(
                "source retirement finalization acknowledgement is pending; sealed acknowledgement retained",
            );
            false
        }
        Err(OperationJournalRequestError::Disconnected) => {
            pending.reason = String::from(
                "source retirement finalization result disconnected; sealed acknowledgement retained",
            );
            false
        }
    }
}

// Private consume-only close contract shared by ordinary and unavailable retained owners.
trait SourceRetirementDatabase {
    fn close_ready(&self) -> bool;
    fn close_with_authority(
        self,
        authority: &mut SourceAuthorityRegistration,
    ) -> Result<SourceAuthorityRetirementAck, SourceAuthorityError>;
}
impl SourceRetirementDatabase for CatalogSourceDatabase {
    fn close_ready(&self) -> bool {
        self.source_authority_close_ready()
    }
    fn close_with_authority(
        self,
        authority: &mut SourceAuthorityRegistration,
    ) -> Result<SourceAuthorityRetirementAck, SourceAuthorityError> {
        authority.close_database(self.into_database())
    }
}
impl SourceRetirementDatabase
    for yield_library::sample_sources::wal_transport::SourceWalProducerOwner
{
    fn close_ready(&self) -> bool {
        self.source_authority_close_ready()
    }
    fn close_with_authority(
        self,
        authority: &mut SourceAuthorityRegistration,
    ) -> Result<SourceAuthorityRetirementAck, SourceAuthorityError> {
        self.close_for_retirement(authority)
    }
}

/// Retire one source. Failures before the source lease is consumed return the complete source so
/// the worker can keep its opaque authority and retry evidence. Once the source-owner close has
/// consumed the database, the sealed acknowledgement is moved into the worker-owned
/// `pending_finalizations` map before any finalize command is submitted.
fn retire_source<D: SourceRetirementDatabase>(
    source_id: SourceId,
    mut source: RegisteredSource<D>,
    journal: &OperationJournalClient,
    pending_finalizations: &mut HashMap<SourceId, PendingSourceFinalization>,
) -> RetireSourceOutcome<D> {
    // A source ID can reach this helper again while an earlier generation's sealed
    // acknowledgement is still pending. Resolve that carrier before consuming the new source;
    // otherwise inserting the new generation's carrier could discard the older exact proof.
    if let Some(mut pending) = pending_finalizations.remove(&source_id) {
        if !poll_pending_source_finalization(&mut pending, journal) {
            let reason = pending.reason.clone();
            pending_finalizations.insert(source_id, pending);
            return RetireSourceOutcome::Retained { source, reason };
        }
    }
    if let Some(mut watcher) = source.watcher.take() {
        watcher.close();
    }
    source.snapshot.take();
    source.attempt_token.take();
    source.curation_lineage.take();

    if let Err(reason) = poll_pending_source_authority(&mut source) {
        report_source_authority_issue(
            "source registration is unresolved; retaining source authority evidence",
            &reason,
        );
        return RetireSourceOutcome::Retained { source, reason };
    }
    let Some(receipt) = source.source_authority_receipt.clone() else {
        if source.source_authority_pending.is_some() {
            return RetireSourceOutcome::Retained {
                source,
                reason: String::from("source authority has no durable receipt and remains pending"),
            };
        }
        drop(source.source_authority.take());
        drop(source);
        return RetireSourceOutcome::Removed;
    };
    let Some(mut authority) = source.source_authority.take() else {
        return RetireSourceOutcome::Retained {
            source,
            reason: String::from("source receipt has no source-owner authority guard"),
        };
    };
    let mut drain = match journal.begin_source_drain(receipt.clone()) {
        Ok(request) => request,
        Err(error) => {
            let reason = format!("source drain command was not admitted: {error}");
            source.source_authority = Some(authority);
            report_source_authority_issue(&reason, "retaining journal evidence");
            return RetireSourceOutcome::Retained { source, reason };
        }
    };
    match drain.recv_timeout(SOURCE_AUTHORITY_HANDOFF_TIMEOUT) {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            let reason = format!("source drain failed: {error}");
            source.source_authority = Some(authority);
            report_source_authority_issue(&reason, "retaining journal evidence");
            return RetireSourceOutcome::Retained { source, reason };
        }
        Err(error) => {
            let reason = format!("source drain acknowledgement was uncertain: {error}");
            source.source_authority = Some(authority);
            report_source_authority_issue(&reason, "retaining journal evidence");
            return RetireSourceOutcome::Retained { source, reason };
        }
    }
    if !source.database.close_ready() {
        let reason = String::from("source retirement is blocked by retained snapshots");
        source.source_authority = Some(authority);
        report_source_authority_issue(&reason, "retaining journal evidence");
        return RetireSourceOutcome::Retained { source, reason };
    }
    let RegisteredSource { database, .. } = source;
    let acknowledgement = match database.close_with_authority(&mut authority) {
        Ok(acknowledgement) => acknowledgement,
        Err(error) => {
            report_source_authority_issue(
                "source retirement failed after drain; no retirement acknowledgement emitted",
                &error,
            );
            return RetireSourceOutcome::Unresolved {
                reason: format!("source retirement failed after drain: {error}"),
            };
        }
    };
    // The source database and authority wrapper are deliberately gone before this carrier is
    // stored. The journal receipt plus sealed acknowledgement are sufficient for an exact retry.
    drop(authority);
    pending_finalizations.insert(
        source_id.clone(),
        PendingSourceFinalization {
            receipt,
            acknowledgement,
            result: None,
            reason: String::from(
                "source retirement finalization acknowledgement is pending; sealed acknowledgement retained",
            ),
        },
    );
    if let Some(pending) = pending_finalizations.get_mut(&source_id)
        && poll_pending_source_finalization(pending, journal)
    {
        pending_finalizations.remove(&source_id);
        RetireSourceOutcome::Removed
    } else {
        RetireSourceOutcome::FinalizationPending {
            reason: pending_finalizations
                .get(&source_id)
                .map(|pending| pending.reason.clone())
                .unwrap_or_else(|| String::from("source retirement finalization remains pending")),
        }
    }
}

struct CatalogScanWriter<'a> {
    profile_guard: &'a WritableProfileGuard,
    database: &'a SourceDatabase,
    cancel: Option<&'a AtomicBool>,
    owner: Option<&'a SourceWriter>,
    lifecycle: Option<CatalogScanLifecycle<'a>>,
}

#[derive(Clone, Copy)]
struct CatalogScanLifecycle<'a> {
    admission: &'a Mutex<AdmissionState>,
    source_id: &'a SourceId,
    generation: u64,
    token: &'a Arc<AtomicBool>,
}

impl<'a> ScanWriter for CatalogScanWriter<'a> {
    type Guard = Option<MutexGuard<'a, AdmissionState>>;

    fn lock(&self, phase: ScanWritePhase) -> Self::Guard {
        self.try_lock(phase)
            .expect("catalog scan writer lock must retain source authority")
    }

    fn try_lock(&self, _phase: ScanWritePhase) -> Result<Self::Guard, ScanError> {
        if self.lifecycle.is_none()
            && self
                .cancel
                .is_some_and(|cancel| cancel.load(Ordering::Acquire))
        {
            return Err(ScanError::Canceled);
        }
        self.validate_authority()?;
        self.lock_lifecycle(true)
    }

    fn try_lock_cleanup(&self) -> Result<Self::Guard, ScanError> {
        self.validate_authority()?;
        self.lock_lifecycle(false)
    }

    fn begin_directory_truth_generation(
        &self,
        db: &SourceDatabase,
        expected_entry_count: u64,
    ) -> Result<u64, ScanError> {
        let owner = self.owner.ok_or_else(|| {
            ScanError::SourceOwner(String::from("catalog audit has no retained source writer"))
        })?;
        if !std::ptr::eq(db, owner.catalog_database()) {
            return Err(ScanError::SourceOwner(String::from(
                "directory staging belongs to another source database",
            )));
        }
        owner
            .begin_scan_directory_truth_generation(expected_entry_count)
            .map_err(scan_writer_error)
    }

    fn stage_directory_truth_entries(
        &self,
        db: &SourceDatabase,
        generation: u64,
        entries: &[SourceDirectoryEntry],
    ) -> Result<(), ScanError> {
        let owner = self.owner.ok_or_else(|| {
            ScanError::SourceOwner(String::from("catalog audit has no retained source writer"))
        })?;
        if !std::ptr::eq(db, owner.catalog_database()) {
            return Err(ScanError::SourceOwner(String::from(
                "directory staging belongs to another source database",
            )));
        }
        owner
            .stage_scan_directory_truth_entries(generation, entries)
            .map_err(scan_writer_error)
    }

    fn discard_directory_truth_generation_batch(
        &self,
        db: &SourceDatabase,
        generation: u64,
        requested_limit: usize,
    ) -> Result<yield_library::sample_sources::db::SourceDirectoryTruthCleanup, ScanError> {
        if let Some(owner) = self.owner {
            if !std::ptr::eq(db, owner.catalog_database()) {
                return Err(ScanError::SourceOwner(String::from(
                    "directory staging belongs to another source database",
                )));
            }
            owner
                .discard_scan_directory_truth_generation_batch(generation, requested_limit)
                .map_err(scan_writer_error)
        } else {
            // Legacy direct-database maintenance fixtures retain the profile guard.
            Ok(db.discard_source_directory_truth_generation_batch(generation, requested_limit)?)
        }
    }

    fn commit_bounded_manifest_batch(
        &self,
        batch: SourceWriteBatch<'_>,
        expected_revision: u64,
    ) -> Result<ManifestCommitResult, ScanError> {
        let owner = self.owner.ok_or_else(|| {
            ScanError::SourceOwner(String::from("catalog scan has no retained source writer"))
        })?;
        let fence = owner.current_scan_fence().map_err(scan_writer_error)?;
        if fence.revision() != expected_revision {
            return Err(ScanError::StaleRevision {
                expected: expected_revision,
                actual: fence.revision(),
            });
        }
        owner
            .commit_scan_manifest_batch(&fence, batch)
            .map_err(scan_writer_error)
    }

    fn commit_pending_rename_scan_completion(
        &self,
        batch: SourceWriteBatch<'_>,
        expected_revision: u64,
    ) -> Result<(), ScanError> {
        self.validate_authority()?;
        let owner = self.owner.ok_or_else(|| {
            ScanError::SourceOwner(String::from("catalog scan has no retained source writer"))
        })?;
        let fence = owner.current_scan_fence().map_err(scan_writer_error)?;
        if fence.revision() != expected_revision {
            return Err(ScanError::StaleRevision {
                expected: expected_revision,
                actual: fence.revision(),
            });
        }
        owner
            .commit_scan_pending_rename_completion(&fence, batch)
            .map_err(scan_writer_error)
    }

    fn commit_scan_audit_completion(
        &self,
        batch: SourceWriteBatch<'_>,
        generation: u64,
        expected_revision: u64,
        completed_at: i64,
        root_identity: RootIdentity,
        audit_request: Option<&SourceAuditRequest>,
    ) -> Result<(SourceAuditCommit, Vec<SourceManifestEntry>), ScanError> {
        let owner = self.owner.ok_or_else(|| {
            ScanError::SourceOwner(String::from("catalog audit has no retained source writer"))
        })?;
        let fence = owner.current_scan_fence().map_err(scan_writer_error)?;
        if fence.revision() != expected_revision {
            return Err(ScanError::StaleRevision {
                expected: expected_revision,
                actual: fence.revision(),
            });
        }
        owner
            .commit_scan_audit_completion(
                &fence,
                batch,
                generation,
                completed_at,
                root_identity,
                audit_request,
            )
            .map_err(scan_writer_error)
    }
}

fn scan_writer_error(error: SourceWriterError) -> ScanError {
    match error {
        SourceWriterError::Database(error) => ScanError::Db(error),
        SourceWriterError::StaleRevision { expected, actual } => {
            ScanError::StaleRevision { expected, actual }
        }
        error => ScanError::SourceOwner(error.to_string()),
    }
}

impl<'a> CatalogScanWriter<'a> {
    fn validate_authority(&self) -> Result<(), ScanError> {
        self.profile_guard
            .validate_current()
            .map_err(|error| ScanError::Db(SourceDbError::ProfileOwnership(error)))?;
        self.database
            .validate_profile_guard(self.profile_guard)
            .map_err(ScanError::Db)?;
        if let Some(owner) = self.owner {
            owner.current_scan_fence().map_err(scan_writer_error)?;
        }
        Ok(())
    }

    fn lock_lifecycle(
        &self,
        check_cancel: bool,
    ) -> Result<Option<MutexGuard<'a, AdmissionState>>, ScanError> {
        let Some(lifecycle) = self.lifecycle else {
            return Ok(None);
        };
        let state = lifecycle
            .admission
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let actual = state.sources.get(lifecycle.source_id);
        if actual.is_none_or(|source| {
            !source.active || source.lifecycle_generation != lifecycle.generation
        }) || state.shutdown
            || state.closed
        {
            return Err(ScanError::StaleLifecycle {
                expected: lifecycle.generation,
                actual: actual.map(|source| source.lifecycle_generation),
            });
        }
        let same_attempt = actual
            .and_then(|source| source.attempt_token.as_ref())
            .is_some_and(|token| Arc::ptr_eq(token, lifecycle.token));
        if !same_attempt || (check_cancel && lifecycle.token.load(Ordering::Acquire)) {
            return Err(ScanError::Canceled);
        }
        Ok(Some(state))
    }
}

fn maintain_catalog_database(
    database: &SourceDatabase,
    profile_guard: &WritableProfileGuard,
    cancel: Option<&AtomicBool>,
    owner: Option<&SourceWriter>,
    should_cancel: impl Fn() -> bool,
) -> Result<(), CatalogError> {
    let writer = CatalogScanWriter {
        profile_guard,
        database,
        cancel,
        owner,
        lifecycle: None,
    };

    loop {
        if should_cancel() {
            return Err(CatalogError::Canceled);
        }
        let generations = {
            let _guard = writer
                .try_lock_cleanup()
                .map_err(catalog_maintenance_error)?;
            database
                .staged_source_directory_truth_generations(SOURCE_DIRECTORY_TRUTH_BATCH_LIMIT)
                .map_err(catalog_error_from_db)?
        };
        if generations.is_empty() {
            break;
        }
        for generation in generations {
            loop {
                if should_cancel() {
                    return Err(CatalogError::Canceled);
                }
                let cleanup = {
                    let _guard = writer
                        .try_lock_cleanup()
                        .map_err(catalog_maintenance_error)?;
                    writer
                        .discard_directory_truth_generation_batch(
                            database,
                            generation,
                            SOURCE_DIRECTORY_TRUTH_BATCH_LIMIT,
                        )
                        .map_err(catalog_maintenance_error)?
                };
                if !cleanup.more_work {
                    break;
                }
            }
        }
    }

    loop {
        if should_cancel() {
            return Err(CatalogError::Canceled);
        }
        let cleanup = {
            let _guard = writer
                .try_lock_cleanup()
                .map_err(catalog_maintenance_error)?;
            if let Some(owner) = owner {
                owner
                    .cleanup_scan_directory_truth(SOURCE_DIRECTORY_TRUTH_CLEANUP_LIMIT)
                    .map_err(scan_writer_error)
                    .map_err(catalog_maintenance_error)?
            } else {
                database
                    .cleanup_source_directory_truth(SOURCE_DIRECTORY_TRUTH_CLEANUP_LIMIT)
                    .map_err(catalog_error_from_db)?
            }
        };
        if !cleanup.more_work {
            return Ok(());
        }
    }
}

fn catalog_maintenance_error(error: ScanError) -> CatalogError {
    match error {
        ScanError::Canceled => CatalogError::Canceled,
        ScanError::Db(error) => catalog_error_from_db(error),
        ScanError::Io { path, source } => {
            CatalogError::DatabaseIntegrityUncertain(format!("{}: {source}", path.display()))
        }
        error => CatalogError::Database(error.to_string()),
    }
}

fn preflight_audit_root(
    source: &RegisteredSource,
    source_id: &SourceId,
) -> Result<(), CatalogError> {
    let current_identity = match source_root_identity(&source.root) {
        Ok(identity) => identity,
        Err(CatalogError::StaleRootGeneration { detail, .. }) => {
            return Err(CatalogError::StaleRootGeneration {
                source_id: source_id.clone(),
                detail,
            });
        }
        Err(CatalogError::InvalidRoot(path)) => {
            return Err(CatalogError::StaleRootGeneration {
                source_id: source_id.clone(),
                detail: format!(
                    "registered source root is no longer a directory: {}",
                    path.display()
                ),
            });
        }
        Err(error) => return Err(error),
    };
    if let Some(known) = &source.known_root_identity
        && known != &current_identity
    {
        return Err(CatalogError::StaleRootGeneration {
            source_id: source_id.clone(),
            detail: String::from("root identity differs from the retained catalog snapshot"),
        });
    }
    Ok(())
}

fn audit_source(
    source: &mut RegisteredSource,
    profile_guard: &WritableProfileGuard,
    source_id: &SourceId,
    token: &Arc<AtomicBool>,
    admission: &Arc<Mutex<AdmissionState>>,
    watcher_mode: WatcherMode,
    test_gate: Option<&CatalogTestGate>,
) -> Result<CatalogSnapshot, CatalogError> {
    profile_guard.validate_current().map_err(|error| {
        catalog_error_from_db_for_source(source_id, SourceDbError::ProfileOwnership(error))
    })?;
    source
        .database
        .validate_profile_guard(profile_guard)
        .map_err(|error| catalog_error_from_db_for_source(source_id, error))?;
    let before_identity = source_root_identity(&source.root)?;
    if let Some(known) = &source.known_root_identity
        && known != &before_identity
    {
        return Err(CatalogError::StaleRootGeneration {
            source_id: source_id.clone(),
            detail: String::from("root identity differs from the retained catalog snapshot"),
        });
    }
    #[cfg(target_os = "macos")]
    let bootstrap_capture = if watcher_mode.uses_native_replay()
        && source
            .database
            .read_durable_replay_prior(
                source_id,
                &before_identity,
                WatcherGeneration::new(source.lifecycle_generation),
                WatcherGeneration::new(source.lifecycle_generation),
            )
            .map_err(|error| catalog_error_from_db_for_source(source_id, error))?
            .is_none()
    {
        let spec = SourceWatchSpec::new(
            source_id.clone(),
            source.lifecycle_generation,
            source.root.clone(),
            Some(before_identity.clone()),
        );
        match BootstrapCapture::start(spec, Duration::from_secs(2)) {
            Ok(capture) => Some(capture),
            Err(error) => {
                eprintln!(
                    "yield watcher replay bootstrap for {source_id:?}: stream start: {error:?}"
                );
                None
            }
        }
    } else {
        None
    };
    #[cfg(not(target_os = "macos"))]
    let _ = watcher_mode;
    let writer = CatalogScanWriter {
        profile_guard,
        database: &source.database,
        cancel: Some(token),
        owner: Some(&source.database.writer),
        lifecycle: Some(CatalogScanLifecycle {
            admission,
            source_id,
            generation: source.lifecycle_generation,
            token,
        }),
    };
    let replay_audit_request = source
        .replay
        .as_ref()
        .and_then(|state| state.audit_request.clone());
    let audit = audit_manifest_for_catalog_with_budget_and_progress_and_writer(
        &source.database,
        Some(token),
        now_epoch_seconds(),
        &mut |_, _| {
            if let Some(gate) = test_gate {
                gate.audit_progress(token);
            }
        },
        &writer,
        replay_audit_request.as_ref(),
    )
    .map_err(|error| scan_error(source_id, error))?;
    if token.load(Ordering::Acquire) {
        return Err(CatalogError::Canceled);
    }
    profile_guard.validate_current().map_err(|error| {
        catalog_error_from_db_for_source(source_id, SourceDbError::ProfileOwnership(error))
    })?;
    source
        .database
        .validate_profile_guard(profile_guard)
        .map_err(|error| catalog_error_from_db_for_source(source_id, error))?;
    let after_identity = source_root_identity(&source.root)?;
    let audit_identity = audit.audit_commit.committed_root_identity().clone();
    let audit_revision = audit.audit_commit.committed_source_revision();
    if audit_identity != before_identity || audit_identity != after_identity {
        return Err(CatalogError::StaleRootGeneration {
            source_id: source_id.clone(),
            detail: String::from("root identity changed during authoritative audit"),
        });
    }
    if !publication_is_current(
        admission,
        source_id,
        source.lifecycle_generation,
        Some(token),
    ) {
        return Err(CatalogError::Canceled);
    }
    if source
        .replay
        .as_mut()
        .is_some_and(|state| state.acknowledge_audit(&audit.audit_commit))
    {
        source.replay = None; // Correlated complete owner audit acknowledged the retained boundary.
    }
    #[cfg(target_os = "macos")]
    if let Some(capture) = bootstrap_capture {
        match capture.finish(Duration::from_secs(2)) {
            Ok(candidate) => {
                let coverage = (
                    candidate.history_complete(),
                    candidate.uncertainty(),
                    candidate.events().len(),
                );
                if let Some(evidence) = candidate
                    .into_bootstrap_evidence(WatcherGeneration::new(source.lifecycle_generation))
                {
                    if !publication_is_current(
                        admission,
                        source_id,
                        source.lifecycle_generation,
                        Some(token),
                    ) {
                        return Err(CatalogError::Canceled);
                    }
                    let result = source
                        .database
                        .writer
                        .current_scan_fence()
                        .and_then(|fence| {
                            source.database.writer.commit_bootstrap_replay_checkpoint(
                                &fence,
                                &audit.audit_commit,
                                &evidence,
                            )
                        });
                    if let Err(error) = result {
                        eprintln!(
                            "yield watcher replay bootstrap for {source_id:?}: checkpoint: {error}"
                        );
                    }
                } else {
                    eprintln!(
                        "yield watcher replay bootstrap for {source_id:?}: incomplete coverage: history_complete={}, uncertainty={:?}, changed_paths={}",
                        coverage.0, coverage.1, coverage.2
                    );
                }
            }
            Err(error) => {
                eprintln!("yield watcher replay bootstrap for {source_id:?}: capture: {error:?}");
            }
        }
    }
    source
        .database
        .validate_profile_guard(profile_guard)
        .map_err(|error| catalog_error_from_db_for_source(source_id, error))?;
    let mut snapshot = read_snapshot_from_database(
        &source.database,
        profile_guard,
        source_id,
        source.lifecycle_generation,
        &audit_identity,
        || token.load(Ordering::Acquire),
    )?;
    if snapshot.committed_revision != audit_revision {
        return Err(CatalogError::Audit(format!(
            "audit committed revision {audit_revision}, snapshot read revision {}",
            snapshot.committed_revision
        )));
    }
    attach_wav_metadata(
        &mut snapshot,
        &source.root,
        &source.database,
        profile_guard,
        source_id,
        &audit_identity,
        || token.load(Ordering::Acquire),
    )?;
    Ok(snapshot)
}

fn attach_wav_metadata(
    snapshot: &mut CatalogSnapshot,
    root: &Path,
    database: &SourceDatabase,
    profile_guard: &WritableProfileGuard,
    source_id: &SourceId,
    expected_root_identity: &RootIdentity,
    mut should_cancel: impl FnMut() -> bool,
) -> Result<(), CatalogError> {
    let metadata = read_audio_display_metadata_for_manifest(
        root,
        expected_root_identity,
        &snapshot.manifest,
        &mut should_cancel,
    )
    .map_err(|error| scan_wav_metadata_error(source_id, error))?;
    if should_cancel() {
        return Err(CatalogError::Canceled);
    }
    database
        .validate_profile_guard(profile_guard)
        .map_err(|error| catalog_error_from_db_for_source(source_id, error))?;
    if should_cancel() {
        return Err(CatalogError::Canceled);
    }
    let current_revision = database
        .get_revision()
        .map_err(|error| catalog_error_from_db_for_source(source_id, error))?;
    if current_revision != snapshot.committed_revision {
        return Err(CatalogError::StaleRevision {
            expected: snapshot.committed_revision,
            actual: current_revision,
        });
    }
    snapshot.wav_metadata = metadata
        .into_iter()
        .map(|(path, metadata)| {
            (
                path,
                CatalogWavMetadata {
                    frames: metadata.frames,
                    sample_rate: metadata.sample_rate,
                },
            )
        })
        .collect();
    Ok(())
}

fn read_snapshot_from_database(
    database: &SourceDatabase,
    profile_guard: &WritableProfileGuard,
    source_id: &SourceId,
    lifecycle_generation: u64,
    root_identity: &RootIdentity,
    mut should_cancel: impl FnMut() -> bool,
) -> Result<CatalogSnapshot, CatalogError> {
    database
        .validate_profile_guard(profile_guard)
        .map_err(|error| catalog_error_from_db_for_source(source_id, error))?;
    let Some(audit_metadata) = database
        .last_authoritative_audit_metadata()
        .map_err(|error| catalog_error_from_db_for_source(source_id, error))?
    else {
        return Err(CatalogError::SnapshotUnavailable);
    };
    if &audit_metadata.root_identity != root_identity {
        return Err(CatalogError::StaleRootGeneration {
            source_id: source_id.clone(),
            detail: String::from("persisted catalog root identity does not match source root"),
        });
    }
    let (revision, mut manifest) = database
        .manifest_snapshot_with_revision()
        .map_err(|error| catalog_error_from_db_for_source(source_id, error))?;
    if audit_metadata.source_revision != revision {
        return Err(CatalogError::DirectoryTruthUnavailable(format!(
            "audit metadata revision {} does not match manifest revision {revision}",
            audit_metadata.source_revision
        )));
    }
    // Keep the retained projection ordered by the native path comparator so bounded exact-path
    // patches can validate their subset with binary search. The database query is ordered by its
    // UTF-8 text key, whose punctuation order differs from component-aware Path ordering for
    // cases such as `a.wav` and `a/file.wav`.
    manifest.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    if should_cancel() {
        return Err(CatalogError::Canceled);
    }
    let first_page = database
        .source_directory_truth_page(None, DIRECTORY_PAGE_LIMIT)
        .map_err(|error| catalog_error_from_db_for_source(source_id, error))?;
    let (directory_generation, mut directories, mut cursor) = match first_page.state {
        SourceDirectoryTruthState::Active {
            generation,
            published_source_revision,
        } if published_source_revision == revision => {
            (generation, first_page.entries, first_page.next_cursor)
        }
        state => {
            return Err(CatalogError::DirectoryTruthUnavailable(format!(
                "state {state:?} does not publish manifest revision {revision}"
            )));
        }
    };
    while let Some(next) = cursor.take() {
        if should_cancel() {
            return Err(CatalogError::Canceled);
        }
        let page: SourceDirectoryTruthPage = database
            .source_directory_truth_page(Some(&next), DIRECTORY_PAGE_LIMIT)
            .map_err(|error| catalog_error_from_db_for_source(source_id, error))?;
        match page.state {
            SourceDirectoryTruthState::Active {
                generation,
                published_source_revision,
            } if generation == directory_generation && published_source_revision == revision => {}
            state => {
                return Err(CatalogError::DirectoryTruthUnavailable(format!(
                    "page state {state:?} does not match revision {revision}"
                )));
            }
        }
        directories.extend(page.entries);
        cursor = page.next_cursor;
    }
    let final_revision = database
        .get_revision()
        .map_err(|error| catalog_error_from_db_for_source(source_id, error))?;
    if final_revision != revision {
        return Err(CatalogError::StaleRevision {
            expected: revision,
            actual: final_revision,
        });
    }
    database
        .validate_profile_guard(profile_guard)
        .map_err(|error| catalog_error_from_db_for_source(source_id, error))?;
    let curation_metadata = curation::load_snapshot_curation_metadata(
        database,
        source_id,
        revision,
        &manifest,
        &mut should_cancel,
    )?;
    Ok(CatalogSnapshot {
        source_id: source_id.clone(),
        root_identity: root_identity.clone(),
        lifecycle_generation,
        committed_revision: revision,
        directory_generation,
        manifest,
        directories,
        wav_metadata: BTreeMap::new(),
        curation_metadata,
    })
}

fn validate_canonical_root(root: &Path) -> Result<(), CatalogError> {
    if !root.is_absolute()
        || root
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
    {
        return Err(CatalogError::InvalidRoot(root.to_path_buf()));
    }
    Ok(())
}

fn source_root_identity(root: &Path) -> Result<RootIdentity, CatalogError> {
    let metadata = fs::metadata(root).map_err(|error| CatalogError::StaleRootGeneration {
        source_id: SourceId::from_string("unknown"),
        detail: format!("could not inspect source root {}: {error}", root.display()),
    })?;
    if !metadata.is_dir() {
        return Err(CatalogError::InvalidRoot(root.to_path_buf()));
    }
    let identity = stable_filesystem_identity(root, &metadata).ok_or_else(|| {
        CatalogError::StaleRootGeneration {
            source_id: SourceId::from_string("unknown"),
            detail: format!("stable identity unavailable for {}", root.display()),
        }
    })?;
    Ok(RootIdentity::from_bytes(identity.into_bytes()))
}

fn catalog_profile_child(source_id: &SourceId) -> PathBuf {
    let digest = blake3::hash(source_id.as_str().as_bytes()).to_hex();
    PathBuf::from(format!("{CATALOG_CHILD_PREFIX}{digest}"))
}

fn ensure_generation(
    source_id: &SourceId,
    expected: u64,
    received: u64,
) -> Result<(), CatalogError> {
    if expected == received {
        Ok(())
    } else {
        Err(CatalogError::StaleLifecycleGeneration {
            source_id: source_id.clone(),
            expected,
            received,
        })
    }
}

fn emit_failure(
    reservation: &mut EventReservation<'_>,
    admission: &Arc<Mutex<AdmissionState>>,
    source_id: Option<SourceId>,
    lifecycle_generation: Option<u64>,
    operation: CatalogOperation,
    error: CatalogError,
) {
    if let (Some(source_id), Some(lifecycle_generation)) =
        (source_id.as_ref(), lifecycle_generation)
    {
        let _ = publish_if_current(
            admission,
            reservation,
            source_id,
            lifecycle_generation,
            None,
            CatalogEvent::Failed {
                source_id: Some(source_id.clone()),
                lifecycle_generation: Some(lifecycle_generation),
                operation,
                error,
            },
        );
    } else {
        reservation.publish(CatalogEvent::Failed {
            source_id,
            lifecycle_generation,
            operation,
            error,
        });
    }
}

fn emit_metadata_failure(
    reservation: &mut EventReservation<'_>,
    admission: &Arc<Mutex<AdmissionState>>,
    source_id: SourceId,
    lifecycle_generation: u64,
    expected_revision: u64,
    request_id: u64,
    error: CatalogError,
) {
    let _ = publish_if_current(
        admission,
        reservation,
        &source_id,
        lifecycle_generation,
        None,
        CatalogEvent::WavMetadataFailed {
            source_id: source_id.clone(),
            lifecycle_generation,
            expected_revision,
            request_id,
            error,
        },
    );
}

fn emit_tag_page_failure(
    reservation: &mut EventReservation<'_>,
    admission: &Arc<Mutex<AdmissionState>>,
    source_id: SourceId,
    lifecycle_generation: u64,
    expected_revision: u64,
    request_id: u64,
    token: Option<&Arc<AtomicBool>>,
    error: CatalogError,
) {
    let observed_revision = match &error {
        CatalogError::StaleRevision { actual, .. } => Some(*actual),
        _ => None,
    };
    let _ = publish_if_current(
        admission,
        reservation,
        &source_id,
        lifecycle_generation,
        token,
        CatalogEvent::TagPageFailed {
            source_id: source_id.clone(),
            lifecycle_generation,
            expected_revision,
            observed_revision,
            request_id,
            error,
        },
    );
}

fn emit_tag_assignments_failure(
    reservation: &mut EventReservation<'_>,
    admission: &Arc<Mutex<AdmissionState>>,
    source_id: SourceId,
    lifecycle_generation: u64,
    expected_revision: u64,
    request_id: u64,
    token: Option<&Arc<AtomicBool>>,
    error: CatalogError,
) {
    let observed_revision = match &error {
        CatalogError::StaleRevision { actual, .. } => Some(*actual),
        _ => None,
    };
    let _ = publish_if_current(
        admission,
        reservation,
        &source_id,
        lifecycle_generation,
        token,
        CatalogEvent::TagAssignmentsFailed {
            source_id: source_id.clone(),
            lifecycle_generation,
            expected_revision,
            observed_revision,
            request_id,
            error,
        },
    );
}

fn emit_tag_filter_failure(
    reservation: &mut EventReservation<'_>,
    admission: &Arc<Mutex<AdmissionState>>,
    source_id: SourceId,
    lifecycle_generation: u64,
    expected_revision: u64,
    request_id: u64,
    token: Option<&Arc<AtomicBool>>,
    error: CatalogError,
) {
    let observed_revision = match &error {
        CatalogError::StaleRevision { actual, .. } => Some(*actual),
        _ => None,
    };
    let _ = publish_if_current(
        admission,
        reservation,
        &source_id,
        lifecycle_generation,
        token,
        CatalogEvent::TagFilterFailed {
            source_id: source_id.clone(),
            lifecycle_generation,
            expected_revision,
            observed_revision,
            request_id,
            error,
        },
    );
}

fn emit_display_labels_failure(
    reservation: &mut EventReservation<'_>,
    admission: &Arc<Mutex<AdmissionState>>,
    source_id: SourceId,
    lifecycle_generation: u64,
    expected_revision: u64,
    request_id: u64,
    token: Option<&Arc<AtomicBool>>,
    error: CatalogError,
) {
    let observed_revision = match &error {
        CatalogError::StaleRevision { actual, .. } => Some(*actual),
        _ => None,
    };
    let _ = publish_if_current(
        admission,
        reservation,
        &source_id,
        lifecycle_generation,
        token,
        CatalogEvent::DisplayLabelsFailed {
            source_id: source_id.clone(),
            lifecycle_generation,
            expected_revision,
            observed_revision,
            request_id,
            error,
        },
    );
}

fn emit_curation_tag_facts_failure(
    reservation: &mut EventReservation<'_>,
    admission: &Arc<Mutex<AdmissionState>>,
    source_id: SourceId,
    lifecycle_generation: u64,
    expected_revision: u64,
    request_id: u64,
    token: Option<&Arc<AtomicBool>>,
    error: CatalogError,
) {
    let observed_revision = match &error {
        CatalogError::StaleRevision { actual, .. } => Some(*actual),
        _ => None,
    };
    let _ = publish_if_current(
        admission,
        reservation,
        &source_id,
        lifecycle_generation,
        token,
        CatalogEvent::CurationTagFactsFailed {
            source_id: source_id.clone(),
            lifecycle_generation,
            expected_revision,
            observed_revision,
            request_id,
            error,
        },
    );
}

fn catalog_error_from_db(error: SourceDbError) -> CatalogError {
    catalog_error_from_db_with_source(None, error)
}

pub(crate) fn catalog_error_from_db_for_source(
    source_id: &SourceId,
    error: SourceDbError,
) -> CatalogError {
    catalog_error_from_db_with_source(Some(source_id), error)
}

fn catalog_error_from_db_with_source(
    source_id: Option<&SourceId>,
    error: SourceDbError,
) -> CatalogError {
    let stale_root = |detail: String| match source_id {
        Some(source_id) => CatalogError::StaleRootGeneration {
            source_id: source_id.clone(),
            detail,
        },
        None => CatalogError::SourceUnavailable(detail),
    };
    let profile_error = |error: ProfileOwnershipError| match error {
        ProfileOwnershipError::SourceRootReplaced { path } => stale_root(format!(
            "bound source root was replaced: {}",
            path.display()
        )),
        ProfileOwnershipError::ExternalSourceRootUnavailable { path, reason } => {
            CatalogError::SourceUnavailable(format!("{}: {reason}", path.display()))
        }
        ProfileOwnershipError::ExternalSourceRootIdentityUnavailable { path, reason } => {
            CatalogError::SourceIdentityUncertain(format!("{}: {reason}", path.display()))
        }
        ProfileOwnershipError::ProfileChildDatabaseRootUnavailable { path, reason } => {
            CatalogError::DatabaseIntegrityUncertain(format!("{}: {reason}", path.display()))
        }
        ProfileOwnershipError::ProfileChildDatabaseRootReplaced { path } => {
            CatalogError::DatabaseIntegrityUncertain(format!(
                "profile child database namespace was replaced: {}",
                path.display()
            ))
        }
        ProfileOwnershipError::ProfileChildDatabaseRootIdentityUnavailable { path, reason } => {
            CatalogError::DatabaseIntegrityUncertain(format!("{}: {reason}", path.display()))
        }
        ProfileOwnershipError::ProfileChildAlreadyLeased { path } => {
            CatalogError::SourceWriterConflict(path.display().to_string())
        }
        ProfileOwnershipError::ProfileOwnedByAnotherProcess { path } => {
            CatalogError::ProfileUnavailable(format!(
                "profile is owned by another process: {}",
                path.display()
            ))
        }
        other => CatalogError::ProfileUnavailable(other.to_string()),
    };

    match error {
        SourceDbError::Canceled => CatalogError::Canceled,
        SourceDbError::Busy => CatalogError::Busy,
        SourceDbError::DirectoryTruth(
            yield_library::sample_sources::db::SourceDirectoryTruthError::StaleRevision {
                expected,
                actual,
            },
        ) => CatalogError::StaleRevision { expected, actual },
        SourceDbError::DisplayLabelStaleRevision { expected, actual } => {
            CatalogError::StaleRevision { expected, actual }
        }
        SourceDbError::CurationTagFactsStaleRevision { expected, actual } => {
            CatalogError::StaleRevision { expected, actual }
        }
        SourceDbError::InvalidTagId { tag_id } => CatalogError::InvalidTagId { tag_id },
        SourceDbError::TagIdNotFound { tag_id } => CatalogError::TagIdNotFound { tag_id },
        SourceDbError::ProfileOwnership(error) => profile_error(error),
        SourceDbError::DatabaseIdentity(error) => {
            CatalogError::DatabaseIntegrityUncertain(error.to_string())
        }
        SourceDbError::SourceLease(error) => match error {
            SourceLeaseError::SourceRootReplaced { path } => stale_root(format!(
                "bound source root was replaced: {}",
                path.display()
            )),
            SourceLeaseError::SourceRootUnavailable { path, reason } => {
                CatalogError::SourceUnavailable(format!("{}: {reason}", path.display()))
            }
            SourceLeaseError::SourceRootIdentityUnavailable { path, reason } => {
                CatalogError::SourceIdentityUncertain(format!("{}: {reason}", path.display()))
            }
            SourceLeaseError::WritableSourceOwnedByAnotherProcess { path }
            | SourceLeaseError::LeaseNotExpired { path, .. } => {
                CatalogError::SourceWriterConflict(path.display().to_string())
            }
            SourceLeaseError::ProfileOwnership(error) => profile_error(error),
            error @ (SourceLeaseError::DatabaseRootReplaced { .. }
            | SourceLeaseError::DatabaseRootUnavailable { .. }
            | SourceLeaseError::DatabaseRootIdentityUnavailable { .. }
            | SourceLeaseError::SidecarReplaced { .. }
            | SourceLeaseError::SchemaUnavailable { .. }
            | SourceLeaseError::DatabaseMissingWithExistingLease { .. }
            | SourceLeaseError::LeaseStateUnavailable { .. }
            | SourceLeaseError::InvalidRow { .. }
            | SourceLeaseError::SynchronousUnavailable { .. }) => {
                CatalogError::DatabaseIntegrityUncertain(error.to_string())
            }
            SourceLeaseError::DatabaseIdentity(error) => {
                CatalogError::DatabaseIntegrityUncertain(error.to_string())
            }
            SourceLeaseError::LivenessUnverified { path, reason } => {
                CatalogError::SourceIdentityUncertain(format!("{}: {reason}", path.display()))
            }
            error @ (SourceLeaseError::Superseded { .. } | SourceLeaseError::Expired { .. }) => {
                CatalogError::SourceIdentityUncertain(error.to_string())
            }
            SourceLeaseError::Busy => CatalogError::Busy,
            error @ SourceLeaseError::SnapshotsActive => {
                CatalogError::SourceWriterConflict(error.to_string())
            }
            error @ (SourceLeaseError::Required
            | SourceLeaseError::Unsupported { .. }
            | SourceLeaseError::ClockUnavailable
            | SourceLeaseError::ControlUnavailable) => {
                CatalogError::SourceIdentityUncertain(error.to_string())
            }
            error @ (SourceLeaseError::MigrationRequired { .. }
            | SourceLeaseError::Sql(_)
            | SourceLeaseError::Io { .. }) => {
                CatalogError::DatabaseIntegrityUncertain(error.to_string())
            }
        },
        SourceDbError::ExternalMetadataRoot { path, source } => {
            CatalogError::SourceUnavailable(format!("{}: {source}", path.display()))
        }
        SourceDbError::InspectSourceDatabasePath { path, source }
        | SourceDbError::ResolveSourceDatabasePath { path, source } => {
            CatalogError::DatabaseIntegrityUncertain(format!("{}: {source}", path.display()))
        }
        SourceDbError::ReadOnlyDatabaseMissing(path) => {
            CatalogError::DatabaseIntegrityUncertain(path.display().to_string())
        }
        SourceDbError::UnsafeSourceDatabasePath { path, reason } => {
            CatalogError::DatabaseIntegrityUncertain(format!("{}: {reason}", path.display()))
        }
        error @ SourceDbError::ProfileOwnershipRequired => {
            CatalogError::ProfileUnavailable(error.to_string())
        }
        error => CatalogError::Database(error.to_string()),
    }
}

fn scan_error(
    source_id: &SourceId,
    error: yield_scan::sample_sources::scanner::ScanError,
) -> CatalogError {
    match error {
        yield_scan::sample_sources::scanner::ScanError::Canceled => CatalogError::Canceled,
        yield_scan::sample_sources::scanner::ScanError::StaleLifecycle {
            expected,
            actual: Some(actual),
        } => CatalogError::StaleLifecycleGeneration {
            source_id: source_id.clone(),
            expected: actual,
            received: expected,
        },
        yield_scan::sample_sources::scanner::ScanError::StaleLifecycle { actual: None, .. } => {
            CatalogError::SourceUnavailable(String::from("source retired while scanning"))
        }
        yield_scan::sample_sources::scanner::ScanError::SourceOwner(error) => {
            CatalogError::SourceIdentityUncertain(error)
        }
        yield_scan::sample_sources::scanner::ScanError::Db(error) => {
            catalog_error_from_db_for_source(source_id, error)
        }
        yield_scan::sample_sources::scanner::ScanError::StaleRootGeneration { root } => {
            CatalogError::StaleRootGeneration {
                source_id: source_id.clone(),
                detail: format!("source root changed while scanning: {}", root.display()),
            }
        }
        yield_scan::sample_sources::scanner::ScanError::Incomplete { committed, error } => {
            CatalogError::AuditIncomplete {
                committed_revision: committed.committed_delta.revision,
                detail: format!("{source_id}: {error}"),
            }
        }
        error => CatalogError::Audit(format!("{source_id}: {error}")),
    }
}

fn scan_wav_metadata_error(
    source_id: &SourceId,
    error: yield_scan::sample_sources::scanner::ScanError,
) -> CatalogError {
    match error {
        yield_scan::sample_sources::scanner::ScanError::Canceled => CatalogError::Canceled,
        yield_scan::sample_sources::scanner::ScanError::StaleRootGeneration { root } => {
            CatalogError::StaleRootGeneration {
                source_id: source_id.clone(),
                detail: format!(
                    "source root changed while reading WAV metadata: {}",
                    root.display()
                ),
            }
        }
        yield_scan::sample_sources::scanner::ScanError::Db(error) => {
            catalog_error_from_db_for_source(source_id, error)
        }
        error => CatalogError::Audit(format!("{source_id}: {error}")),
    }
}

fn now_epoch_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_secs()).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "macos")]
    mod supervised_watcher;

    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{MutexGuard, OnceLock};
    use std::thread;
    use tempfile::TempDir;
    use yield_library::app_dirs::{ConfigBaseGuard, PersistenceProfileGuard};
    use yield_library::operation_journal::{
        OPERATION_JOURNAL_OWNER_RESULT_CAPACITY, OperationId, OperationJournalOwner,
        OperationJournalOwnerQueueError, OperationJournalOwnerStatus, OperationJournalStore,
    };
    use yield_library::sample_sources::{
        GlobalLibraryWriter, GlobalLibraryWriterStatus, SampleSource, SourceRegistrySnapshot,
    };

    static TEST_LOCK: OnceLock<std::sync::Mutex<()>> = OnceLock::new();

    pub(super) struct Fixture {
        _serial: MutexGuard<'static, ()>,
        _base: ConfigBaseGuard,
        _config_root: TempDir,
        _profile: PersistenceProfileGuard,
        pub(super) guard: WritableProfileGuard,
        pub(super) root: TempDir,
    }

    impl Fixture {
        pub(super) fn new(name: &str) -> Self {
            let serial = TEST_LOCK
                .get_or_init(|| std::sync::Mutex::new(()))
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let root = tempfile::tempdir().expect("source root");
            let config_root = tempfile::tempdir().expect("config base");
            let base = ConfigBaseGuard::set(
                fs::canonicalize(config_root.path()).expect("canonical config base"),
            );
            let profile = PersistenceProfileGuard::named(name);
            let guard = WritableProfileGuard::acquire_current().expect("profile guard");
            guard.validate_current().expect("profile validation");
            guard.try_clone().expect("profile clone");
            Self {
                _serial: serial,
                _base: base,
                _config_root: config_root,
                _profile: profile,
                guard,
                root,
            }
        }
    }

    fn persist_preview_registry(fixture: &Fixture, sources: Vec<(SourceId, PathBuf)>) {
        let mut writer = GlobalLibraryWriter::start(&fixture.guard).expect("global writer");
        let deadline = Instant::now() + Duration::from_secs(2);
        while writer.status() == GlobalLibraryWriterStatus::Initializing {
            assert!(
                Instant::now() < deadline,
                "global writer did not initialize"
            );
            thread::sleep(Duration::from_millis(5));
        }
        let snapshot = SourceRegistrySnapshot::new(
            sources
                .into_iter()
                .map(|(id, root)| SampleSource::new_with_id(id, root))
                .collect(),
        );
        writer
            .replace_source_registry(snapshot)
            .expect("registry admission")
            .recv_timeout(Duration::from_secs(2))
            .expect("registry result")
            .expect("registry persisted");
        assert!(writer.shutdown());
    }

    fn receive_until(
        service: &CatalogService,
        predicate: impl Fn(&CatalogEvent) -> bool,
    ) -> CatalogEvent {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let event = match service.recv_event_timeout(Duration::from_millis(50)) {
                Ok(event) => event,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "timed out waiting for catalog event"
                    );
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    panic!("catalog event stream closed before expected event")
                }
            };
            if predicate(&event) {
                return event;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "unexpected catalog event: {event:?}"
            );
        }
    }

    fn wait_for_tag_page_input_release(service: &CatalogService) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if admission_state(&service.admission, |state| state.tag_page_input_bytes) == 0 {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "tag-page input reservation was not released"
            );
            thread::yield_now();
        }
    }

    fn wait_for_tag_read_payload(service: &CatalogService, expected: usize) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if admission_state(&service.admission, |state| state.tag_read_payload_bytes) == expected
            {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "tag-read payload credit did not reach {expected}"
            );
            thread::yield_now();
        }
    }

    fn register_and_audit(
        service: &CatalogService,
        root: &Path,
        source_id: &SourceId,
    ) -> CatalogSnapshot {
        service
            .submit(CatalogCommand::Register {
                source_id: source_id.clone(),
                canonical_root: root.to_path_buf(),
                lifecycle_generation: 1,
            })
            .expect("register");
        let _ = receive_until(service, |event| {
            matches!(event, CatalogEvent::Registered { .. })
        });
        service
            .submit(CatalogCommand::RequestAudit {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
            })
            .expect("audit");
        match receive_until(service, |event| {
            matches!(event, CatalogEvent::AuditCommitted { .. })
        }) {
            CatalogEvent::AuditCommitted { snapshot, .. } => snapshot,
            _ => unreachable!(),
        }
    }

    fn write_test_wav(path: &Path, sample_rate: u32, frames: u32) {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(path, spec).expect("create test WAV");
        for sample in 0..frames {
            writer
                .write_sample(sample as i16)
                .expect("write test WAV sample");
        }
        writer.finalize().expect("finalize test WAV");
    }

    fn apply_curation_updates(
        service: &CatalogService,
        source_id: &SourceId,
        snapshot: &CatalogSnapshot,
        request_id: u64,
        updates: Vec<SourceCurationUpdate>,
    ) -> SourceCurationCommitReceipt {
        service
            .submit(CatalogCommand::ApplyCuration {
                source_id: source_id.clone(),
                lifecycle_generation: snapshot.lifecycle_generation,
                expected_revision: snapshot.committed_revision,
                root_identity: snapshot.root_identity.clone(),
                request_id,
                updates,
            })
            .expect("curation admission");
        match receive_until(service, |event| {
            matches!(
                event,
                CatalogEvent::CurationCommitted {
                    request_id: received,
                    ..
                } if *received == request_id
            )
        }) {
            CatalogEvent::CurationCommitted { receipt, .. } => receipt,
            _ => unreachable!(),
        }
    }

    #[test]
    fn rating_decay_commits_one_fenced_page_and_preserves_timestamp_remainder() {
        let fixture = Fixture::new("catalog-rating-decay");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-rating-decay");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let path = RootRelativePath::try_from_path(PathBuf::from("one.wav"))
            .expect("relative sample path");
        let seed_timestamp = 100_i64;
        let seeded = apply_curation_updates(
            &service,
            &source_id,
            &snapshot,
            800,
            vec![
                SourceCurationUpdate::SetRatingAndLastCuratedAt {
                    path: path.clone(),
                    rating: yield_library::sample_sources::Rating::KEEP_3,
                    last_curated_at: seed_timestamp,
                },
                SourceCurationUpdate::SetLastPlayedAt {
                    path,
                    played_at: Some(7),
                },
            ],
        );
        let period = 4_i64 * 7 * 24 * 60 * 60;
        let first_now = seed_timestamp + period;
        service
            .submit(CatalogCommand::ApplyRatingDecay {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: seeded.source_revision(),
                root_identity: seeded.root_identity().clone(),
                request_id: 801,
                rating_decay_weeks: 4,
                now_epoch_seconds: first_now,
                after_cursor: None,
            })
            .expect("rating-decay admission");
        let first = match receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::RatingDecayProgress {
                    request_id: 801,
                    ..
                }
            )
        }) {
            CatalogEvent::RatingDecayProgress {
                revision,
                processed_count,
                updated_count,
                next_cursor,
                receipt,
                ..
            } => {
                assert_eq!(revision, seeded.source_revision() + 1);
                assert_eq!(processed_count, 1);
                assert_eq!(updated_count, 1);
                assert!(next_cursor.is_none());
                let receipt = receipt.expect("decay receipt");
                assert_eq!(receipt.files().len(), 1);
                assert_eq!(receipt.files()[0].rating.val(), 2);
                assert_eq!(receipt.files()[0].last_curated_at, Some(first_now));
                assert_eq!(receipt.files()[0].last_played_at, Some(7));
                receipt
            }
            _ => unreachable!(),
        };

        let second_now = first_now + period + period / 2;
        service
            .submit(CatalogCommand::ApplyRatingDecay {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: first.source_revision(),
                root_identity: first.root_identity().clone(),
                request_id: 802,
                rating_decay_weeks: 4,
                now_epoch_seconds: second_now,
                after_cursor: None,
            })
            .expect("second rating-decay admission");
        match receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::RatingDecayProgress {
                    request_id: 802,
                    ..
                }
            )
        }) {
            CatalogEvent::RatingDecayProgress {
                revision,
                updated_count,
                receipt,
                ..
            } => {
                assert_eq!(revision, first.source_revision() + 1);
                assert_eq!(updated_count, 1);
                let receipt = receipt.expect("second decay receipt");
                assert_eq!(receipt.files()[0].rating.val(), 1);
                assert_eq!(receipt.files()[0].last_curated_at, Some(first_now + period));
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn rating_decay_refuses_stale_revision_and_root_fences() {
        let fixture = Fixture::new("catalog-rating-decay-fences");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-rating-decay-fences");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let path = RootRelativePath::try_from_path(PathBuf::from("one.wav"))
            .expect("relative sample path");
        let seeded = apply_curation_updates(
            &service,
            &source_id,
            &snapshot,
            810,
            vec![SourceCurationUpdate::SetRatingAndLastCuratedAt {
                path,
                rating: yield_library::sample_sources::Rating::KEEP_1,
                last_curated_at: 100,
            }],
        );
        service
            .submit(CatalogCommand::ApplyRatingDecay {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                root_identity: snapshot.root_identity.clone(),
                request_id: 811,
                rating_decay_weeks: 4,
                now_epoch_seconds: 100 + 4 * 7 * 24 * 60 * 60,
                after_cursor: None,
            })
            .expect("stale revision admission");
        match receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::RatingDecayFailed {
                    request_id: 811,
                    ..
                }
            )
        }) {
            CatalogEvent::RatingDecayFailed {
                error: CatalogError::StaleRevision { expected, actual },
                ..
            } => {
                assert_eq!(expected, snapshot.committed_revision);
                assert_eq!(actual, seeded.source_revision());
            }
            event => panic!("expected stale revision, got {event:?}"),
        }

        let wrong_root = RootIdentity::from_bytes(vec![0_u8; 16]);
        service
            .submit(CatalogCommand::ApplyRatingDecay {
                source_id,
                lifecycle_generation: 1,
                expected_revision: seeded.source_revision(),
                root_identity: wrong_root,
                request_id: 812,
                rating_decay_weeks: 4,
                now_epoch_seconds: 100 + 4 * 7 * 24 * 60 * 60,
                after_cursor: None,
            })
            .expect("stale root admission");
        match receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::RatingDecayFailed {
                    request_id: 812,
                    ..
                }
            )
        }) {
            CatalogEvent::RatingDecayFailed {
                error: CatalogError::StaleRootGeneration { .. },
                ..
            } => {}
            event => panic!("expected stale root, got {event:?}"),
        }
    }

    #[test]
    fn rating_decay_pages_metadata_without_loading_the_whole_source() {
        let fixture = Fixture::new("catalog-rating-decay-pages");
        for index in 0..65 {
            write_test_wav(
                &fixture.root.path().join(format!("{index:02}.wav")),
                16_000,
                1,
            );
        }
        let source_id = SourceId::from_string("source-rating-decay-pages");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        service
            .submit(CatalogCommand::ApplyRatingDecay {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                root_identity: snapshot.root_identity.clone(),
                request_id: 821,
                rating_decay_weeks: 4,
                now_epoch_seconds: 100,
                after_cursor: None,
            })
            .expect("first page admission");
        let first_cursor = match receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::RatingDecayProgress {
                    request_id: 821,
                    ..
                }
            )
        }) {
            CatalogEvent::RatingDecayProgress {
                processed_count,
                updated_count,
                revision,
                next_cursor,
                receipt,
                ..
            } => {
                assert_eq!(processed_count, 64);
                assert_eq!(updated_count, 0);
                assert_eq!(revision, snapshot.committed_revision);
                assert!(receipt.is_none());
                next_cursor.expect("continuation after bounded first page")
            }
            _ => unreachable!(),
        };
        service
            .submit(CatalogCommand::ApplyRatingDecay {
                source_id,
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                root_identity: snapshot.root_identity,
                request_id: 822,
                rating_decay_weeks: 4,
                now_epoch_seconds: 100,
                after_cursor: Some(first_cursor),
            })
            .expect("second page admission");
        match receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::RatingDecayProgress {
                    request_id: 822,
                    ..
                }
            )
        }) {
            CatalogEvent::RatingDecayProgress {
                processed_count,
                updated_count,
                next_cursor,
                revision,
                ..
            } => {
                assert_eq!(processed_count, 1);
                assert_eq!(updated_count, 0);
                assert!(next_cursor.is_none());
                assert_eq!(revision, snapshot.committed_revision);
            }
            _ => unreachable!(),
        }
    }

    include!("index_pages_tests.rs");
    #[cfg(target_os = "linux")]
    include!("index_reveal_tests.rs");

    #[test]
    fn bounded_tag_pages_publish_selected_and_literal_vocabulary_results() {
        let fixture = Fixture::new("catalog-tag-pages");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        write_test_wav(&fixture.root.path().join("two.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-tag-pages");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let one =
            RootRelativePath::try_from_path(PathBuf::from("one.wav")).expect("relative one path");
        let two =
            RootRelativePath::try_from_path(PathBuf::from("two.wav")).expect("relative two path");
        let receipt = apply_curation_updates(
            &service,
            &source_id,
            &snapshot,
            700,
            vec![
                SourceCurationUpdate::AddTag {
                    path: one.clone(),
                    label: String::from("shared"),
                },
                SourceCurationUpdate::AddTag {
                    path: two.clone(),
                    label: String::from("shared"),
                },
                SourceCurationUpdate::AddTag {
                    path: one.clone(),
                    label: String::from("only-one"),
                },
                SourceCurationUpdate::AddTag {
                    path: one,
                    label: String::from("foo%literal"),
                },
                SourceCurationUpdate::AddTag {
                    path: two,
                    label: String::from("foo_other"),
                },
            ],
        );
        let revision = receipt.source_revision();

        service
            .submit(CatalogCommand::RequestTagPage {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: revision,
                request_id: 701,
                query: CatalogTagPageQuery::SelectedPaths {
                    relative_paths: vec![PathBuf::from("one.wav"), PathBuf::from("two.wav")],
                },
                after_cursor: None,
                page_limit: 2,
            })
            .expect("selected tag page request");
        let first = match receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::TagPageReady {
                    request_id: 701,
                    ..
                }
            )
        }) {
            CatalogEvent::TagPageReady {
                source_id: event_source,
                lifecycle_generation,
                root_identity,
                revision: event_revision,
                request_id: 701,
                page,
            } => {
                assert_eq!(event_source, source_id);
                assert_eq!(lifecycle_generation, 1);
                assert_eq!(root_identity, snapshot.root_identity);
                assert_eq!(event_revision, revision);
                assert_eq!(page.revision, revision);
                assert_eq!(page.entries.len(), 2);
                assert!(
                    page.entries
                        .iter()
                        .all(|entry| entry.assignment_count.is_some())
                );
                page
            }
            _ => unreachable!(),
        };
        wait_for_tag_page_input_release(&service);
        let first_ids = first
            .entries
            .iter()
            .map(|entry| entry.id)
            .collect::<Vec<_>>();
        let first_cursor = first.next_cursor.expect("selected continuation");
        service
            .submit(CatalogCommand::RequestTagPage {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: revision,
                request_id: 702,
                query: CatalogTagPageQuery::SelectedPaths {
                    relative_paths: vec![PathBuf::from("two.wav"), PathBuf::from("one.wav")],
                },
                after_cursor: Some(first_cursor),
                page_limit: 2,
            })
            .expect("selected continuation request");
        let second = match receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::TagPageReady {
                    request_id: 702,
                    ..
                }
            )
        }) {
            CatalogEvent::TagPageReady { page, .. } => page,
            _ => unreachable!(),
        };
        assert_eq!(second.revision, revision);
        assert!(second.next_cursor.is_none());
        assert_eq!(second.entries.len(), 2);
        assert!(
            second
                .entries
                .iter()
                .all(|entry| !first_ids.contains(&entry.id))
        );

        service
            .submit(CatalogCommand::RequestTagPage {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: revision,
                request_id: 703,
                query: CatalogTagPageQuery::VocabularyPrefix {
                    prefix: String::from("foo%"),
                },
                after_cursor: None,
                page_limit: SOURCE_TAG_PAGE_MAX_PAGE_SIZE,
            })
            .expect("literal vocabulary page request");
        let vocabulary = match receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::TagPageReady {
                    request_id: 703,
                    ..
                }
            )
        }) {
            CatalogEvent::TagPageReady { page, .. } => page,
            _ => unreachable!(),
        };
        assert_eq!(vocabulary.revision, revision);
        assert_eq!(vocabulary.entries.len(), 1);
        assert_eq!(vocabulary.entries[0].normalized_text, "foo%literal");
        assert_eq!(vocabulary.entries[0].assignment_count, None);
        service.shutdown();
    }

    #[test]
    fn bounded_selected_tag_id_page_publishes_zero_and_mixed_counts() {
        let fixture = Fixture::new("catalog-selected-tag-ids");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        write_test_wav(&fixture.root.path().join("two.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-selected-tag-ids");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let one =
            RootRelativePath::try_from_path(PathBuf::from("one.wav")).expect("relative one path");
        let two =
            RootRelativePath::try_from_path(PathBuf::from("two.wav")).expect("relative two path");
        let receipt = apply_curation_updates(
            &service,
            &source_id,
            &snapshot,
            810,
            vec![
                SourceCurationUpdate::AddTag {
                    path: one.clone(),
                    label: String::from("shared"),
                },
                SourceCurationUpdate::AddTag {
                    path: two.clone(),
                    label: String::from("shared"),
                },
                SourceCurationUpdate::AddTag {
                    path: one,
                    label: String::from("only-one"),
                },
            ],
        );
        let revision = receipt.source_revision();

        service
            .submit(CatalogCommand::RequestTagPage {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: revision,
                request_id: 811,
                query: CatalogTagPageQuery::VocabularyPrefix {
                    prefix: String::new(),
                },
                after_cursor: None,
                page_limit: 64,
            })
            .expect("tag vocabulary request");
        let vocabulary = match receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::TagPageReady {
                    request_id: 811,
                    ..
                }
            )
        }) {
            CatalogEvent::TagPageReady { page, .. } => page,
            _ => unreachable!(),
        };
        let shared_id = vocabulary
            .entries
            .iter()
            .find(|entry| entry.normalized_text == "shared")
            .expect("shared tag id")
            .id;
        let only_one_id = vocabulary
            .entries
            .iter()
            .find(|entry| entry.normalized_text == "only-one")
            .expect("only-one tag id")
            .id;
        wait_for_tag_page_input_release(&service);

        service
            .submit(CatalogCommand::RequestTagPage {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: revision,
                request_id: 812,
                query: CatalogTagPageQuery::SelectedTagIds {
                    relative_paths: vec![PathBuf::from("two.wav"), PathBuf::from("two.wav")],
                    tag_ids: vec![only_one_id, shared_id, shared_id, 999_999],
                },
                after_cursor: None,
                page_limit: 64,
            })
            .expect("selected tag-id request");
        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::TagPageReady {
                    request_id: 812,
                    ..
                }
            )
        });
        assert!(matches!(
            event,
            CatalogEvent::TagPageReady {
                source_id: event_source,
                lifecycle_generation: 1,
                revision: event_revision,
                root_identity,
                page,
                ..
            } if event_source == source_id
                && event_revision == revision
                && root_identity == snapshot.root_identity
                && page.revision == revision
                && page.entries.iter().map(|entry| (
                    entry.normalized_text.as_str(),
                    entry.assignment_count,
                )).collect::<Vec<_>>()
                    == vec![("only-one", Some(0)), ("shared", Some(1))]
        ));
        wait_for_tag_page_input_release(&service);
        service.shutdown();
    }

    #[test]
    fn selected_tag_id_page_admission_bounds_ids_and_retains_id_overhead() {
        let fixture = Fixture::new("catalog-selected-tag-id-admission");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-selected-tag-id-admission");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let pause = test_gate.pause_next();
        let tag_ids = (1..=SOURCE_TAG_PAGE_MAX_TAG_IDS as i64).collect::<Vec<_>>();
        let relative_paths = vec![PathBuf::from("one.wav")];
        service
            .submit(CatalogCommand::RequestTagPage {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                request_id: 820,
                query: CatalogTagPageQuery::SelectedTagIds {
                    relative_paths: relative_paths.clone(),
                    tag_ids: tag_ids.clone(),
                },
                after_cursor: None,
                page_limit: 1,
            })
            .expect("selected tag-id admission");
        let expected_bytes = selected_paths_input_bytes(&relative_paths)
            + tag_ids.len() * std::mem::size_of::<i64>();
        assert_eq!(
            admission_state(&service.admission, |state| state.tag_page_input_bytes),
            expected_bytes
        );
        pause.release();
        let _ = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::TagPageReady {
                    request_id: 820,
                    ..
                }
            )
        });
        wait_for_tag_page_input_release(&service);

        let too_many_ids = (1..=(SOURCE_TAG_PAGE_MAX_TAG_IDS as i64 + 1)).collect::<Vec<_>>();
        assert!(matches!(
            service.submit(CatalogCommand::RequestTagPage {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                request_id: 821,
                query: CatalogTagPageQuery::SelectedTagIds {
                    relative_paths: vec![PathBuf::from("one.wav")],
                    tag_ids: too_many_ids,
                },
                after_cursor: None,
                page_limit: 1,
            }),
            Err(CatalogSubmitError::InvalidTagPageRequest(
                CatalogTagPageRequestError::TooManyTagIds { .. }
            ))
        ));
        assert!(matches!(
            service.submit(CatalogCommand::RequestTagPage {
                source_id,
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                request_id: 822,
                query: CatalogTagPageQuery::SelectedTagIds {
                    relative_paths: vec![PathBuf::from("one.wav")],
                    tag_ids: vec![0],
                },
                after_cursor: None,
                page_limit: 1,
            }),
            Err(CatalogSubmitError::InvalidTagPageRequest(
                CatalogTagPageRequestError::InvalidTagId { tag_id: 0 }
            ))
        ));
        service.shutdown();
    }

    #[test]
    fn tag_assignment_pages_report_exact_affected_rows_and_reject_stale_revision() {
        let fixture = Fixture::new("catalog-tag-assignment-pages");
        for name in ["one.wav", "two.wav", "unrelated.wav"] {
            write_test_wav(&fixture.root.path().join(name), 16_000, 4);
        }
        let source_id = SourceId::from_string("source-tag-assignment-pages");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let receipt = apply_curation_updates(
            &service,
            &source_id,
            &snapshot,
            1_600,
            ["one.wav", "two.wav"]
                .into_iter()
                .map(|name| SourceCurationUpdate::AddTag {
                    path: RootRelativePath::try_from_path(PathBuf::from(name)).unwrap(),
                    label: String::from("shared"),
                })
                .collect(),
        );
        let revision = receipt.source_revision();
        service
            .submit(CatalogCommand::RequestTagAssignments {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: revision,
                request_id: 1_601,
                label: String::from("SHARED"),
                after_cursor: None,
                page_limit: 1,
            })
            .unwrap();
        let first = match receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::TagAssignmentsReady {
                    request_id: 1_601,
                    ..
                }
            )
        }) {
            CatalogEvent::TagAssignmentsReady {
                root_identity,
                revision: event_revision,
                page,
                ..
            } => {
                assert_eq!(root_identity, snapshot.root_identity);
                assert_eq!(event_revision, revision);
                assert_eq!(page.paths, vec![PathBuf::from("one.wav")]);
                page
            }
            event => panic!("expected first assignment page, got {event:?}"),
        };
        service
            .submit(CatalogCommand::RequestTagAssignments {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: revision,
                request_id: 1_602,
                label: String::from("shared"),
                after_cursor: first.next_cursor,
                page_limit: 1,
            })
            .unwrap();
        match receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::TagAssignmentsReady {
                    request_id: 1_602,
                    ..
                }
            )
        }) {
            CatalogEvent::TagAssignmentsReady { page, .. } => {
                assert_eq!(page.paths, vec![PathBuf::from("two.wav")]);
                assert!(page.next_cursor.is_none());
            }
            event => panic!("expected second assignment page, got {event:?}"),
        }
        service
            .submit(CatalogCommand::RequestTagAssignments {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: revision,
                request_id: 1_603,
                label: String::from("absent"),
                after_cursor: None,
                page_limit: 1,
            })
            .unwrap();
        match receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::TagAssignmentsReady {
                    request_id: 1_603,
                    ..
                }
            )
        }) {
            CatalogEvent::TagAssignmentsReady { page, .. } => {
                assert!(page.paths.is_empty());
                assert_eq!(page.tag_id, None);
            }
            event => panic!("expected empty assignment page, got {event:?}"),
        }
        service
            .submit(CatalogCommand::RequestTagAssignments {
                source_id,
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                request_id: 1_604,
                label: String::from("shared"),
                after_cursor: None,
                page_limit: 1,
            })
            .unwrap();
        match receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::TagAssignmentsFailed {
                    request_id: 1_604,
                    ..
                }
            )
        }) {
            CatalogEvent::TagAssignmentsFailed {
                observed_revision: Some(actual),
                error: CatalogError::StaleRevision { .. },
                ..
            } => assert_eq!(actual, revision),
            event => panic!("expected stale assignment failure, got {event:?}"),
        }
        service.shutdown();
    }

    #[test]
    fn assignment_preview_captures_complete_cross_source_set() {
        let fixture = Fixture::new("catalog-assignment-preview");
        let second_root = tempfile::tempdir().unwrap();
        for name in ["one.wav", "unrelated.wav"] {
            write_test_wav(&fixture.root.path().join(name), 16_000, 4);
        }
        write_test_wav(&second_root.path().join("two.wav"), 16_000, 4);
        let first_id = SourceId::from_string("preview-first");
        let second_id = SourceId::from_string("preview-second");
        persist_preview_registry(
            &fixture,
            vec![
                (first_id.clone(), fixture.root.path().to_path_buf()),
                (second_id.clone(), second_root.path().to_path_buf()),
            ],
        );
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let first_snapshot = register_and_audit(&service, fixture.root.path(), &first_id);
        let second_snapshot = register_and_audit(&service, second_root.path(), &second_id);
        let first_receipt = apply_curation_updates(
            &service,
            &first_id,
            &first_snapshot,
            1_610,
            vec![SourceCurationUpdate::AddTag {
                path: RootRelativePath::try_from_path(PathBuf::from("one.wav")).unwrap(),
                label: String::from("shared"),
            }],
        );
        let second_receipt = apply_curation_updates(
            &service,
            &second_id,
            &second_snapshot,
            1_611,
            vec![SourceCurationUpdate::AddTag {
                path: RootRelativePath::try_from_path(PathBuf::from("two.wav")).unwrap(),
                label: String::from("shared"),
            }],
        );
        service
            .submit(CatalogCommand::RequestTagAssignmentPreview {
                request_id: 1_612,
                label: String::from("SHARED"),
                expected_source_ids: vec![first_id.clone(), second_id.clone()],
            })
            .unwrap();
        match receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::TagAssignmentPreviewReady {
                    request_id: 1_612,
                    ..
                }
            )
        }) {
            CatalogEvent::TagAssignmentPreviewReady { preview, .. } => {
                assert_eq!(preview.checked_sources, 2);
                assert_eq!(preview.total_assignments, 2);
                assert_eq!(preview.affected_sources.len(), 2);
                assert_eq!(preview.affected_sources[0].source_id, first_id);
                assert_eq!(
                    preview.affected_sources[0].revision,
                    first_receipt.source_revision()
                );
                assert_eq!(
                    preview.affected_sources[0].paths,
                    vec![PathBuf::from("one.wav")]
                );
                assert_eq!(preview.affected_sources[1].source_id, second_id);
                assert_eq!(
                    preview.affected_sources[1].revision,
                    second_receipt.source_revision()
                );
                assert_eq!(
                    preview.affected_sources[1].paths,
                    vec![PathBuf::from("two.wav")]
                );
            }
            event => panic!("expected complete assignment preview, got {event:?}"),
        }
        service.shutdown();
    }

    #[test]
    fn assignment_preview_refuses_an_unaudited_registered_source() {
        let fixture = Fixture::new("catalog-assignment-preview-unaudited");
        let source_id = SourceId::from_string("preview-unaudited");
        persist_preview_registry(
            &fixture,
            vec![(source_id.clone(), fixture.root.path().to_path_buf())],
        );
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        service
            .submit(CatalogCommand::Register {
                source_id,
                canonical_root: fixture.root.path().to_path_buf(),
                lifecycle_generation: 1,
            })
            .unwrap();
        let _ = receive_until(&service, |event| {
            matches!(event, CatalogEvent::Registered { .. })
        });
        service
            .submit(CatalogCommand::RequestTagAssignmentPreview {
                request_id: 1_613,
                label: String::from("shared"),
                expected_source_ids: vec![SourceId::from_string("preview-unaudited")],
            })
            .unwrap();
        assert!(matches!(
            receive_until(&service, |event| matches!(
                event,
                CatalogEvent::TagAssignmentPreviewFailed {
                    request_id: 1_613,
                    ..
                }
            )),
            CatalogEvent::TagAssignmentPreviewFailed {
                error: CatalogError::SnapshotUnavailable,
                ..
            }
        ));
        service.shutdown();
    }

    #[test]
    fn assignment_preview_rejects_a_partial_profile_source_set() {
        let fixture = Fixture::new("catalog-assignment-preview-partial");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let first_id = SourceId::from_string("preview-active");
        let second_id = SourceId::from_string("preview-inactive");
        let second_root = tempfile::tempdir().unwrap();
        persist_preview_registry(
            &fixture,
            vec![
                (first_id.clone(), fixture.root.path().to_path_buf()),
                (second_id.clone(), second_root.path().to_path_buf()),
            ],
        );
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        register_and_audit(&service, fixture.root.path(), &first_id);
        service
            .submit(CatalogCommand::RequestTagAssignmentPreview {
                request_id: 1_614,
                label: String::from("shared"),
                expected_source_ids: vec![first_id],
            })
            .unwrap();
        assert!(matches!(
            receive_until(&service, |event| matches!(
                event,
                CatalogEvent::TagAssignmentPreviewFailed {
                    request_id: 1_614,
                    ..
                }
            )),
            CatalogEvent::TagAssignmentPreviewFailed {
                error: CatalogError::TagAssignmentPreviewIncomplete {
                    expected: 2,
                    available: 1,
                },
                ..
            }
        ));
        service.shutdown();
    }

    #[test]
    fn assignment_preview_reads_an_inactive_profile_source() {
        let fixture = Fixture::new("catalog-assignment-preview-inactive");
        let inactive_root = tempfile::tempdir().unwrap();
        write_test_wav(&fixture.root.path().join("active.wav"), 16_000, 4);
        write_test_wav(&inactive_root.path().join("inactive.wav"), 16_000, 4);
        let active_id = SourceId::from_string("preview-current");
        let inactive_id = SourceId::from_string("preview-retired");
        persist_preview_registry(
            &fixture,
            vec![
                (active_id.clone(), fixture.root.path().to_path_buf()),
                (inactive_id.clone(), inactive_root.path().to_path_buf()),
            ],
        );
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let inactive_snapshot = register_and_audit(&service, inactive_root.path(), &inactive_id);
        apply_curation_updates(
            &service,
            &inactive_id,
            &inactive_snapshot,
            1_615,
            vec![SourceCurationUpdate::AddTag {
                path: RootRelativePath::try_from_path(PathBuf::from("inactive.wav")).unwrap(),
                label: String::from("shared"),
            }],
        );
        service
            .submit(CatalogCommand::Remove {
                source_id: inactive_id.clone(),
                lifecycle_generation: 1,
            })
            .unwrap();
        let _ = receive_until(
            &service,
            |event| matches!(event, CatalogEvent::Removed { source_id, .. } if source_id == &inactive_id),
        );
        let active_snapshot = register_and_audit(&service, fixture.root.path(), &active_id);
        apply_curation_updates(
            &service,
            &active_id,
            &active_snapshot,
            1_616,
            vec![SourceCurationUpdate::AddTag {
                path: RootRelativePath::try_from_path(PathBuf::from("active.wav")).unwrap(),
                label: String::from("shared"),
            }],
        );
        service
            .submit(CatalogCommand::RequestTagAssignmentPreview {
                request_id: 1_617,
                label: String::from("shared"),
                expected_source_ids: vec![active_id.clone(), inactive_id.clone()],
            })
            .unwrap();
        match receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::TagAssignmentPreviewReady {
                    request_id: 1_617,
                    ..
                } | CatalogEvent::TagAssignmentPreviewFailed {
                    request_id: 1_617,
                    ..
                }
            )
        }) {
            CatalogEvent::TagAssignmentPreviewReady { preview, .. } => {
                assert_eq!(preview.checked_sources, 2);
                assert_eq!(preview.total_assignments, 2);
                assert_eq!(preview.affected_sources.len(), 2);
                assert_eq!(preview.affected_sources[0].source_id, active_id);
                assert_eq!(preview.affected_sources[1].source_id, inactive_id);
                assert_eq!(
                    preview.affected_sources[1].paths,
                    vec![PathBuf::from("inactive.wav")]
                );
            }
            event => panic!("expected complete inactive-source preview, got {event:?}"),
        }
        service.shutdown();
    }

    #[test]
    fn assignment_preview_refuses_an_inactive_source_without_a_catalog() {
        let fixture = Fixture::new("catalog-assignment-preview-uninitialized");
        let inactive_root = tempfile::tempdir().unwrap();
        write_test_wav(&fixture.root.path().join("active.wav"), 16_000, 4);
        let active_id = SourceId::from_string("preview-initialized");
        let inactive_id = SourceId::from_string("preview-uninitialized");
        persist_preview_registry(
            &fixture,
            vec![
                (active_id.clone(), fixture.root.path().to_path_buf()),
                (inactive_id.clone(), inactive_root.path().to_path_buf()),
            ],
        );
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        register_and_audit(&service, fixture.root.path(), &active_id);
        service
            .submit(CatalogCommand::RequestTagAssignmentPreview {
                request_id: 1_618,
                label: String::from("shared"),
                expected_source_ids: vec![active_id, inactive_id],
            })
            .unwrap();
        assert!(matches!(
            receive_until(&service, |event| matches!(
                event,
                CatalogEvent::TagAssignmentPreviewFailed {
                    request_id: 1_618,
                    ..
                }
            )),
            CatalogEvent::TagAssignmentPreviewFailed {
                error: CatalogError::SnapshotUnavailable,
                ..
            }
        ));
        service.shutdown();
    }

    #[test]
    fn assignment_preview_rejects_an_unbounded_source_set_before_queueing() {
        let fixture = Fixture::new("catalog-assignment-preview-bound");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let ids = (0..=MAX_TAG_ASSIGNMENT_PREVIEW_SOURCES)
            .map(|index| SourceId::from_string(format!("preview-{index}")))
            .collect();
        assert!(
            matches!(service.submit(CatalogCommand::RequestTagAssignmentPreview {
            request_id: 1_619,
            label: String::from("shared"),
            expected_source_ids: ids,
        }), Err(CatalogSubmitError::InvalidTagPageRequest(
            CatalogTagPageRequestError::TooManyPreviewSources { max: MAX_TAG_ASSIGNMENT_PREVIEW_SOURCES, actual }
        )) if actual == MAX_TAG_ASSIGNMENT_PREVIEW_SOURCES + 1)
        );
        service.shutdown();
    }

    #[test]
    fn tag_page_stale_revision_reports_observed_revision() {
        let fixture = Fixture::new("catalog-tag-page-stale");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-tag-page-stale");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let receipt = apply_curation_updates(
            &service,
            &source_id,
            &snapshot,
            710,
            vec![SourceCurationUpdate::AddTag {
                path: RootRelativePath::try_from_path(PathBuf::from("one.wav"))
                    .expect("relative path"),
                label: String::from("stale-check"),
            }],
        );
        let current_revision = receipt.source_revision();
        service
            .submit(CatalogCommand::RequestTagPage {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                request_id: 711,
                query: CatalogTagPageQuery::VocabularyPrefix {
                    prefix: String::new(),
                },
                after_cursor: None,
                page_limit: 1,
            })
            .expect("stale tag page request");
        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::TagPageFailed {
                    request_id: 711,
                    ..
                }
            )
        });
        assert!(matches!(
            event,
            CatalogEvent::TagPageFailed {
                source_id: event_source,
                lifecycle_generation: 1,
                expected_revision,
                observed_revision: Some(observed),
                request_id: 711,
                error: CatalogError::StaleRevision { expected, actual },
            } if event_source == source_id
                && expected_revision == snapshot.committed_revision
                && expected == snapshot.committed_revision
                && observed == current_revision
                && actual == current_revision
        ));
        service.shutdown();
    }

    #[test]
    fn tag_page_admission_rejects_unbounded_or_unsafe_input_but_allows_empty_selection() {
        let fixture = Fixture::new("catalog-tag-page-admission");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-tag-page-admission");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let request = |query, page_limit| CatalogCommand::RequestTagPage {
            source_id: source_id.clone(),
            lifecycle_generation: 1,
            expected_revision: snapshot.committed_revision,
            request_id: 720,
            query,
            after_cursor: None,
            page_limit,
        };

        let too_many = (0..=SOURCE_TAG_PAGE_MAX_PATHS)
            .map(|index| PathBuf::from(format!("{index}.wav")))
            .collect();
        assert_eq!(
            service.submit(request(
                CatalogTagPageQuery::SelectedPaths {
                    relative_paths: too_many,
                },
                1,
            )),
            Err(CatalogSubmitError::InvalidTagPageRequest(
                CatalogTagPageRequestError::TooManyPaths {
                    max: SOURCE_TAG_PAGE_MAX_PATHS,
                    actual: SOURCE_TAG_PAGE_MAX_PATHS + 1,
                }
            ))
        );
        let too_many_bytes = vec![PathBuf::from(
            "x".repeat(SOURCE_TAG_PAGE_MAX_PATH_BYTES + 1),
        )];
        assert!(matches!(
            service.submit(request(
                CatalogTagPageQuery::SelectedPaths {
                    relative_paths: too_many_bytes,
                },
                1,
            )),
            Err(CatalogSubmitError::InvalidTagPageRequest(
                CatalogTagPageRequestError::PathBytesTooLarge { .. }
            ))
        ));
        assert!(matches!(
            service.submit(request(
                CatalogTagPageQuery::SelectedPaths {
                    relative_paths: vec![PathBuf::from("../escape.wav")],
                },
                1,
            )),
            Err(CatalogSubmitError::InvalidTagPageRequest(
                CatalogTagPageRequestError::InvalidPath {
                    reason: yield_library::sample_sources::reconciliation::RootRelativePathError::ParentTraversal,
                    ..
                }
            ))
        ));
        assert!(matches!(
            service.submit(request(
                CatalogTagPageQuery::VocabularyPrefix {
                    prefix: "p".repeat(SOURCE_TAG_PAGE_MAX_PREFIX_BYTES + 1),
                },
                1,
            )),
            Err(CatalogSubmitError::InvalidTagPageRequest(
                CatalogTagPageRequestError::PrefixTooLong { .. }
            ))
        ));
        assert_eq!(
            service.submit(request(
                CatalogTagPageQuery::VocabularyPrefix {
                    prefix: String::from("tag\0prefix"),
                },
                1,
            )),
            Err(CatalogSubmitError::InvalidTagPageRequest(
                CatalogTagPageRequestError::PrefixContainsNul
            ))
        );
        assert!(matches!(
            service.submit(request(
                CatalogTagPageQuery::VocabularyPrefix {
                    prefix: String::new(),
                },
                0,
            )),
            Err(CatalogSubmitError::InvalidTagPageRequest(
                CatalogTagPageRequestError::InvalidPageLimit { actual: 0, .. }
            ))
        ));
        assert!(matches!(
            service.submit(request(
                CatalogTagPageQuery::VocabularyPrefix {
                    prefix: String::new(),
                },
                SOURCE_TAG_PAGE_MAX_PAGE_SIZE + 1,
            )),
            Err(CatalogSubmitError::InvalidTagPageRequest(
                CatalogTagPageRequestError::InvalidPageLimit { .. }
            ))
        ));

        service
            .submit(request(
                CatalogTagPageQuery::SelectedPaths {
                    relative_paths: Vec::new(),
                },
                1,
            ))
            .expect("empty selected query admission");
        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::TagPageReady {
                    request_id: 720,
                    ..
                }
            )
        });
        assert!(matches!(
            event,
            CatalogEvent::TagPageReady {
                source_id: event_source,
                page,
                ..
            } if event_source == source_id && page.entries.is_empty()
        ));
        service.shutdown();
    }

    #[test]
    fn tag_filter_publishes_exact_manifest_mask_and_fences_metadata() {
        let fixture = Fixture::new("catalog-tag-filter-mask");
        for index in 0..130 {
            write_test_wav(
                &fixture.root.path().join(format!("{index:03}.wav")),
                16_000,
                4,
            );
        }
        let source_id = SourceId::from_string("source-tag-filter-mask");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        assert_eq!(snapshot.manifest.len(), 130);

        let tagged_indices = [1_usize, 65, 129];
        let updates = tagged_indices
            .iter()
            .map(|index| SourceCurationUpdate::AddTag {
                path: RootRelativePath::try_from_path(PathBuf::from(format!("{index:03}.wav")))
                    .expect("relative tag path"),
                label: String::from("DrUm"),
            })
            .collect();
        let receipt = apply_curation_updates(&service, &source_id, &snapshot, 1_401, updates);
        let revision = receipt.source_revision();
        service
            .submit(CatalogCommand::RequestTagFilter {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: revision,
                request_id: 1_402,
                expected_manifest_len: snapshot.manifest.len(),
                required_tags: vec![String::from("dRuM")],
            })
            .expect("tag-filter request");

        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::TagFilterReady {
                    request_id: 1_402,
                    ..
                }
            )
        });
        let CatalogEvent::TagFilterReady {
            source_id: event_source,
            lifecycle_generation,
            root_identity,
            directory_generation,
            revision: event_revision,
            manifest_len,
            request_id: 1_402,
            mask,
        } = event
        else {
            unreachable!()
        };
        assert_eq!(event_source, source_id);
        assert_eq!(lifecycle_generation, 1);
        assert_eq!(root_identity, snapshot.root_identity);
        assert_eq!(directory_generation, snapshot.directory_generation);
        assert_eq!(event_revision, revision);
        assert_eq!(manifest_len, snapshot.manifest.len());
        assert_eq!(mask.len(), 3);

        for index in 0..snapshot.manifest.len() {
            let actual = (mask[index / 64] >> (index % 64)) & 1;
            let expected = if tagged_indices.contains(&index) {
                1
            } else {
                0
            };
            assert_eq!(actual, expected, "unexpected tag-filter bit at {index}");
        }
        let valid_tail = (1_u64 << (snapshot.manifest.len() % 64)) - 1;
        assert_eq!(mask[2] & !valid_tail, 0);
        assert_eq!(
            admission_state(&service.admission, |state| { state.tag_read_payload_bytes }),
            0
        );
        service.shutdown();
    }

    #[test]
    fn tag_filter_admission_bounds_mask_and_retains_payload_until_consumed() {
        let fixture = Fixture::new("catalog-tag-filter-admission");
        let source_id = SourceId::from_string("source-tag-filter-admission");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");

        let too_many =
            vec![String::new(); yield_library::sample_sources::SOURCE_TAG_FILTER_MAX_TAGS + 1];
        assert!(matches!(
            service.submit(CatalogCommand::RequestTagFilter {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: 0,
                request_id: 1_410,
                expected_manifest_len: 0,
                required_tags: too_many,
            }),
            Err(CatalogSubmitError::InvalidTagFilterRequest(
                CatalogTagFilterRequestError::TooManyTokens { .. }
            ))
        ));
        assert!(matches!(
            service.submit(CatalogCommand::RequestTagFilter {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: 0,
                request_id: 1_410 + 1,
                expected_manifest_len: 0,
                required_tags: vec![
                    "x".repeat(
                        yield_library::sample_sources::SOURCE_TAG_FILTER_MAX_TOKEN_BYTES + 1
                    )
                ],
            }),
            Err(CatalogSubmitError::InvalidTagFilterRequest(
                CatalogTagFilterRequestError::TokenTooLong { .. }
            ))
        ));
        assert!(matches!(
            service.submit(CatalogCommand::RequestTagFilter {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: 0,
                request_id: 1_411,
                expected_manifest_len: MAX_TAG_FILTER_MASK_BYTES * 8 + 1,
                required_tags: Vec::new(),
            }),
            Err(CatalogSubmitError::InvalidTagFilterRequest(
                CatalogTagFilterRequestError::MaskTooLarge { .. }
            ))
        ));
        assert!(matches!(
            service.submit(CatalogCommand::RequestTagFilter {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: 0,
                request_id: 1_412,
                expected_manifest_len: usize::MAX,
                required_tags: Vec::new(),
            }),
            Err(CatalogSubmitError::InvalidTagFilterRequest(
                CatalogTagFilterRequestError::ManifestLengthOverflow { .. }
            ))
        ));

        let pause = test_gate.pause_next();
        service
            .submit(CatalogCommand::Register {
                source_id: source_id.clone(),
                canonical_root: fixture.root.path().to_path_buf(),
                lifecycle_generation: 1,
            })
            .expect("register admission");
        let expected_manifest_len = MAX_TAG_FILTER_MASK_BYTES * 8;
        let request = |request_id| CatalogCommand::RequestTagFilter {
            source_id: source_id.clone(),
            lifecycle_generation: 1,
            expected_revision: 0,
            request_id,
            expected_manifest_len,
            required_tags: Vec::new(),
        };
        let expected_payload = MAX_TAG_FILTER_MASK_BYTES + TAG_FILTER_PAYLOAD_METADATA_BYTES;
        for request_id in 0..7 {
            service
                .submit(request(1_420 + request_id))
                .expect("bounded tag-filter payload admission");
        }
        assert_eq!(
            admission_state(&service.admission, |state| state.tag_read_payload_bytes),
            expected_payload * 7
        );
        assert_eq!(
            service.submit(request(1_427)),
            Err(CatalogSubmitError::Full)
        );
        pause.release();

        let _ = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::TagFilterFailed {
                    request_id: 1_420,
                    ..
                }
            )
        });
        assert_eq!(
            admission_state(&service.admission, |state| state.tag_read_payload_bytes),
            expected_payload * 6
        );
        for request_id in 1_421..1_427 {
            let _ = receive_until(&service, |event| {
                matches!(
                    event,
                    CatalogEvent::TagFilterFailed {
                        request_id: received,
                        ..
                    } if *received == request_id
                )
            });
        }
        assert_eq!(
            admission_state(&service.admission, |state| state.tag_read_payload_bytes),
            0
        );
        service.shutdown();
    }

    #[test]
    fn tag_filter_stale_revision_failure_reports_observed_revision() {
        let fixture = Fixture::new("catalog-tag-filter-stale-revision");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-tag-filter-stale-revision");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let expected_revision = snapshot.committed_revision + 1;
        service
            .submit(CatalogCommand::RequestTagFilter {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision,
                request_id: 1_430,
                expected_manifest_len: snapshot.manifest.len(),
                required_tags: Vec::new(),
            })
            .expect("stale tag-filter request admission");
        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::TagFilterFailed {
                    request_id: 1_430,
                    ..
                }
            )
        });
        assert!(matches!(
            event,
            CatalogEvent::TagFilterFailed {
                source_id: event_source,
                lifecycle_generation: 1,
                expected_revision: received_expected,
                observed_revision: Some(observed_revision),
                request_id: 1_430,
                error: CatalogError::StaleRevision { expected, actual },
            } if event_source == source_id
                && received_expected == expected_revision
                && expected == expected_revision
                && actual == snapshot.committed_revision
                && observed_revision == snapshot.committed_revision
        ));
        assert_eq!(
            admission_state(&service.admission, |state| state.tag_read_payload_bytes),
            0
        );
        service.shutdown();
    }

    #[test]
    fn superseded_queued_tag_filter_discards_and_releases_both_credits() {
        let fixture = Fixture::new("catalog-tag-filter-superseded");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-tag-filter-superseded");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let pause = test_gate.pause_next();
        service
            .submit(CatalogCommand::RequestTagFilter {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                request_id: 1_440,
                expected_manifest_len: snapshot.manifest.len(),
                required_tags: vec![String::from("drum")],
            })
            .expect("tag-filter admission");
        assert!(admission_state(&service.admission, |state| {
            state.tag_page_input_bytes > 0 && state.tag_read_payload_bytes > 0
        }));
        service
            .submit(CatalogCommand::Register {
                source_id: source_id.clone(),
                canonical_root: fixture.root.path().to_path_buf(),
                lifecycle_generation: 2,
            })
            .expect("replacement admission");
        pause.release();

        let _ = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::Registered {
                    source_id: event_source,
                    lifecycle_generation: 2,
                } if event_source == &source_id
            )
        });
        let _ = receive_until(&service, |event| {
            matches!(event, CatalogEvent::SnapshotReady { snapshot: received } if
                received.source_id == source_id && received.lifecycle_generation == 2
            )
        });
        assert!(matches!(service.try_recv_event(), Err(TryRecvError::Empty)));
        assert_eq!(
            admission_state(&service.admission, |state| {
                (state.tag_page_input_bytes, state.tag_read_payload_bytes)
            }),
            (0, 0)
        );
        service.shutdown();
    }

    #[test]
    fn removed_queued_tag_filter_discards_and_releases_both_credits() {
        let fixture = Fixture::new("catalog-tag-filter-removed");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-tag-filter-removed");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let pause = test_gate.pause_next();
        service
            .submit(CatalogCommand::RequestTagFilter {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                request_id: 1_450,
                expected_manifest_len: snapshot.manifest.len(),
                required_tags: vec![String::from("drum")],
            })
            .expect("tag-filter admission");
        assert!(admission_state(&service.admission, |state| {
            state.tag_page_input_bytes > 0 && state.tag_read_payload_bytes > 0
        }));
        service
            .submit(CatalogCommand::Remove {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
            })
            .expect("remove admission");
        pause.release();

        let _ = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::Removed {
                    source_id: event_source,
                    lifecycle_generation: 1,
                } if event_source == &source_id
            )
        });
        assert!(matches!(service.try_recv_event(), Err(TryRecvError::Empty)));
        assert_eq!(
            admission_state(&service.admission, |state| {
                (state.tag_page_input_bytes, state.tag_read_payload_bytes)
            }),
            (0, 0)
        );
        service.shutdown();
    }

    #[test]
    fn shutdown_releases_queued_tag_filter_credits_without_publishing() {
        let fixture = Fixture::new("catalog-tag-filter-shutdown");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-tag-filter-shutdown");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let pause = test_gate.pause_next();
        service
            .submit(CatalogCommand::RequestTagFilter {
                source_id,
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                request_id: 1_460,
                expected_manifest_len: snapshot.manifest.len(),
                required_tags: vec![String::from("drum")],
            })
            .expect("tag-filter admission");
        assert!(admission_state(&service.admission, |state| {
            state.tag_page_input_bytes > 0 && state.tag_read_payload_bytes > 0
        }));
        let service = Arc::new(service);
        let shutdown_service = Arc::clone(&service);
        let shutdown_thread = thread::spawn(move || shutdown_service.shutdown());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !admission_state(&service.admission, |state| state.shutdown) {
            assert!(
                std::time::Instant::now() < deadline,
                "shutdown was not admitted"
            );
            thread::yield_now();
        }
        pause.release();
        shutdown_thread.join().expect("catalog shutdown");

        let mut saw_closed = false;
        while let Ok(event) = service.try_recv_event() {
            match event {
                CatalogEvent::Closed => saw_closed = true,
                CatalogEvent::TagFilterReady { .. } | CatalogEvent::TagFilterFailed { .. } => {
                    panic!("shutdown dropped tag filter must not publish: {event:?}")
                }
                _ => {}
            }
        }
        assert!(saw_closed);
        assert_eq!(
            admission_state(&service.admission, |state| {
                (state.tag_page_input_bytes, state.tag_read_payload_bytes)
            }),
            (0, 0)
        );
    }

    #[test]
    fn audited_tag_filter_wrong_manifest_count_fails_with_typed_error() {
        let fixture = Fixture::new("catalog-tag-filter-manifest-count");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-tag-filter-manifest-count");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let expected_manifest_len = snapshot.manifest.len() + 1;
        service
            .submit(CatalogCommand::RequestTagFilter {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                request_id: 1_470,
                expected_manifest_len,
                required_tags: Vec::new(),
            })
            .expect("wrong manifest count admission");
        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::TagFilterFailed {
                    request_id: 1_470,
                    ..
                }
            )
        });
        assert!(matches!(
            event,
            CatalogEvent::TagFilterFailed {
                source_id: event_source,
                lifecycle_generation: 1,
                expected_revision,
                observed_revision: None,
                request_id: 1_470,
                error: CatalogError::TagFilterManifestLengthMismatch { expected, actual },
            } if event_source == source_id
                && expected_revision == snapshot.committed_revision
                && expected == expected_manifest_len
                && actual == snapshot.manifest.len()
        ));
        assert_eq!(
            admission_state(&service.admission, |state| {
                (state.tag_page_input_bytes, state.tag_read_payload_bytes)
            }),
            (0, 0)
        );
        service.shutdown();
    }

    #[test]
    fn tag_filter_root_replacement_fails_closed_before_publication() {
        let fixture = Fixture::new("catalog-tag-filter-root-replacement");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-tag-filter-root-replacement");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let pause = test_gate.pause_next();
        service
            .submit(CatalogCommand::RequestTagFilter {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                request_id: 1_480,
                expected_manifest_len: snapshot.manifest.len(),
                required_tags: vec![String::from("drum")],
            })
            .expect("tag-filter admission");
        assert!(admission_state(&service.admission, |state| {
            state.tag_page_input_bytes > 0 && state.tag_read_payload_bytes > 0
        }));

        let root = fixture.root.path().to_path_buf();
        let displaced_root = root.with_extension("old");
        assert!(!displaced_root.exists());
        fs::rename(&root, &displaced_root).expect("displace source root");
        fs::create_dir(&root).expect("replace source root");
        pause.release();

        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::TagFilterFailed {
                    request_id: 1_480,
                    ..
                }
            )
        });
        assert!(matches!(
            event,
            CatalogEvent::TagFilterFailed {
                source_id: event_source,
                lifecycle_generation: 1,
                request_id: 1_480,
                error: CatalogError::StaleRootGeneration { .. },
                ..
            } if event_source == source_id
        ));
        // The event may arrive before the worker drops its command-input reservation.
        wait_for_tag_page_input_release(&service);
        assert_eq!(
            admission_state(&service.admission, |state| {
                (state.tag_page_input_bytes, state.tag_read_payload_bytes)
            }),
            (0, 0)
        );
        service.shutdown();
        fs::remove_dir_all(displaced_root).expect("remove displaced source root");
    }

    #[test]
    fn tag_page_input_admission_accounts_path_container_overhead_and_releases_after_failure() {
        let fixture = Fixture::new("catalog-tag-page-input-budget");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-tag-page-input-budget");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let pause = test_gate.pause_next();
        let giant_path = PathBuf::from("x".repeat(SOURCE_TAG_PAGE_MAX_PATH_BYTES));
        let request = |request_id| CatalogCommand::RequestTagPage {
            source_id: source_id.clone(),
            lifecycle_generation: 1,
            expected_revision: snapshot.committed_revision,
            request_id,
            query: CatalogTagPageQuery::SelectedPaths {
                relative_paths: vec![giant_path.clone()],
            },
            after_cursor: None,
            page_limit: 1,
        };
        service
            .submit(request(750))
            .expect("first input reservation");
        let expected_bytes = selected_paths_input_bytes(std::slice::from_ref(&giant_path));
        assert_eq!(
            admission_state(&service.admission, |state| state.tag_page_input_bytes),
            expected_bytes
        );
        assert!(expected_bytes > SOURCE_TAG_PAGE_MAX_PATH_BYTES);
        assert_eq!(service.submit(request(751)), Err(CatalogSubmitError::Full));
        assert_eq!(
            admission_state(&service.admission, |state| state.tag_page_input_bytes),
            expected_bytes
        );
        pause.release();

        let event = service
            .recv_event_timeout(Duration::from_secs(5))
            .expect("tag page failure");
        assert!(matches!(
            event,
            CatalogEvent::TagPageFailed {
                request_id: 750,
                error: CatalogError::TagPagePathMissing { .. },
                ..
            }
        ));
        wait_for_tag_page_input_release(&service);
        service.shutdown();
    }

    #[test]
    fn obsolete_tag_page_generation_is_discarded_and_event_credit_is_released() {
        let fixture = Fixture::new("catalog-tag-page-generation");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-tag-page-generation");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let pause = test_gate.pause_next();
        service
            .submit(CatalogCommand::RequestTagPage {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                request_id: 730,
                query: CatalogTagPageQuery::SelectedPaths {
                    relative_paths: vec![PathBuf::from("one.wav")],
                },
                after_cursor: None,
                page_limit: 1,
            })
            .expect("tag page admission");
        assert!(admission_state(&service.admission, |state| {
            state.tag_page_input_bytes > 0
        }));
        service
            .submit(CatalogCommand::Register {
                source_id: source_id.clone(),
                canonical_root: fixture.root.path().to_path_buf(),
                lifecycle_generation: 2,
            })
            .expect("replacement registration admission");
        pause.release();

        assert!(matches!(
            receive_until(&service, |event| {
                matches!(
                    event,
                    CatalogEvent::Registered {
                        source_id: event_source,
                        lifecycle_generation: 2,
                    } if event_source == &source_id
                )
            }),
            CatalogEvent::Registered {
                lifecycle_generation: 2,
                ..
            }
        ));
        let _ = receive_until(&service, |event| {
            matches!(event, CatalogEvent::SnapshotReady { .. })
        });
        wait_for_tag_page_input_release(&service);
        service
            .submit(CatalogCommand::RequestTagPage {
                source_id: source_id.clone(),
                lifecycle_generation: 2,
                expected_revision: snapshot.committed_revision,
                request_id: 731,
                query: CatalogTagPageQuery::VocabularyPrefix {
                    prefix: String::new(),
                },
                after_cursor: None,
                page_limit: 1,
            })
            .expect("post-discard tag page admission proves credit release");
        assert!(matches!(
            receive_until(&service, |event| {
                matches!(
                    event,
                    CatalogEvent::TagPageReady {
                        request_id: 731,
                        ..
                    }
                )
            }),
            CatalogEvent::TagPageReady {
                request_id: 731,
                ..
            }
        ));
        service.shutdown();
        // The superseded request had no completion event; only the replacement request can
        // produce a page after generation 2 becomes current.
    }

    #[test]
    fn queued_tag_page_is_dropped_during_shutdown_and_worker_closes() {
        let fixture = Fixture::new("catalog-tag-page-shutdown");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-tag-page-shutdown");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let pause = test_gate.pause_next();
        service
            .submit(CatalogCommand::RequestTagPage {
                source_id,
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                request_id: 740,
                query: CatalogTagPageQuery::SelectedPaths {
                    relative_paths: vec![PathBuf::from("one.wav")],
                },
                after_cursor: None,
                page_limit: 1,
            })
            .expect("tag page admission");
        assert!(admission_state(&service.admission, |state| {
            state.tag_page_input_bytes > 0
        }));
        let service = Arc::new(service);
        let shutdown_service = Arc::clone(&service);
        let shutdown_thread = thread::spawn(move || shutdown_service.shutdown());
        while !admission_state(&service.admission, |state| state.shutdown) {
            thread::yield_now();
        }
        pause.release();
        shutdown_thread.join().expect("catalog shutdown");
        wait_for_tag_page_input_release(&service);

        let mut saw_closed = false;
        while let Ok(event) = service.try_recv_event() {
            match event {
                CatalogEvent::Closed => saw_closed = true,
                CatalogEvent::TagPageReady { .. } | CatalogEvent::TagPageFailed { .. } => {
                    panic!("shutdown dropped tag page must not publish: {event:?}")
                }
                _ => {}
            }
        }
        assert!(saw_closed);
    }

    fn curation_operation(
        source_id: &SourceId,
        lifecycle_generation: u64,
        root_identity: &RootIdentity,
        request_id: u64,
        fence: SourceCurationOperationFence,
        batches: Vec<Vec<SourceCurationUpdate>>,
    ) -> CatalogCommand {
        CatalogCommand::ApplyCurationOperation {
            source_id: source_id.clone(),
            lifecycle_generation,
            fence,
            root_identity: root_identity.clone(),
            request_id,
            batches,
        }
    }

    fn receive_curation_operation(
        service: &CatalogService,
        request_id: u64,
    ) -> SourceCurationOperationOutcome {
        match receive_until(service, |event| {
            matches!(
                event,
                CatalogEvent::CurationOperationCompleted {
                    request_id: received,
                    ..
                } if *received == request_id
            )
        }) {
            CatalogEvent::CurationOperationCompleted { outcome, .. } => outcome,
            _ => unreachable!(),
        }
    }

    fn repeated_rating_batches(
        update_count: usize,
        path: &RootRelativePath,
    ) -> Vec<Vec<SourceCurationUpdate>> {
        let updates = (0..update_count)
            .map(|_| SourceCurationUpdate::SetRating {
                path: path.clone(),
                rating: yield_library::sample_sources::Rating::KEEP_1,
            })
            .collect::<Vec<_>>();
        updates
            .chunks(MAX_CURATION_UPDATES)
            .map(|batch| batch.to_vec())
            .collect()
    }

    #[test]
    fn bounded_metadata_request_publishes_exact_patch_with_terminal_paths() {
        let fixture = Fixture::new("catalog-wav-metadata-patch");
        let valid = fixture.root.path().join("visible.wav");
        let malformed = fixture.root.path().join("malformed.wav");
        let punctuation = fixture.root.path().join("a.wav");
        let nested = fixture.root.path().join("a").join("file.wav");
        fs::create_dir_all(nested.parent().expect("nested parent")).expect("create nested dir");
        write_test_wav(&valid, 16_000, 9);
        fs::write(&malformed, b"not a wave").expect("write malformed WAV");
        write_test_wav(&punctuation, 22_050, 4);
        write_test_wav(&nested, 44_100, 5);

        let source_id = SourceId::from_string("source-wav-metadata-patch");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let requested_paths = vec![
            PathBuf::from("visible.wav"),
            PathBuf::from("malformed.wav"),
            PathBuf::from("a.wav"),
            PathBuf::from("a/file.wav"),
            PathBuf::from("missing.wav"),
        ];
        service
            .submit(CatalogCommand::RequestWavMetadata {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                request_id: 41,
                relative_paths: requested_paths.clone(),
            })
            .expect("metadata request");

        let event = receive_until(&service, |event| {
            matches!(event, CatalogEvent::WavMetadataReady { request_id: 41, .. })
        });
        assert!(matches!(
            event,
            CatalogEvent::WavMetadataReady {
                source_id: event_source,
                lifecycle_generation: 1,
                root_identity,
                revision,
                request_id: 41,
                requested_paths: event_paths,
                metadata,
            } if event_source == source_id
                && root_identity == snapshot.root_identity
                && revision == snapshot.committed_revision
                && event_paths == requested_paths
                && metadata.get(Path::new("visible.wav")) == Some(&CatalogWavMetadata {
                    frames: 9,
                    sample_rate: 16_000,
                })
                && metadata.get(Path::new("a.wav")) == Some(&CatalogWavMetadata {
                    frames: 4,
                    sample_rate: 22_050,
                })
                && metadata.get(Path::new("a/file.wav")) == Some(&CatalogWavMetadata {
                    frames: 5,
                    sample_rate: 44_100,
                })
                && !metadata.contains_key(Path::new("malformed.wav"))
                && !metadata.contains_key(Path::new("missing.wav"))
        ));
        service.shutdown();
    }

    #[test]
    fn metadata_revision_mismatch_is_a_distinct_request_failure() {
        let fixture = Fixture::new("catalog-wav-metadata-stale-revision");
        let path = fixture.root.path().join("stale.wav");
        write_test_wav(&path, 8_000, 3);

        let source_id = SourceId::from_string("source-wav-metadata-stale-revision");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        service
            .submit(CatalogCommand::RequestWavMetadata {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision + 1,
                request_id: 42,
                relative_paths: vec![PathBuf::from("stale.wav")],
            })
            .expect("metadata request");

        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::WavMetadataFailed { request_id: 42, .. }
            )
        });
        assert!(matches!(
            event,
            CatalogEvent::WavMetadataFailed {
                source_id: event_source,
                lifecycle_generation: 1,
                expected_revision,
                request_id: 42,
                error: CatalogError::StaleRevision { expected, actual },
            } if event_source == source_id
                && expected_revision == snapshot.committed_revision + 1
                && expected == snapshot.committed_revision + 1
                && actual == snapshot.committed_revision
        ));
        service.shutdown();
    }

    #[test]
    fn stale_metadata_lifecycle_is_fenced_without_a_completion_event() {
        let fixture = Fixture::new("catalog-wav-metadata-stale-lifecycle");
        let path = fixture.root.path().join("stale-lifecycle.wav");
        write_test_wav(&path, 8_000, 3);

        let source_id = SourceId::from_string("source-wav-metadata-stale-lifecycle");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        service
            .submit(CatalogCommand::RequestWavMetadata {
                source_id,
                lifecycle_generation: 0,
                expected_revision: snapshot.committed_revision,
                request_id: 43,
                relative_paths: vec![PathBuf::from("stale-lifecycle.wav")],
            })
            .expect("stale metadata request admission");
        thread::sleep(Duration::from_millis(50));
        assert!(matches!(service.try_recv_event(), Err(TryRecvError::Empty)));
        service.shutdown();
    }

    #[test]
    fn metadata_request_admission_rejects_empty_invalid_and_oversized_batches() {
        let fixture = Fixture::new("catalog-wav-metadata-admission");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let source_id = SourceId::from_string("source-wav-metadata-admission");
        let request = |relative_paths| CatalogCommand::RequestWavMetadata {
            source_id: source_id.clone(),
            lifecycle_generation: 1,
            expected_revision: 1,
            request_id: 44,
            relative_paths,
        };

        assert_eq!(
            service.submit(request(Vec::new())),
            Err(CatalogSubmitError::InvalidWavMetadataRequest(
                CatalogWavMetadataRequestError::Empty
            ))
        );
        assert!(matches!(
            service.submit(request(vec![PathBuf::from("../escape.wav")])),
            Err(CatalogSubmitError::InvalidWavMetadataRequest(
                CatalogWavMetadataRequestError::InvalidPath {
                    reason: yield_library::sample_sources::reconciliation::RootRelativePathError::ParentTraversal,
                    ..
                }
            ))
        ));
        let oversized = (0..=MAX_WAV_METADATA_REQUEST_PATHS)
            .map(|index| PathBuf::from(format!("{index}.wav")))
            .collect();
        assert_eq!(
            service.submit(request(oversized)),
            Err(CatalogSubmitError::InvalidWavMetadataRequest(
                CatalogWavMetadataRequestError::TooManyPaths {
                    max: MAX_WAV_METADATA_REQUEST_PATHS,
                    actual: MAX_WAV_METADATA_REQUEST_PATHS + 1,
                }
            ))
        );
        service.shutdown();
    }

    #[test]
    fn removal_fences_queued_metadata_completion() {
        let fixture = Fixture::new("catalog-wav-metadata-remove");
        let path = fixture.root.path().join("removed.wav");
        write_test_wav(&path, 8_000, 3);

        let source_id = SourceId::from_string("source-wav-metadata-remove");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        service
            .submit(CatalogCommand::RequestWavMetadata {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                request_id: 45,
                relative_paths: vec![PathBuf::from("removed.wav")],
            })
            .expect("metadata request");
        service
            .submit(CatalogCommand::Remove {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
            })
            .expect("remove request");

        let event = receive_until(&service, |event| {
            matches!(event, CatalogEvent::Removed { .. })
        });
        assert!(matches!(
            event,
            CatalogEvent::Removed {
                source_id: event_source,
                lifecycle_generation: 1,
            } if event_source == source_id
        ));
        assert!(matches!(service.try_recv_event(), Err(TryRecvError::Empty)));
        service.shutdown();
    }

    #[test]
    fn canceled_metadata_token_fences_before_filesystem_read() {
        let fixture = Fixture::new("catalog-wav-metadata-canceled");
        let source_id = SourceId::from_string("source-wav-metadata-canceled");
        let database = SourceDatabase::open_for_catalog_with_profile_guard(
            fixture.root.path(),
            &fixture.guard,
            catalog_profile_child(&source_id),
        )
        .expect("profile catalog database");
        let publication_fence = database
            .source_publication_fence()
            .expect("publication fence");
        let root_identity = source_root_identity(fixture.root.path()).expect("root identity");
        let token = Arc::new(AtomicBool::new(true));
        let admission = Arc::new(Mutex::new(AdmissionState::new()));
        admission.lock().expect("admission lock").sources.insert(
            source_id.clone(),
            DesiredSource {
                lifecycle_generation: 1,
                active: true,
                attempt_token: Some(Arc::clone(&token)),
                last_curation_request_id: None,
            },
        );
        let source = RegisteredSource {
            collection_history_token: None,
            replay: None,
            root: fixture.root.path().to_path_buf(),
            lifecycle_generation: 1,
            database: CatalogSourceDatabase::new(database, source_id.clone(), 1)
                .expect("retained source writer"),
            publication_fence,
            known_root_identity: Some(root_identity.clone()),
            snapshot: Some(CatalogSnapshot {
                source_id: source_id.clone(),
                root_identity,
                lifecycle_generation: 1,
                committed_revision: 0,
                directory_generation: 0,
                manifest: Vec::new(),
                directories: Vec::new(),
                wav_metadata: BTreeMap::new(),
                curation_metadata: BTreeMap::new(),
            }),
            attempt_token: Some(Arc::clone(&token)),
            curation_lineage: None,
            watcher: None,
            watcher_schedule: WatcherSchedule::new(false),
            source_authority: None,
            source_authority_receipt: None,
            source_authority_pending: None,
        };

        assert!(matches!(
            wav_metadata::read_patch(
                &source,
                &source_id,
                1,
                0,
                vec![PathBuf::from("canceled.wav")],
                &token,
                &admission,
                &fixture.guard,
            ),
            Err(CatalogError::Canceled)
        ));
    }

    #[test]
    fn source_publication_fence_discards_stale_catalog_success() {
        let fixture = Fixture::new("catalog-publication-fence");
        let source_id = SourceId::from_string("source-publication-fence");
        let replacement_root = tempfile::tempdir().expect("replacement source root");
        let database = SourceDatabase::open_for_catalog_with_profile_guard(
            fixture.root.path(),
            &fixture.guard,
            catalog_profile_child(&source_id),
        )
        .expect("profile catalog database");
        let stale_publication_fence = database
            .source_publication_fence()
            .expect("publication fence");
        let database = database
            .retarget_catalog_root(replacement_root.path(), &fixture.guard)
            .expect("catalog handoff");
        let publication_fence = database
            .source_publication_fence()
            .expect("fresh publication fence");
        let root_identity = source_root_identity(replacement_root.path()).expect("root identity");
        let token = Arc::new(AtomicBool::new(false));
        let admission = Arc::new(Mutex::new(AdmissionState::new()));
        admission.lock().expect("admission lock").sources.insert(
            source_id.clone(),
            DesiredSource {
                lifecycle_generation: 1,
                active: true,
                attempt_token: Some(Arc::clone(&token)),
                last_curation_request_id: None,
            },
        );
        let mut source = RegisteredSource {
            collection_history_token: None,
            replay: None,
            root: replacement_root.path().to_path_buf(),
            lifecycle_generation: 1,
            database: CatalogSourceDatabase::new(database, source_id.clone(), 1)
                .expect("retained source writer"),
            publication_fence,
            known_root_identity: Some(root_identity.clone()),
            snapshot: None,
            attempt_token: Some(Arc::clone(&token)),
            curation_lineage: None,
            watcher: None,
            watcher_schedule: WatcherSchedule::new(false),
            source_authority: None,
            source_authority_receipt: None,
            source_authority_pending: None,
        };
        assert!(source.publication_fence.is_live());
        assert!(source.publication_fence.validate().is_ok());

        let hub = EventHub::new();
        let mut reservation = EventReservation {
            hub: &hub,
            admission: &admission,
            remaining: 2,
            curation_payload_bytes: 0,
            curation_update_count: 0,
            tag_read_payload_bytes: 0,
        };
        assert!(publish_source_if_current(
            &admission,
            &mut reservation,
            &source_id,
            1,
            Some(&token),
            &source,
            CatalogEvent::Registered {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
            },
        ));
        source.publication_fence = stale_publication_fence;
        assert!(!source.publication_fence.is_live());
        assert!(source.publication_fence.validate().is_err());
        assert!(!publish_source_if_current(
            &admission,
            &mut reservation,
            &source_id,
            1,
            Some(&token),
            &source,
            CatalogEvent::Registered {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
            },
        ));
        let (delivery, _, _, _) = hub.try_recv_delivery().expect("fresh fence publication");
        let (event, publication_fence) = delivery
            .into_parts_if_live()
            .expect("fresh source projection remains deliverable");
        assert!(
            publication_fence
                .expect("source projection retains publication fence")
                .is_live()
        );
        assert!(matches!(
            event,
            CatalogEvent::Registered {
                source_id: event_source,
                lifecycle_generation: 1,
            } if event_source == source_id
        ));
        assert!(matches!(hub.try_recv(), Err(TryRecvError::Empty)));
    }

    #[test]
    fn queued_source_projection_drops_after_owner_retirement_without_retaining_lease() {
        let fixture = Fixture::new("catalog-publication-delivery-retirement");
        let source_id = SourceId::from_string("source-publication-delivery-retirement");
        let database = SourceDatabase::open_for_catalog_with_profile_guard(
            fixture.root.path(),
            &fixture.guard,
            catalog_profile_child(&source_id),
        )
        .expect("profile catalog database");
        let publication_fence = database
            .source_publication_fence()
            .expect("publication fence");
        assert!(publication_fence.is_live());

        let hub = EventHub::new();
        assert!(hub.send_with_fence(
            CatalogEvent::SnapshotReady {
                snapshot: CatalogSnapshot {
                    source_id: source_id.clone(),
                    root_identity:
                        source_root_identity(fixture.root.path()).expect("source root identity"),
                    lifecycle_generation: 1,
                    committed_revision: 0,
                    directory_generation: 0,
                    manifest: Vec::new(),
                    directories: Vec::new(),
                    wav_metadata: BTreeMap::new(),
                    curation_metadata: BTreeMap::new(),
                },
            },
            Some(publication_fence.clone()),
            0,
            0,
            0,
        ));

        drop(database);
        assert!(!publication_fence.is_live());
        let reopened = SourceDatabase::open_for_catalog_with_profile_guard(
            fixture.root.path(),
            &fixture.guard,
            catalog_profile_child(&source_id),
        )
        .expect("queued delivery does not retain the source lease");
        drop(reopened);

        let (delivery, ..) = hub
            .try_recv_delivery()
            .expect("retired source delivery remains queued");
        assert!(delivery.into_parts_if_live().is_none());
    }

    #[test]
    fn source_publication_receipt_delivers_stale_operation_outcome_as_non_projectable() {
        let fixture = Fixture::new("catalog-publication-receipt");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-publication-receipt");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let path = RootRelativePath::try_from_path(PathBuf::from("one.wav"))
            .expect("relative curation path");
        let outcome = {
            service
                .submit(curation_operation(
                    &source_id,
                    1,
                    &snapshot.root_identity,
                    901,
                    SourceCurationOperationFence::ExactRevision(snapshot.committed_revision),
                    vec![vec![SourceCurationUpdate::SetRating {
                        path,
                        rating: yield_library::sample_sources::Rating::KEEP_1,
                    }]],
                ))
                .expect("curation operation admission");
            receive_curation_operation(&service, 901)
        };
        assert!(outcome.is_success());
        assert_eq!(outcome.committed_batches().len(), 1);
        service.shutdown();

        let replacement_root = tempfile::tempdir().expect("replacement source root");
        let database = SourceDatabase::open_for_catalog_with_profile_guard(
            fixture.root.path(),
            &fixture.guard,
            catalog_profile_child(&source_id),
        )
        .expect("reopen profile catalog database");
        let stale_publication_fence = database
            .source_publication_fence()
            .expect("publication fence");
        let database = database
            .retarget_catalog_root(replacement_root.path(), &fixture.guard)
            .expect("catalog handoff");
        let root_identity = source_root_identity(replacement_root.path()).expect("root identity");
        let token = Arc::new(AtomicBool::new(false));
        let admission = Arc::new(Mutex::new(AdmissionState::new()));
        admission.lock().expect("admission lock").sources.insert(
            source_id.clone(),
            DesiredSource {
                lifecycle_generation: 1,
                active: true,
                attempt_token: Some(Arc::clone(&token)),
                last_curation_request_id: None,
            },
        );
        let source = RegisteredSource {
            collection_history_token: None,
            replay: None,
            root: replacement_root.path().to_path_buf(),
            lifecycle_generation: 1,
            database: CatalogSourceDatabase::new(database, source_id.clone(), 1)
                .expect("retained source writer"),
            publication_fence: stale_publication_fence,
            known_root_identity: Some(root_identity),
            snapshot: None,
            attempt_token: Some(Arc::clone(&token)),
            curation_lineage: None,
            watcher: None,
            watcher_schedule: WatcherSchedule::new(false),
            source_authority: None,
            source_authority_receipt: None,
            source_authority_pending: None,
        };
        assert!(publication_is_current(
            &admission,
            &source_id,
            1,
            Some(&token)
        ));
        assert!(source.publication_fence.validate().is_err());

        let hub = EventHub::new();
        let mut reservation = EventReservation {
            hub: &hub,
            admission: &admission,
            remaining: 1,
            curation_payload_bytes: 0,
            curation_update_count: 0,
            tag_read_payload_bytes: 0,
        };
        assert!(publish_source_receipt(
            &admission,
            &mut reservation,
            &source_id,
            1,
            Some(&token),
            Some(&source),
            |publication| CatalogEvent::CurationOperationCompleted {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                request_id: 901,
                outcome: outcome.clone(),
                publication,
            },
        ));
        let (delivery, _, _, _) = hub.try_recv_delivery().expect("stale receipt publication");
        let (event, publication_fence) = delivery
            .into_parts_if_live()
            .expect("stale terminal receipt is retained");
        assert!(
            !publication_fence
                .expect("receipt retains source publication fence")
                .is_live()
        );
        assert!(matches!(
            event,
            CatalogEvent::CurationOperationCompleted {
                source_id: event_source,
                lifecycle_generation: 1,
                request_id: 901,
                outcome: event_outcome,
                publication: CatalogPublicationStatus::NonProjectable,
            } if event_source == source_id && event_outcome == outcome
        ));
        assert!(matches!(hub.try_recv(), Err(TryRecvError::Empty)));
    }

    #[test]
    fn queued_current_source_receipt_downgrades_after_retirement_and_releases_credits() {
        let fixture = Fixture::new("catalog-publication-receipt-queued");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-publication-receipt-queued");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let path = RootRelativePath::try_from_path(PathBuf::from("one.wav"))
            .expect("relative curation path");
        let outcome = {
            service
                .submit(curation_operation(
                    &source_id,
                    1,
                    &snapshot.root_identity,
                    902,
                    SourceCurationOperationFence::ExactRevision(snapshot.committed_revision),
                    vec![vec![SourceCurationUpdate::SetRating {
                        path,
                        rating: yield_library::sample_sources::Rating::KEEP_1,
                    }]],
                ))
                .expect("curation operation admission");
            receive_curation_operation(&service, 902)
        };
        assert!(outcome.is_success());
        assert_eq!(outcome.committed_batches().len(), 1);
        service.shutdown();

        let database = SourceDatabase::open_for_catalog_with_profile_guard(
            fixture.root.path(),
            &fixture.guard,
            catalog_profile_child(&source_id),
        )
        .expect("reopen profile catalog database");
        let publication_fence = database
            .source_publication_fence()
            .expect("publication fence");
        assert!(publication_fence.is_live());
        let root_identity = source_root_identity(fixture.root.path()).expect("root identity");
        let token = Arc::new(AtomicBool::new(false));
        let admission = Arc::new(Mutex::new(AdmissionState::new()));
        admission.lock().expect("admission lock").sources.insert(
            source_id.clone(),
            DesiredSource {
                lifecycle_generation: 1,
                active: true,
                attempt_token: Some(Arc::clone(&token)),
                last_curation_request_id: None,
            },
        );
        let source = RegisteredSource {
            collection_history_token: None,
            replay: None,
            root: fixture.root.path().to_path_buf(),
            lifecycle_generation: 1,
            database: CatalogSourceDatabase::new(database, source_id.clone(), 1)
                .expect("retained source writer"),
            publication_fence,
            known_root_identity: Some(root_identity),
            snapshot: Some(snapshot),
            attempt_token: Some(Arc::clone(&token)),
            curation_lineage: None,
            watcher: None,
            watcher_schedule: WatcherSchedule::new(false),
            source_authority: None,
            source_authority_receipt: None,
            source_authority_pending: None,
        };

        let hub = Arc::new(EventHub::new());
        let (commands, _command_receiver) = mpsc::sync_channel(1);
        let delivery_service = CatalogService {
            commands,
            events: Arc::clone(&hub),
            admission: Arc::clone(&admission),
            worker: Mutex::new(WorkerJoinState::new(None)),
        };
        let terminal_credits = (17, 3, 11);
        {
            let mut state = admission.lock().expect("admission lock");
            state.event_budget += 1;
            state.curation_payload_bytes += terminal_credits.0;
            state.curation_update_count += terminal_credits.1;
            state.tag_read_payload_bytes += terminal_credits.2;
        }
        {
            let mut reservation = EventReservation {
                hub: hub.as_ref(),
                admission: &admission,
                remaining: 1,
                curation_payload_bytes: terminal_credits.0,
                curation_update_count: terminal_credits.1,
                tag_read_payload_bytes: terminal_credits.2,
            };
            assert!(publish_source_receipt(
                &admission,
                &mut reservation,
                &source_id,
                1,
                Some(&token),
                Some(&source),
                |publication| {
                    assert_eq!(publication, CatalogPublicationStatus::Current);
                    CatalogEvent::CurationOperationCompleted {
                        source_id: source_id.clone(),
                        lifecycle_generation: 1,
                        request_id: 902,
                        outcome: outcome.clone(),
                        publication,
                    }
                },
            ));
        }

        let projection_credits = (5, 2, 7);
        {
            let mut state = admission.lock().expect("admission lock");
            state.event_budget += 1;
            state.curation_payload_bytes += projection_credits.0;
            state.curation_update_count += projection_credits.1;
            state.tag_read_payload_bytes += projection_credits.2;
        }
        let mut projection_reservation = EventReservation {
            hub: hub.as_ref(),
            admission: &admission,
            remaining: 1,
            curation_payload_bytes: projection_credits.0,
            curation_update_count: projection_credits.1,
            tag_read_payload_bytes: projection_credits.2,
        };
        projection_reservation.publish_with_fence(
            CatalogEvent::Registered {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
            },
            Some(source.publication_fence.clone()),
        );

        let queued_fence = source.publication_fence.clone();
        drop(source);
        assert!(!queued_fence.is_live());
        assert_eq!(
            admission_state(&admission, |state| {
                (
                    state.event_budget,
                    state.curation_payload_bytes,
                    state.curation_update_count,
                    state.tag_read_payload_bytes,
                )
            }),
            (3, 22, 5, 18)
        );

        let terminal_delivery = delivery_service
            .try_recv_delivery()
            .expect("queued terminal receipt");
        let (terminal_event, terminal_fence) = terminal_delivery
            .into_parts_if_live()
            .expect("retired terminal receipt remains deliverable");
        assert!(
            !terminal_fence
                .expect("terminal receipt retains source fence")
                .is_live()
        );
        assert!(matches!(
            terminal_event,
            CatalogEvent::CurationOperationCompleted {
                source_id: event_source,
                lifecycle_generation: 1,
                request_id: 902,
                outcome: event_outcome,
                publication: CatalogPublicationStatus::NonProjectable,
            } if event_source == source_id && event_outcome == outcome
        ));
        assert_eq!(
            admission_state(&admission, |state| {
                (
                    state.event_budget,
                    state.curation_payload_bytes,
                    state.curation_update_count,
                    state.tag_read_payload_bytes,
                )
            }),
            (2, 5, 2, 7)
        );

        let projection_delivery = delivery_service
            .try_recv_delivery()
            .expect("queued stale projection");
        assert!(projection_delivery.into_parts_if_live().is_none());
        assert_eq!(
            admission_state(&admission, |state| {
                (
                    state.event_budget,
                    state.curation_payload_bytes,
                    state.curation_update_count,
                    state.tag_read_payload_bytes,
                )
            }),
            (1, 0, 0, 0)
        );
        assert!(matches!(
            delivery_service.try_recv_delivery(),
            Err(TryRecvError::Empty)
        ));
        assert_eq!(
            admission_state(&admission, |state| {
                (
                    state.event_budget,
                    state.curation_payload_bytes,
                    state.curation_update_count,
                    state.tag_read_payload_bytes,
                )
            }),
            (1, 0, 0, 0)
        );
    }

    #[test]
    fn stale_catalog_event_timeout_honors_zero_deadline_after_delivery() {
        let fixture = Fixture::new("catalog-publication-timeout");
        let source_id = SourceId::from_string("source-publication-timeout");
        let database = SourceDatabase::open_for_catalog_with_profile_guard(
            fixture.root.path(),
            &fixture.guard,
            catalog_profile_child(&source_id),
        )
        .expect("profile catalog database");
        let publication_fence = database
            .source_publication_fence()
            .expect("publication fence");
        let hub = Arc::new(EventHub::new());
        let admission = Arc::new(Mutex::new(AdmissionState::new()));
        let stale_credits = (3, 1, 2);
        let fresh_credits = (5, 2, 4);
        {
            let mut state = admission.lock().expect("admission lock");
            state.event_budget += 2;
            state.curation_payload_bytes += stale_credits.0 + fresh_credits.0;
            state.curation_update_count += stale_credits.1 + fresh_credits.1;
            state.tag_read_payload_bytes += stale_credits.2 + fresh_credits.2;
        }
        assert!(hub.send_with_fence(
            CatalogEvent::Registered {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
            },
            Some(publication_fence.clone()),
            stale_credits.0,
            stale_credits.1,
            stale_credits.2,
        ));
        assert!(hub.send_with_fence(
            CatalogEvent::Registered {
                source_id: source_id.clone(),
                lifecycle_generation: 2,
            },
            None,
            fresh_credits.0,
            fresh_credits.1,
            fresh_credits.2,
        ));
        drop(database);
        assert!(!publication_fence.is_live());

        let (commands, _command_receiver) = mpsc::sync_channel(1);
        let service = CatalogService {
            commands,
            events: Arc::clone(&hub),
            admission: Arc::clone(&admission),
            worker: Mutex::new(WorkerJoinState::new(None)),
        };
        assert!(matches!(
            service.recv_event_timeout(Duration::ZERO),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        assert_eq!(
            admission_state(&admission, |state| {
                (
                    state.event_budget,
                    state.curation_payload_bytes,
                    state.curation_update_count,
                    state.tag_read_payload_bytes,
                )
            }),
            (2, fresh_credits.0, fresh_credits.1, fresh_credits.2),
            "zero timeout consumes only the stale delivery"
        );
        assert!(matches!(
            service.try_recv_event(),
            Ok(CatalogEvent::Registered {
                source_id: event_source,
                lifecycle_generation: 2,
            }) if event_source == source_id
        ));
        assert_eq!(
            admission_state(&admission, |state| {
                (
                    state.event_budget,
                    state.curation_payload_bytes,
                    state.curation_update_count,
                    state.tag_read_payload_bytes,
                )
            }),
            (1, 0, 0, 0),
            "the fresh sentinel retains its credit until its dequeue"
        );
        assert!(matches!(
            service.try_recv_delivery(),
            Err(TryRecvError::Empty)
        ));
    }

    #[test]
    fn audited_snapshot_includes_descriptor_checked_wav_and_aiff_metadata() {
        let fixture = Fixture::new("catalog-wav-metadata");
        let path = fixture.root.path().join("stereo.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 44_100,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(&path, spec).expect("create WAV");
        for frame in 0..7_i16 {
            writer.write_sample(frame).expect("left sample");
            writer.write_sample(-frame).expect("right sample");
        }
        writer.finalize().expect("finalize WAV");
        std::fs::write(
            fixture.root.path().join("clip.aiff"),
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../test-fixtures/stereo-pcm16.aiff"
            )),
        )
        .unwrap();

        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let source_id = SourceId::from_string("source-wav-metadata");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        assert_eq!(
            snapshot.wav_metadata.get(Path::new("stereo.wav")),
            Some(&CatalogWavMetadata {
                frames: 7,
                sample_rate: 44_100,
            })
        );
        assert_eq!(
            snapshot.wav_metadata.get(Path::new("clip.aiff")),
            Some(&CatalogWavMetadata {
                frames: 2,
                sample_rate: 48_000,
            })
        );
        service.shutdown();
    }

    #[test]
    fn registered_snapshot_rehydrates_descriptor_checked_wav_metadata() {
        let fixture = Fixture::new("catalog-wav-metadata-reopen");
        let path = fixture.root.path().join("reopen.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(&path, spec).expect("create WAV");
        for sample in 0..5_i16 {
            writer.write_sample(sample).expect("sample");
        }
        writer.finalize().expect("finalize WAV");

        let source_id = SourceId::from_string("source-wav-metadata-reopen");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let _ = register_and_audit(&service, fixture.root.path(), &source_id);
        service.shutdown();

        let service = CatalogService::start(&fixture.guard).expect("reopened catalog service");
        service
            .submit(CatalogCommand::Register {
                source_id: source_id.clone(),
                canonical_root: fixture.root.path().to_path_buf(),
                lifecycle_generation: 2,
            })
            .expect("register reopen");
        let event = receive_until(&service, |event| {
            matches!(event, CatalogEvent::SnapshotReady { .. })
        });
        let CatalogEvent::SnapshotReady { snapshot } = event else {
            unreachable!();
        };
        assert_eq!(
            snapshot.wav_metadata.get(Path::new("reopen.wav")),
            Some(&CatalogWavMetadata {
                frames: 5,
                sample_rate: 16_000,
            })
        );
        service.shutdown();
    }

    #[test]
    fn direct_profile_catalog_factory_smoke() {
        let fixture = Fixture::new("catalog-factory");
        let child = PathBuf::from("catalog-smoke");
        fixture
            .guard
            .open_child_dir(Path::new("catalog-direct"))
            .expect("profile child directory");
        let first = SourceDatabase::open_for_catalog_with_profile_guard(
            fixture.root.path(),
            &fixture.guard,
            &child,
        )
        .expect("profile catalog database");
        let duplicate = match SourceDatabase::open_for_catalog_with_profile_guard(
            fixture.root.path(),
            &fixture.guard,
            &child,
        ) {
            Ok(_) => panic!("duplicate profile child lease was accepted"),
            Err(error) => error,
        };
        assert!(matches!(
            duplicate,
            SourceDbError::ProfileOwnership(
                ProfileOwnershipError::ProfileChildAlreadyLeased { .. }
            )
        ));
        drop(first);
    }

    #[test]
    fn journal_client_registration_reopens_and_removes_source_authority() {
        let fixture = Fixture::new("catalog-journal-authority");
        let registry_base = tempfile::tempdir().expect("fixture registry root");
        let registry_path =
            fs::canonicalize(registry_base.path()).expect("canonical fixture registry root");
        let registry_path = registry_path.join("volume-registry");
        fs::create_dir_all(&registry_path).expect("fixture volume registry");
        let store = OperationJournalStore::open(&fixture.guard).expect("journal store");
        let mut journal_owner =
            OperationJournalOwner::start_with_capacity_fixture_for_test(store, registry_path)
                .expect("journal owner");
        let deadline = Instant::now() + Duration::from_secs(5);
        while journal_owner.status() == OperationJournalOwnerStatus::Initializing {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for journal owner"
            );
            thread::yield_now();
        }
        assert_eq!(
            journal_owner.status(),
            OperationJournalOwnerStatus::Available
        );
        let service = CatalogService::start_with_journal(&fixture.guard, journal_owner.client())
            .expect("catalog service with journal client");
        let source_id = SourceId::from_string("catalog-journal-authority-source");
        let register = |generation| CatalogCommand::Register {
            source_id: source_id.clone(),
            canonical_root: fixture.root.path().to_path_buf(),
            lifecycle_generation: generation,
        };
        service.submit(register(1)).expect("first registration");
        receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::Registered {
                    source_id: registered,
                    lifecycle_generation: 1,
                } if registered == &source_id
            )
        });
        service.submit(register(2)).expect("same-root reopen");
        receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::Registered {
                    source_id: registered,
                    lifecycle_generation: 2,
                } if registered == &source_id
            )
        });
        service
            .submit(CatalogCommand::Remove {
                source_id: source_id.clone(),
                lifecycle_generation: 2,
            })
            .expect("source removal");
        receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::Removed {
                    source_id: removed,
                    lifecycle_generation: 2,
                } if removed == &source_id
            )
        });
        service.shutdown();
        assert!(journal_owner.shutdown());
    }

    #[test]
    fn unavailable_journal_client_does_not_block_catalog_reopen_or_removal() {
        assert_ended_journal_client_catalog_lifecycle(false);
        assert_ended_journal_client_catalog_lifecycle(true);
    }

    fn assert_ended_journal_client_catalog_lifecycle(with_capacity: bool) {
        let fixture = Fixture::new("catalog-journal-unavailable");
        let registry_base = tempfile::tempdir().expect("fixture registry root");
        let registry_path =
            fs::canonicalize(registry_base.path()).expect("canonical fixture registry root");
        let registry_path = registry_path.join("volume-registry");
        fs::create_dir_all(&registry_path).expect("fixture volume registry");
        let store = OperationJournalStore::open(&fixture.guard).expect("journal store");
        let mut journal_owner = if with_capacity {
            OperationJournalOwner::start_with_capacity_fixture_for_test(store, registry_path)
        } else {
            // The actual store, child lease, recovery and worker remain installed. This fixture
            // installs no volume owner, protected reserve or live capacity/source authority.
            OperationJournalOwner::start_without_capacity_for_test(store)
        }
        .expect("journal owner");
        let journal = journal_owner.client();
        let deadline = Instant::now() + Duration::from_secs(5);
        while journal.status() == OperationJournalOwnerStatus::Initializing {
            assert!(Instant::now() < deadline, "journal fixture initialization");
            thread::yield_now();
        }
        if !with_capacity {
            assert_eq!(journal.status(), OperationJournalOwnerStatus::Available);
        }
        let ended = match journal.status() {
            OperationJournalOwnerStatus::Available => {
                assert!(
                    journal_owner.shutdown(),
                    "available fixture must drain cleanly"
                );
                assert!(matches!(
                    journal.get(OperationId::new()),
                    Err(OperationJournalOwnerQueueError::Closed)
                ));
                OperationJournalOwnerStatus::Closed
            }
            OperationJournalOwnerStatus::Unavailable { reason } => {
                // A real bootstrap failure is already an ended, unavailable client. Shutdown
                // joins its worker but deliberately returns false and preserves the diagnostic.
                assert!(
                    !journal_owner.shutdown(),
                    "failed fixture cannot report a clean drain"
                );
                assert!(matches!(
                    journal.get(OperationId::new()),
                    Err(OperationJournalOwnerQueueError::Unavailable { reason: observed })
                        if observed == reason
                ));
                OperationJournalOwnerStatus::Unavailable { reason }
            }
            status => panic!("unexpected fixture lifecycle before shutdown: {status:?}"),
        };
        assert_eq!(journal.status(), ended);
        let service = CatalogService::start_with_journal(&fixture.guard, journal)
            .expect("catalog service with unavailable journal client");
        let source_id = SourceId::from_string("catalog-journal-unavailable-source");
        let register = |generation| CatalogCommand::Register {
            source_id: source_id.clone(),
            canonical_root: fixture.root.path().to_path_buf(),
            lifecycle_generation: generation,
        };
        service.submit(register(1)).expect("first registration");
        receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::Registered {
                    source_id: registered,
                    lifecycle_generation: 1,
                } if registered == &source_id
            )
        });
        service
            .submit(CatalogCommand::Remove {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
            })
            .expect("remove after rejected capacity registration");
        receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::Removed {
                    source_id: removed,
                    lifecycle_generation: 1,
                } if removed == &source_id
            )
        });
        service.submit(register(2)).expect("reopen registration");
        receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::Registered {
                    source_id: registered,
                    lifecycle_generation: 2,
                } if registered == &source_id
            )
        });
        service
            .submit(CatalogCommand::Remove {
                source_id: source_id.clone(),
                lifecycle_generation: 2,
            })
            .expect("reopen removal");
        receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::Removed {
                    source_id: removed,
                    lifecycle_generation: 2,
                } if removed == &source_id
            )
        });
        service.shutdown();
    }

    #[test]
    fn source_finalization_queue_rejection_retains_ack_for_exact_retry() {
        let fixture = Fixture::new("catalog-source-finalization-retry");
        let source_id = SourceId::from_string("catalog-source-finalization-retry");
        let registry_base = tempfile::tempdir().expect("fixture registry root");
        let registry_path =
            fs::canonicalize(registry_base.path()).expect("canonical fixture registry root");
        let registry_path = registry_path.join("volume-registry");
        fs::create_dir_all(&registry_path).expect("fixture volume registry");
        let store = OperationJournalStore::open(&fixture.guard).expect("journal store");
        let mut journal_owner =
            OperationJournalOwner::start_with_capacity_fixture_for_test(store, registry_path)
                .expect("journal owner");
        let deadline = Instant::now() + Duration::from_secs(5);
        while journal_owner.status() == OperationJournalOwnerStatus::Initializing {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for journal owner"
            );
            thread::yield_now();
        }
        let client = journal_owner.client();
        let source_root = tempfile::tempdir().expect("source root");
        let database = SourceDatabase::open_for_catalog_with_profile_guard(
            source_root.path(),
            &fixture.guard,
            "source-finalization-retry-catalog",
        )
        .expect("source database");
        let mut authority = database
            .prepare_source_authority()
            .expect("source authority");
        let request = authority.journal_request().expect("journal request");
        let mut registration = client
            .register_source_authority(request)
            .expect("source registration request");
        let receipt = registration
            .recv_timeout(SOURCE_AUTHORITY_HANDOFF_TIMEOUT)
            .expect("source registration result")
            .expect("source registration");
        let mut drain = client
            .begin_source_drain(receipt.clone())
            .expect("source drain request");
        drain
            .recv_timeout(SOURCE_AUTHORITY_HANDOFF_TIMEOUT)
            .expect("source drain result")
            .expect("source drain");
        let acknowledgement = authority
            .close_database(database)
            .expect("durable source retirement");

        let mut held_results = Vec::new();
        loop {
            match client.get(OperationId::new()) {
                Ok(request) => held_results.push(request),
                Err(OperationJournalOwnerQueueError::ResultsFull) => break,
                Err(OperationJournalOwnerQueueError::Full) => thread::yield_now(),
                Err(error) => panic!("unexpected result-capacity fixture error: {error}"),
            }
        }
        // Ordinary requests cannot consume the reserved control result permits. Fill those
        // with real idempotent drains too, because finalization uses the control lane.
        let mut held_control_results = Vec::new();
        loop {
            match client.begin_source_drain(receipt.clone()) {
                Ok(request) => held_control_results.push(request),
                Err(OperationJournalOwnerQueueError::ResultsFull) => break,
                Err(OperationJournalOwnerQueueError::Full) => thread::yield_now(),
                Err(error) => panic!("unexpected control-capacity fixture error: {error}"),
            }
        }
        assert_eq!(
            held_results.len() + held_control_results.len(),
            OPERATION_JOURNAL_OWNER_RESULT_CAPACITY,
            "fixture must fill result permits before finalization retry"
        );

        let mut pending = PendingSourceFinalization {
            receipt: receipt.clone(),
            acknowledgement: acknowledgement.clone(),
            result: None,
            reason: String::from("initial finalization attempt"),
        };
        assert!(
            !poll_pending_source_finalization(&mut pending, &client),
            "result-capacity rejection must retain the sealed acknowledgement"
        );
        assert!(pending.result.is_none());
        let mut pending_finalizations = HashMap::new();
        pending_finalizations.insert(source_id.clone(), pending);

        // A current removal reports the unresolved carrier to its caller, while retaining the
        // exact pair for retry instead of silently waiting forever.
        let admission = Arc::new(Mutex::new(AdmissionState::new()));
        admission.lock().expect("admission lock").sources.insert(
            source_id.clone(),
            DesiredSource {
                lifecycle_generation: 1,
                active: true,
                attempt_token: None,
                last_curation_request_id: None,
            },
        );
        let hub = EventHub::new();
        let mut reservation = EventReservation {
            hub: &hub,
            admission: &admission,
            remaining: 1,
            curation_payload_bytes: 0,
            curation_update_count: 0,
            tag_read_payload_bytes: 0,
        };
        let mut sources = HashMap::new();
        remove_source(
            source_id.clone(),
            1,
            &mut reservation,
            &admission,
            &mut sources,
            &mut pending_finalizations,
            None,
            Some(&client),
        );
        let (event, ..) = hub.try_recv().expect("unresolved removal failure event");
        assert!(matches!(
            event,
            CatalogEvent::Failed {
                source_id: Some(event_source),
                lifecycle_generation: Some(1),
                operation: CatalogOperation::Remove,
                error: CatalogError::DatabaseIntegrityUncertain(_),
            } if event_source == source_id
        ));
        let retained = pending_finalizations
            .get(&source_id)
            .expect("unresolved carrier retained after failure event");
        assert_eq!(retained.receipt, receipt);
        assert_eq!(retained.acknowledgement, acknowledgement);

        // A second source retirement must resolve the old carrier first; it cannot replace that
        // sealed proof with a new generation's carrier while the journal result queue is full.
        drop(reservation);
        drop(authority);
        let database = SourceDatabase::open_for_catalog_with_profile_guard(
            source_root.path(),
            &fixture.guard,
            "source-finalization-collision-catalog",
        )
        .expect("source database for carrier collision guard");
        let publication_fence = database
            .source_publication_fence()
            .expect("publication fence for carrier collision guard");
        let replacement_source = RegisteredSource {
            collection_history_token: None,
            replay: None,
            root: source_root.path().to_path_buf(),
            lifecycle_generation: 2,
            database: CatalogSourceDatabase::new(database, source_id.clone(), 2)
                .expect("retained source writer"),
            publication_fence,
            known_root_identity: None,
            snapshot: None,
            attempt_token: None,
            curation_lineage: None,
            watcher: None,
            watcher_schedule: WatcherSchedule::new(false),
            source_authority: None,
            source_authority_receipt: None,
            source_authority_pending: None,
        };
        let outcome = retire_source(
            source_id.clone(),
            replacement_source,
            &client,
            &mut pending_finalizations,
        );
        let RetireSourceOutcome::Retained { source, .. } = outcome else {
            panic!("unresolved old carrier must retain the replacement source");
        };
        drop(source);
        let retained = pending_finalizations
            .get(&source_id)
            .expect("old carrier survives replacement retirement attempt");
        assert_eq!(retained.receipt, receipt);
        assert_eq!(retained.acknowledgement, acknowledgement);
        drop(held_results);
        drop(held_control_results);

        let mut pending = pending_finalizations
            .remove(&source_id)
            .expect("retained finalization carrier");
        let retry_deadline = Instant::now() + Duration::from_secs(5);
        while !poll_pending_source_finalization(&mut pending, &client) {
            assert!(
                Instant::now() < retry_deadline,
                "exact finalization retry did not complete"
            );
            thread::yield_now();
        }

        // The owner treats an exact receipt/ack pair as an idempotent duplicate. Polling an
        // already submitted request exercises the late-result path without minting a new proof.
        let late_result = client
            .finalize_source_retirement(receipt.clone(), acknowledgement.clone())
            .expect("duplicate finalization request");
        let mut late = PendingSourceFinalization {
            receipt: receipt.clone(),
            acknowledgement: acknowledgement.clone(),
            result: Some(late_result),
            reason: String::from("duplicate finalization result"),
        };
        assert!(poll_pending_source_finalization(&mut late, &client));
        let reopened = SourceDatabase::open_for_catalog_with_profile_guard(
            source_root.path(),
            &fixture.guard,
            "source-finalization-retry-catalog",
        )
        .expect("finalization carrier must retain no profile-child lease capsule");
        drop(reopened);
        assert!(journal_owner.shutdown());
    }

    #[test]
    fn audit_uses_profile_catalog_without_source_local_database() {
        let fixture = Fixture::new("catalog-audit");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let source_id = SourceId::from_string("source-a");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        assert_eq!(snapshot.manifest, Vec::<SourceManifestEntry>::new());
        assert!(snapshot.directories.is_empty());
        assert!(!fixture.root.path().join(".yield.db").exists());
        service
            .submit(CatalogCommand::ReadSnapshot {
                source_id,
                expected_revision: Some(snapshot.committed_revision),
            })
            .expect("read snapshot after audit");
        assert!(matches!(
            receive_until(&service, |event| {
                matches!(event, CatalogEvent::SnapshotReady { .. })
            }),
            CatalogEvent::SnapshotReady { .. }
        ));
        service.shutdown();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn native_watcher_hint_commits_bounded_replay_delta() {
        // Actual native producer/catalog SQL integration, not qualification of the separate
        // journal Source-authority registration, physical capacity family or Finder UI.
        let fixture = Fixture::new("catalog-native-replay-controller");
        let root = fs::canonicalize(fixture.root.path()).expect("canonical source");
        fs::write(root.join("changed.wav"), b"original audio").unwrap();
        let source_id = SourceId::from_string("native-replay-controller");
        let service = CatalogService::start_inner(&fixture.guard, None, None, WatcherMode::Native)
            .expect("actual native catalog");
        let snapshot = register_and_audit(&service, &root, &source_id);
        fs::write(root.join("changed.wav"), b"changed audio bytes").unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut conservative_audits = 0;
        loop {
            assert!(
                Instant::now() < deadline,
                "native known-file hint produced no bounded replay delta; recovery audits={conservative_audits}"
            );
            match service.recv_event_timeout(Duration::from_millis(100)) {
                Ok(CatalogEvent::ReplayCommitted {
                    source_id: actual_source,
                    lifecycle_generation,
                    root_identity,
                    expected_revision,
                    receipt,
                    delta,
                }) => {
                    assert_eq!(actual_source, source_id);
                    assert_eq!(lifecycle_generation, snapshot.lifecycle_generation);
                    assert_eq!(root_identity, snapshot.root_identity);
                    assert!(expected_revision >= snapshot.committed_revision);
                    assert_eq!(receipt.source_revision(), delta.revision);
                    assert_eq!(receipt.prior().source_id(), &source_id);
                    assert!(delta.authoritative_snapshot.is_none());
                    assert!(delta.touched_path_changes.len() <= MAX_CATALOG_REPLAY_DELTA_ENTRIES);
                    assert!(delta.touched_path_changes.iter().any(|(path, entry)| {
                        path == Path::new("changed.wav")
                            && entry.as_ref().is_some_and(|e| e.file_size == 19)
                    }));
                    break;
                }
                Ok(CatalogEvent::AuditCommitted { .. }) => conservative_audits += 1,
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    panic!("native catalog closed before delivery")
                }
            }
        }
        service.shutdown();
    }

    #[cfg(target_os = "macos")]
    mod native_metadata_mtime {
        use std::ffi::{CString, OsStr};
        use std::fs::{self, File};
        use std::io;
        use std::os::fd::{AsRawFd, FromRawFd};
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;
        use std::path::{Component, Path};
        use std::time::{Duration, SystemTime};

        const DIR_FLAGS: i32 =
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        const FILE_FLAGS: i32 = libc::O_RDWR | libc::O_NOFOLLOW | libc::O_CLOEXEC;

        struct DirectoryLink {
            parent: File,
            name: CString,
            child: File,
            identity: (u64, u64),
        }

        fn c_name(name: &OsStr) -> io::Result<CString> {
            CString::new(name.as_bytes()).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "path component contains NUL")
            })
        }

        fn open_at(parent: &File, name: &CString, flags: i32) -> io::Result<File> {
            // SAFETY: `name` is NUL-terminated and both descriptors remain owned for the call.
            let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `openat` returned a new descriptor transferred to this File.
            Ok(unsafe { File::from_raw_fd(fd) })
        }

        fn named_metadata(parent: &File, name: &CString) -> io::Result<libc::stat> {
            let mut value = std::mem::MaybeUninit::<libc::stat>::uninit();
            // SAFETY: `value` is writable storage and `name` is NUL-terminated; NOFOLLOW prevents
            // following a replacement symlink at the named entry.
            let result = unsafe {
                libc::fstatat(
                    parent.as_raw_fd(),
                    name.as_ptr(),
                    value.as_mut_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            if result < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: successful fstatat initialized the complete stat value.
            Ok(unsafe { value.assume_init() })
        }

        fn identity(metadata: &fs::Metadata) -> (u64, u64) {
            (metadata.dev(), metadata.ino())
        }

        fn stat_identity(value: &libc::stat) -> (u64, u64) {
            (value.st_dev as u64, value.st_ino as u64)
        }

        fn require_stat_kind(value: &libc::stat, directory: bool, label: &str) -> io::Result<()> {
            let expected_kind = if directory {
                libc::S_IFDIR
            } else {
                libc::S_IFREG
            };
            if value.st_mode & libc::S_IFMT != expected_kind {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("native fixture entry has the wrong type: {label}"),
                ));
            }
            Ok(())
        }

        fn require_user_owned(metadata: &fs::Metadata, label: &str) -> io::Result<()> {
            if metadata.uid() != unsafe { libc::geteuid() } {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("native fixture entry is not owned by this user: {label}"),
                ));
            }
            Ok(())
        }

        fn open_directory_chain(path: &Path) -> io::Result<Vec<DirectoryLink>> {
            if !path.is_absolute() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "fixture path must be absolute",
                ));
            }
            let mut current = File::open("/")?;
            let mut links = Vec::new();
            for component in path.components() {
                let Component::Normal(name) = component else {
                    if matches!(component, Component::RootDir) {
                        continue;
                    }
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "fixture path is not normalized",
                    ));
                };
                let name = c_name(name)?;
                let child = open_at(&current, &name, DIR_FLAGS)?;
                let child_metadata = child.metadata()?;
                if !child_metadata.is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "fixture ancestor is not a directory",
                    ));
                }
                let entry = named_metadata(&current, &name)?;
                require_stat_kind(&entry, true, "fixture ancestor")?;
                let child_identity = identity(&child_metadata);
                if child_identity != stat_identity(&entry) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "fixture ancestor changed while opening",
                    ));
                }
                links.push(DirectoryLink {
                    parent: current.try_clone()?,
                    name,
                    child: child.try_clone()?,
                    identity: child_identity,
                });
                current = child;
            }
            if links.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "fixture root cannot be filesystem root",
                ));
            }
            require_user_owned(
                &links
                    .last()
                    .expect("nonempty directory chain")
                    .child
                    .metadata()?,
                "source root",
            )?;
            Ok(links)
        }

        fn verify_directory_link(link: &DirectoryLink, label: &str) -> io::Result<()> {
            let child = link.child.metadata()?;
            let entry = named_metadata(&link.parent, &link.name)?;
            require_stat_kind(&entry, true, label)?;
            if !child.is_dir()
                || identity(&child) != link.identity
                || stat_identity(&entry) != link.identity
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("fixture directory was replaced: {label}"),
                ));
            }
            Ok(())
        }

        fn verify_directory_entry(
            parent: &File,
            name: &CString,
            child: &File,
            label: &str,
        ) -> io::Result<()> {
            let child_metadata = child.metadata()?;
            let entry = named_metadata(parent, name)?;
            require_stat_kind(&entry, true, label)?;
            if !child_metadata.is_dir() || identity(&child_metadata) != stat_identity(&entry) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("fixture directory was replaced: {label}"),
                ));
            }
            Ok(())
        }

        fn verify_file_entry(
            parent: &File,
            name: &CString,
            file: &File,
            expected: (u64, u64),
        ) -> io::Result<()> {
            let opened = file.metadata()?;
            let entry = named_metadata(parent, name)?;
            require_stat_kind(&entry, false, "Library/.DS_Store")?;
            if !opened.is_file()
                || identity(&opened) != expected
                || stat_identity(&entry) != expected
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "native metadata file was replaced; refusing to modify a replacement",
                ));
            }
            Ok(())
        }

        pub(super) struct FileMtimeRestoreGuard {
            directory_chain: Vec<DirectoryLink>,
            library: File,
            library_name: CString,
            file: File,
            file_name: CString,
            file_identity: (u64, u64),
            original_modified: SystemTime,
            restored: bool,
        }

        impl FileMtimeRestoreGuard {
            pub(super) fn new(path: &Path) -> io::Result<Self> {
                if path.file_name() != Some(OsStr::new(".DS_Store"))
                    || path.parent().and_then(Path::file_name) != Some(OsStr::new("Library"))
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "unexpected metadata fixture path",
                    ));
                }
                let root_path = path.parent().and_then(Path::parent).ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "metadata fixture root is missing",
                    )
                })?;
                let directory_chain = open_directory_chain(root_path)?;
                let root = &directory_chain
                    .last()
                    .expect("nonempty directory chain")
                    .child;
                let library_name = CString::new("Library").expect("static component has no NUL");
                let library = open_at(root, &library_name, DIR_FLAGS)?;
                let library_metadata = library.metadata()?;
                if !library_metadata.is_dir()
                    || library_metadata.uid() != unsafe { libc::geteuid() }
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Library fixture directory is not owned",
                    ));
                }
                verify_directory_entry(root, &library_name, &library, "Library")?;
                let file_name = CString::new(".DS_Store").expect("static component has no NUL");
                let file = open_at(&library, &file_name, FILE_FLAGS)?;
                let metadata = file.metadata()?;
                if !metadata.is_file() || metadata.uid() != unsafe { libc::geteuid() } {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "metadata fixture is not a user-owned regular file",
                    ));
                }
                let file_identity = identity(&metadata);
                verify_file_entry(&library, &file_name, &file, file_identity)?;
                Ok(Self {
                    directory_chain,
                    library,
                    library_name,
                    file,
                    file_name,
                    file_identity,
                    original_modified: metadata.modified()?,
                    restored: false,
                })
            }

            fn verify_bindings(&self) -> io::Result<()> {
                for link in &self.directory_chain {
                    verify_directory_link(link, "source fixture ancestor")?;
                }
                let root = &self
                    .directory_chain
                    .last()
                    .expect("nonempty directory chain")
                    .child;
                require_user_owned(&root.metadata()?, "source root")?;
                require_user_owned(&self.library.metadata()?, "Library")?;
                verify_directory_entry(root, &self.library_name, &self.library, "Library")?;
                verify_file_entry(
                    &self.library,
                    &self.file_name,
                    &self.file,
                    self.file_identity,
                )
            }

            pub(super) fn advance_mtime(&self) -> io::Result<()> {
                self.verify_bindings()?;
                let modified = self
                    .file
                    .metadata()?
                    .modified()?
                    .checked_add(Duration::from_secs(2))
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "metadata time overflow")
                    })?;
                self.file
                    .set_times(fs::FileTimes::new().set_modified(modified))?;
                Ok(())
            }

            pub(super) fn restore(&mut self) -> io::Result<()> {
                self.verify_bindings()?;
                self.file
                    .set_times(fs::FileTimes::new().set_modified(self.original_modified))?;
                self.restored = true;
                Ok(())
            }
        }

        impl Drop for FileMtimeRestoreGuard {
            fn drop(&mut self) {
                if !self.restored {
                    // Drop never follows a pathname or panics. A changed binding leaves the
                    // replacement untouched and the fixture retained for explicit investigation.
                    let _ = self.restore();
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    use native_metadata_mtime::FileMtimeRestoreGuard;

    #[cfg(all(test, target_os = "macos"))]
    mod native_metadata_mtime_tests {
        use super::native_metadata_mtime::FileMtimeRestoreGuard;
        use std::fs::{self, FileTimes, OpenOptions};
        use std::os::unix::fs::PermissionsExt;
        use std::path::PathBuf;
        use std::time::{Duration, SystemTime, UNIX_EPOCH};

        fn fixture_tree() -> (tempfile::TempDir, PathBuf) {
            let temp = tempfile::tempdir().expect("temporary metadata fixture");
            let root = temp.path().join("source");
            let library = root.join("Library");
            fs::create_dir_all(&library).expect("create fixture Library");
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700))
                .expect("mode source root");
            fs::set_permissions(&library, fs::Permissions::from_mode(0o700)).expect("mode Library");
            let metadata = library.join(".DS_Store");
            fs::write(&metadata, b"metadata").expect("write metadata fixture");
            fs::set_permissions(&metadata, fs::Permissions::from_mode(0o600))
                .expect("mode metadata");
            (temp, metadata)
        }

        fn set_mtime(path: &std::path::Path, seconds: u64) -> SystemTime {
            let time = UNIX_EPOCH + Duration::from_secs(seconds);
            OpenOptions::new()
                .write(true)
                .open(path)
                .expect("open test fixture")
                .set_times(FileTimes::new().set_modified(time))
                .expect("set test fixture mtime");
            fs::metadata(path)
                .expect("read test fixture mtime")
                .modified()
                .expect("mtime")
        }

        #[test]
        fn mtime_guard_refuses_replaced_file_without_touching_replacement() {
            let (_temp, path) = fixture_tree();
            let mut guard = FileMtimeRestoreGuard::new(&path).expect("pin fixture file");
            let retired = path.with_extension("retired");
            fs::rename(&path, &retired).expect("retain original inode under another name");
            fs::write(&path, b"replacement").expect("create replacement file");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
                .expect("mode replacement");
            let replacement_time = set_mtime(&path, 1_700_000_123);

            assert!(guard.advance_mtime().is_err());
            assert!(guard.restore().is_err());
            drop(guard);
            assert_eq!(
                fs::metadata(&path).unwrap().modified().unwrap(),
                replacement_time
            );
            assert_eq!(fs::read(&retired).unwrap(), b"metadata");
        }

        #[test]
        fn mtime_guard_refuses_symlink_without_touching_external_target() {
            use std::os::unix::fs::symlink;

            let (temp, path) = fixture_tree();
            let mut guard = FileMtimeRestoreGuard::new(&path).expect("pin fixture file");
            let external = temp.path().join("outside");
            fs::write(&external, b"external").expect("write external target");
            fs::set_permissions(&external, fs::Permissions::from_mode(0o600))
                .expect("mode external target");
            let external_time = set_mtime(&external, 1_700_000_321);
            fs::remove_file(&path).expect("remove fixture name");
            symlink(&external, &path).expect("replace fixture entry with symlink");

            assert!(guard.advance_mtime().is_err());
            assert!(guard.restore().is_err());
            drop(guard);
            assert_eq!(
                fs::metadata(&external).unwrap().modified().unwrap(),
                external_time
            );
        }
    }

    #[cfg(target_os = "macos")]
    fn update_existing_file_mtime(guard: &FileMtimeRestoreGuard) {
        guard
            .advance_mtime()
            .expect("update existing metadata through its verified pinned file handle");
    }

    #[cfg(target_os = "macos")]
    fn native_fixture_file_identity(path: &Path) -> (u64, u64) {
        use std::os::unix::fs::MetadataExt;

        let metadata = fs::metadata(path).expect("native fixture file metadata");
        (metadata.dev(), metadata.ino())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn native_inode_metadata_only_capture_advances_durable_cursor_without_reconciliation() {
        let fixture = Fixture::new("catalog-native-metadata-cursor");
        let root = fs::canonicalize(
            std::env::var_os("YIELD_NATIVE_METADATA_FIXTURE_ROOT")
                .expect("managed native metadata fixture must be prepared before Cargo"),
        )
        .expect("canonical persistent native source fixture");
        let metadata_path = root.join("Library/.DS_Store");
        let stable_path = root.join("stable.wav");
        let mut mtime_restore = FileMtimeRestoreGuard::new(&metadata_path)
            .expect("pin native metadata fixture identity");
        let original_metadata_mtime = fs::metadata(&metadata_path)
            .expect("metadata fixture file facts")
            .modified()
            .expect("metadata fixture original mtime");
        let metadata_identity_before = native_fixture_file_identity(&metadata_path);
        let stable_identity_before = native_fixture_file_identity(&stable_path);
        let metadata_bytes_before = fs::read(&metadata_path).expect("metadata fixture bytes");
        let stable_bytes_before = fs::read(&stable_path).expect("stable WAV fixture bytes");
        let metadata_hash_before = blake3::hash(&metadata_bytes_before);
        let stable_hash_before = blake3::hash(&stable_bytes_before);
        hound::WavReader::open(&stable_path).expect("checked-in stable audio is a valid WAV");

        let source_id = SourceId::from_string("native-metadata-cursor");
        let lifecycle_generation = 1;
        let root_identity = source_root_identity(&root).expect("source root identity");
        let spec = SourceWatchSpec::new(
            source_id.clone(),
            lifecycle_generation,
            root.clone(),
            Some(root_identity.clone()),
        );
        // The content-keyed persistent source is prepared before Cargo starts, so its root and
        // files remain stable across detached checkouts and clean catalog profiles.
        let settled_capture = BootstrapCapture::start(spec.clone(), Duration::from_secs(5))
            .expect("start bounded no-mutation history capture on populated source");
        let settled_candidate = settled_capture
            .finish(Duration::from_secs(2))
            .expect("finish settled populated-source history capture");
        assert!(settled_candidate.history_complete());
        assert!(
            settled_candidate.uncertainty().is_empty(),
            "settled history must be complete and certain: {settled_candidate:?}"
        );
        assert!(
            settled_candidate.events().is_empty(),
            "settled history must not contain live path changes: {settled_candidate:?}"
        );
        assert_eq!(settled_candidate.source_id(), &source_id);
        assert_eq!(settled_candidate.root_identity(), &root_identity);
        assert_eq!(
            settled_candidate.lifecycle_generation(),
            lifecycle_generation
        );
        let settled_stream = settled_candidate.stream_identity().clone();
        let settled_cursor = settled_candidate.started_after();
        drop(settled_candidate);

        // Keep a second real bootstrap stream alive across the inode-metadata mutation. This
        // establishes the exact live callback before the separate historical replay check.
        let live_capture = BootstrapCapture::start(spec.clone(), Duration::from_secs(5))
            .expect("start bounded live capture before metadata mutation");
        let before_preflight_mtime = fs::metadata(&metadata_path)
            .expect("metadata before preflight")
            .modified()
            .expect("metadata mtime before preflight");
        update_existing_file_mtime(&mtime_restore);
        let after_preflight_mtime = fs::metadata(&metadata_path)
            .expect("metadata after preflight")
            .modified()
            .expect("metadata mtime after preflight");
        assert!(after_preflight_mtime > before_preflight_mtime);
        let live_candidate = live_capture
            .finish(Duration::from_secs(2))
            .expect("finish bounded live capture after metadata mutation");
        assert!(live_candidate.history_complete());
        assert!(
            live_candidate.uncertainty().is_empty(),
            "live metadata delivery must be certain: {live_candidate:?}"
        );
        assert!(
            live_candidate.events().is_empty(),
            "live metadata delivery must not include ordinary source-path changes: {live_candidate:?}"
        );
        assert_eq!(live_candidate.source_id(), &source_id);
        assert_eq!(live_candidate.root_identity(), &root_identity);
        assert_eq!(live_candidate.lifecycle_generation(), lifecycle_generation);
        assert_eq!(live_candidate.stream_identity(), &settled_stream);
        let live_batch = live_candidate
            .into_observation_batch(
                lifecycle_generation,
                WatcherGeneration::new(lifecycle_generation),
            )
            .expect("live metadata callback yields an observation batch");
        // Bootstrap conversion returns the passive batch directly. Certain, empty ordinary
        // events above plus this nonempty exact sidecar batch qualify its private metadata lane.
        assert!(live_batch.continuous());
        let live_provenance = live_batch.batch().provenance();
        assert_eq!(live_provenance.source_id(), &source_id);
        assert_eq!(live_provenance.root_identity(), Some(&root_identity));
        assert_eq!(
            live_provenance.backend_stream_identity(),
            Some(&settled_stream)
        );
        assert_eq!(
            live_provenance.watcher_generation(),
            WatcherGeneration::new(lifecycle_generation)
        );
        assert!(
            live_provenance
                .capture_boundary()
                .last_sequence()
                .is_some_and(|last| last > settled_cursor),
            "live metadata callback must advance beyond the settled cursor"
        );
        let live_observations = live_batch.batch().observations();
        assert_eq!(live_observations.len(), 1);
        assert_eq!(
            live_observations[0].kind(),
            yield_library::sample_sources::reconciliation::RawEventKind::Modify
        );
        assert_eq!(live_observations[0].paths().len(), 1);
        assert_eq!(
            live_observations[0].paths()[0].path(),
            Path::new("Library/.DS_Store")
        );
        drop(live_batch);

        let mut metadata_request = yield_source_watcher::replay::NativeReplayCaptureRequest::start(
            spec.clone(),
            settled_cursor,
            Duration::from_secs(2),
        )
        .expect("start bounded history after settled populated-source history");
        let capture_deadline = Instant::now() + Duration::from_secs(2);
        let captured = loop {
            match metadata_request.try_result() {
                Ok(Some(captured)) => break captured,
                Ok(None) => {
                    assert!(
                        Instant::now() < capture_deadline,
                        "native inode-metadata history did not complete"
                    );
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("native inode-metadata capture failed: {error:?}"),
            }
        };
        let metadata_batch = captured
            .into_observation_batch(
                lifecycle_generation,
                WatcherGeneration::new(lifecycle_generation),
            )
            .expect("native metadata event yields an observation batch");
        assert!(
            metadata_batch.is_metadata_only(),
            "metadata preflight failed: metadata_only={}, continuous={}, bounded observations={:?}",
            metadata_batch.is_metadata_only(),
            metadata_batch.observation().continuous(),
            metadata_batch.observation().batch().observations()
        );
        assert!(metadata_batch.observation().continuous());
        let provenance = metadata_batch.observation().batch().provenance();
        assert_eq!(provenance.source_id(), &source_id);
        assert_eq!(provenance.root_identity(), Some(&root_identity));
        assert_eq!(provenance.backend_stream_identity(), Some(&settled_stream));
        assert_eq!(
            provenance.watcher_generation(),
            WatcherGeneration::new(lifecycle_generation)
        );
        let boundary = provenance.capture_boundary();
        assert_eq!(boundary.first_sequence(), Some(settled_cursor + 1));
        assert!(
            boundary
                .last_sequence()
                .is_some_and(|last| last > settled_cursor)
        );
        let observations = metadata_batch.observation().batch().observations();
        assert_eq!(observations.len(), 1);
        assert_eq!(
            observations[0].kind(),
            yield_library::sample_sources::reconciliation::RawEventKind::Modify
        );
        assert_eq!(observations[0].paths().len(), 1);
        assert_eq!(
            observations[0].paths()[0].path(),
            Path::new("Library/.DS_Store")
        );
        drop(metadata_batch);
        drop(metadata_request);

        let service = CatalogService::start_inner(&fixture.guard, None, None, WatcherMode::Native)
            .expect("actual native catalog");
        let snapshot = register_and_audit(&service, &root, &source_id);
        assert_eq!(snapshot.root_identity, root_identity);
        assert_eq!(snapshot.lifecycle_generation, lifecycle_generation);
        let database = SourceDatabase::open_for_ui_read_with_database_root(
            &root,
            fixture
                .guard
                .profile_root()
                .join(catalog_profile_child(&source_id)),
        )
        .expect("read the same source-owned replay database");
        let bootstrap_receipt = database
            .read_durable_replay_receipt(
                &source_id,
                &snapshot.root_identity,
                WatcherGeneration::new(snapshot.lifecycle_generation),
                WatcherGeneration::new(snapshot.lifecycle_generation),
            )
            .expect("read initial durable receipt")
            .expect("completed source audit bootstraps native replay");

        // The file exists before catalog startup. Its ordinary initial audit and replay bootstrap
        // establish the baseline, so the measured interval contains only a later write.
        let initial = bootstrap_receipt;
        assert_eq!(initial.prior().backend_stream_identity(), &settled_stream);
        let baseline_revision = database
            .get_revision()
            .expect("bootstrapped source revision");
        let baseline_index = database
            .source_index_snapshot()
            .expect("read bootstrapped metadata index entry");
        let baseline_manifest = database
            .manifest_snapshot_with_revision()
            .expect("read bootstrapped audio manifest");
        assert!(
            baseline_manifest
                .1
                .iter()
                .any(|entry| entry.relative_path == Path::new("stable.wav"))
        );
        assert_eq!(baseline_manifest.0, baseline_revision);
        let metadata_entry = baseline_index
            .entries
            .iter()
            .find(|entry| entry.relative_path == Path::new("Library/.DS_Store"))
            .expect("pre-existing metadata file is in the source index");
        assert_eq!(
            metadata_entry.file_size,
            Some(metadata_bytes_before.len() as u64)
        );

        // Change only the inode modification time on the existing file. Content rewrites may
        // legitimately carry ItemCreated on macOS and remain on ordinary conservative replay.
        let before_measured_mtime = fs::metadata(&metadata_path)
            .expect("metadata before measured change")
            .modified()
            .expect("metadata mtime before measured change");
        update_existing_file_mtime(&mtime_restore);
        assert!(
            fs::metadata(&metadata_path)
                .expect("metadata after measured change")
                .modified()
                .expect("metadata mtime after measured change")
                > before_measured_mtime
        );
        let deadline = Instant::now() + Duration::from_secs(20);
        let committed = loop {
            assert!(
                Instant::now() < deadline,
                "metadata-only native capture did not advance its durable receipt"
            );
            match service.recv_event_timeout(Duration::from_millis(50)) {
                Ok(
                    ref event @ CatalogEvent::AuditCommitted {
                        snapshot: ref event_snapshot,
                    },
                ) if event_snapshot.source_id == source_id => {
                    panic!("metadata-only event triggered reconciliation: {event:?}")
                }
                Ok(
                    ref event @ CatalogEvent::ReplayCommitted {
                        source_id: ref actual,
                        ..
                    },
                ) if actual == &source_id => {
                    panic!("metadata-only event triggered reconciliation: {event:?}")
                }
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    panic!("native catalog closed before metadata cursor commit")
                }
            }
            let receipt = database
                .read_durable_replay_receipt(
                    &source_id,
                    &snapshot.root_identity,
                    WatcherGeneration::new(snapshot.lifecycle_generation),
                    WatcherGeneration::new(snapshot.lifecycle_generation),
                )
                .expect("read durable receipt while waiting");
            if let Some(receipt) = receipt.filter(|receipt| {
                receipt.prior().acknowledged_sequence() > initial.prior().acknowledged_sequence()
            }) {
                break receipt;
            }
        };
        assert_eq!(committed.source_revision(), baseline_revision);
        assert_eq!(
            database.get_revision().expect("source revision"),
            baseline_revision
        );
        let final_index = database
            .source_index_snapshot()
            .expect("read source index after metadata cursor commit");
        assert_eq!(final_index, baseline_index);
        assert_eq!(
            database
                .manifest_snapshot_with_revision()
                .expect("read audio manifest after metadata cursor commit"),
            baseline_manifest
        );
        assert_eq!(committed.prior().source_id(), &source_id);
        assert_eq!(committed.prior().root_identity(), &snapshot.root_identity);
        assert_eq!(
            committed.prior().backend_stream_identity(),
            initial.prior().backend_stream_identity()
        );
        assert_eq!(
            committed.prior().watcher_generation(),
            WatcherGeneration::new(snapshot.lifecycle_generation)
        );
        assert!(committed.matches_interval(
            initial.prior().acknowledged_sequence() + 1,
            committed.prior().acknowledged_sequence()
        ));
        assert!(matches!(
            database
                .read_durable_replay_uncertainty()
                .expect("read uncertainty"),
            yield_library::sample_sources::db::DurableReplayUncertaintyState::Absent
        ));
        let root_identity_hex = snapshot
            .root_identity
            .as_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let stream_identity_hex = committed
            .prior()
            .backend_stream_identity()
            .as_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        eprintln!(
            "YIELD_NATIVE_INODE_METADATA_CURSOR_ACCEPTANCE {{\"source_id\":\"{}\",\"root_identity_hex\":\"{}\",\"stream_identity_hex\":\"{}\",\"lifecycle_generation\":{},\"prior_cursor\":{},\"terminal_cursor\":{},\"manifest_revision_before\":{},\"manifest_revision_after\":{},\"audit_emitted\":false,\"projection_delta_emitted\":false}}",
            source_id.as_str(),
            root_identity_hex,
            stream_identity_hex,
            snapshot.lifecycle_generation,
            initial.prior().acknowledged_sequence(),
            committed.prior().acknowledged_sequence(),
            baseline_revision,
            database.get_revision().expect("source revision")
        );
        service.shutdown();
        mtime_restore
            .restore()
            .expect("restore checked-in metadata fixture modification time");
        assert_eq!(
            fs::metadata(&metadata_path)
                .expect("metadata after mtime restoration")
                .modified()
                .expect("restored metadata mtime"),
            original_metadata_mtime
        );
        assert_eq!(
            source_root_identity(&root).expect("source root identity after restore"),
            root_identity
        );
        assert_eq!(
            native_fixture_file_identity(&metadata_path),
            metadata_identity_before
        );
        assert_eq!(
            native_fixture_file_identity(&stable_path),
            stable_identity_before
        );
        assert_eq!(
            blake3::hash(&fs::read(&metadata_path).expect("metadata bytes after run")),
            metadata_hash_before
        );
        assert_eq!(
            blake3::hash(&fs::read(&stable_path).expect("stable WAV bytes after run")),
            stable_hash_before
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn native_initial_audit_bootstraps_durable_replay_prior() {
        let fixture = Fixture::new("catalog-native-replay-bootstrap");
        let root = fs::canonicalize(fixture.root.path()).expect("canonical source root");
        let source_id = SourceId::from_string("native-replay-bootstrap");
        let service = CatalogService::start_inner(&fixture.guard, None, None, WatcherMode::Native)
            .expect("native catalog service");
        let snapshot = register_and_audit(&service, &root, &source_id);
        service.shutdown();

        let database = SourceDatabase::open_for_catalog_with_profile_guard(
            &root,
            &fixture.guard,
            catalog_profile_child(&source_id),
        )
        .expect("reopen source catalog");
        let prior = database
            .read_durable_replay_prior(
                &source_id,
                &snapshot.root_identity,
                WatcherGeneration::new(snapshot.lifecycle_generation),
                WatcherGeneration::new(snapshot.lifecycle_generation),
            )
            .expect("read durable replay checkpoint")
            .expect("complete native audit must bootstrap a prior");
        fs::write(root.join("kick.wav"), b"sample").expect("later source mutation");
        let spec = SourceWatchSpec::new(
            source_id,
            snapshot.lifecycle_generation,
            root,
            Some(snapshot.root_identity),
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let candidate = yield_source_watcher::replay::macos::capture_history(
                spec.clone(),
                prior.acknowledged_sequence(),
                Duration::from_secs(5),
            )
            .expect("capture from the durable device cursor");
            assert_eq!(candidate.stream_identity(), prior.backend_stream_identity());
            assert!(candidate.history_complete());
            assert!(candidate.uncertainty().is_empty(), "{candidate:?}");
            if candidate
                .events()
                .iter()
                .any(|event| event.relative_path() == Path::new("kick.wav"))
            {
                break;
            }
            assert!(Instant::now() < deadline, "{candidate:?}");
            thread::sleep(Duration::from_millis(100));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn canceled_native_initial_audit_leaves_no_replay_prior() {
        let fixture = Fixture::new("catalog-native-replay-canceled");
        let root = fs::canonicalize(fixture.root.path()).expect("canonical source root");
        let source_id = SourceId::from_string("native-replay-canceled");
        let gate = Arc::new(CatalogTestGate::new());
        let service = CatalogService::start_inner(
            &fixture.guard,
            Some(Arc::clone(&gate)),
            None,
            WatcherMode::Native,
        )
        .expect("native catalog service");
        service
            .submit(CatalogCommand::Register {
                source_id: source_id.clone(),
                canonical_root: root.clone(),
                lifecycle_generation: 1,
            })
            .expect("register");
        // Native FSEvents setup can exceed the generic five-second event wait (observed
        // at 6.9 seconds). This is fixture setup, before cancellation is requested; keep
        // the cancellation acknowledgment below on its existing five-second deadline.
        let registered = service
            .recv_event_timeout(Duration::from_secs(20))
            .expect("native source registration must finish before testing cancellation");
        assert!(
            matches!(
                &registered,
                CatalogEvent::Registered { source_id: registered_source, lifecycle_generation: 1 }
                    if registered_source == &source_id
            ),
            "unexpected native registration event: {registered:?}"
        );
        let pause = gate.arm_next_audit();
        service
            .submit(CatalogCommand::RequestAudit {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
            })
            .expect("audit");
        gate.wait_until_audit_entered();
        service.cancel_audit(&source_id, 1).expect("cancel audit");
        drop(pause);
        let _ = receive_until(&service, |event| {
            matches!(event, CatalogEvent::AuditCanceled { .. })
        });
        service.shutdown();

        let database = SourceDatabase::open_for_catalog_with_profile_guard(
            &root,
            &fixture.guard,
            catalog_profile_child(&source_id),
        )
        .expect("reopen source catalog");
        assert!(
            database
                .get_metadata(yield_library::sample_sources::db::META_SOURCE_WATCHER_CHECKPOINT)
                .expect("checkpoint read")
                .is_none()
        );
    }

    #[test]
    fn audit_snapshot_reopens_with_revision_and_empty_directory_truth() {
        let fixture = Fixture::new("catalog-reopen");
        let source_id = SourceId::from_string("source-a");
        let first = {
            let service = CatalogService::start(&fixture.guard).expect("catalog service");
            let first = register_and_audit(&service, fixture.root.path(), &source_id);
            service.shutdown();
            first
        };
        let service = CatalogService::start(&fixture.guard).expect("catalog service reopen");
        service
            .submit(CatalogCommand::Register {
                source_id: source_id.clone(),
                canonical_root: fixture.root.path().to_path_buf(),
                lifecycle_generation: 2,
            })
            .expect("register reopen");
        let reopened = receive_until(&service, |event| {
            matches!(event, CatalogEvent::SnapshotReady { .. })
        });
        let CatalogEvent::SnapshotReady { snapshot } = reopened else {
            unreachable!();
        };
        assert_eq!(snapshot.committed_revision, first.committed_revision);
        assert_eq!(snapshot.directories, first.directories);
        assert!(snapshot.directories.is_empty());
        service.shutdown();
    }

    #[test]
    fn audit_publishes_complete_directory_truth_at_exact_manifest_revision() {
        let fixture = Fixture::new("catalog-directory-truth");
        let nested = fixture.root.path().join("drums").join("kicks");
        fs::create_dir_all(&nested).expect("nested source directories");
        let source_id = SourceId::from_string("source-a");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);

        assert_eq!(snapshot.committed_revision, 1);
        assert_eq!(snapshot.directories.len(), 2);
        assert_eq!(
            snapshot
                .directories
                .iter()
                .map(|entry| entry.relative_path.clone())
                .collect::<Vec<_>>(),
            vec![PathBuf::from("drums"), PathBuf::from("drums/kicks")]
        );
        service.shutdown();
    }

    #[test]
    fn replacing_registered_generation_releases_child_lease() {
        let fixture = Fixture::new("catalog-generation-replacement");
        let source_id = SourceId::from_string("source-a");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let _ = register_and_audit(&service, fixture.root.path(), &source_id);
        service
            .submit(CatalogCommand::Register {
                source_id: source_id.clone(),
                canonical_root: fixture.root.path().to_path_buf(),
                lifecycle_generation: 2,
            })
            .expect("replacement register");
        let registered = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::Registered {
                    lifecycle_generation: 2,
                    ..
                }
            )
        });
        assert!(matches!(
            registered,
            CatalogEvent::Registered {
                lifecycle_generation: 2,
                ..
            }
        ));
        service
            .submit(CatalogCommand::RequestAudit {
                source_id,
                lifecycle_generation: 2,
            })
            .expect("replacement audit");
        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::AuditCommitted {
                    snapshot: CatalogSnapshot {
                        lifecycle_generation: 2,
                        ..
                    },
                    ..
                }
            )
        });
        assert!(matches!(event, CatalogEvent::AuditCommitted { .. }));
        service.shutdown();
    }

    #[test]
    fn verified_root_registers_and_audits_normally() {
        let fixture = Fixture::new("catalog-verified-root");
        let source_id = SourceId::from_string("source-verified-root");
        let verified = resolve_source_root(fixture.root.path()).expect("resolve source root");
        assert_eq!(
            verified.canonical_root(),
            fs::canonicalize(fixture.root.path()).expect("canonical source root")
        );

        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        service
            .submit(CatalogCommand::RegisterVerified {
                source_id: source_id.clone(),
                root: verified,
                lifecycle_generation: 1,
            })
            .expect("verified register admission");
        assert!(matches!(
            receive_until(&service, |event| matches!(
                event,
                CatalogEvent::Registered {
                    lifecycle_generation: 1,
                    ..
                }
            )),
            CatalogEvent::Registered { .. }
        ));
        service
            .submit(CatalogCommand::RequestAudit {
                source_id,
                lifecycle_generation: 1,
            })
            .expect("verified audit admission");
        assert!(matches!(
            receive_until(&service, |event| matches!(
                event,
                CatalogEvent::AuditCommitted { .. }
            )),
            CatalogEvent::AuditCommitted { .. }
        ));
        service.shutdown();
    }

    #[cfg(unix)]
    #[test]
    fn missing_register_retains_handle_and_restored_root_reconnects_same_source() {
        let fixture = Fixture::new("catalog-register-missing-root");
        let source_id = SourceId::from_string("source-register-missing-root");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let _ = register_and_audit(&service, fixture.root.path(), &source_id);

        let moved_root = fixture.root.path().with_extension("moved");
        fs::rename(fixture.root.path(), &moved_root).expect("move source root away");
        service
            .submit(CatalogCommand::Register {
                source_id: source_id.clone(),
                canonical_root: fixture.root.path().to_path_buf(),
                lifecycle_generation: 2,
            })
            .expect("missing replacement admission");
        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::Failed {
                    operation: CatalogOperation::Register,
                    error: CatalogError::StaleRootGeneration { .. },
                    ..
                }
            )
        });
        assert!(matches!(
            event,
            CatalogEvent::Failed {
                operation: CatalogOperation::Register,
                error: CatalogError::StaleRootGeneration { .. },
                ..
            }
        ));

        fs::rename(&moved_root, fixture.root.path()).expect("restore source root");
        let duplicate = match SourceDatabase::open_for_catalog_with_profile_guard(
            fixture.root.path(),
            &fixture.guard,
            catalog_profile_child(&source_id),
        ) {
            Ok(_) => panic!("failed preflight must retain the old profile handle"),
            Err(error) => error,
        };
        assert!(matches!(
            duplicate,
            SourceDbError::ProfileOwnership(
                ProfileOwnershipError::ProfileChildAlreadyLeased { .. }
            )
        ));
        let restored_proof = resolve_source_root(fixture.root.path()).expect("restored root");
        service
            .submit(CatalogCommand::RegisterVerified {
                source_id: source_id.clone(),
                root: restored_proof,
                lifecycle_generation: 3,
            })
            .expect("restored source register admission");
        let registered = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::Registered { source_id: observed, lifecycle_generation: 3 }
                    if observed == &source_id
            )
        });
        assert!(matches!(registered, CatalogEvent::Registered { .. }));
        service
            .submit(CatalogCommand::RequestAudit {
                source_id: source_id.clone(),
                lifecycle_generation: 3,
            })
            .expect("restored source audit admission");
        let restored = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::AuditCommitted { snapshot }
                    if snapshot.source_id == source_id
                        && snapshot.lifecycle_generation == 3
            )
        });
        assert!(matches!(
            restored,
            CatalogEvent::AuditCommitted { snapshot }
                if snapshot.source_id == source_id && snapshot.lifecycle_generation == 3
        ));
        service.shutdown();
    }

    #[cfg(unix)]
    #[test]
    fn verified_register_rejects_physical_root_replacement_before_drop() {
        let fixture = Fixture::new("catalog-verified-root-replacement");
        let source_id = SourceId::from_string("source-verified-root-replacement");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let _ = register_and_audit(&service, fixture.root.path(), &source_id);
        let verified = resolve_source_root(fixture.root.path()).expect("resolve source root");

        let moved_root = fixture.root.path().with_extension("moved");
        fs::rename(fixture.root.path(), &moved_root).expect("move old source root");
        fs::create_dir(fixture.root.path()).expect("create replacement source root");
        service
            .submit(CatalogCommand::RegisterVerified {
                source_id: source_id.clone(),
                root: verified,
                lifecycle_generation: 2,
            })
            .expect("replacement admission");
        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::Failed {
                    operation: CatalogOperation::Register,
                    error: CatalogError::StaleRootGeneration { .. },
                    ..
                }
            )
        });
        assert!(matches!(
            event,
            CatalogEvent::Failed {
                operation: CatalogOperation::Register,
                error: CatalogError::StaleRootGeneration { .. },
                ..
            }
        ));

        let duplicate = match SourceDatabase::open_for_catalog_with_profile_guard(
            fixture.root.path(),
            &fixture.guard,
            catalog_profile_child(&source_id),
        ) {
            Ok(_) => panic!("failed verified preflight must retain the old profile handle"),
            Err(error) => error,
        };
        assert!(matches!(
            duplicate,
            SourceDbError::ProfileOwnership(
                ProfileOwnershipError::ProfileChildAlreadyLeased { .. }
            )
        ));
        service.shutdown();
        fs::remove_dir(fixture.root.path()).expect("remove replacement source root");
        fs::rename(moved_root, fixture.root.path()).expect("restore old source root");
    }

    #[cfg(unix)]
    #[test]
    fn verified_register_rejects_symlink_target_replacement() {
        use std::os::unix::fs::symlink;

        let fixture = Fixture::new("catalog-verified-symlink-replacement");
        let source_a = tempfile::tempdir().expect("first symlink target");
        let source_b = tempfile::tempdir().expect("replacement symlink target");
        let link = fixture.root.path().join("source-link");
        symlink(source_a.path(), &link).expect("create source symlink");
        let verified = resolve_source_root(&link).expect("resolve symlink source root");
        fs::remove_file(&link).expect("remove old source symlink");
        symlink(source_b.path(), &link).expect("replace source symlink");

        let source_id = SourceId::from_string("source-verified-symlink-replacement");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        service
            .submit(CatalogCommand::RegisterVerified {
                source_id,
                root: verified,
                lifecycle_generation: 1,
            })
            .expect("verified symlink admission");
        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::Failed {
                    operation: CatalogOperation::Register,
                    error: CatalogError::StaleRootGeneration { .. },
                    ..
                }
            )
        });
        assert!(matches!(
            event,
            CatalogEvent::Failed {
                operation: CatalogOperation::Register,
                error: CatalogError::StaleRootGeneration { .. },
                ..
            }
        ));
        service.shutdown();
    }

    #[cfg(unix)]
    #[test]
    fn initial_audit_fences_root_when_registration_has_no_snapshot() {
        let fixture = Fixture::new("catalog-register-root-fence");
        let source_id = SourceId::from_string("source-register-root-fence");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        service
            .submit(CatalogCommand::Register {
                source_id: source_id.clone(),
                canonical_root: fixture.root.path().to_path_buf(),
                lifecycle_generation: 1,
            })
            .expect("register admission");
        assert!(matches!(
            receive_until(&service, |event| matches!(
                event,
                CatalogEvent::Registered {
                    lifecycle_generation: 1,
                    ..
                }
            )),
            CatalogEvent::Registered { .. }
        ));

        let moved_root = fixture.root.path().with_extension("moved");
        fs::rename(fixture.root.path(), &moved_root).expect("move old source root");
        fs::create_dir(fixture.root.path()).expect("create replacement source root");
        service
            .submit(CatalogCommand::RequestAudit {
                source_id,
                lifecycle_generation: 1,
            })
            .expect("audit admission");
        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::Failed {
                    operation: CatalogOperation::Audit,
                    error: CatalogError::StaleRootGeneration { .. },
                    ..
                }
            )
        });
        assert!(matches!(
            event,
            CatalogEvent::Failed {
                operation: CatalogOperation::Audit,
                error: CatalogError::StaleRootGeneration { .. },
                ..
            }
        ));
        service.shutdown();
        fs::remove_dir(fixture.root.path()).expect("remove replacement source root");
        fs::rename(moved_root, fixture.root.path()).expect("restore old source root");
    }

    #[cfg(unix)]
    #[test]
    fn replacing_retained_child_path_fails_closed_without_touching_replacement() {
        let fixture = Fixture::new("catalog-child-replacement");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let source_id = SourceId::from_string("source-a");
        service
            .submit(CatalogCommand::Register {
                source_id: source_id.clone(),
                canonical_root: fixture.root.path().to_path_buf(),
                lifecycle_generation: 1,
            })
            .expect("register");
        let _ = receive_until(&service, |event| {
            matches!(event, CatalogEvent::Registered { .. })
        });

        let child_path = fixture
            .guard
            .profile_root()
            .join(catalog_profile_child(&source_id));
        let moved_path = fixture.guard.profile_root().join("catalog-moved-child");
        fs::rename(&child_path, &moved_path).expect("rename retained child");
        fs::create_dir(&child_path).expect("replacement child");

        service
            .submit(CatalogCommand::RequestAudit {
                source_id,
                lifecycle_generation: 1,
            })
            .expect("audit");
        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::Failed {
                    operation: CatalogOperation::Audit,
                    error: CatalogError::DatabaseIntegrityUncertain(_),
                    ..
                }
            )
        });
        assert!(matches!(
            event,
            CatalogEvent::Failed {
                operation: CatalogOperation::Audit,
                error: CatalogError::DatabaseIntegrityUncertain(_),
                ..
            }
        ));
        assert!(
            fs::read_dir(&child_path)
                .expect("replacement child remains readable")
                .next()
                .is_none(),
            "a failed retained-child audit must not write the replacement directory"
        );
        service.shutdown();
    }

    #[cfg(unix)]
    #[test]
    fn canceled_cleanup_revalidates_retained_child_before_writing() {
        let fixture = Fixture::new("catalog-cleanup-child-replacement");
        let source_id = SourceId::from_string("source-a");
        let child = catalog_profile_child(&source_id);
        let database = SourceDatabase::open_for_catalog_with_profile_guard(
            fixture.root.path(),
            &fixture.guard,
            &child,
        )
        .expect("profile catalog database");
        let cancel = AtomicBool::new(true);
        let writer = CatalogScanWriter {
            profile_guard: &fixture.guard,
            database: &database,
            cancel: Some(&cancel),
            owner: None,
            lifecycle: None,
        };
        assert!(writer.try_lock_cleanup().is_ok());

        let child_path = fixture.guard.profile_root().join(&child);
        let moved_path = fixture
            .guard
            .profile_root()
            .join("catalog-cleanup-moved-child");
        fs::rename(&child_path, &moved_path).expect("rename retained child");
        fs::create_dir(&child_path).expect("replacement child");
        fs::write(child_path.join("sentinel"), b"untouched").expect("replacement sentinel");

        assert!(matches!(
            writer.try_lock_cleanup(),
            Err(ScanError::Db(SourceDbError::SourceLease(
                SourceLeaseError::DatabaseRootReplaced { .. }
            )))
        ));
        assert!(child_path.join("sentinel").is_file());
    }

    #[test]
    fn retained_scan_writer_commits_first_audit_then_rejects_retired_lifecycle() {
        let fixture = Fixture::new("catalog-scan-retired-lifecycle");
        let source_id = SourceId::from_string("source-scan-retired-lifecycle");
        write_test_wav(&fixture.root.path().join("one.wav"), 44_100, 128);
        let database = SourceDatabase::open_for_catalog_with_profile_guard(
            fixture.root.path(),
            &fixture.guard,
            catalog_profile_child(&source_id),
        )
        .expect("profile catalog database");
        let retained = CatalogSourceDatabase::new(database, source_id.clone(), 1)
            .expect("pre-audit source writer");
        let token = Arc::new(AtomicBool::new(false));
        let admission = Mutex::new(AdmissionState::new());
        admission.lock().unwrap().sources.insert(
            source_id.clone(),
            DesiredSource {
                lifecycle_generation: 1,
                active: true,
                attempt_token: Some(Arc::clone(&token)),
                last_curation_request_id: None,
            },
        );
        let writer = CatalogScanWriter {
            profile_guard: &fixture.guard,
            database: &retained,
            cancel: Some(token.as_ref()),
            owner: Some(&retained.writer),
            lifecycle: Some(CatalogScanLifecycle {
                admission: &admission,
                source_id: &source_id,
                generation: 1,
                token: &token,
            }),
        };
        let other_root = fixture.root.path().join("other-directory-source");
        fs::create_dir(&other_root).expect("other source root");
        let other_id = SourceId::from_string("other-directory-source");
        let other_database = SourceDatabase::open_for_catalog_with_profile_guard(
            &other_root,
            &fixture.guard,
            catalog_profile_child(&other_id),
        )
        .expect("other profile catalog database");
        assert!(matches!(
            writer.begin_directory_truth_generation(&other_database, 1),
            Err(ScanError::SourceOwner(_))
        ));
        assert!(
            retained
                .staged_source_directory_truth_generations(1)
                .expect("no staged generation on either source")
                .is_empty()
        );
        assert!(writer.try_lock(ScanWritePhase::Manifest).is_ok());
        let mut progress_count = 0;
        let audit = audit_manifest_for_catalog_with_budget_and_progress_and_writer(
            &retained,
            None,
            now_epoch_seconds(),
            &mut |_, _| {
                assert!(
                    admission.try_lock().is_ok(),
                    "traversal must not hold the lifecycle write guard"
                );
                progress_count += 1;
            },
            &writer,
            None,
        )
        .expect("first complete audit through retained writer");
        assert!(progress_count > 0);
        assert_eq!(audit.stats.committed_delta.created.len(), 1);
        assert_eq!(
            audit.stats.committed_delta.revision,
            audit.audit_commit.committed_source_revision()
        );
        assert_eq!(
            retained.writer.current_revision().unwrap().revision(),
            audit.audit_commit.committed_source_revision()
        );
        let rename_revision = audit.audit_commit.committed_source_revision();
        let rename_generation_before = retained
            .pending_rename_diagnostics()
            .unwrap()
            .authoritative_generation;
        assert!(matches!(
            writer.commit_pending_rename_scan_completion(
                other_database.write_batch().unwrap(),
                rename_revision
            ),
            Err(ScanError::SourceOwner(_))
        ));
        assert!(matches!(
            writer.commit_pending_rename_scan_completion(
                retained.write_batch().unwrap(),
                rename_revision - 1
            ),
            Err(ScanError::StaleRevision { .. })
        ));
        assert_eq!(
            retained
                .pending_rename_diagnostics()
                .unwrap()
                .authoritative_generation,
            rename_generation_before
        );
        let mut rename_batch = retained.write_batch().unwrap();
        let rename_report = rename_batch
            .complete_pending_rename_authoritative_scan(false)
            .unwrap();
        writer
            .commit_pending_rename_scan_completion(rename_batch, rename_revision)
            .expect("retained writer commits rename completion");
        assert_eq!(
            rename_report.diagnostics.authoritative_generation,
            rename_generation_before + 1
        );
        write_test_wav(&fixture.root.path().join("one.wav"), 44_100, 256);
        let mut retired_during_traversal = false;
        let mut at_retirement = None;
        assert!(matches!(
            audit_manifest_for_catalog_with_budget_and_progress_and_writer(
                &retained,
                None,
                now_epoch_seconds(),
                &mut |_, _| {
                    if !retired_during_traversal {
                        at_retirement = Some(retained.manifest_snapshot_with_revision().unwrap());
                        apply_admission_action(
                            &mut admission.lock().unwrap(),
                            AdmissionAction::Remove {
                                source_id: source_id.clone(),
                                lifecycle_generation: 2,
                            },
                        );
                        retired_during_traversal = true;
                    }
                },
                &writer,
                None,
            ),
            Err(ScanError::StaleLifecycle { .. })
        ));
        assert!(retired_during_traversal);
        assert!(matches!(
            writer.try_lock(ScanWritePhase::Manifest),
            Err(ScanError::StaleLifecycle {
                expected: 1,
                actual: Some(2)
            })
        ));
        assert_eq!(
            retained
                .pending_rename_diagnostics()
                .unwrap()
                .authoritative_generation,
            rename_generation_before + 1
        );
        assert_eq!(
            retained.manifest_snapshot_with_revision().unwrap(),
            at_retirement.expect("revision observed at retirement")
        );
    }

    #[test]
    fn retained_writer_routes_exact_and_overlapping_subtree_scans() {
        use yield_scan::sample_sources::scanner::{
            sync_exact_paths_with_source_writer, sync_paths_with_progress_and_writer,
            sync_paths_with_source_writer,
        };

        let fixture = Fixture::new("catalog-targeted-source-writer");
        let source_id = SourceId::from_string("source-targeted-source-writer");
        fs::create_dir(fixture.root.path().join("group")).unwrap();
        write_test_wav(&fixture.root.path().join("one.wav"), 44_100, 128);
        write_test_wav(&fixture.root.path().join("group/two.wav"), 44_100, 128);
        write_test_wav(&fixture.root.path().join("outside.wav"), 44_100, 128);
        let database = SourceDatabase::open_for_catalog_with_profile_guard(
            fixture.root.path(),
            &fixture.guard,
            catalog_profile_child(&source_id),
        )
        .unwrap();
        let retained = CatalogSourceDatabase::new(database, source_id.clone(), 1).unwrap();
        let token = Arc::new(AtomicBool::new(false));
        let admission = Mutex::new(AdmissionState::new());
        admission.lock().unwrap().sources.insert(
            source_id.clone(),
            DesiredSource {
                lifecycle_generation: 1,
                active: true,
                attempt_token: Some(Arc::clone(&token)),
                last_curation_request_id: None,
            },
        );
        let catalog_writer = CatalogScanWriter {
            profile_guard: &fixture.guard,
            database: &retained,
            cancel: Some(token.as_ref()),
            owner: Some(&retained.writer),
            lifecycle: Some(CatalogScanLifecycle {
                admission: &admission,
                source_id: &source_id,
                generation: 1,
                token: &token,
            }),
        };
        audit_manifest_for_catalog_with_budget_and_progress_and_writer(
            &retained,
            None,
            now_epoch_seconds(),
            &mut |_, _| {},
            &catalog_writer,
            None,
        )
        .unwrap();

        write_test_wav(&fixture.root.path().join("one.wav"), 44_100, 256);
        let exact = RootRelativePath::try_from_path(PathBuf::from("one.wav")).unwrap();
        let exact_stats =
            sync_exact_paths_with_source_writer(&retained.writer, &[exact], None, &mut |_, _| {})
                .unwrap();
        assert_eq!(exact_stats.targeted_manifest_scope_count, 1);
        assert_eq!(exact_stats.committed_delta.changed.len(), 1);
        assert_eq!(
            exact_stats.committed_delta.revision,
            retained.writer.current_scan_fence().unwrap().revision()
        );

        write_test_wav(&fixture.root.path().join("group/two.wav"), 44_100, 256);
        let subtree_stats = sync_paths_with_source_writer(
            &retained.writer,
            &[PathBuf::from("group"), PathBuf::from("group/two.wav")],
            None,
            &mut |_, _| {},
        )
        .unwrap();
        assert_eq!(subtree_stats.targeted_manifest_scope_count, 1);
        assert_eq!(subtree_stats.committed_delta.changed.len(), 1);
        assert_eq!(
            subtree_stats.committed_delta.changed[0].relative_path,
            PathBuf::from("group/two.wav")
        );
        assert_eq!(
            subtree_stats.committed_delta.revision,
            retained.writer.current_scan_fence().unwrap().revision()
        );
        assert!(
            retained
                .entry_for_path(Path::new("outside.wav"))
                .unwrap()
                .is_some()
        );

        token.store(true, Ordering::Release);
        let revision = retained.get_revision().unwrap();
        assert!(matches!(
            sync_paths_with_source_writer(
                &retained.writer,
                &[PathBuf::from("group")],
                Some(token.as_ref()),
                &mut |_, _| {},
            ),
            Err(ScanError::Canceled)
        ));
        assert_eq!(retained.get_revision().unwrap(), revision);
        token.store(false, Ordering::Release);

        write_test_wav(&fixture.root.path().join("one.wav"), 44_100, 512);
        let mut retired_during_targeted_traversal = false;
        assert!(matches!(
            sync_paths_with_progress_and_writer(
                &retained,
                &[PathBuf::from("one.wav")],
                None,
                &mut |_, _| {
                    apply_admission_action(
                        &mut admission.lock().unwrap(),
                        AdmissionAction::Remove {
                            source_id: source_id.clone(),
                            lifecycle_generation: 2,
                        },
                    );
                    retired_during_targeted_traversal = true;
                },
                &catalog_writer,
            ),
            Err(ScanError::StaleLifecycle { .. })
        ));
        assert!(retired_during_targeted_traversal);
        assert_eq!(retained.get_revision().unwrap(), revision);
    }

    #[test]
    fn targeted_source_writer_rejects_root_replacement_before_commit() {
        use yield_scan::sample_sources::scanner::sync_paths_with_source_writer;

        let fixture = Fixture::new("catalog-targeted-root-replacement");
        let root = fixture.root.path().join("source");
        let moved_root = fixture.root.path().join("retired-source");
        fs::create_dir(&root).unwrap();
        write_test_wav(&root.join("one.wav"), 44_100, 128);
        let source_id = SourceId::from_string("source-targeted-root-replacement");
        let database = SourceDatabase::open_for_catalog_with_profile_guard(
            &root,
            &fixture.guard,
            catalog_profile_child(&source_id),
        )
        .unwrap();
        let retained = CatalogSourceDatabase::new(database, source_id, 1).unwrap();
        sync_paths_with_source_writer(
            &retained.writer,
            &[PathBuf::from("one.wav")],
            None,
            &mut |_, _| {},
        )
        .unwrap();
        let before = retained
            .entry_for_path(Path::new("one.wav"))
            .unwrap()
            .expect("initial live row");
        let revision = retained.get_revision().unwrap();
        write_test_wav(&root.join("one.wav"), 44_100, 256);
        let mut replaced = false;
        let result = sync_paths_with_source_writer(
            &retained.writer,
            &[PathBuf::from("one.wav")],
            None,
            &mut |_, _| {
                fs::rename(&root, &moved_root).unwrap();
                fs::create_dir(&root).unwrap();
                write_test_wav(&root.join("one.wav"), 44_100, 256);
                replaced = true;
            },
        );
        assert!(replaced);
        assert!(result.is_err());
        assert_eq!(retained.get_revision().unwrap(), revision);
        let after = retained
            .entry_for_path(Path::new("one.wav"))
            .unwrap()
            .expect("last-good live row");
        assert_eq!(after.file_size, before.file_size);
        assert_eq!(after.content_hash, before.content_hash);
    }

    #[test]
    fn registration_reclaims_restart_abandoned_staging() {
        let fixture = Fixture::new("catalog-restart-orphan");
        let source_id = SourceId::from_string("source-a");
        let child = catalog_profile_child(&source_id);
        {
            let database = SourceDatabase::open_for_catalog_with_profile_guard(
                fixture.root.path(),
                &fixture.guard,
                &child,
            )
            .expect("profile catalog database");
            database
                .begin_source_directory_truth_generation(7, 1)
                .expect("orphan staging generation");
            database
                .stage_source_directory_truth_entries(
                    7,
                    &[SourceDirectoryEntry {
                        relative_path: PathBuf::from("abandoned"),
                        directory_identity: String::from("abandoned-id"),
                    }],
                )
                .expect("orphan staging row");
        }

        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        service
            .submit(CatalogCommand::Register {
                source_id: source_id.clone(),
                canonical_root: fixture.root.path().to_path_buf(),
                lifecycle_generation: 1,
            })
            .expect("register");
        assert!(matches!(
            receive_until(&service, |event| {
                matches!(event, CatalogEvent::Registered { .. })
            }),
            CatalogEvent::Registered { .. }
        ));
        service
            .submit(CatalogCommand::Remove {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
            })
            .expect("remove");
        assert!(matches!(
            receive_until(&service, |event| {
                matches!(event, CatalogEvent::Removed { .. })
            }),
            CatalogEvent::Removed { .. }
        ));
        service.shutdown();

        let database = SourceDatabase::open_for_catalog_with_profile_guard(
            fixture.root.path(),
            &fixture.guard,
            &child,
        )
        .expect("reopen profile catalog database");
        assert!(
            database
                .staged_source_directory_truth_generations(SOURCE_DIRECTORY_TRUTH_BATCH_LIMIT)
                .expect("staging generations")
                .is_empty()
        );
        assert_eq!(database.get_revision().expect("source revision"), 0);
    }

    #[test]
    fn successful_audits_retain_only_one_inactive_directory_generation() {
        let fixture = Fixture::new("catalog-generation-retention");
        let source_id = SourceId::from_string("source-a");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let _ = register_and_audit(&service, fixture.root.path(), &source_id);
        for _ in 0..2 {
            service
                .submit(CatalogCommand::RequestAudit {
                    source_id: source_id.clone(),
                    lifecycle_generation: 1,
                })
                .expect("audit");
            assert!(matches!(
                receive_until(&service, |event| {
                    matches!(event, CatalogEvent::AuditCommitted { .. })
                }),
                CatalogEvent::AuditCommitted { .. }
            ));
        }
        service.shutdown();

        let database = SourceDatabase::open_for_catalog_with_profile_guard(
            fixture.root.path(),
            &fixture.guard,
            catalog_profile_child(&source_id),
        )
        .expect("reopen profile catalog database");
        assert!(
            database
                .staged_source_directory_truth_generations(SOURCE_DIRECTORY_TRUTH_BATCH_LIMIT)
                .expect("staging generations")
                .is_empty()
        );
        assert_eq!(database.get_revision().expect("source revision"), 3);
        let cleanup = database
            .cleanup_source_directory_truth(1)
            .expect("inactive generation cleanup");
        assert_eq!(cleanup.deleted_generations, 1);
        assert!(!cleanup.more_work);
    }

    #[cfg(unix)]
    #[test]
    fn maintenance_fails_closed_after_retained_child_replacement() {
        let fixture = Fixture::new("catalog-maintenance-child-replacement");
        let source_id = SourceId::from_string("source-a");
        let child = catalog_profile_child(&source_id);
        let database = SourceDatabase::open_for_catalog_with_profile_guard(
            fixture.root.path(),
            &fixture.guard,
            &child,
        )
        .expect("profile catalog database");
        database
            .begin_source_directory_truth_generation(1, 1)
            .expect("staging generation");
        database
            .stage_source_directory_truth_entries(
                1,
                &[SourceDirectoryEntry {
                    relative_path: PathBuf::from("pending"),
                    directory_identity: String::from("pending-id"),
                }],
            )
            .expect("staging row");

        let child_path = fixture.guard.profile_root().join(&child);
        let moved_path = fixture
            .guard
            .profile_root()
            .join("catalog-maintenance-moved-child");
        fs::rename(&child_path, &moved_path).expect("rename retained child");
        fs::create_dir(&child_path).expect("replacement child");
        fs::write(child_path.join("sentinel"), b"untouched").expect("replacement sentinel");

        assert!(matches!(
            maintain_catalog_database(&database, &fixture.guard, None, None, || false),
            Err(CatalogError::DatabaseIntegrityUncertain(_))
        ));
        assert!(child_path.join("sentinel").is_file());
        assert_eq!(
            database
                .staged_source_directory_truth_generations(SOURCE_DIRECTORY_TRUTH_BATCH_LIMIT)
                .expect("retained staging generation"),
            vec![1]
        );
    }

    #[test]
    fn canceled_registration_maintenance_stops_between_batches_for_later_recovery() {
        let fixture = Fixture::new("catalog-registration-maintenance-cancel");
        let source_id = SourceId::from_string("source-a");
        let database = SourceDatabase::open_for_catalog_with_profile_guard(
            fixture.root.path(),
            &fixture.guard,
            catalog_profile_child(&source_id),
        )
        .expect("profile catalog database");
        let entry_count = SOURCE_DIRECTORY_TRUTH_BATCH_LIMIT * 2 + 1;
        database
            .begin_source_directory_truth_generation(1, entry_count as u64)
            .expect("staging generation");
        let entries = (0..entry_count)
            .map(|index| SourceDirectoryEntry {
                relative_path: PathBuf::from(format!("pending/{index}")),
                directory_identity: format!("pending-{index}"),
            })
            .collect::<Vec<_>>();
        for chunk in entries.chunks(SOURCE_DIRECTORY_TRUTH_BATCH_LIMIT) {
            database
                .stage_source_directory_truth_entries(1, chunk)
                .expect("staging rows");
        }

        let admission = Arc::new(Mutex::new(AdmissionState::new()));
        admission.lock().expect("admission lock").sources.insert(
            source_id.clone(),
            DesiredSource {
                lifecycle_generation: 1,
                active: true,
                attempt_token: None,
                last_curation_request_id: None,
            },
        );
        let predicate_admission = Arc::clone(&admission);
        let predicate_source_id = source_id.clone();
        let checks = AtomicUsize::new(0);
        let result = maintain_catalog_database(&database, &fixture.guard, None, None, || {
            if checks.fetch_add(1, Ordering::SeqCst) == 2 {
                predicate_admission
                    .lock()
                    .expect("admission lock")
                    .sources
                    .get_mut(&predicate_source_id)
                    .expect("registered source")
                    .active = false;
            }
            !publication_is_current(&predicate_admission, &predicate_source_id, 1, None)
        });
        assert!(matches!(result, Err(CatalogError::Canceled)));
        assert_eq!(checks.load(Ordering::SeqCst), 3);
        assert_eq!(database.get_revision().expect("source revision"), 0);
        assert_eq!(
            database
                .source_directory_truth_state()
                .expect("directory truth state"),
            SourceDirectoryTruthState::Uninitialized
        );
        assert_eq!(
            database
                .staged_source_directory_truth_generations(SOURCE_DIRECTORY_TRUTH_BATCH_LIMIT)
                .expect("remaining staging generation"),
            vec![1]
        );

        maintain_catalog_database(&database, &fixture.guard, None, None, || false)
            .expect("later registration recovery");
        assert!(
            database
                .staged_source_directory_truth_generations(SOURCE_DIRECTORY_TRUTH_BATCH_LIMIT)
                .expect("recovered staging generations")
                .is_empty()
        );
    }

    #[test]
    fn explicit_audit_cancel_acknowledges_only_the_active_generation() {
        let fixture = Fixture::new("catalog-explicit-audit-cancel");
        let (service, gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let source_id = SourceId::from_string("source-a");
        service
            .submit(CatalogCommand::Register {
                source_id: source_id.clone(),
                canonical_root: fixture.root.path().to_path_buf(),
                lifecycle_generation: 1,
            })
            .expect("register");
        let _ = receive_until(&service, |event| {
            matches!(event, CatalogEvent::Registered { .. })
        });
        assert_eq!(
            service.cancel_audit(&source_id, 1),
            Err(CatalogAuditCancelError::NotRunning)
        );
        let pause = gate.arm_next_audit();
        service
            .submit(CatalogCommand::RequestAudit {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
            })
            .expect("audit");
        gate.wait_until_audit_entered();
        assert!(service.audit_is_running(&source_id, 1));
        assert!(!service.audit_is_running(&source_id, 2));
        assert_eq!(
            service.cancel_audit(&source_id, 2),
            Err(CatalogAuditCancelError::Stale)
        );
        assert_eq!(service.cancel_audit(&source_id, 1), Ok(()));
        assert!(!service.audit_is_running(&source_id, 1));
        assert_eq!(
            service.cancel_audit(&source_id, 1),
            Err(CatalogAuditCancelError::AlreadyRequested)
        );
        drop(pause);
        assert!(matches!(
            receive_until(&service, |event| matches!(event, CatalogEvent::AuditCanceled { .. })),
            CatalogEvent::AuditCanceled {
                source_id: canceled,
                lifecycle_generation: 1
            } if canceled == source_id
        ));
        assert!(matches!(service.try_recv_event(), Err(TryRecvError::Empty)));
        service
            .submit(CatalogCommand::RequestAudit {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
            })
            .expect("later audit");
        let committed = receive_until(&service, |event| {
            matches!(event, CatalogEvent::AuditCommitted { .. })
        });
        let CatalogEvent::AuditCommitted { snapshot } = committed else {
            unreachable!();
        };
        service.shutdown();
        let reopened = CatalogService::start(&fixture.guard).expect("reopen catalog service");
        reopened
            .submit(CatalogCommand::Register {
                source_id: source_id.clone(),
                canonical_root: fixture.root.path().to_path_buf(),
                lifecycle_generation: 2,
            })
            .expect("register reopened source");
        let event = receive_until(&reopened, |event| {
            matches!(event, CatalogEvent::SnapshotReady { .. })
        });
        let CatalogEvent::SnapshotReady { snapshot: restored } = event else {
            unreachable!();
        };
        assert_eq!(restored.committed_revision, snapshot.committed_revision);
        assert_eq!(restored.manifest, snapshot.manifest);
        reopened.shutdown();
    }

    #[test]
    fn stale_generation_does_not_publish_audit_result() {
        let fixture = Fixture::new("catalog-stale-generation");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let source_id = SourceId::from_string("source-a");
        service
            .submit(CatalogCommand::Register {
                source_id: source_id.clone(),
                canonical_root: fixture.root.path().to_path_buf(),
                lifecycle_generation: 2,
            })
            .expect("register");
        let _ = receive_until(&service, |event| {
            matches!(event, CatalogEvent::Registered { .. })
        });
        service
            .submit(CatalogCommand::RequestAudit {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
            })
            .expect("stale audit admission");
        thread::sleep(Duration::from_millis(50));
        assert!(matches!(service.try_recv_event(), Err(TryRecvError::Empty)));
        service.shutdown();
    }

    #[test]
    fn accepted_remove_before_register_start_cancels_queued_generation() {
        let fixture = Fixture::new("catalog-remove-before-start");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let source_id = SourceId::from_string("source-a");
        service
            .submit(CatalogCommand::Register {
                source_id: source_id.clone(),
                canonical_root: fixture.root.path().to_path_buf(),
                lifecycle_generation: 1,
            })
            .expect("register");
        service
            .submit(CatalogCommand::Remove {
                source_id,
                lifecycle_generation: 1,
            })
            .expect("remove admission");
        assert!(matches!(
            receive_until(&service, |event| {
                matches!(event, CatalogEvent::Removed { .. })
            }),
            CatalogEvent::Removed { .. }
        ));
        assert!(matches!(service.try_recv_event(), Err(TryRecvError::Empty)));
        service.shutdown();
    }

    #[test]
    fn full_admission_does_not_invalidate_existing_attempt() {
        let fixture = Fixture::new("catalog-full-admission");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let source_id = SourceId::from_string("source-a");
        let token = Arc::new(AtomicBool::new(false));
        {
            let mut admission = service.admission.lock().expect("admission lock");
            admission.event_budget = EVENT_CAPACITY;
            admission.sources.insert(
                source_id.clone(),
                DesiredSource {
                    lifecycle_generation: 1,
                    active: true,
                    attempt_token: Some(Arc::clone(&token)),
                    last_curation_request_id: None,
                },
            );
        }
        let result = service.submit(CatalogCommand::Register {
            source_id,
            canonical_root: fixture.root.path().to_path_buf(),
            lifecycle_generation: 2,
        });
        assert_eq!(result, Err(CatalogSubmitError::Full));
        assert!(!token.load(Ordering::Acquire));
        service.shutdown();
    }

    #[test]
    fn shutdown_cancels_audit_and_closes_without_event_consumer() {
        let fixture = Fixture::new("catalog-shutdown");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let source_id = SourceId::from_string("source-a");
        service
            .submit(CatalogCommand::Register {
                source_id: source_id.clone(),
                canonical_root: fixture.root.path().to_path_buf(),
                lifecycle_generation: 1,
            })
            .expect("register");
        let _ = receive_until(&service, |event| {
            matches!(event, CatalogEvent::Registered { .. })
        });
        service
            .submit(CatalogCommand::RequestAudit {
                source_id,
                lifecycle_generation: 1,
            })
            .expect("audit");
        thread::sleep(Duration::from_millis(1));
        service.shutdown();
    }

    #[test]
    fn shutdown_before_queued_audit_starts_does_not_publish_partial_completion() {
        let fixture = Fixture::new("catalog-shutdown-before-start");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let source_id = SourceId::from_string("source-a");
        service
            .submit(CatalogCommand::Register {
                source_id: source_id.clone(),
                canonical_root: fixture.root.path().to_path_buf(),
                lifecycle_generation: 1,
            })
            .expect("register");
        service
            .submit(CatalogCommand::RequestAudit {
                source_id,
                lifecycle_generation: 1,
            })
            .expect("audit");
        service.shutdown();
    }

    #[test]
    fn profile_guard_is_shared_without_second_profile_lock() {
        let fixture = Fixture::new("catalog-profile-conflict");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        assert!(matches!(
            WritableProfileGuard::acquire_current(),
            Err(ProfileOwnershipError::ProfileOwnedByAnotherProcess { .. })
        ));
        service.shutdown();
        drop(fixture.guard);
        let replacement = WritableProfileGuard::acquire_current().expect("released profile");
        drop(replacement);
    }

    #[test]
    fn curation_commit_returns_receipt_and_updates_cached_metadata_projection() {
        let fixture = Fixture::new("catalog-curation-commit");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-curation-commit");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let path = RootRelativePath::try_from_path(PathBuf::from("one.wav"))
            .expect("relative curation path");
        let collection =
            yield_library::sample_sources::SampleCollection::new(0).expect("collection slot");
        let seeded = apply_curation_updates(
            &service,
            &source_id,
            &snapshot,
            500,
            vec![SourceCurationUpdate::SetRating {
                path: path.clone(),
                rating: yield_library::sample_sources::Rating::KEEP_3,
            }],
        );
        assert!(!seeded.files()[0].locked);
        service
            .submit(CatalogCommand::ApplyCuration {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: seeded.source_revision(),
                root_identity: snapshot.root_identity.clone(),
                request_id: 501,
                updates: vec![
                    SourceCurationUpdate::AcceptKeep { path: path.clone() },
                    SourceCurationUpdate::AddCollection { path, collection },
                ],
            })
            .expect("curation admission");

        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::CurationCommitted {
                    request_id: 501,
                    ..
                }
            )
        });
        let CatalogEvent::CurationCommitted { receipt, .. } = event else {
            unreachable!();
        };
        assert_eq!(receipt.source_revision(), seeded.source_revision() + 1);
        assert_eq!(receipt.root_identity(), &snapshot.root_identity);
        assert_eq!(
            receipt.directory_generation(),
            snapshot.directory_generation
        );
        assert_eq!(receipt.files().len(), 1);
        assert_eq!(receipt.files()[0].rating.val(), 3);
        assert!(receipt.files()[0].locked);
        assert_eq!(receipt.files()[0].collections, vec![collection]);
        let committed_revision = receipt.source_revision();

        service
            .submit(CatalogCommand::ReadSnapshot {
                source_id,
                expected_revision: Some(committed_revision),
            })
            .expect("read patched snapshot");
        let event = receive_until(&service, |event| {
            matches!(event, CatalogEvent::SnapshotReady { .. })
        });
        let CatalogEvent::SnapshotReady { snapshot } = event else {
            unreachable!();
        };
        let metadata = snapshot
            .curation_metadata
            .get(Path::new("one.wav"))
            .expect("curation metadata row");
        assert_eq!(metadata.rating.val(), 3);
        assert!(metadata.locked);
        assert_eq!(metadata.collections, vec![collection]);
        assert_eq!(snapshot.committed_revision, committed_revision);
        service.shutdown();
    }

    #[test]
    fn curation_after_idle_expiry_renews_retained_source_owner() {
        let fixture = Fixture::new("catalog-curation-idle-renewal");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-curation-idle-renewal");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let database_path = fixture
            .guard
            .profile_root()
            .join(catalog_profile_child(&source_id))
            .join(".yield.db");
        let connection = rusqlite::Connection::open_with_flags(
            database_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
        )
        .expect("existing source database");
        connection
            .execute(
                "UPDATE source_lease SET expires_at = acquired_at WHERE singleton = 1",
                [],
            )
            .expect("expire idle lease while the source owner remains live");
        drop(connection);

        service
            .submit(CatalogCommand::ApplyCuration {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                root_identity: snapshot.root_identity,
                request_id: 1,
                updates: vec![SourceCurationUpdate::SetRating {
                    path: RootRelativePath::try_from_path(PathBuf::from("one.wav"))
                        .expect("relative sample path"),
                    rating: yield_library::sample_sources::Rating::KEEP_1,
                }],
            })
            .expect("curation admission");
        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::CurationCommitted { request_id: 1, .. }
                    | CatalogEvent::CurationFailed { request_id: 1, .. }
            )
        });
        let CatalogEvent::CurationCommitted { receipt, .. } = event else {
            panic!("live source owner failed to renew for curation: {event:?}");
        };
        assert_eq!(receipt.source_revision(), snapshot.committed_revision + 1);
        assert_eq!(receipt.files()[0].rating.val(), 1);
        service.shutdown();
    }

    #[cfg(unix)]
    #[test]
    fn source_reopens_with_curation_after_volume_device_renumbering() {
        use std::os::unix::fs::MetadataExt;

        let fixture = Fixture::new("catalog-device-renumbering");
        let sample = fixture.root.path().join("one.wav");
        write_test_wav(&sample, 16_000, 4);
        let source_id = SourceId::from_string("source-device-renumbering");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        service
            .submit(CatalogCommand::ApplyCuration {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                root_identity: snapshot.root_identity.clone(),
                request_id: 1,
                updates: vec![SourceCurationUpdate::SetRating {
                    path: RootRelativePath::try_from_path(PathBuf::from("one.wav"))
                        .expect("relative sample path"),
                    rating: yield_library::sample_sources::Rating::KEEP_1,
                }],
            })
            .expect("curation admission");
        receive_until(&service, |event| {
            matches!(event, CatalogEvent::CurationCommitted { request_id: 1, .. })
        });
        service.shutdown();

        // Restate every stored identity as the previous mount's device number recorded it.
        let live_prefix = format!("unix:{}:", fs::metadata(&sample).expect("sample").dev());
        let old_prefix = "unix:4000000000:";
        let connection = rusqlite::Connection::open(
            fixture
                .guard
                .profile_root()
                .join(catalog_profile_child(&source_id))
                .join(".yield.db"),
        )
        .expect("existing source database");
        for (table, column) in [
            ("source_lease", "media_root_identity"),
            ("source_lease", "database_root_identity"),
            ("source_lease", "database_identity"),
            ("source_lease", "source_lock_identity"),
            ("source_lease", "profile_root_identity"),
            ("source_lease", "profile_lock_identity"),
            ("wav_files", "file_identity"),
        ] {
            let changed = connection
                .execute(
                    &format!("UPDATE {table} SET {column} = replace({column}, ?1, ?2)"),
                    [live_prefix.as_str(), old_prefix],
                )
                .expect("store previous device number");
            assert_eq!(changed, 1, "{table}.{column}");
        }
        let old_root = String::from_utf8(snapshot.root_identity.as_bytes().to_vec())
            .expect("textual root identity")
            .replace(&live_prefix, old_prefix);
        connection
            .execute(
                "UPDATE metadata SET value = ?1
                 WHERE key = 'last_authoritative_audit_root_identity_v1'",
                [serde_json::to_string(old_root.as_bytes()).expect("encoded root identity")],
            )
            .expect("store previous audit root");
        drop(connection);

        let service = CatalogService::start(&fixture.guard).expect("restarted catalog service");
        let reopened = register_and_audit(&service, fixture.root.path(), &source_id);
        assert_eq!(reopened.root_identity, snapshot.root_identity);
        assert_eq!(
            reopened
                .curation_metadata
                .get(Path::new("one.wav"))
                .expect("preserved curation row")
                .rating
                .val(),
            1
        );
        service.shutdown();
    }

    #[test]
    fn catalog_metadata_commands_do_not_exhaust_operation_receipt_history() {
        let fixture = Fixture::new("catalog-curation-long-session");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-curation-long-session");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let path = RootRelativePath::try_from_path(PathBuf::from("one.wav"))
            .expect("relative curation path");
        let mut revision = snapshot.committed_revision;

        // Operation-journal receipts have a separate finite 256-row budget. Ordinary catalog
        // metadata edits must continue beyond it while retaining one exact revision per edit.
        for request_id in 1..=257 {
            service
                .submit(CatalogCommand::ApplyCuration {
                    source_id: source_id.clone(),
                    lifecycle_generation: 1,
                    expected_revision: revision,
                    root_identity: snapshot.root_identity.clone(),
                    request_id,
                    updates: vec![SourceCurationUpdate::SetLocked {
                        path: path.clone(),
                        locked: request_id % 2 == 1,
                    }],
                })
                .expect("curation admission");
            let event = receive_until(&service, |event| {
                matches!(
                    event,
                    CatalogEvent::CurationCommitted {
                        request_id: observed,
                        ..
                    } | CatalogEvent::CurationFailed {
                        request_id: observed,
                        ..
                    } if *observed == request_id
                )
            });
            let CatalogEvent::CurationCommitted { receipt, .. } = event else {
                panic!("catalog curation must commit: {event:?}");
            };
            assert_eq!(receipt.source_revision(), revision + 1);
            revision = receipt.source_revision();
        }

        service
            .submit(CatalogCommand::ReadSnapshot {
                source_id: source_id.clone(),
                expected_revision: Some(revision),
            })
            .expect("read last catalog revision");
        let event = receive_until(&service, |event| {
            matches!(event, CatalogEvent::SnapshotReady { .. })
        });
        let CatalogEvent::SnapshotReady { snapshot } = event else {
            unreachable!();
        };
        assert_eq!(snapshot.committed_revision, revision);
        assert!(
            snapshot
                .curation_metadata
                .get(Path::new("one.wav"))
                .expect("last metadata row")
                .locked
        );
        service.shutdown();

        let reopened = CatalogService::start(&fixture.guard).expect("reopened catalog service");
        let snapshot = register_and_audit(&reopened, fixture.root.path(), &source_id);
        assert!(
            snapshot
                .curation_metadata
                .get(Path::new("one.wav"))
                .expect("reopened metadata row")
                .locked
        );
        reopened.shutdown();
    }

    #[test]
    fn curation_tag_admission_validates_labels_and_releases_payload_credit() {
        let fixture = Fixture::new("catalog-curation-tags");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-curation-tags");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let path = RootRelativePath::try_from_path(PathBuf::from("one.wav"))
            .expect("relative curation path");

        assert!(matches!(
            service.submit(CatalogCommand::ApplyCuration {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                root_identity: snapshot.root_identity.clone(),
                request_id: 600,
                updates: vec![SourceCurationUpdate::AssignExistingTag {
                    path: path.clone(),
                    tag_id: 0,
                }],
            }),
            Err(CatalogSubmitError::InvalidCurationRequest(
                CatalogCurationRequestError::InvalidTagId { tag_id: 0 }
            ))
        ));

        let submit = |label: String| {
            service.submit(CatalogCommand::ApplyCuration {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                root_identity: snapshot.root_identity.clone(),
                request_id: 601,
                updates: vec![SourceCurationUpdate::AddTag {
                    path: path.clone(),
                    label,
                }],
            })
        };
        assert!(matches!(
            submit("x".repeat(MAX_CURATION_TAG_LABEL_BYTES + 1)),
            Err(CatalogSubmitError::InvalidCurationRequest(
                CatalogCurationRequestError::TagLabelTooLong { .. }
            ))
        ));
        assert!(matches!(
            submit(String::from("bad\0tag")),
            Err(CatalogSubmitError::InvalidCurationRequest(
                CatalogCurationRequestError::TagLabelContainsNul
            ))
        ));
        assert!(matches!(
            submit(String::from(" \t\n")),
            Err(CatalogSubmitError::InvalidCurationRequest(
                CatalogCurationRequestError::EmptyTagLabel
            ))
        ));
        let baseline_event_budget = service
            .admission
            .lock()
            .expect("admission lock")
            .event_budget;
        assert_eq!(
            service
                .admission
                .lock()
                .expect("admission lock")
                .curation_payload_bytes,
            0
        );

        let pause = test_gate.pause_next();
        let valid_label = String::from(" LOOP ");
        let valid_update = SourceCurationUpdate::AddTag {
            path,
            label: valid_label,
        };
        service
            .submit(CatalogCommand::ApplyCuration {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                root_identity: snapshot.root_identity.clone(),
                request_id: 602,
                updates: vec![valid_update.clone()],
            })
            .expect("tag curation admission");
        assert_eq!(
            service
                .admission
                .lock()
                .expect("admission lock")
                .curation_payload_bytes,
            curation::operation_payload_bytes(
                &snapshot.root_identity,
                std::slice::from_ref(&vec![valid_update])
            )
        );
        pause.release();
        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::CurationCommitted {
                    request_id: 602,
                    ..
                }
            )
        });
        let CatalogEvent::CurationCommitted { receipt, .. } = event else {
            unreachable!();
        };
        assert_eq!(
            receipt.files()[0].playback_type,
            Some(yield_library::sample_sources::SourcePlaybackType::Loop)
        );
        assert_eq!(
            service
                .admission
                .lock()
                .expect("admission lock")
                .curation_payload_bytes,
            0
        );
        assert_eq!(
            service
                .admission
                .lock()
                .expect("admission lock")
                .event_budget,
            baseline_event_budget
        );
        service.shutdown();
    }

    #[test]
    fn curation_operation_existing_tag_id_commits_bounded_receipt_and_releases_accounting() {
        let fixture = Fixture::new("catalog-curation-existing-tag-id");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-curation-existing-tag-id");
        let seeded_database = SourceDatabase::open_for_catalog_with_profile_guard(
            fixture.root.path(),
            &fixture.guard,
            catalog_profile_child(&source_id),
        )
        .expect("seed source database");
        seeded_database
            .upsert_file(Path::new("one.wav"), 10, 1)
            .expect("seed source file");
        let tag_id = seeded_database
            .assign_tag_to_path(Path::new("one.wav"), "loop")
            .expect("seed source tag")
            .id;
        drop(seeded_database);

        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let path = RootRelativePath::try_from_path(PathBuf::from("one.wav"))
            .expect("relative curation path");
        let batches = vec![vec![SourceCurationUpdate::AssignExistingTag {
            path: path.clone(),
            tag_id,
        }]];
        let expected_payload = curation::operation_payload_bytes(&snapshot.root_identity, &batches);
        let pause = test_gate.pause_next();
        service
            .submit(curation_operation(
                &source_id,
                1,
                &snapshot.root_identity,
                605,
                SourceCurationOperationFence::ExactRevision(snapshot.committed_revision),
                batches,
            ))
            .expect("existing tag operation admission");
        {
            let admission = service.admission.lock().expect("admission lock");
            assert_eq!(admission.curation_payload_bytes, expected_payload);
            assert_eq!(admission.curation_update_count, 1);
        }
        pause.release();

        let outcome = receive_curation_operation(&service, 605);
        assert!(outcome.is_success());
        assert_eq!(outcome.committed_batches().len(), 1);
        assert_eq!(
            outcome.committed_batches()[0].files()[0].playback_type,
            Some(yield_library::sample_sources::SourcePlaybackType::Loop)
        );
        {
            let admission = service.admission.lock().expect("admission lock");
            assert_eq!(admission.curation_payload_bytes, 0);
            assert_eq!(admission.curation_update_count, 0);
        }

        let committed_revision = outcome.committed_batches()[0].source_revision();
        service
            .submit(CatalogCommand::ApplyCuration {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: committed_revision,
                root_identity: snapshot.root_identity.clone(),
                request_id: 606,
                updates: vec![SourceCurationUpdate::AssignExistingTag {
                    path,
                    tag_id: tag_id + 1,
                }],
            })
            .expect("missing tag operation admission");
        assert!(matches!(
            receive_until(&service, |event| {
                matches!(
                    event,
                    CatalogEvent::CurationFailed { request_id: 606, .. }
                )
            }),
            CatalogEvent::CurationFailed {
                request_id: 606,
                error: CatalogError::TagIdNotFound { tag_id: actual },
                ..
            } if actual == tag_id + 1
        ));
        service
            .submit(CatalogCommand::ReadSnapshot {
                source_id,
                expected_revision: Some(committed_revision),
            })
            .expect("unchanged revision read");
        assert!(matches!(
            receive_until(&service, |event| {
                matches!(event, CatalogEvent::SnapshotReady { .. })
            }),
            CatalogEvent::SnapshotReady { snapshot }
                if snapshot.committed_revision == committed_revision
        ));
        service.shutdown();
    }

    #[test]
    fn curation_operation_label_bytes_can_exceed_the_bounded_payload() {
        let fixture = Fixture::new("catalog-curation-tag-payload");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-curation-tag-payload");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let path_len = MAX_CURATION_OPERATION_PATH_BYTES - 640;
        let path = RootRelativePath::try_from_path(PathBuf::from("x".repeat(path_len)))
            .expect("large relative curation path");
        let result = service.submit(curation_operation(
            &source_id,
            1,
            &snapshot.root_identity,
            603,
            SourceCurationOperationFence::ExactRevision(snapshot.committed_revision),
            vec![vec![SourceCurationUpdate::AddTag {
                path,
                label: "x".repeat(MAX_CURATION_TAG_LABEL_BYTES),
            }]],
        ));
        assert!(matches!(
            result,
            Err(CatalogSubmitError::InvalidCurationRequest(
                CatalogCurationRequestError::OperationPayloadTooLarge {
                    max: MAX_CURATION_OPERATION_RECEIPT_BYTES,
                    actual,
                }
            )) if actual > MAX_CURATION_OPERATION_RECEIPT_BYTES
        ));
        assert_eq!(
            service
                .admission
                .lock()
                .expect("admission lock")
                .curation_payload_bytes,
            0
        );
        service.shutdown();
    }

    #[test]
    fn curation_before_remove_commits_and_remove_admission_fences_later_writes() {
        let fixture = Fixture::new("catalog-curation-remove");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-curation-remove");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let update = SourceCurationUpdate::SetRating {
            path: RootRelativePath::try_from_path(PathBuf::from("one.wav"))
                .expect("relative curation path"),
            rating: yield_library::sample_sources::Rating::KEEP_1,
        };
        let pause = test_gate.pause_next();
        service
            .submit(CatalogCommand::ApplyCuration {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                root_identity: snapshot.root_identity.clone(),
                request_id: 502,
                updates: vec![update.clone()],
            })
            .expect("curation admission");
        service
            .submit(CatalogCommand::Remove {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
            })
            .expect("remove admission");
        assert!(matches!(
            service.submit(CatalogCommand::ApplyCuration {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                root_identity: snapshot.root_identity.clone(),
                request_id: 503,
                updates: vec![update],
            }),
            Err(CatalogSubmitError::InvalidCurationRequest(
                CatalogCurationRequestError::Inactive { .. }
            ))
        ));
        pause.release();

        let first = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::CurationCommitted {
                    request_id: 502,
                    ..
                }
            )
        });
        assert!(matches!(first, CatalogEvent::CurationCommitted { .. }));
        assert!(matches!(
            receive_until(&service, |event| {
                matches!(event, CatalogEvent::Removed { .. })
            }),
            CatalogEvent::Removed { .. }
        ));
        service.shutdown();
        let database = SourceDatabase::open_for_catalog_with_profile_guard(
            fixture.root.path(),
            &fixture.guard,
            catalog_profile_child(&source_id),
        )
        .expect("reopen committed source database");
        let metadata = database
            .browser_metadata_snapshot()
            .expect("read committed curation metadata");
        assert_eq!(metadata.revision, snapshot.committed_revision + 1);
        assert_eq!(metadata.files[0].rating.val(), 1);
    }

    #[test]
    fn curation_before_register_replacement_commits_against_old_binding() {
        let fixture = Fixture::new("catalog-curation-register-replacement");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let replacement_root = tempfile::tempdir().expect("replacement source root");
        let source_id = SourceId::from_string("source-curation-register-replacement");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let path = RootRelativePath::try_from_path(PathBuf::from("one.wav"))
            .expect("relative curation path");
        let pause = test_gate.pause_next();
        service
            .submit(CatalogCommand::ApplyCuration {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                root_identity: snapshot.root_identity.clone(),
                request_id: 509,
                updates: vec![SourceCurationUpdate::SetRating {
                    path,
                    rating: yield_library::sample_sources::Rating::KEEP_1,
                }],
            })
            .expect("curation admission");
        service
            .submit(CatalogCommand::Register {
                source_id: source_id.clone(),
                canonical_root: replacement_root.path().to_path_buf(),
                lifecycle_generation: 2,
            })
            .expect("replacement registration admission");
        {
            let admission = service.admission.lock().expect("admission lock");
            assert_eq!(
                admission
                    .sources
                    .get(&source_id)
                    .expect("replacement admission")
                    .lifecycle_generation,
                2
            );
        }
        pause.release();

        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::CurationCommitted {
                    request_id: 509,
                    ..
                }
            )
        });
        assert!(matches!(event, CatalogEvent::CurationCommitted { .. }));
        assert!(matches!(
            receive_until(&service, |event| {
                matches!(
                    event,
                    CatalogEvent::Registered {
                        lifecycle_generation: 2,
                        ..
                    }
                )
            }),
            CatalogEvent::Registered {
                lifecycle_generation: 2,
                ..
            }
        ));
        service.shutdown();

        let database = SourceDatabase::open_for_catalog_with_profile_guard(
            replacement_root.path(),
            &fixture.guard,
            catalog_profile_child(&source_id),
        )
        .expect("reopen replacement source database");
        let metadata = database
            .browser_metadata_snapshot()
            .expect("read old binding curation metadata");
        assert_eq!(metadata.revision, snapshot.committed_revision + 1);
        assert_eq!(metadata.files[0].rating.val(), 1);
    }

    #[test]
    fn curation_is_terminal_snapshot_unavailable_before_first_audit() {
        let fixture = Fixture::new("catalog-curation-pre-snapshot");
        let source_id = SourceId::from_string("source-curation-pre-snapshot");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        service
            .submit(CatalogCommand::Register {
                source_id: source_id.clone(),
                canonical_root: fixture.root.path().to_path_buf(),
                lifecycle_generation: 1,
            })
            .expect("register");
        let root_identity = source_root_identity(fixture.root.path()).expect("root identity");
        service
            .submit(CatalogCommand::ApplyCuration {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: 0,
                root_identity,
                request_id: 504,
                updates: vec![SourceCurationUpdate::SetRating {
                    path: RootRelativePath::try_from_path(PathBuf::from("one.wav"))
                        .expect("relative curation path"),
                    rating: yield_library::sample_sources::Rating::KEEP_1,
                }],
            })
            .expect("pre-snapshot curation admission");

        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::CurationFailed {
                    request_id: 504,
                    ..
                }
            )
        });
        assert!(matches!(
            event,
            CatalogEvent::CurationFailed {
                error: CatalogError::SnapshotUnavailable,
                ..
            }
        ));
        service.shutdown();
    }

    #[test]
    fn curation_same_revision_conflict_has_one_commit_and_one_terminal_stale_failure() {
        let fixture = Fixture::new("catalog-curation-conflict");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-curation-conflict");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let update = SourceCurationUpdate::SetRating {
            path: RootRelativePath::try_from_path(PathBuf::from("one.wav"))
                .expect("relative curation path"),
            rating: yield_library::sample_sources::Rating::KEEP_1,
        };
        for request_id in [505, 506] {
            service
                .submit(CatalogCommand::ApplyCuration {
                    source_id: source_id.clone(),
                    lifecycle_generation: 1,
                    expected_revision: snapshot.committed_revision,
                    root_identity: snapshot.root_identity.clone(),
                    request_id,
                    updates: vec![update.clone()],
                })
                .expect("curation admission");
        }
        let first = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::CurationCommitted {
                    request_id: 505,
                    ..
                } | CatalogEvent::CurationFailed {
                    request_id: 505,
                    ..
                }
            )
        });
        let second = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::CurationCommitted {
                    request_id: 506,
                    ..
                } | CatalogEvent::CurationFailed {
                    request_id: 506,
                    ..
                }
            )
        });
        assert!(matches!(first, CatalogEvent::CurationCommitted { .. }));
        assert!(matches!(
            second,
            CatalogEvent::CurationFailed {
                error: CatalogError::StaleRevision { .. },
                ..
            }
        ));
        service.shutdown();
    }

    #[cfg(unix)]
    #[test]
    fn curation_root_replacement_fails_before_mutation() {
        let fixture = Fixture::new("catalog-curation-root-replacement");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-curation-root-replacement");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let old_root = fixture.root.path().to_path_buf();
        let displaced = old_root.with_extension("moved");
        std::fs::rename(&old_root, &displaced).expect("displace source root");
        std::fs::create_dir(&old_root).expect("replace source root");
        service
            .submit(CatalogCommand::ApplyCuration {
                source_id,
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                root_identity: snapshot.root_identity,
                request_id: 507,
                updates: vec![SourceCurationUpdate::SetRating {
                    path: RootRelativePath::try_from_path(PathBuf::from("one.wav"))
                        .expect("relative curation path"),
                    rating: yield_library::sample_sources::Rating::KEEP_1,
                }],
            })
            .expect("curation admission");
        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::CurationFailed {
                    request_id: 507,
                    ..
                }
            )
        });
        assert!(matches!(
            event,
            CatalogEvent::CurationFailed {
                error: CatalogError::StaleRootGeneration { .. },
                ..
            }
        ));
        service.shutdown();
    }

    #[test]
    fn shutdown_drains_admitted_curation_before_closed() {
        let fixture = Fixture::new("catalog-curation-shutdown");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-curation-shutdown");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let pause = test_gate.pause_next();
        service
            .submit(CatalogCommand::ApplyCuration {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                root_identity: snapshot.root_identity,
                request_id: 508,
                updates: vec![SourceCurationUpdate::SetRating {
                    path: RootRelativePath::try_from_path(PathBuf::from("one.wav"))
                        .expect("relative curation path"),
                    rating: yield_library::sample_sources::Rating::KEEP_3,
                }],
            })
            .expect("curation admission");
        let service = Arc::new(service);
        let shutdown_service = Arc::clone(&service);
        let shutdown_thread = thread::spawn(move || shutdown_service.shutdown());
        while !admission_state(&service.admission, |state| state.shutdown) {
            thread::yield_now();
        }
        pause.release();
        shutdown_thread.join().expect("catalog shutdown");

        let mut seen_commit = false;
        let mut seen_closed = false;
        while let Ok(event) = service.try_recv_event() {
            match event {
                CatalogEvent::CurationCommitted {
                    request_id: 508, ..
                } => {
                    assert!(!seen_closed);
                    seen_commit = true;
                }
                CatalogEvent::Closed => {
                    assert!(seen_commit);
                    seen_closed = true;
                }
                _ => {}
            }
        }
        assert!(seen_commit);
        assert!(seen_closed);
        let database = SourceDatabase::open_for_catalog_with_profile_guard(
            fixture.root.path(),
            &fixture.guard,
            catalog_profile_child(&source_id),
        )
        .expect("reopen committed source database");
        assert_eq!(
            database.get_revision().expect("committed source revision"),
            snapshot.committed_revision + 1
        );
    }

    #[test]
    fn shutdown_drains_full_durable_curation_queue_without_a_sentinel() {
        let fixture = Fixture::new("catalog-curation-shutdown-full-queue");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-curation-shutdown-full-queue");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let path = RootRelativePath::try_from_path(PathBuf::from("one.wav"))
            .expect("relative curation path");
        let pause = test_gate.pause_next();
        for index in 0..COMMAND_CAPACITY {
            service
                .submit(CatalogCommand::ApplyCuration {
                    source_id: source_id.clone(),
                    lifecycle_generation: 1,
                    expected_revision: snapshot.committed_revision + index as u64,
                    root_identity: snapshot.root_identity.clone(),
                    request_id: 600 + index as u64,
                    updates: vec![SourceCurationUpdate::SetRating {
                        path: path.clone(),
                        rating: yield_library::sample_sources::Rating::KEEP_1,
                    }],
                })
                .expect("admit queued curation");
        }
        assert_eq!(
            service.submit(CatalogCommand::ApplyCuration {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision + COMMAND_CAPACITY as u64,
                root_identity: snapshot.root_identity.clone(),
                request_id: 700,
                updates: vec![SourceCurationUpdate::SetRating {
                    path,
                    rating: yield_library::sample_sources::Rating::KEEP_1,
                }],
            }),
            Err(CatalogSubmitError::Full)
        );

        let service = Arc::new(service);
        let shutdown_service = Arc::clone(&service);
        let shutdown_thread = thread::spawn(move || shutdown_service.shutdown());
        while !admission_state(&service.admission, |state| state.shutdown) {
            thread::yield_now();
        }
        pause.release();
        shutdown_thread.join().expect("catalog shutdown");

        let mut committed_revisions = Vec::new();
        let mut seen_closed = false;
        while let Ok(event) = service.try_recv_event() {
            match event {
                CatalogEvent::CurationCommitted { receipt, .. } => {
                    assert!(!seen_closed);
                    committed_revisions.push(receipt.source_revision());
                }
                CatalogEvent::Closed => {
                    assert!(!seen_closed);
                    seen_closed = true;
                }
                event => panic!("unexpected shutdown event: {event:?}"),
            }
        }
        assert!(seen_closed);
        assert_eq!(committed_revisions.len(), COMMAND_CAPACITY);
        assert_eq!(
            committed_revisions,
            (snapshot.committed_revision + 1
                ..=snapshot.committed_revision + COMMAND_CAPACITY as u64)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            service
                .admission
                .lock()
                .expect("admission lock")
                .event_budget,
            0
        );

        let database = SourceDatabase::open_for_catalog_with_profile_guard(
            fixture.root.path(),
            &fixture.guard,
            catalog_profile_child(&source_id),
        )
        .expect("reopen committed source database");
        assert_eq!(
            database.get_revision().expect("committed source revision"),
            snapshot.committed_revision + COMMAND_CAPACITY as u64
        );
    }

    #[test]
    fn curation_operation_commits_serial_batches_and_chains_only_after_full_success() {
        let fixture = Fixture::new("catalog-curation-operation-chain");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-curation-operation-chain");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let path = RootRelativePath::try_from_path(PathBuf::from("one.wav"))
            .expect("relative curation path");
        let collection =
            yield_library::sample_sources::SampleCollection::new(0).expect("collection slot");

        service
            .submit(curation_operation(
                &source_id,
                1,
                &snapshot.root_identity,
                800,
                SourceCurationOperationFence::ExactRevision(snapshot.committed_revision),
                vec![
                    vec![SourceCurationUpdate::SetLastPlayedAt {
                        path: path.clone(),
                        played_at: Some(1_800_000_000),
                    }],
                    vec![
                        SourceCurationUpdate::SetRating {
                            path: path.clone(),
                            rating: yield_library::sample_sources::Rating::KEEP_1,
                        },
                        SourceCurationUpdate::SetLocked {
                            path: path.clone(),
                            locked: true,
                        },
                        SourceCurationUpdate::AddCollection { path, collection },
                    ],
                ],
            ))
            .expect("compound curation admission");

        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::CurationOperationCompleted {
                    request_id: 800,
                    ..
                }
            )
        });
        let CatalogEvent::CurationOperationCompleted { outcome, .. } = event else {
            unreachable!();
        };
        assert!(outcome.is_success());
        assert_eq!(
            outcome.initial_revision(),
            Some(snapshot.committed_revision)
        );
        assert_eq!(
            outcome.final_revision(),
            Some(snapshot.committed_revision + 2)
        );
        assert_eq!(outcome.committed_batches().len(), 2);
        assert_eq!(
            outcome.committed_batches()[0].source_revision(),
            snapshot.committed_revision + 1
        );
        assert_eq!(
            outcome.committed_batches()[1].source_revision(),
            snapshot.committed_revision + 2
        );

        service
            .submit(curation_operation(
                &source_id,
                1,
                &snapshot.root_identity,
                801,
                SourceCurationOperationFence::AfterOperation { request_id: 800 },
                vec![vec![
                    SourceCurationUpdate::RemoveCollection {
                        path: RootRelativePath::try_from_path(PathBuf::from("one.wav"))
                            .expect("relative curation path"),
                        collection,
                    },
                    SourceCurationUpdate::SetRating {
                        path: RootRelativePath::try_from_path(PathBuf::from("one.wav"))
                            .expect("relative curation path"),
                        rating: yield_library::sample_sources::Rating::KEEP_3,
                    },
                ]],
            ))
            .expect("successor curation admission");
        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::CurationOperationCompleted {
                    request_id: 801,
                    ..
                }
            )
        });
        let CatalogEvent::CurationOperationCompleted { outcome, .. } = event else {
            unreachable!();
        };
        assert!(outcome.is_success());
        assert_eq!(
            outcome.initial_revision(),
            Some(snapshot.committed_revision + 2)
        );
        assert_eq!(
            outcome.final_revision(),
            Some(snapshot.committed_revision + 3)
        );
        assert_eq!(outcome.committed_batches().len(), 1);
        assert!(outcome.committed_batches()[0].files()[0].locked);
        assert_eq!(
            outcome.committed_batches()[0].files()[0].rating,
            yield_library::sample_sources::Rating::KEEP_3
        );
        assert_eq!(
            outcome.committed_batches()[0].files()[0].last_played_at,
            Some(1_800_000_000)
        );
        assert!(
            outcome.committed_batches()[0].files()[0]
                .collections
                .is_empty()
        );
        service.shutdown();
    }

    #[test]
    fn curation_operation_fifo_chain_survives_before_any_event_is_drained() {
        let fixture = Fixture::new("catalog-curation-operation-fifo");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-curation-operation-fifo");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let path = RootRelativePath::try_from_path(PathBuf::from("one.wav"))
            .expect("relative curation path");
        let pause = test_gate.pause_next();

        service
            .submit(curation_operation(
                &source_id,
                1,
                &snapshot.root_identity,
                1_100,
                SourceCurationOperationFence::ExactRevision(snapshot.committed_revision),
                vec![vec![SourceCurationUpdate::SetRating {
                    path: path.clone(),
                    rating: yield_library::sample_sources::Rating::KEEP_1,
                }]],
            ))
            .expect("first operation admission");
        service
            .submit(curation_operation(
                &source_id,
                1,
                &snapshot.root_identity,
                1_101,
                SourceCurationOperationFence::AfterOperation { request_id: 1_100 },
                vec![vec![SourceCurationUpdate::SetLocked { path, locked: true }]],
            ))
            .expect("successor operation admission");
        pause.release();

        let first = receive_curation_operation(&service, 1_100);
        assert!(first.is_success());
        assert_eq!(first.initial_revision(), Some(snapshot.committed_revision));
        assert_eq!(
            first.final_revision(),
            Some(snapshot.committed_revision + 1)
        );
        let second = receive_curation_operation(&service, 1_101);
        assert!(second.is_success());
        assert_eq!(
            second.initial_revision(),
            Some(snapshot.committed_revision + 1)
        );
        assert_eq!(
            second.final_revision(),
            Some(snapshot.committed_revision + 2)
        );
        service.shutdown();
    }

    #[test]
    fn curation_operation_partial_failure_breaks_successor_chain_without_rebasing() {
        let fixture = Fixture::new("catalog-curation-operation-partial");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-curation-operation-partial");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let valid_path = RootRelativePath::try_from_path(PathBuf::from("one.wav"))
            .expect("relative curation path");

        service
            .submit(curation_operation(
                &source_id,
                1,
                &snapshot.root_identity,
                900,
                SourceCurationOperationFence::ExactRevision(snapshot.committed_revision),
                vec![
                    vec![SourceCurationUpdate::SetRating {
                        path: valid_path.clone(),
                        rating: yield_library::sample_sources::Rating::KEEP_1,
                    }],
                    vec![SourceCurationUpdate::SetRating {
                        path: RootRelativePath::try_from_path(PathBuf::from("missing.wav"))
                            .expect("relative missing path"),
                        rating: yield_library::sample_sources::Rating::KEEP_3,
                    }],
                ],
            ))
            .expect("partial operation admission");
        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::CurationOperationCompleted {
                    request_id: 900,
                    ..
                }
            )
        });
        let CatalogEvent::CurationOperationCompleted { outcome, .. } = event else {
            unreachable!();
        };
        assert!(!outcome.is_success());
        assert_eq!(
            outcome.initial_revision(),
            Some(snapshot.committed_revision)
        );
        assert_eq!(
            outcome.final_revision(),
            Some(snapshot.committed_revision + 1)
        );
        assert_eq!(outcome.committed_batches().len(), 1);
        assert_eq!(outcome.failure().expect("failed batch").batch_index(), 1);

        service
            .submit(curation_operation(
                &source_id,
                1,
                &snapshot.root_identity,
                901,
                SourceCurationOperationFence::AfterOperation { request_id: 900 },
                vec![vec![SourceCurationUpdate::SetRating {
                    path: valid_path,
                    rating: yield_library::sample_sources::Rating::KEEP_3,
                }]],
            ))
            .expect("successor admission");
        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::CurationOperationCompleted {
                    request_id: 901,
                    ..
                }
            )
        });
        let CatalogEvent::CurationOperationCompleted { outcome, .. } = event else {
            unreachable!();
        };
        assert!(!outcome.is_success());
        assert_eq!(outcome.initial_revision(), None);
        assert_eq!(outcome.final_revision(), None);
        assert!(outcome.committed_batches().is_empty());
        assert!(matches!(
            outcome.failure().expect("predecessor failure").error(),
            CatalogError::CurationPredecessorUnavailable {
                request_id: 900,
                ..
            }
        ));

        let expected_prefix_revision = snapshot.committed_revision + 1;
        service
            .submit(CatalogCommand::ReadSnapshot {
                source_id,
                expected_revision: Some(expected_prefix_revision),
            })
            .expect("read committed prefix");
        let event = receive_until(&service, |event| {
            matches!(event, CatalogEvent::SnapshotReady { .. })
        });
        let CatalogEvent::SnapshotReady { snapshot } = event else {
            unreachable!();
        };
        assert_eq!(snapshot.committed_revision, expected_prefix_revision);
        assert_eq!(
            snapshot
                .curation_metadata
                .get(Path::new("one.wav"))
                .expect("prefix metadata")
                .rating
                .val(),
            1
        );
        service.shutdown();
    }

    #[test]
    fn curation_operation_rejects_nonlatest_and_unrelated_revision_without_rebasing() {
        let fixture = Fixture::new("catalog-curation-operation-fences");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-curation-operation-fences");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let path = RootRelativePath::try_from_path(PathBuf::from("one.wav"))
            .expect("relative curation path");

        service
            .submit(curation_operation(
                &source_id,
                1,
                &snapshot.root_identity,
                1_100,
                SourceCurationOperationFence::ExactRevision(snapshot.committed_revision),
                vec![vec![SourceCurationUpdate::SetRating {
                    path: path.clone(),
                    rating: yield_library::sample_sources::Rating::KEEP_1,
                }]],
            ))
            .expect("first operation admission");
        assert!(receive_curation_operation(&service, 1_100).is_success());

        service
            .submit(curation_operation(
                &source_id,
                1,
                &snapshot.root_identity,
                1_101,
                SourceCurationOperationFence::AfterOperation { request_id: 1_100 },
                vec![vec![SourceCurationUpdate::SetLocked {
                    path: path.clone(),
                    locked: true,
                }]],
            ))
            .expect("second operation admission");
        assert!(receive_curation_operation(&service, 1_101).is_success());

        service
            .submit(curation_operation(
                &source_id,
                1,
                &snapshot.root_identity,
                1_102,
                SourceCurationOperationFence::AfterOperation { request_id: 1_100 },
                vec![vec![SourceCurationUpdate::SetRating {
                    path: path.clone(),
                    rating: yield_library::sample_sources::Rating::KEEP_3,
                }]],
            ))
            .expect("nonlatest predecessor admission");
        let nonlatest = receive_curation_operation(&service, 1_102);
        assert!(!nonlatest.is_success());
        assert!(nonlatest.committed_batches().is_empty());
        assert_eq!(nonlatest.initial_revision(), None);
        assert!(matches!(
            nonlatest.failure().expect("nonlatest failure").error(),
            CatalogError::CurationPredecessorUnavailable {
                request_id: 1_100,
                ..
            }
        ));

        let second_revision = snapshot.committed_revision + 2;
        service
            .submit(curation_operation(
                &source_id,
                1,
                &snapshot.root_identity,
                1_103,
                SourceCurationOperationFence::ExactRevision(second_revision),
                vec![vec![SourceCurationUpdate::SetLocked {
                    path: path.clone(),
                    locked: false,
                }]],
            ))
            .expect("new exact operation admission");
        assert!(receive_curation_operation(&service, 1_103).is_success());

        service
            .submit(CatalogCommand::ApplyCuration {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision + 3,
                root_identity: snapshot.root_identity.clone(),
                request_id: 1_104,
                updates: vec![SourceCurationUpdate::SetRating {
                    path: path.clone(),
                    rating: yield_library::sample_sources::Rating::KEEP_3,
                }],
            })
            .expect("unrelated curation admission");
        assert!(matches!(
            receive_until(&service, |event| {
                matches!(
                    event,
                    CatalogEvent::CurationCommitted {
                        request_id: 1_104,
                        ..
                    }
                )
            }),
            CatalogEvent::CurationCommitted { .. }
        ));

        service
            .submit(curation_operation(
                &source_id,
                1,
                &snapshot.root_identity,
                1_105,
                SourceCurationOperationFence::AfterOperation { request_id: 1_103 },
                vec![vec![SourceCurationUpdate::SetLocked {
                    path: path.clone(),
                    locked: true,
                }]],
            ))
            .expect("post-independent-writer admission");
        let after_unrelated = receive_curation_operation(&service, 1_105);
        assert!(!after_unrelated.is_success());
        assert!(after_unrelated.committed_batches().is_empty());
        assert!(matches!(
            after_unrelated
                .failure()
                .expect("independent writer failure")
                .error(),
            CatalogError::CurationPredecessorUnavailable {
                request_id: 1_103,
                ..
            }
        ));

        service
            .submit(curation_operation(
                &source_id,
                1,
                &snapshot.root_identity,
                1_106,
                SourceCurationOperationFence::ExactRevision(snapshot.committed_revision),
                vec![vec![SourceCurationUpdate::SetRating {
                    path,
                    rating: yield_library::sample_sources::Rating::KEEP_1,
                }]],
            ))
            .expect("stale exact operation admission");
        let stale = receive_curation_operation(&service, 1_106);
        assert!(!stale.is_success());
        assert_eq!(stale.initial_revision(), Some(snapshot.committed_revision));
        assert_eq!(stale.final_revision(), Some(snapshot.committed_revision));
        assert!(stale.committed_batches().is_empty());
        assert_eq!(
            stale.failure().expect("stale exact failure").batch_index(),
            0
        );
        assert!(matches!(
            stale.failure().expect("stale exact failure").error(),
            CatalogError::StaleRevision {
                expected,
                actual
            } if *expected == snapshot.committed_revision
                && *actual == snapshot.committed_revision + 4
        ));
        service.shutdown();
    }

    #[test]
    fn curation_operation_lifecycle_replacement_fails_without_rebasing() {
        let fixture = Fixture::new("catalog-curation-operation-replacement");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let replacement_root = tempfile::tempdir().expect("replacement source root");
        let source_id = SourceId::from_string("source-curation-operation-replacement");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        service
            .submit(CatalogCommand::Register {
                source_id: source_id.clone(),
                canonical_root: replacement_root.path().to_path_buf(),
                lifecycle_generation: 2,
            })
            .expect("replacement registration admission");
        assert!(matches!(
            receive_until(&service, |event| {
                matches!(
                    event,
                    CatalogEvent::Registered {
                        source_id: registered,
                        lifecycle_generation: 2,
                    } if registered == &source_id
                )
            }),
            CatalogEvent::Registered {
                lifecycle_generation: 2,
                ..
            }
        ));

        let path = RootRelativePath::try_from_path(PathBuf::from("one.wav"))
            .expect("relative curation path");
        service
            .submit(curation_operation(
                &source_id,
                2,
                &snapshot.root_identity,
                1_200,
                SourceCurationOperationFence::ExactRevision(snapshot.committed_revision),
                vec![vec![SourceCurationUpdate::SetRating {
                    path,
                    rating: yield_library::sample_sources::Rating::KEEP_3,
                }]],
            ))
            .expect("replacement operation admission");
        let outcome = receive_curation_operation(&service, 1_200);
        assert!(!outcome.is_success());
        assert_eq!(
            outcome.initial_revision(),
            Some(snapshot.committed_revision)
        );
        assert_eq!(outcome.final_revision(), Some(snapshot.committed_revision));
        assert!(outcome.committed_batches().is_empty());
        assert!(matches!(
            outcome.failure().expect("replacement failure").error(),
            CatalogError::SnapshotUnavailable
        ));
        service.shutdown();
        let database = SourceDatabase::open_for_catalog_with_profile_guard(
            replacement_root.path(),
            &fixture.guard,
            catalog_profile_child(&source_id),
        )
        .expect("reopen replacement database");
        assert_eq!(
            database.get_revision().expect("replacement revision"),
            snapshot.committed_revision
        );
    }

    #[test]
    fn curation_operation_admission_is_bounded_and_payload_credit_is_released() {
        let fixture = Fixture::new("catalog-curation-operation-admission");
        let source_id = SourceId::from_string("source-curation-operation-admission");
        let root_identity = source_root_identity(fixture.root.path()).expect("root identity");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let path = RootRelativePath::try_from_path(PathBuf::from("one.wav"))
            .expect("relative curation path");
        let update = SourceCurationUpdate::SetRating {
            path,
            rating: yield_library::sample_sources::Rating::KEEP_1,
        };
        assert!(matches!(
            service.submit(curation_operation(
                &source_id,
                1,
                &root_identity,
                1,
                SourceCurationOperationFence::ExactRevision(0),
                Vec::new(),
            )),
            Err(CatalogSubmitError::InvalidCurationRequest(
                CatalogCurationRequestError::Empty
            ))
        ));
        let too_many_batches = (0..=MAX_CURATION_OPERATION_BATCHES)
            .map(|_| vec![update.clone()])
            .collect();
        assert!(matches!(
            service.submit(curation_operation(
                &source_id,
                1,
                &root_identity,
                2,
                SourceCurationOperationFence::ExactRevision(0),
                too_many_batches,
            )),
            Err(CatalogSubmitError::InvalidCurationRequest(
                CatalogCurationRequestError::TooManyOperationBatches { .. }
            ))
        ));

        let pause = test_gate.pause_next();
        service
            .submit(CatalogCommand::Register {
                source_id: source_id.clone(),
                canonical_root: fixture.root.path().to_path_buf(),
                lifecycle_generation: 1,
            })
            .expect("register admission");
        service
            .submit(curation_operation(
                &source_id,
                1,
                &root_identity,
                3,
                SourceCurationOperationFence::ExactRevision(0),
                vec![vec![update]],
            ))
            .expect("bounded operation admission");
        assert!(
            service
                .admission
                .lock()
                .expect("admission lock")
                .curation_payload_bytes
                > 0
        );
        assert_eq!(
            service
                .admission
                .lock()
                .expect("admission lock")
                .curation_update_count,
            1
        );
        pause.release();
        assert!(matches!(
            receive_until(&service, |event| {
                matches!(
                    event,
                    CatalogEvent::CurationOperationCompleted { request_id: 3, .. }
                )
            }),
            CatalogEvent::CurationOperationCompleted { .. }
        ));
        assert_eq!(
            service
                .admission
                .lock()
                .expect("admission lock")
                .curation_payload_bytes,
            0
        );
        assert_eq!(
            service
                .admission
                .lock()
                .expect("admission lock")
                .curation_update_count,
            0
        );
        service.shutdown();
    }

    #[test]
    fn curation_operation_tag_payload_credit_releases_after_terminal_receipt() {
        let fixture = Fixture::new("catalog-curation-operation-tag-credit");
        let source_id = SourceId::from_string("source-curation-operation-tag-credit");
        let root_identity = source_root_identity(fixture.root.path()).expect("root identity");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let path = RootRelativePath::try_from_path(PathBuf::from("one.wav"))
            .expect("relative curation path");
        let batches = vec![vec![SourceCurationUpdate::AddTag {
            path,
            label: String::from("loop"),
        }]];
        let expected_payload = curation::operation_payload_bytes(&root_identity, &batches);
        let pause = test_gate.pause_next();
        service
            .submit(CatalogCommand::Register {
                source_id: source_id.clone(),
                canonical_root: fixture.root.path().to_path_buf(),
                lifecycle_generation: 1,
            })
            .expect("register admission");
        service
            .submit(curation_operation(
                &source_id,
                1,
                &root_identity,
                4,
                SourceCurationOperationFence::ExactRevision(0),
                batches,
            ))
            .expect("tag operation admission");
        {
            let admission = service.admission.lock().expect("admission lock");
            assert_eq!(admission.curation_payload_bytes, expected_payload);
            assert_eq!(admission.curation_update_count, 1);
        }
        pause.release();
        let outcome = receive_curation_operation(&service, 4);
        assert!(!outcome.is_success());
        {
            let admission = service.admission.lock().expect("admission lock");
            assert_eq!(admission.curation_payload_bytes, 0);
            assert_eq!(admission.curation_update_count, 0);
        }
        service.shutdown();
    }

    #[test]
    fn curation_operation_aggregate_quotas_release_after_multiple_operations() {
        let fixture = Fixture::new("catalog-curation-operation-aggregate-quotas");
        let source_id = SourceId::from_string("source-curation-operation-aggregate-quotas");
        let root_identity = source_root_identity(fixture.root.path()).expect("root identity");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let short_path =
            RootRelativePath::try_from_path(PathBuf::from("one.wav")).expect("short curation path");
        let half_update_batches =
            repeated_rating_batches(MAX_CURATION_OPERATION_UPDATES / 2, &short_path);
        let pause = test_gate.pause_next();
        service
            .submit(CatalogCommand::Register {
                source_id: source_id.clone(),
                canonical_root: fixture.root.path().to_path_buf(),
                lifecycle_generation: 1,
            })
            .expect("register admission");
        service
            .submit(curation_operation(
                &source_id,
                1,
                &root_identity,
                1_200,
                SourceCurationOperationFence::ExactRevision(0),
                half_update_batches.clone(),
            ))
            .expect("first aggregate update operation admission");
        service
            .submit(curation_operation(
                &source_id,
                1,
                &root_identity,
                1_201,
                SourceCurationOperationFence::ExactRevision(0),
                half_update_batches,
            ))
            .expect("second aggregate update operation admission");
        let one_update = vec![vec![SourceCurationUpdate::SetRating {
            path: short_path.clone(),
            rating: yield_library::sample_sources::Rating::KEEP_1,
        }]];
        assert_eq!(
            service.submit(curation_operation(
                &source_id,
                1,
                &root_identity,
                1_202,
                SourceCurationOperationFence::ExactRevision(0),
                one_update,
            )),
            Err(CatalogSubmitError::Full)
        );
        assert_eq!(
            service
                .admission
                .lock()
                .expect("admission lock")
                .curation_update_count,
            MAX_CURATION_OPERATION_UPDATES
        );
        pause.release();

        assert!(!receive_curation_operation(&service, 1_200).is_success());
        assert!(!receive_curation_operation(&service, 1_201).is_success());
        {
            let admission = service.admission.lock().expect("admission lock");
            assert_eq!(admission.curation_update_count, 0);
            assert_eq!(admission.curation_payload_bytes, 0);
        }

        let long_path = RootRelativePath::try_from_path(PathBuf::from("x".repeat(512)))
            .expect("long curation path");
        let long_batches = repeated_rating_batches(MAX_CURATION_OPERATION_UPDATES / 4, &long_path);
        let pause = test_gate.pause_next();
        service
            .submit(curation_operation(
                &source_id,
                1,
                &root_identity,
                1_300,
                SourceCurationOperationFence::ExactRevision(0),
                long_batches.clone(),
            ))
            .expect("first aggregate byte operation admission");
        {
            let admission = service.admission.lock().expect("admission lock");
            assert!(admission.curation_payload_bytes > MAX_CURATION_OPERATION_RECEIPT_BYTES / 2);
            assert_eq!(
                admission.curation_update_count,
                MAX_CURATION_OPERATION_UPDATES / 4
            );
        }
        assert_eq!(
            service.submit(curation_operation(
                &source_id,
                1,
                &root_identity,
                1_301,
                SourceCurationOperationFence::ExactRevision(0),
                long_batches.clone(),
            )),
            Err(CatalogSubmitError::Full)
        );
        pause.release();
        assert!(!receive_curation_operation(&service, 1_300).is_success());
        {
            let admission = service.admission.lock().expect("admission lock");
            assert_eq!(admission.curation_update_count, 0);
            assert_eq!(admission.curation_payload_bytes, 0);
        }

        service
            .submit(curation_operation(
                &source_id,
                1,
                &root_identity,
                1_301,
                SourceCurationOperationFence::ExactRevision(0),
                long_batches,
            ))
            .expect("aggregate byte operation re-admission");
        assert!(!receive_curation_operation(&service, 1_301).is_success());
        service.shutdown();
        let mut saw_closed = false;
        while let Ok(event) = service.try_recv_event() {
            if matches!(event, CatalogEvent::Closed) {
                saw_closed = true;
            }
        }
        assert!(saw_closed);
        let admission = service.admission.lock().expect("admission lock");
        assert_eq!(admission.event_budget, 0);
        assert_eq!(admission.curation_update_count, 0);
        assert_eq!(admission.curation_payload_bytes, 0);
    }

    #[test]
    fn shutdown_drains_admitted_curation_operation_before_closed() {
        let fixture = Fixture::new("catalog-curation-operation-shutdown");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-curation-operation-shutdown");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let pause = test_gate.pause_next();
        service
            .submit(curation_operation(
                &source_id,
                1,
                &snapshot.root_identity,
                950,
                SourceCurationOperationFence::ExactRevision(snapshot.committed_revision),
                vec![vec![SourceCurationUpdate::SetRating {
                    path: RootRelativePath::try_from_path(PathBuf::from("one.wav"))
                        .expect("relative curation path"),
                    rating: yield_library::sample_sources::Rating::KEEP_3,
                }]],
            ))
            .expect("operation admission");
        let service = Arc::new(service);
        let shutdown_service = Arc::clone(&service);
        let shutdown_thread = thread::spawn(move || shutdown_service.shutdown());
        while !admission_state(&service.admission, |state| state.shutdown) {
            thread::yield_now();
        }
        pause.release();
        shutdown_thread.join().expect("catalog shutdown");

        let mut saw_operation = false;
        let mut saw_closed = false;
        while let Ok(event) = service.try_recv_event() {
            match event {
                CatalogEvent::CurationOperationCompleted {
                    request_id: 950,
                    outcome,
                    ..
                } => {
                    assert!(!saw_closed);
                    assert!(outcome.is_success());
                    saw_operation = true;
                }
                CatalogEvent::Closed => {
                    assert!(saw_operation);
                    saw_closed = true;
                }
                event => panic!("unexpected shutdown event: {event:?}"),
            }
        }
        assert!(saw_operation);
        assert!(saw_closed);
        let database = SourceDatabase::open_for_catalog_with_profile_guard(
            fixture.root.path(),
            &fixture.guard,
            catalog_profile_child(&source_id),
        )
        .expect("reopen committed source database");
        assert_eq!(
            database.get_revision().expect("committed source revision"),
            snapshot.committed_revision + 1
        );
    }

    #[test]
    fn detached_watcher_hint_runs_debounced_authoritative_audit() {
        let fixture = Fixture::new("catalog-watcher-audit");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-watcher-audit");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let initial = register_and_audit(&service, fixture.root.path(), &source_id);

        write_test_wav(&fixture.root.path().join("two.wav"), 16_000, 4);
        assert!(test_gate.record_watcher_evidence(
            &source_id,
            1,
            WatchHintEvidence::DESCENDANT_CHANGED,
        ));
        let event = receive_until(&service, |event| {
            matches!(event, CatalogEvent::AuditCommitted { .. })
        });
        let CatalogEvent::AuditCommitted { snapshot } = event else {
            unreachable!();
        };
        assert_eq!(snapshot.lifecycle_generation, initial.lifecycle_generation);
        let paths = snapshot
            .manifest
            .iter()
            .map(|entry| entry.relative_path.as_path())
            .collect::<Vec<_>>();
        assert_eq!(paths, vec![Path::new("one.wav"), Path::new("two.wav")]);
        service.shutdown();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn native_watcher_restart_audits_one_external_change_through_source_owner() {
        let fixture = Fixture::new("catalog-native-watcher-restart-gap");
        let root = fs::canonicalize(fixture.root.path()).expect("canonical source root");
        write_test_wav(&root.join("before-restart.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-native-watcher-restart-gap");
        let test_gate = Arc::new(CatalogTestGate::new());
        let service = CatalogService::start_inner(
            &fixture.guard,
            Some(Arc::clone(&test_gate)),
            None,
            WatcherMode::Native,
        )
        .expect("production native catalog watcher service");
        let initial = register_and_audit(&service, &root, &source_id);
        assert!(
            initial
                .manifest
                .iter()
                .any(|entry| entry.relative_path == Path::new("before-restart.wav"))
        );

        // Let native events caused by registration/bootstrap settle before introducing the
        // injected backend failure. Preserve any resulting committed audit as the baseline.
        let mut baseline = initial;
        let settle_deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(
                Instant::now() < settle_deadline,
                "initial watcher did not settle"
            );
            match service.recv_event_timeout(Duration::from_millis(650)) {
                Ok(CatalogEvent::AuditCommitted { snapshot })
                    if snapshot.source_id == source_id
                        && snapshot.lifecycle_generation == baseline.lifecycle_generation =>
                {
                    assert!(snapshot.committed_revision >= baseline.committed_revision);
                    assert!(
                        snapshot
                            .manifest
                            .iter()
                            .any(|entry| entry.relative_path == Path::new("before-restart.wav"))
                    );
                    baseline = snapshot;
                }
                Ok(event) => panic!("unexpected event before watcher restart: {event:?}"),
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    panic!("catalog event stream closed before watcher restart")
                }
            }
        }

        // Drive the production backend-failure branch through its existing test signal. The
        // catalog closes that watcher, retries SourceWatcher::start, then performs its pending
        // conservative source audit before accepting the next filesystem mutation as current.
        assert!(test_gate.record_watcher_evidence(
            &source_id,
            baseline.lifecycle_generation,
            WatchHintEvidence::BACKEND_ERROR,
        ));
        let recovered = receive_until(&service, |event| {
            matches!(event, CatalogEvent::AuditCommitted { snapshot }
                if snapshot.source_id == source_id
                    && snapshot.lifecycle_generation == baseline.lifecycle_generation)
        });
        let CatalogEvent::AuditCommitted {
            snapshot: recovered,
        } = recovered
        else {
            unreachable!();
        };
        assert!(
            test_gate.watcher_install_count(&source_id, baseline.lifecycle_generation) >= 2,
            "recovery audit must follow a restarted native source watcher"
        );
        assert!(recovered.committed_revision >= baseline.committed_revision);
        assert!(
            recovered
                .manifest
                .iter()
                .any(|entry| entry.relative_path == Path::new("before-restart.wav"))
        );

        // Classify any late, independently delivered native hints from the restart itself before
        // adding the post-restart file. Each must still publish only the existing source state.
        let mut stable_recovery = recovered;
        let recovery_settle_deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(
                Instant::now() < recovery_settle_deadline,
                "native restart audits did not reach a quiet boundary"
            );
            match service.recv_event_timeout(Duration::from_millis(1_200)) {
                Ok(CatalogEvent::AuditCommitted { snapshot })
                    if snapshot.source_id == source_id
                        && snapshot.lifecycle_generation == baseline.lifecycle_generation =>
                {
                    assert!(snapshot.committed_revision >= stable_recovery.committed_revision);
                    assert!(
                        snapshot
                            .manifest
                            .iter()
                            .any(|entry| entry.relative_path == Path::new("before-restart.wav"))
                    );
                    assert!(
                        !snapshot
                            .manifest
                            .iter()
                            .any(|entry| entry.relative_path == Path::new("after-restart.wav"))
                    );
                    stable_recovery = snapshot;
                }
                Ok(event) => panic!("unexpected event while settling restart audits: {event:?}"),
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    panic!("catalog event stream closed while settling restart audits")
                }
            }
        }

        // This file is created only after the restart-recovery audit committed. It must be
        // observed by the newly installed native watcher and become one source-owner publication,
        // either a bounded replay delta or (if uncertainty requires it) an authoritative audit.
        write_test_wav(&root.join("after-restart.wav"), 16_000, 4);
        let mutation_deadline = Instant::now() + Duration::from_secs(5);
        let (converged_revision, was_authoritative_audit) =
            loop {
                assert!(
                    Instant::now() < mutation_deadline,
                    "external source change did not publish through the source owner"
                );
                match service.recv_event_timeout(Duration::from_millis(50)) {
                    Ok(CatalogEvent::ReplayCommitted {
                        source_id: actual_source,
                        lifecycle_generation,
                        root_identity: actual_root,
                        expected_revision,
                        receipt,
                        delta,
                    }) if actual_source == source_id => {
                        assert_eq!(lifecycle_generation, stable_recovery.lifecycle_generation);
                        assert_eq!(actual_root, stable_recovery.root_identity);
                        assert_eq!(expected_revision, stable_recovery.committed_revision);
                        assert_eq!(delta.revision, stable_recovery.committed_revision + 1);
                        assert_eq!(receipt.source_revision(), delta.revision);
                        assert_eq!(receipt.prior().source_id(), &source_id);
                        assert_eq!(
                            receipt.prior().root_identity(),
                            &stable_recovery.root_identity
                        );
                        assert_eq!(
                            receipt.prior().watcher_generation(),
                            WatcherGeneration::new(stable_recovery.lifecycle_generation)
                        );
                        assert_eq!(delta.touched_path_changes.len(), 1);
                        assert!(delta.touched_path_changes.iter().any(|(path, entry)| {
                            path == Path::new("after-restart.wav")
                                && entry.as_ref().is_some_and(|entry| entry.file_size == 52)
                        }));
                        assert!(delta.authoritative_snapshot.is_none());
                        break (delta.revision, false);
                    }
                    Ok(CatalogEvent::AuditCommitted { snapshot })
                        if snapshot.source_id == source_id
                            && snapshot.lifecycle_generation
                                == stable_recovery.lifecycle_generation =>
                    {
                        assert_eq!(snapshot.root_identity, stable_recovery.root_identity);
                        assert_eq!(
                            snapshot.committed_revision,
                            stable_recovery.committed_revision + 2,
                            "an uncertainty-driven audit publishes its manifest and completion"
                        );
                        assert!(snapshot.manifest.iter().any(|entry| {
                            entry.relative_path == Path::new("before-restart.wav")
                        }));
                        assert!(snapshot.manifest.iter().any(|entry| {
                            entry.relative_path == Path::new("after-restart.wav")
                                && entry.file_size == 52
                        }));
                        break (snapshot.committed_revision, true);
                    }
                    Ok(event) => panic!("unexpected event after external source change: {event:?}"),
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        panic!("catalog event stream closed before external change audit")
                    }
                }
            };
        // Exactly one selected source-owner publication is accepted above; an extra publication
        // remains a failure under the original quiet window.
        match service.recv_event_timeout(Duration::from_millis(650)) {
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            other => panic!("duplicate watcher publication after convergence: {other:?}"),
        }
        service.shutdown();

        let database = SourceDatabase::open_for_catalog_with_profile_guard(
            &root,
            &fixture.guard,
            catalog_profile_child(&source_id),
        )
        .expect("reopen source-owned catalog after watcher restart");
        assert_eq!(
            database.get_revision().expect("durable source revision"),
            converged_revision
        );
        let durable_files = database
            .list_files()
            .expect("durable source manifest after watcher restart");
        assert!(durable_files.iter().any(|entry| {
            entry.relative_path == Path::new("before-restart.wav") && entry.file_size == 52
        }));
        assert!(durable_files.iter().any(|entry| {
            entry.relative_path == Path::new("after-restart.wav") && entry.file_size == 52
        }));
        if was_authoritative_audit {
            assert_eq!(
                converged_revision,
                stable_recovery.committed_revision + 2,
                "the conservative audit path retains its two original manifest revisions"
            );
        } else {
            assert_eq!(
                converged_revision,
                stable_recovery.committed_revision + 1,
                "the ordinary owner-backed replay publishes exactly one revision"
            );
        }
    }

    #[test]
    fn failed_initial_audit_keeps_watcher_hints_pending_until_explicit_recovery() {
        let fixture = Fixture::new("catalog-watcher-initial-audit-retry");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-watcher-initial-audit-retry");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        service
            .submit(CatalogCommand::Register {
                source_id: source_id.clone(),
                canonical_root: fixture.root.path().to_path_buf(),
                lifecycle_generation: 1,
            })
            .expect("register source");
        let _ = receive_until(&service, |event| {
            matches!(event, CatalogEvent::Registered { .. })
        });

        let moved_root = fixture
            .root
            .path()
            .with_extension("temporarily-unavailable");
        fs::rename(fixture.root.path(), &moved_root).expect("hide source root");
        service
            .submit(CatalogCommand::RequestAudit {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
            })
            .expect("request initial audit");
        let failed = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::Failed {
                    operation: CatalogOperation::Audit,
                    ..
                }
            )
        });
        assert!(matches!(failed, CatalogEvent::Failed { .. }));
        fs::rename(&moved_root, fixture.root.path()).expect("restore source root");

        assert!(test_gate.record_watcher_evidence(
            &source_id,
            1,
            WatchHintEvidence::DESCENDANT_CHANGED,
        ));
        thread::sleep(Duration::from_millis(650));
        assert!(
            matches!(service.try_recv_event(), Err(TryRecvError::Empty)),
            "a failed initial audit must not let watcher hints publish an audit"
        );

        service
            .submit(CatalogCommand::RequestAudit {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
            })
            .expect("retry initial audit");
        assert!(matches!(
            receive_until(&service, |event| {
                matches!(event, CatalogEvent::AuditCommitted { .. })
            }),
            CatalogEvent::AuditCommitted { .. }
        ));
        service.shutdown();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn incomplete_watcher_audit_retains_last_snapshot_and_retries_after_unreadable_subtree() {
        use std::os::unix::fs::PermissionsExt;

        struct RestorePermissions {
            path: PathBuf,
            original: fs::Permissions,
        }
        impl Drop for RestorePermissions {
            fn drop(&mut self) {
                fs::set_permissions(&self.path, self.original.clone())
                    .expect("restore source permissions");
            }
        }

        let fixture = Fixture::new("catalog-watcher-incomplete-retry");
        let protected = fixture.root.path().join("protected");
        fs::create_dir(&protected).expect("protected source directory");
        write_test_wav(&protected.join("kick.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-watcher-incomplete-retry");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let initial = register_and_audit(&service, fixture.root.path(), &source_id);
        assert!(
            initial
                .manifest
                .iter()
                .any(|entry| entry.relative_path == Path::new("protected/kick.wav"))
        );

        fs::remove_file(protected.join("kick.wav")).expect("remove source sample");
        let permissions = RestorePermissions {
            path: protected.clone(),
            original: fs::metadata(&protected)
                .expect("directory metadata")
                .permissions(),
        };
        fs::set_permissions(&protected, fs::Permissions::from_mode(0))
            .expect("make subtree unreadable");
        assert!(test_gate.record_watcher_evidence(
            &source_id,
            1,
            WatchHintEvidence::DESCENDANT_CHANGED,
        ));

        let failed = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::Failed {
                    operation: CatalogOperation::Audit,
                    ..
                }
            )
        });
        assert!(matches!(
            failed,
            CatalogEvent::Failed {
                error: CatalogError::AuditIncomplete {
                    detail,
                    committed_revision: _,
                },
                ..
            } if detail.contains("retry required")
        ));
        drop(permissions);

        let recovered = receive_until(&service, |event| {
            matches!(event, CatalogEvent::AuditCommitted { .. })
        });
        let CatalogEvent::AuditCommitted { snapshot } = recovered else {
            unreachable!();
        };
        assert!(
            snapshot
                .manifest
                .iter()
                .all(|entry| entry.relative_path != Path::new("protected/kick.wav")),
            "the later complete audit must publish the real deletion"
        );
        service.shutdown();
    }

    #[test]
    fn unchanged_root_metadata_hint_does_not_trigger_audit() {
        let fixture = Fixture::new("catalog-watcher-root-ambiguity");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-watcher-root-ambiguity");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        register_and_audit(&service, fixture.root.path(), &source_id);

        assert!(test_gate.record_watcher_evidence(
            &source_id,
            1,
            WatchHintEvidence::ROOT_METADATA_AMBIGUOUS,
        ));
        thread::sleep(Duration::from_millis(550));
        assert!(matches!(service.try_recv_event(), Err(TryRecvError::Empty)));
        service.shutdown();
    }

    #[test]
    fn detached_finder_metadata_wake_does_not_trigger_audit() {
        let fixture = Fixture::new("catalog-watcher-finder-metadata");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-watcher-finder-metadata");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        register_and_audit(&service, fixture.root.path(), &source_id);

        assert!(
            test_gate.record_watcher_evidence(
                &source_id,
                1,
                WatchHintEvidence::FINDER_METADATA_CHANGED
                    .union(WatchHintEvidence::ROOT_METADATA_AMBIGUOUS),
            )
        );
        thread::sleep(Duration::from_millis(550));
        assert!(matches!(service.try_recv_event(), Err(TryRecvError::Empty)));
        service.shutdown();
    }

    #[test]
    fn removed_source_drops_watcher_signal_before_late_hint() {
        let fixture = Fixture::new("catalog-watcher-remove");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-watcher-remove");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        register_and_audit(&service, fixture.root.path(), &source_id);

        let pause = test_gate.pause_next();
        assert!(test_gate.record_watcher_evidence(
            &source_id,
            1,
            WatchHintEvidence::DESCENDANT_CHANGED,
        ));
        service
            .submit(CatalogCommand::Remove {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
            })
            .expect("remove admission");
        pause.release();
        let _ = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::Removed {
                    source_id: removed,
                    lifecycle_generation: 1,
                } if removed == &source_id
            )
        });
        assert!(!test_gate.record_watcher_evidence(
            &source_id,
            1,
            WatchHintEvidence::DESCENDANT_CHANGED,
        ));
        assert!(matches!(service.try_recv_event(), Err(TryRecvError::Empty)));
        service.shutdown();
    }

    #[test]
    fn watcher_hint_during_audit_is_retained_for_a_follow_up_audit() {
        let fixture = Fixture::new("catalog-watcher-during-audit");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-watcher-during-audit");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        register_and_audit(&service, fixture.root.path(), &source_id);

        let audit_pause = test_gate.arm_next_audit();
        assert!(test_gate.record_watcher_evidence(
            &source_id,
            1,
            WatchHintEvidence::DESCENDANT_CHANGED,
        ));
        audit_pause.wait_until_entered();
        assert!(test_gate.record_watcher_evidence(
            &source_id,
            1,
            WatchHintEvidence::DESCENDANT_CHANGED,
        ));
        audit_pause.release();

        let first = receive_until(&service, |event| {
            matches!(event, CatalogEvent::AuditCommitted { .. })
        });
        assert!(matches!(first, CatalogEvent::AuditCommitted { .. }));
        let second = receive_until(&service, |event| {
            matches!(event, CatalogEvent::AuditCommitted { .. })
        });
        assert!(matches!(second, CatalogEvent::AuditCommitted { .. }));
        service.shutdown();
    }

    #[test]
    fn watcher_hint_waits_for_event_budget_after_explicit_read() {
        let fixture = Fixture::new("catalog-watcher-event-budget");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-watcher-event-budget");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let initial = register_and_audit(&service, fixture.root.path(), &source_id);

        let boundary = test_gate.pause_next();
        write_test_wav(&fixture.root.path().join("two.wav"), 16_000, 4);
        assert!(test_gate.record_watcher_evidence(
            &source_id,
            1,
            WatchHintEvidence::DESCENDANT_CHANGED,
        ));
        service
            .submit(CatalogCommand::ReadSnapshot {
                source_id: source_id.clone(),
                expected_revision: Some(initial.committed_revision),
            })
            .expect("snapshot read admission");
        assert!(admission_state(&service.admission, |state| state
            .event_budget
            > 1));
        boundary.release();
        thread::sleep(Duration::from_millis(650));
        assert_eq!(
            admission_state(&service.admission, |state| state.event_budget),
            2
        );
        let _ = receive_until(&service, |event| {
            matches!(event, CatalogEvent::SnapshotReady { .. })
        });
        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::AuditCommitted { snapshot }
                    if snapshot.manifest.iter().any(|entry| {
                        entry.relative_path == Path::new("two.wav")
                    })
            )
        });
        assert!(matches!(event, CatalogEvent::AuditCommitted { .. }));
        service.shutdown();
    }

    #[test]
    fn shutdown_drops_late_watcher_hint_without_automatic_audit() {
        let fixture = Fixture::new("catalog-watcher-shutdown");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-watcher-shutdown");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        register_and_audit(&service, fixture.root.path(), &source_id);
        assert!(test_gate.record_watcher_evidence(
            &source_id,
            1,
            WatchHintEvidence::DESCENDANT_CHANGED,
        ));

        service.shutdown();
        let mut saw_closed = false;
        while let Ok(event) = service.try_recv_event() {
            match event {
                CatalogEvent::Closed => saw_closed = true,
                CatalogEvent::AuditCommitted { .. } => {
                    panic!("shutdown must discard automatic watcher audit")
                }
                _ => {}
            }
        }
        assert!(saw_closed);
        assert!(!test_gate.record_watcher_evidence(
            &source_id,
            1,
            WatchHintEvidence::DESCENDANT_CHANGED,
        ));
    }

    #[test]
    fn curation_tag_facts_publish_exact_per_file_flags_and_empty_rows() {
        let fixture = Fixture::new("catalog-curation-tag-facts-ready");
        for name in ["complete.wav", "playback.wav", "empty.wav"] {
            write_test_wav(&fixture.root.path().join(name), 16_000, 4);
        }
        let source_id = SourceId::from_string("source-curation-tag-facts-ready");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let complete =
            RootRelativePath::try_from_path(PathBuf::from("complete.wav")).expect("complete path");
        let playback =
            RootRelativePath::try_from_path(PathBuf::from("playback.wav")).expect("playback path");
        let receipt = apply_curation_updates(
            &service,
            &source_id,
            &snapshot,
            9_300,
            vec![
                SourceCurationUpdate::AddTag {
                    path: complete.clone(),
                    label: String::from("loop"),
                },
                SourceCurationUpdate::AddTag {
                    path: complete,
                    label: String::from("warm"),
                },
                SourceCurationUpdate::AddTag {
                    path: playback,
                    label: String::from("one-shot"),
                },
            ],
        );
        let revision = receipt.source_revision();
        let requested_paths = vec![
            PathBuf::from("playback.wav"),
            PathBuf::from("empty.wav"),
            PathBuf::from("complete.wav"),
            PathBuf::from("playback.wav"),
        ];
        service
            .submit(CatalogCommand::RequestCurationTagFacts {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: revision,
                request_id: 9_301,
                relative_paths: requested_paths.clone(),
            })
            .expect("Curation tag-facts request");
        wait_for_tag_read_payload(&service, MAX_CURATION_TAG_FACTS_PAYLOAD_BYTES);

        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::CurationTagFactsReady {
                    request_id: 9_301,
                    ..
                }
            )
        });
        match event {
            CatalogEvent::CurationTagFactsReady {
                source_id: event_source,
                lifecycle_generation,
                root_identity,
                directory_generation,
                revision: event_revision,
                request_id: 9_301,
                requested_paths: received_paths,
                entries,
            } => {
                assert_eq!(event_source, source_id);
                assert_eq!(lifecycle_generation, 1);
                assert_eq!(root_identity, snapshot.root_identity);
                assert_eq!(directory_generation, snapshot.directory_generation);
                assert_eq!(event_revision, revision);
                assert_eq!(received_paths, requested_paths);
                assert_eq!(entries.len(), 3);
                assert_eq!(entries[0].relative_path, Path::new("complete.wav"));
                assert!(entries[0].has_any_tag);
                assert!(entries[0].has_descriptive_tag);
                assert!(entries[0].has_playback_type_tag);
                assert_eq!(entries[1].relative_path, Path::new("empty.wav"));
                assert!(!entries[1].has_any_tag);
                assert!(!entries[1].has_descriptive_tag);
                assert!(!entries[1].has_playback_type_tag);
                assert_eq!(entries[2].relative_path, Path::new("playback.wav"));
                assert!(entries[2].has_any_tag);
                assert!(!entries[2].has_descriptive_tag);
                assert!(entries[2].has_playback_type_tag);
            }
            _ => unreachable!(),
        }
        assert_eq!(
            admission_state(&service.admission, |state| state.tag_read_payload_bytes),
            0
        );
        service.shutdown();
    }

    #[test]
    fn curation_tag_facts_admission_rejects_empty_invalid_and_overlarge_paths() {
        let fixture = Fixture::new("catalog-curation-tag-facts-admission");
        let source_id = SourceId::from_string("source-curation-tag-facts-admission");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let request = |relative_paths| CatalogCommand::RequestCurationTagFacts {
            source_id: source_id.clone(),
            lifecycle_generation: 1,
            expected_revision: 0,
            request_id: 9_110,
            relative_paths,
        };

        assert_eq!(
            service.submit(request(Vec::new())),
            Err(CatalogSubmitError::InvalidCurationTagFactsRequest(
                CatalogCurationTagFactsRequestError::Empty
            ))
        );
        let too_many = (0..=SOURCE_CURATION_TAG_FACTS_MAX_PATHS)
            .map(|index| PathBuf::from(format!("{index}.wav")))
            .collect();
        assert!(matches!(
            service.submit(request(too_many)),
            Err(CatalogSubmitError::InvalidCurationTagFactsRequest(
                CatalogCurationTagFactsRequestError::TooManyPaths { .. }
            ))
        ));
        let too_many_bytes = vec![PathBuf::from(
            "x".repeat(MAX_CURATION_TAG_FACTS_PATH_BYTES + 1),
        )];
        assert!(matches!(
            service.submit(request(too_many_bytes)),
            Err(CatalogSubmitError::InvalidCurationTagFactsRequest(
                CatalogCurationTagFactsRequestError::PathBytesTooLarge { .. }
            ))
        ));
        let combined_bytes = vec![PathBuf::from(format!(
            "{}/./y",
            "x".repeat(MAX_CURATION_TAG_FACTS_PATH_BYTES / 2)
        ))];
        assert!(matches!(
            service.submit(request(combined_bytes)),
            Err(CatalogSubmitError::InvalidCurationTagFactsRequest(
                CatalogCurationTagFactsRequestError::PathBytesTooLarge { .. }
            ))
        ));
        assert!(matches!(
            service.submit(request(vec![PathBuf::from("../escape.wav")])),
            Err(CatalogSubmitError::InvalidCurationTagFactsRequest(
                CatalogCurationTagFactsRequestError::InvalidPath {
                    reason: yield_library::sample_sources::reconciliation::RootRelativePathError::ParentTraversal,
                    ..
                }
            ))
        ));
        assert_eq!(
            admission_state(&service.admission, |state| {
                (state.tag_page_input_bytes, state.tag_read_payload_bytes)
            }),
            (0, 0)
        );
        service.shutdown();
    }

    #[test]
    fn curation_tag_facts_stale_revision_reports_observed_revision() {
        let fixture = Fixture::new("catalog-curation-tag-facts-stale");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-curation-tag-facts-stale");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let expected_revision = snapshot.committed_revision + 1;
        service
            .submit(CatalogCommand::RequestCurationTagFacts {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision,
                request_id: 9_120,
                relative_paths: vec![PathBuf::from("one.wav")],
            })
            .expect("stale curation-tag-facts request");
        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::CurationTagFactsFailed {
                    request_id: 9_120,
                    ..
                }
            )
        });
        assert!(matches!(
            event,
            CatalogEvent::CurationTagFactsFailed {
                source_id: event_source,
                lifecycle_generation: 1,
                expected_revision: received_expected,
                observed_revision: Some(observed),
                request_id: 9_120,
                error: CatalogError::StaleRevision { expected, actual },
            } if event_source == source_id
                && received_expected == expected_revision
                && expected == expected_revision
                && observed == snapshot.committed_revision
                && actual == snapshot.committed_revision
        ));
        assert_eq!(
            admission_state(&service.admission, |state| state.tag_read_payload_bytes),
            0
        );
        service.shutdown();
    }

    #[test]
    fn curation_tag_facts_reject_absent_and_unsupported_snapshot_paths() {
        let fixture = Fixture::new("catalog-curation-tag-facts-path-fence");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        fs::write(fixture.root.path().join("notes.txt"), b"not audio").expect("notes file");
        let source_id = SourceId::from_string("source-curation-tag-facts-path-fence");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        for (request_id, path) in [(9_130, "missing.wav"), (9_131, "notes.txt")] {
            service
                .submit(CatalogCommand::RequestCurationTagFacts {
                    source_id: source_id.clone(),
                    lifecycle_generation: 1,
                    expected_revision: snapshot.committed_revision,
                    request_id,
                    relative_paths: vec![PathBuf::from(path)],
                })
                .expect("path-fenced curation-tag-facts request");
            let event = receive_until(&service, |event| {
                matches!(
                    event,
                    CatalogEvent::CurationTagFactsFailed {
                        request_id: received,
                        ..
                    } if *received == request_id
                )
            });
            assert!(matches!(
                event,
                CatalogEvent::CurationTagFactsFailed {
                    source_id: event_source,
                    error: CatalogError::CurationTagFactsPathMissing {
                        source_id: error_source,
                        path: error_path,
                    },
                    ..
                } if event_source == source_id
                    && error_source == source_id
                    && error_path == Path::new(path)
            ));
        }
        service.shutdown();
    }

    #[test]
    fn curation_tag_facts_root_replacement_fails_closed_before_publication() {
        let fixture = Fixture::new("catalog-curation-tag-facts-root-replacement");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-curation-tag-facts-root-replacement");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let pause = test_gate.pause_next();
        service
            .submit(CatalogCommand::RequestCurationTagFacts {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                request_id: 9_140,
                relative_paths: vec![PathBuf::from("one.wav")],
            })
            .expect("curation-tag-facts request");

        let root = fixture.root.path().to_path_buf();
        let displaced_root = root.with_extension("old");
        assert!(!displaced_root.exists());
        fs::rename(&root, &displaced_root).expect("displace source root");
        fs::create_dir(&root).expect("replace source root");
        pause.release();

        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::CurationTagFactsFailed {
                    request_id: 9_140,
                    ..
                }
            )
        });
        assert!(matches!(
            event,
            CatalogEvent::CurationTagFactsFailed {
                source_id: event_source,
                lifecycle_generation: 1,
                error: CatalogError::StaleRootGeneration { .. },
                ..
            } if event_source == source_id
        ));
        wait_for_tag_page_input_release(&service);
        assert_eq!(
            admission_state(&service.admission, |state| state.tag_read_payload_bytes),
            0
        );
        service.shutdown();
        fs::remove_dir_all(displaced_root).expect("remove displaced source root");
    }

    #[test]
    fn superseded_curation_tag_facts_are_discarded_and_release_credits() {
        let fixture = Fixture::new("catalog-curation-tag-facts-superseded");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-curation-tag-facts-superseded");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let pause = test_gate.pause_next();
        service
            .submit(CatalogCommand::RequestCurationTagFacts {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                request_id: 9_150,
                relative_paths: vec![PathBuf::from("one.wav")],
            })
            .expect("curation-tag-facts request");
        service
            .submit(CatalogCommand::Register {
                source_id: source_id.clone(),
                canonical_root: fixture.root.path().to_path_buf(),
                lifecycle_generation: 2,
            })
            .expect("replacement admission");
        pause.release();

        let _ = receive_until(&service, |event| {
            assert!(
                !matches!(
                    event,
                    CatalogEvent::CurationTagFactsReady { .. }
                        | CatalogEvent::CurationTagFactsFailed { .. }
                ),
                "superseded curation-tag-facts request published an event: {event:?}"
            );
            matches!(
                event,
                CatalogEvent::Registered {
                    source_id: event_source,
                    lifecycle_generation: 2,
                } if event_source == &source_id
            )
        });
        let _ = receive_until(&service, |event| {
            assert!(
                !matches!(
                    event,
                    CatalogEvent::CurationTagFactsReady { .. }
                        | CatalogEvent::CurationTagFactsFailed { .. }
                ),
                "superseded curation-tag-facts request published an event: {event:?}"
            );
            matches!(
                event,
                CatalogEvent::SnapshotReady { snapshot: received }
                    if received.source_id == source_id && received.lifecycle_generation == 2
            )
        });
        wait_for_tag_page_input_release(&service);
        assert!(matches!(service.try_recv_event(), Err(TryRecvError::Empty)));
        assert_eq!(
            admission_state(&service.admission, |state| state.tag_read_payload_bytes),
            0
        );
        service.shutdown();
    }

    #[test]
    fn curation_tag_facts_submit_rejection_releases_shared_payload_credit() {
        let fixture = Fixture::new("catalog-curation-tag-facts-submit-rejection");
        let source_id = SourceId::from_string("source-curation-tag-facts-submit-rejection");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let pause = test_gate.pause_next();
        let request = |request_id| CatalogCommand::RequestCurationTagFacts {
            source_id: source_id.clone(),
            lifecycle_generation: 1,
            expected_revision: 0,
            request_id,
            relative_paths: vec![PathBuf::from("one.wav")],
        };
        for request_id in 0..COMMAND_CAPACITY {
            service
                .submit(request(9_160 + request_id as u64))
                .expect("bounded curation-tag-facts admission");
        }
        assert_eq!(
            service.submit(request(9_200)),
            Err(CatalogSubmitError::Full)
        );
        assert_eq!(
            admission_state(&service.admission, |state| state.tag_read_payload_bytes),
            MAX_CURATION_TAG_FACTS_PAYLOAD_BYTES * COMMAND_CAPACITY
        );
        pause.release();
        wait_for_tag_page_input_release(&service);
        wait_for_tag_read_payload(&service, 0);
        assert!(matches!(service.try_recv_event(), Err(TryRecvError::Empty)));
        service.shutdown();
    }

    #[test]
    fn bounded_display_labels_publish_ordered_fallback_and_fenced_output() {
        let fixture = Fixture::new("catalog-display-labels-ready");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        write_test_wav(&fixture.root.path().join("empty.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-display-labels-ready");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let one =
            RootRelativePath::try_from_path(PathBuf::from("one.wav")).expect("relative one path");
        let receipt = apply_curation_updates(
            &service,
            &source_id,
            &snapshot,
            9_100,
            vec![
                SourceCurationUpdate::AddTag {
                    path: one.clone(),
                    label: String::from("zulu"),
                },
                SourceCurationUpdate::AddTag {
                    path: one.clone(),
                    label: String::from("Alpha"),
                },
                SourceCurationUpdate::AddTag {
                    path: one.clone(),
                    label: String::from("loop"),
                },
                SourceCurationUpdate::AddTag {
                    path: one,
                    label: String::from("warm"),
                },
            ],
        );
        let revision = receipt.source_revision();
        let requested_paths = vec![PathBuf::from("one.wav"), PathBuf::from("empty.wav")];
        service
            .submit(CatalogCommand::RequestDisplayLabels {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: revision,
                request_id: 9_101,
                relative_paths: requested_paths.clone(),
            })
            .expect("display-label request");
        wait_for_tag_read_payload(&service, MAX_DISPLAY_LABEL_PAYLOAD_BYTES);

        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::DisplayLabelsReady {
                    request_id: 9_101,
                    ..
                }
            )
        });
        match event {
            CatalogEvent::DisplayLabelsReady {
                source_id: event_source,
                lifecycle_generation,
                root_identity,
                directory_generation,
                revision: event_revision,
                request_id: 9_101,
                requested_paths: received_paths,
                entries,
            } => {
                assert_eq!(event_source, source_id);
                assert_eq!(lifecycle_generation, 1);
                assert_eq!(root_identity, snapshot.root_identity);
                assert_eq!(directory_generation, snapshot.directory_generation);
                assert_eq!(event_revision, revision);
                assert_eq!(received_paths, requested_paths);
                assert_eq!(entries.len(), 2);
                assert_eq!(entries[0].relative_path, Path::new("empty.wav"));
                assert_eq!(entries[0].display_label, None);
                assert!(!entries[0].truncated);
                assert_eq!(entries[1].relative_path, Path::new("one.wav"));
                assert_eq!(
                    entries[1].display_label.as_deref(),
                    Some("Alpha_loop_warm_zulu")
                );
                assert!(!entries[1].truncated);
            }
            _ => unreachable!(),
        }
        assert_eq!(
            admission_state(&service.admission, |state| state.tag_read_payload_bytes),
            0
        );
        service.shutdown();
    }

    #[test]
    fn display_labels_admission_rejects_empty_invalid_and_overlarge_paths() {
        let fixture = Fixture::new("catalog-display-labels-admission");
        let source_id = SourceId::from_string("source-display-labels-admission");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let request = |relative_paths| CatalogCommand::RequestDisplayLabels {
            source_id: source_id.clone(),
            lifecycle_generation: 1,
            expected_revision: 0,
            request_id: 9_110,
            relative_paths,
        };

        assert_eq!(
            service.submit(request(Vec::new())),
            Err(CatalogSubmitError::InvalidDisplayLabelsRequest(
                CatalogDisplayLabelsRequestError::Empty
            ))
        );
        let too_many = (0..=SOURCE_DISPLAY_LABEL_MAX_PATHS)
            .map(|index| PathBuf::from(format!("{index}.wav")))
            .collect();
        assert!(matches!(
            service.submit(request(too_many)),
            Err(CatalogSubmitError::InvalidDisplayLabelsRequest(
                CatalogDisplayLabelsRequestError::TooManyPaths { .. }
            ))
        ));
        let too_many_bytes = vec![PathBuf::from(
            "x".repeat(SOURCE_DISPLAY_LABEL_MAX_PATH_BYTES + 1),
        )];
        assert!(matches!(
            service.submit(request(too_many_bytes)),
            Err(CatalogSubmitError::InvalidDisplayLabelsRequest(
                CatalogDisplayLabelsRequestError::PathBytesTooLarge { .. }
            ))
        ));
        let combined_bytes = vec![PathBuf::from(format!(
            "{}/./y",
            "x".repeat(SOURCE_DISPLAY_LABEL_MAX_PATH_BYTES / 2)
        ))];
        assert!(matches!(
            service.submit(request(combined_bytes)),
            Err(CatalogSubmitError::InvalidDisplayLabelsRequest(
                CatalogDisplayLabelsRequestError::PathBytesTooLarge { .. }
            ))
        ));
        assert!(matches!(
            service.submit(request(vec![PathBuf::from("../escape.wav")])),
            Err(CatalogSubmitError::InvalidDisplayLabelsRequest(
                CatalogDisplayLabelsRequestError::InvalidPath {
                    reason: yield_library::sample_sources::reconciliation::RootRelativePathError::ParentTraversal,
                    ..
                }
            ))
        ));
        assert_eq!(
            admission_state(&service.admission, |state| {
                (state.tag_page_input_bytes, state.tag_read_payload_bytes)
            }),
            (0, 0)
        );
        service.shutdown();
    }

    #[test]
    fn display_labels_stale_revision_reports_observed_revision() {
        let fixture = Fixture::new("catalog-display-labels-stale");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-display-labels-stale");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let expected_revision = snapshot.committed_revision + 1;
        service
            .submit(CatalogCommand::RequestDisplayLabels {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision,
                request_id: 9_120,
                relative_paths: vec![PathBuf::from("one.wav")],
            })
            .expect("stale display-label request");
        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::DisplayLabelsFailed {
                    request_id: 9_120,
                    ..
                }
            )
        });
        assert!(matches!(
            event,
            CatalogEvent::DisplayLabelsFailed {
                source_id: event_source,
                lifecycle_generation: 1,
                expected_revision: received_expected,
                observed_revision: Some(observed),
                request_id: 9_120,
                error: CatalogError::StaleRevision { expected, actual },
            } if event_source == source_id
                && received_expected == expected_revision
                && expected == expected_revision
                && observed == snapshot.committed_revision
                && actual == snapshot.committed_revision
        ));
        assert_eq!(
            admission_state(&service.admission, |state| state.tag_read_payload_bytes),
            0
        );
        service.shutdown();
    }

    #[test]
    fn display_labels_reject_absent_and_unsupported_snapshot_paths() {
        let fixture = Fixture::new("catalog-display-labels-path-fence");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        fs::write(fixture.root.path().join("notes.txt"), b"not audio").expect("notes file");
        let source_id = SourceId::from_string("source-display-labels-path-fence");
        let service = CatalogService::start(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        for (request_id, path) in [(9_130, "missing.wav"), (9_131, "notes.txt")] {
            service
                .submit(CatalogCommand::RequestDisplayLabels {
                    source_id: source_id.clone(),
                    lifecycle_generation: 1,
                    expected_revision: snapshot.committed_revision,
                    request_id,
                    relative_paths: vec![PathBuf::from(path)],
                })
                .expect("path-fenced display-label request");
            let event = receive_until(&service, |event| {
                matches!(
                    event,
                    CatalogEvent::DisplayLabelsFailed {
                        request_id: received,
                        ..
                    } if *received == request_id
                )
            });
            assert!(matches!(
                event,
                CatalogEvent::DisplayLabelsFailed {
                    source_id: event_source,
                    error: CatalogError::DisplayLabelPathMissing {
                        source_id: error_source,
                        path: error_path,
                    },
                    ..
                } if event_source == source_id
                    && error_source == source_id
                    && error_path == Path::new(path)
            ));
        }
        service.shutdown();
    }

    #[test]
    fn display_labels_root_replacement_fails_closed_before_publication() {
        let fixture = Fixture::new("catalog-display-labels-root-replacement");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-display-labels-root-replacement");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let pause = test_gate.pause_next();
        service
            .submit(CatalogCommand::RequestDisplayLabels {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                request_id: 9_140,
                relative_paths: vec![PathBuf::from("one.wav")],
            })
            .expect("display-label request");

        let root = fixture.root.path().to_path_buf();
        let displaced_root = root.with_extension("old");
        assert!(!displaced_root.exists());
        fs::rename(&root, &displaced_root).expect("displace source root");
        fs::create_dir(&root).expect("replace source root");
        pause.release();

        let event = receive_until(&service, |event| {
            matches!(
                event,
                CatalogEvent::DisplayLabelsFailed {
                    request_id: 9_140,
                    ..
                }
            )
        });
        assert!(matches!(
            event,
            CatalogEvent::DisplayLabelsFailed {
                source_id: event_source,
                lifecycle_generation: 1,
                error: CatalogError::StaleRootGeneration { .. },
                ..
            } if event_source == source_id
        ));
        wait_for_tag_page_input_release(&service);
        assert_eq!(
            admission_state(&service.admission, |state| state.tag_read_payload_bytes),
            0
        );
        service.shutdown();
        fs::remove_dir_all(displaced_root).expect("remove displaced source root");
    }

    #[test]
    fn superseded_display_labels_are_discarded_and_release_credits() {
        let fixture = Fixture::new("catalog-display-labels-superseded");
        write_test_wav(&fixture.root.path().join("one.wav"), 16_000, 4);
        let source_id = SourceId::from_string("source-display-labels-superseded");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let snapshot = register_and_audit(&service, fixture.root.path(), &source_id);
        let pause = test_gate.pause_next();
        service
            .submit(CatalogCommand::RequestDisplayLabels {
                source_id: source_id.clone(),
                lifecycle_generation: 1,
                expected_revision: snapshot.committed_revision,
                request_id: 9_150,
                relative_paths: vec![PathBuf::from("one.wav")],
            })
            .expect("display-label request");
        service
            .submit(CatalogCommand::Register {
                source_id: source_id.clone(),
                canonical_root: fixture.root.path().to_path_buf(),
                lifecycle_generation: 2,
            })
            .expect("replacement admission");
        pause.release();

        let _ = receive_until(&service, |event| {
            assert!(
                !matches!(
                    event,
                    CatalogEvent::DisplayLabelsReady { .. }
                        | CatalogEvent::DisplayLabelsFailed { .. }
                ),
                "superseded display-label request published an event: {event:?}"
            );
            matches!(
                event,
                CatalogEvent::Registered {
                    source_id: event_source,
                    lifecycle_generation: 2,
                } if event_source == &source_id
            )
        });
        let _ = receive_until(&service, |event| {
            assert!(
                !matches!(
                    event,
                    CatalogEvent::DisplayLabelsReady { .. }
                        | CatalogEvent::DisplayLabelsFailed { .. }
                ),
                "superseded display-label request published an event: {event:?}"
            );
            matches!(
                event,
                CatalogEvent::SnapshotReady { snapshot: received }
                    if received.source_id == source_id && received.lifecycle_generation == 2
            )
        });
        wait_for_tag_page_input_release(&service);
        assert!(matches!(service.try_recv_event(), Err(TryRecvError::Empty)));
        assert_eq!(
            admission_state(&service.admission, |state| state.tag_read_payload_bytes),
            0
        );
        service.shutdown();
    }

    #[test]
    fn display_labels_submit_rejection_releases_shared_payload_credit() {
        let fixture = Fixture::new("catalog-display-labels-submit-rejection");
        let source_id = SourceId::from_string("source-display-labels-submit-rejection");
        let (service, test_gate) =
            CatalogService::start_with_test_gate(&fixture.guard).expect("catalog service");
        let pause = test_gate.pause_next();
        let request = |request_id| CatalogCommand::RequestDisplayLabels {
            source_id: source_id.clone(),
            lifecycle_generation: 1,
            expected_revision: 0,
            request_id,
            relative_paths: vec![PathBuf::from("one.wav")],
        };
        for request_id in 0..COMMAND_CAPACITY {
            service
                .submit(request(9_160 + request_id as u64))
                .expect("bounded display-label admission");
        }
        assert_eq!(
            service.submit(request(9_200)),
            Err(CatalogSubmitError::Full)
        );
        assert_eq!(
            admission_state(&service.admission, |state| state.tag_read_payload_bytes),
            MAX_DISPLAY_LABEL_PAYLOAD_BYTES * COMMAND_CAPACITY
        );
        pause.release();
        wait_for_tag_page_input_release(&service);
        wait_for_tag_read_payload(&service, 0);
        assert!(matches!(service.try_recv_event(), Err(TryRecvError::Empty)));
        service.shutdown();
    }

    #[test]
    fn event_hub_publishes_closed_as_terminal_queue_state() {
        let events = EventHub::new();
        let source_id = SourceId::from_string("event-hub-terminal");
        assert!(events.send(
            CatalogEvent::Registered {
                source_id,
                lifecycle_generation: 1,
            },
            0,
            0,
            0,
        ));
        assert!(events.send_closed());

        let (event, ..) = events.try_recv().expect("regular event");
        assert!(matches!(event, CatalogEvent::Registered { .. }));
        let (event, ..) = events.try_recv().expect("closed event");
        assert!(matches!(event, CatalogEvent::Closed));
        assert!(matches!(events.try_recv(), Err(TryRecvError::Disconnected)));
        assert!(!events.send(CatalogEvent::Closed, 0, 0, 0));
    }

    #[test]
    fn catalog_error_mapping_keeps_source_and_database_boundaries_distinct() {
        let source_id = SourceId::from_string("typed-boundary");
        let retired = catalog_error_from_db_for_source(
            &source_id,
            SourceDbError::SourceLease(SourceLeaseError::Superseded {
                path: PathBuf::from("catalog.db"),
            }),
        );
        assert!(matches!(
            retired,
            CatalogError::SourceIdentityUncertain(message)
                if message.contains("no longer current")
        ));
        let source_unavailable = catalog_error_from_db_for_source(
            &source_id,
            SourceDbError::SourceLease(SourceLeaseError::SourceRootUnavailable {
                path: PathBuf::from("/media/library"),
                reason: String::from("root is offline"),
            }),
        );
        assert!(matches!(
            source_unavailable,
            CatalogError::SourceUnavailable(message) if message.contains("root is offline")
        ));

        let source_replaced = catalog_error_from_db_for_source(
            &source_id,
            SourceDbError::SourceLease(SourceLeaseError::SourceRootReplaced {
                path: PathBuf::from("/media/library"),
            }),
        );
        assert!(matches!(
            source_replaced,
            CatalogError::StaleRootGeneration { source_id: id, .. } if id == source_id
        ));

        let child_uncertain = catalog_error_from_db_for_source(
            &source_id,
            SourceDbError::ProfileOwnership(
                ProfileOwnershipError::ProfileChildDatabaseRootIdentityUnavailable {
                    path: PathBuf::from("catalog"),
                    reason: String::from("identity unavailable"),
                },
            ),
        );
        assert!(matches!(
            child_uncertain,
            CatalogError::DatabaseIntegrityUncertain(message)
                if message.contains("identity unavailable")
        ));

        let writer_conflict = catalog_error_from_db_for_source(
            &source_id,
            SourceDbError::ProfileOwnership(ProfileOwnershipError::ProfileChildAlreadyLeased {
                path: PathBuf::from("catalog"),
            }),
        );
        assert!(matches!(
            writer_conflict,
            CatalogError::SourceWriterConflict(_)
        ));

        let profile_conflict = catalog_error_from_db_for_source(
            &source_id,
            SourceDbError::ProfileOwnership(ProfileOwnershipError::ProfileOwnedByAnotherProcess {
                path: PathBuf::from("profile-owner.lock"),
            }),
        );
        assert!(matches!(
            profile_conflict,
            CatalogError::ProfileUnavailable(_)
        ));

        let lease_state = catalog_error_from_db_for_source(
            &source_id,
            SourceDbError::SourceLease(SourceLeaseError::LeaseStateUnavailable {
                path: PathBuf::from("catalog.db"),
                reason: "missing lease row",
            }),
        );
        assert!(matches!(
            lease_state,
            CatalogError::DatabaseIntegrityUncertain(message)
                if message.contains("missing lease row")
        ));

        let missing_lease = catalog_error_from_db_for_source(
            &source_id,
            SourceDbError::SourceLease(SourceLeaseError::Required),
        );
        assert!(matches!(
            missing_lease,
            CatalogError::SourceIdentityUncertain(message)
                if message.contains("no retained physical-source lease")
        ));

        let unsupported_lock = catalog_error_from_db_for_source(
            &source_id,
            SourceDbError::SourceLease(SourceLeaseError::Unsupported {
                path: PathBuf::from("catalog.lock"),
            }),
        );
        assert!(matches!(
            unsupported_lock,
            CatalogError::SourceIdentityUncertain(message) if message.contains("unsupported")
        ));

        let migration_required = catalog_error_from_db_for_source(
            &source_id,
            SourceDbError::SourceLease(SourceLeaseError::MigrationRequired {
                path: PathBuf::from("catalog.db"),
                user_version: 7,
            }),
        );
        assert!(matches!(
            migration_required,
            CatalogError::DatabaseIntegrityUncertain(message)
                if message.contains("requires migration")
        ));

        let profile_required =
            catalog_error_from_db_for_source(&source_id, SourceDbError::ProfileOwnershipRequired);
        assert!(matches!(
            profile_required,
            CatalogError::ProfileUnavailable(message)
                if message.contains("profile ownership is required")
        ));
    }

    #[test]
    fn incomplete_scan_result_retains_typed_retryable_catalog_evidence() {
        let source_id = SourceId::from_string("incomplete-policy");
        let mut committed = yield_scan::sample_sources::scanner::ScanStats::default();
        committed.committed_delta.revision = 7;
        let error = scan_error(
            &source_id,
            ScanError::Incomplete {
                committed: Box::new(committed),
                error: String::from("unreadable subtree; retry required"),
            },
        );
        assert!(matches!(
            error,
            CatalogError::AuditIncomplete {
                committed_revision: 7,
                ref detail,
            } if detail.contains("retry required")
        ));
        assert_eq!(audit_error_policy(&error), (true, false));
    }

    #[test]
    fn audit_error_policy_recovery_matrix_is_fail_closed_for_uncertainty() {
        let source_id = SourceId::from_string("policy");
        assert_eq!(
            audit_error_policy(&CatalogError::StaleRootGeneration {
                source_id: source_id.clone(),
                detail: String::from("changed"),
            }),
            (false, true)
        );
        assert_eq!(
            audit_error_policy(&CatalogError::SourceUnavailable(String::from("offline"))),
            (false, true)
        );
        assert_eq!(
            audit_error_policy(&CatalogError::SourceIdentityUncertain(String::from(
                "unknown"
            ))),
            (false, false)
        );
        assert_eq!(
            audit_error_policy(&CatalogError::DatabaseIntegrityUncertain(String::from(
                "malformed",
            ))),
            (false, false)
        );
        assert_eq!(
            audit_error_policy(&CatalogError::ProfileUnavailable(String::from("lost"))),
            (false, false)
        );
        assert_eq!(
            audit_error_policy(&CatalogError::SourceWriterConflict(String::from("locked"))),
            (true, false)
        );
        assert_eq!(audit_error_policy(&CatalogError::Busy), (true, false));
        assert_eq!(
            audit_error_policy(&CatalogError::Database(String::from("transient SQL error"))),
            (true, false)
        );
    }
    #[cfg(test)]
    #[cfg(feature = "test-support")]
    mod collection_history_group_tests;
    #[cfg(feature = "test-support")]
    mod compound_batch_fault;
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    mod feature_job_tests;
    mod feature_progress_tests;
    #[cfg(target_os = "linux")]
    mod feature_request_tests;
    mod harvest_facts_tests;
    mod history_selection_tests;
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    mod playmark_tempo_tests;
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    mod sample_preparation_tests;
    mod similarity_dispatch_tests;
    mod similarity_query_tests;
    mod transient_dispatch_tests;
}
