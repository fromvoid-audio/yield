//! Keeps every source that is not open registered with the catalog, so its samples are prepared
//! and its file changes are noticed without opening it.
//!
//! Scans share one catalog thread with the open source. They therefore run one at a time, start
//! only while the open source is settled, and are abandoned when the user opens another source.
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::Context;
use yield_library::sample_sources::SourceId;
use yield_session::{CatalogCommand, CatalogEvent, CatalogOperation, CatalogStatus};

use super::source_registry::SourceRegistryGlobal;
use super::{Browser, catalog};

const FIRST_RETRY: Duration = Duration::from_secs(5 * 60);
const MAX_RETRY: Duration = Duration::from_secs(60 * 60);

#[derive(Default)]
pub(super) struct BackgroundSources {
    sources: HashMap<SourceId, BackgroundSource>,
}

struct BackgroundSource {
    root: PathBuf,
    lifecycle_generation: u64,
    step: Step,
    /// Failed attempts since the last complete scan.
    failures: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Registering,
    NeedsScan,
    Scanning,
    /// The catalog now watches and prepares this source by itself.
    Settled,
    /// The source was unavailable or could not be scanned completely.
    RetryAt(Instant),
}

impl BackgroundSource {
    fn retry_later(&mut self, now: Instant) {
        let delay = FIRST_RETRY.saturating_mul(1 << self.failures.min(4));
        self.step = Step::RetryAt(now + delay.min(MAX_RETRY));
        self.failures = self.failures.saturating_add(1);
    }
}

/// Hand a source over to the browser and stop a scan that would delay opening it. The browser's
/// own registration then replaces the background one.
pub(super) fn yield_to_open_source(
    browser: &mut Browser,
    source_id: &SourceId,
    cx: &mut Context<Browser>,
) {
    browser.background_sources.sources.remove(source_id);
    if !cx.has_global::<SourceRegistryGlobal>() {
        return;
    }
    let not_running: Vec<_> = browser
        .background_sources
        .sources
        .iter()
        .filter(|(id, source)| {
            source.step == Step::Scanning
                && cx
                    .global::<SourceRegistryGlobal>()
                    .cancel_catalog_audit(id, source.lifecycle_generation)
                    .is_err()
        })
        .map(|(id, _)| id.clone())
        .collect();
    // A scan that is still queued cannot be cancelled and would run before the open source.
    // Withdrawing its registration makes the catalog skip it.
    for id in not_running {
        forget(browser, &id);
    }
}

/// Unregister a source that is being forgotten.
pub(super) fn forget(browser: &mut Browser, source_id: &SourceId) {
    if let Some(source) = browser.background_sources.sources.remove(source_id) {
        browser.queue_catalog_remove(source_id.clone(), source.lifecycle_generation);
    }
}

/// Consume an event that belongs to a background registration. `None` leaves it to the browser;
/// otherwise the value says whether anything visible changed.
pub(super) fn apply_catalog_event(
    browser: &mut Browser,
    event: &CatalogEvent,
    cx: &mut Context<Browser>,
) -> Option<bool> {
    let (source_id, lifecycle_generation) = catalog::catalog_event_identity(event)?;
    let source = browser
        .background_sources
        .sources
        .get_mut(&source_id)
        .filter(|source| source.lifecycle_generation == lifecycle_generation)?;
    match event {
        CatalogEvent::Registered { .. } => {
            source.step = Step::NeedsScan;
            let open = browser
                .catalog_activation
                .as_ref()
                .map(|activation| activation.source_id.clone());
            cx.global::<SourceRegistryGlobal>()
                .enable_sample_preparation(open);
        }
        CatalogEvent::AuditCommitted { .. } => {
            source.step = Step::Settled;
            source.failures = 0;
        }
        CatalogEvent::AuditCanceled { .. } => source.step = Step::NeedsScan,
        CatalogEvent::Failed {
            operation: operation @ (CatalogOperation::Register | CatalogOperation::Audit),
            error,
            ..
        } => {
            tracing::warn!("Background {operation:?} of source {source_id:?} failed: {error}");
            source.retry_later(Instant::now());
        }
        CatalogEvent::SamplePreparation(update) => {
            browser.sample_preparation.apply(update);
            return Some(true);
        }
        _ => {}
    }
    Some(false)
}

/// Start the next registration or scan if the open source is settled.
pub(super) fn poll(browser: &mut Browser, cx: &mut Context<Browser>) {
    if !matches!(catalog::catalog_status(cx), Some(CatalogStatus::Ready)) {
        // Registrations do not outlive the catalog that accepted them.
        browser.background_sources.sources.clear();
        return;
    }
    drop_changed_roots(browser);
    let in_flight = browser
        .background_sources
        .sources
        .values()
        .any(|source| matches!(source.step, Step::Registering | Step::Scanning));
    if in_flight || !browser.source_registry_loaded || catalog::is_catalog_busy(browser) {
        return;
    }
    let Some((source_id, root)) = next_candidate(browser, Instant::now()) else {
        return;
    };
    let source = browser.background_sources.sources.get(&source_id);
    if let Some(source) = source
        && source.step == Step::NeedsScan
    {
        let command = CatalogCommand::RequestAudit {
            source_id: source_id.clone(),
            lifecycle_generation: source.lifecycle_generation,
        };
        if catalog::submit_catalog_command(command, cx).is_ok()
            && let Some(source) = browser.background_sources.sources.get_mut(&source_id)
        {
            source.step = Step::Scanning;
        }
        return;
    }
    let failures = source.map_or(0, |source| source.failures);
    let lifecycle_generation = browser.next_catalog_lifecycle();
    let command = CatalogCommand::Register {
        source_id: source_id.clone(),
        canonical_root: root.clone(),
        lifecycle_generation,
    };
    if catalog::submit_catalog_command(command, cx).is_ok() {
        browser.background_sources.sources.insert(
            source_id,
            BackgroundSource {
                root,
                lifecycle_generation,
                step: Step::Registering,
                failures,
            },
        );
    }
}

/// Forget registrations whose source disappeared from the list or now points elsewhere.
fn drop_changed_roots(browser: &mut Browser) {
    let changed: Vec<_> = browser
        .background_sources
        .sources
        .iter()
        .filter(|(id, source)| {
            !browser.source_sessions.iter().any(|session| {
                session.source_id.as_ref() == Some(*id) && session.root == source.root
            })
        })
        .map(|(id, _)| id.clone())
        .collect();
    for source_id in changed {
        forget(browser, &source_id);
    }
}

fn next_candidate(browser: &Browser, now: Instant) -> Option<(SourceId, PathBuf)> {
    let open = browser
        .catalog_activation
        .as_ref()
        .map(|activation| &activation.source_id);
    browser.source_sessions.iter().find_map(|session| {
        let source_id = session.source_id.as_ref()?;
        let wanted = open != Some(source_id)
            && !browser
                .source_registry_removed_roots
                .contains(&session.root)
            && match browser.background_sources.sources.get(source_id) {
                None => true,
                Some(source) => match source.step {
                    Step::NeedsScan => true,
                    Step::RetryAt(at) => at <= now,
                    Step::Registering | Step::Scanning | Step::Settled => false,
                },
            };
        wanted.then(|| (source_id.clone(), session.root.clone()))
    })
}

#[cfg(test)]
mod tests {
    use super::super::SourceSession;
    use super::*;
    use gpui::{AppContext, BorrowAppContext, Entity, TestAppContext};
    use std::path::Path;
    use yield_library::app_dirs::{ConfigBaseGuard, PersistenceProfileGuard, WritableProfileGuard};

    fn id(name: &str) -> SourceId {
        SourceId::from_string(name)
    }

    fn write_wav(path: &Path) {
        let samples = 16_000_u32;
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + samples * 2).to_le_bytes());
        wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
        wav.extend(16_000_u32.to_le_bytes());
        wav.extend(32_000_u32.to_le_bytes());
        wav.extend(b"\x02\0\x10\0data");
        wav.extend((samples * 2).to_le_bytes());
        for index in 0..samples {
            let phase = index as f32 * 440.0 * std::f32::consts::TAU / 16_000.0;
            wav.extend(((phase.sin() * 12_000.0) as i16).to_le_bytes());
        }
        std::fs::write(path, wav).unwrap();
    }

    #[track_caller]
    fn poll_until(
        browser: &Entity<Browser>,
        cx: &mut TestAppContext,
        mut done: impl FnMut(&Browser) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            browser.update(cx, |view, cx| {
                view.poll_source_registry(cx);
            });
            cx.run_until_parked();
            if browser.read_with(cx, |view, _| done(view)) {
                return;
            }
            if Instant::now() >= deadline {
                let steps = browser.read_with(cx, |view, _| {
                    let sources = &view.background_sources.sources;
                    let steps = sources.iter().map(|(id, source)| (id.clone(), source.step));
                    steps.collect::<Vec<_>>()
                });
                panic!("background sources stalled: {steps:?}");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn step(browser: &Browser, name: &str) -> Option<Step> {
        let source = browser.background_sources.sources.get(&id(name))?;
        Some(source.step)
    }

    fn prepared(browser: &Browser, name: &str, file: &str) -> bool {
        browser
            .sample_preparation
            .sample(&id(name), Path::new(file))
            == Some(yield_session::SamplePreparation::Ready)
    }

    #[gpui::test]
    fn sources_prepare_without_being_opened_and_hand_over_when_opened(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path().canonicalize().unwrap();
        let config = base.join("config");
        std::fs::create_dir(&config).unwrap();
        for name in ["kicks", "snares"] {
            std::fs::create_dir(base.join(name)).unwrap();
            write_wav(&base.join(name).join("one.wav"));
        }
        let _base = ConfigBaseGuard::set(config);
        let _profile = PersistenceProfileGuard::named("gpui-background-sources");
        let guard = WritableProfileGuard::acquire_current().unwrap();
        let service = yield_catalog::CatalogService::start(&guard).unwrap();
        cx.set_global(SourceRegistryGlobal::for_catalog_fixture(service));
        cx.set_global(crate::theme::ActiveTheme::default());
        let browser = cx.new(Browser::new);
        browser.update(cx, |view, _| {
            view.source_registry_loaded = true;
            for name in ["missing", "kicks", "snares"] {
                let mut session = SourceSession::new(base.join(name));
                session.source_id = Some(id(name));
                view.source_sessions.push(session);
            }
        });

        // Nothing is open, and the unavailable first source does not hold back the others.
        poll_until(&browser, cx, |view| {
            prepared(view, "kicks", "one.wav") && prepared(view, "snares", "one.wav")
        });
        browser.read_with(cx, |view, _| {
            assert!(matches!(step(view, "missing"), Some(Step::RetryAt(_))));
            assert!(view.active_source.is_none());
        });

        // A later scan of a source that is not open prepares what it found. Tests run without
        // native file watching, so this requests the scan that a watcher would start.
        write_wav(&base.join("snares").join("two.wav"));
        browser.update(cx, |view, cx| {
            let source_id = id("snares");
            let lifecycle_generation =
                view.background_sources.sources[&source_id].lifecycle_generation;
            let command = CatalogCommand::RequestAudit {
                source_id,
                lifecycle_generation,
            };
            catalog::submit_catalog_command(command, cx).unwrap();
        });
        poll_until(&browser, cx, |view| prepared(view, "snares", "two.wav"));

        // Opening takes over the registration; opening another source gives it back.
        let opened = |view: &Browser| {
            view.catalog_activation
                .as_ref()
                .is_some_and(|open| open.audit_finished && open.audit_error.is_none())
        };
        for (index, open, other) in [(1, "kicks", "snares"), (2, "snares", "kicks")] {
            browser.update(cx, |view, cx| {
                assert!(view.begin_catalog_activation(index, false, false, false, cx));
            });
            poll_until(&browser, cx, |view| {
                opened(view) && step(view, other) == Some(Step::Settled)
            });
            browser.read_with(cx, |view, _| {
                assert_eq!(step(view, open), None);
                assert!(!view.source_sessions[index].entries.is_empty());
            });
        }

        // Forgetting a source that is not open unregisters it.
        browser.update(cx, |view, _| {
            view.source_sessions.remove(1);
        });
        poll_until(&browser, cx, |view| {
            step(view, "kicks").is_none() && view.catalog_pending_removes.is_empty()
        });
        cx.update(|app| {
            app.update_global::<SourceRegistryGlobal, _>(|global, _| global.shutdown())
        });
    }
}
