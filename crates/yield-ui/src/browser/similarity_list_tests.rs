#[cfg(test)]
mod fixtures {
    use super::super::*;
    use crate::browser::catalog_metadata::CatalogMetadataContext;
    use gpui::TestAppContext;
    use std::sync::Arc;

    fn install(browser: &mut Browser) {
        super::super::super::analysis::tests::install(
            browser,
            yield_session::FeatureAnalysisState::Queued,
        );
        browser.entries = ["anchor.wav", "same.wav", "missing.wav"]
            .into_iter()
            .map(|path| yield_core::AudioFile {
                path: browser.root.as_ref().unwrap().join(path),
                relative_path: path.into(),
                byte_len: 64,
                duration_seconds: None,
                sample_rate: None,
                playback_type: None,
                curation: None,
            })
            .collect();
        browser.view_model = yield_core::BrowserViewModel::new(&browser.entries);
        let mut context = browser.catalog_metadata.context().unwrap();
        context.entry_indices = Arc::new(
            browser
                .entries
                .iter()
                .enumerate()
                .map(|(index, entry)| (entry.relative_path.clone(), index))
                .collect(),
        );
        browser.catalog_metadata.install_projection(context);
    }
    #[gpui::test]
    fn unprepared_samples_show_a_source_count_and_failed_ones_a_mark(cx: &mut TestAppContext) {
        use yield_session::{CatalogEvent, SamplePreparation, SamplePreparationUpdate};
        cx.set_global(crate::theme::ActiveTheme::default());
        // A window's debug bounds outlive the frame that drew them, so each state gets its own.
        let mut show = |second: SamplePreparation| {
            let (browser, cx) = cx.add_window_view(|_, cx| Browser::new(cx));
            cx.simulate_resize(gpui::size(gpui::px(1400.), gpui::px(900.)));
            browser.update(cx, |view, cx| {
                install(view);
                let activation = view.catalog_activation.as_ref().unwrap();
                let update = SamplePreparationUpdate {
                    source_id: activation.source_id.clone(),
                    lifecycle_generation: activation.lifecycle_generation,
                    replaces_all: true,
                    changes: vec![
                        ("anchor.wav".into(), SamplePreparation::Ready),
                        ("same.wav".into(), second),
                        ("missing.wav".into(), SamplePreparation::Ready),
                    ],
                    ready: 2,
                    total: 3,
                };
                assert!(view.apply_catalog_event(CatalogEvent::SamplePreparation(update), cx));
                cx.notify();
            });
            cx.run_until_parked();
            let marks = [
                "sample-preparation-problem-0",
                "sample-preparation-problem-1",
                "sample-preparation-problem-2",
            ]
            .into_iter()
            .filter(|mark| cx.debug_bounds(mark).is_some())
            .count();
            (cx.debug_bounds("source-preparation-0").is_some(), marks)
        };
        assert_eq!(show(SamplePreparation::Pending), (true, 0));
        assert_eq!(show(SamplePreparation::Failed), (false, 1));
        assert_eq!(show(SamplePreparation::Ready), (false, 0));
    }
    use super::super::super::{
        SourceSession, catalog::CatalogActivation, source_registry::SourceRegistryGlobal,
    };
    use std::time::{Duration, Instant};
    use yield_library::app_dirs::{ConfigBaseGuard, PersistenceProfileGuard, WritableProfileGuard};
    struct OwnerFixture {
        _guard: WritableProfileGuard,
        _profile: PersistenceProfileGuard,
        _base: ConfigBaseGuard,
        root: tempfile::TempDir,
        _config: tempfile::TempDir,
    }
    fn owner() -> (
        OwnerFixture,
        yield_catalog::CatalogService,
        yield_catalog::CatalogSnapshot,
    ) {
        let config = tempfile::tempdir().unwrap();
        let base = ConfigBaseGuard::set(config.path().canonicalize().unwrap());
        let profile = PersistenceProfileGuard::named("similarity-gpui-owner");
        let guard = WritableProfileGuard::acquire_current().unwrap();
        let root = tempfile::tempdir().unwrap();
        let frames = 4000u32;
        let bytes = frames * 2;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + bytes).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&16000u32.to_le_bytes());
        wav.extend_from_slice(&32000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&bytes.to_le_bytes());
        for i in 0..frames {
            wav.extend_from_slice(&(((i as f64 / 16.).sin() * 12000.) as i16).to_le_bytes());
        }
        for name in ["anchor.wav", "same.wav", "missing.wav", "variant.wav"] {
            let mut payload = wav.clone();
            if matches!(name, "same.wav" | "variant.wav") {
                for (index, chunk) in payload[44..].chunks_exact_mut(2).enumerate() {
                    let phase = index as f64 / if name == "same.wav" { 16.0 } else { 11.0 };
                    let sample = phase.sin() * if name == "same.wav" { 2000.0 } else { 12000.0 };
                    chunk.copy_from_slice(&(sample as i16).to_le_bytes());
                }
            }
            std::fs::write(root.path().join(name), &payload).unwrap();
        }
        let service = yield_catalog::CatalogService::start(&guard).unwrap();
        let id = yield_library::sample_sources::SourceId::from_string("similarity-gpui-owner");
        service
            .submit(CatalogCommand::Register {
                source_id: id.clone(),
                canonical_root: root.path().into(),
                lifecycle_generation: 1,
            })
            .unwrap();
        next_owner(&service, |e| matches!(e, CatalogEvent::Registered { .. }));
        service
            .submit(CatalogCommand::RequestAudit {
                source_id: id.clone(),
                lifecycle_generation: 1,
            })
            .unwrap();
        let CatalogEvent::AuditCommitted { snapshot } = next_owner(&service, |e| {
            matches!(e, CatalogEvent::AuditCommitted { .. })
        }) else {
            panic!()
        };
        for (index, name) in ["anchor.wav", "same.wav", "variant.wav"]
            .into_iter()
            .enumerate()
        {
            service
                .submit(CatalogCommand::RequestFeatureAnalysis {
                    source_id: id.clone(),
                    lifecycle_generation: 1,
                    expected_revision: snapshot.committed_revision,
                    request_id: index as u64 + 1,
                    relative_path: name.into(),
                    cancellation: yield_session::FeatureAnalysisCancellation::new(),
                })
                .unwrap();
            let event = next_owner(&service, |e| {
                matches!(
                    e,
                    CatalogEvent::FeatureAnalysisState {
                        state: yield_session::FeatureAnalysisState::Ready { .. }
                            | yield_session::FeatureAnalysisState::Blocked { .. },
                        ..
                    }
                )
            });
            assert!(
                matches!(
                    event,
                    CatalogEvent::FeatureAnalysisState {
                        state: yield_session::FeatureAnalysisState::Ready { .. },
                        ..
                    }
                ),
                "{event:?}"
            );
        }
        (
            OwnerFixture {
                _guard: guard,
                _profile: profile,
                _base: base,
                root,
                _config: config,
            },
            service,
            snapshot,
        )
    }
    fn next_owner(
        service: &yield_catalog::CatalogService,
        matches: impl Fn(&CatalogEvent) -> bool,
    ) -> CatalogEvent {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Ok(event) = service.try_recv_event() {
                if matches(&event) {
                    return event;
                }
            }
            assert!(Instant::now() < deadline, "owner completion timeout");
            std::thread::yield_now();
        }
    }
    fn install_owned(
        view: &mut Browser,
        fixture: &OwnerFixture,
        snapshot: &yield_catalog::CatalogSnapshot,
    ) {
        let root = fixture.root.path().to_path_buf();
        let mut session = SourceSession::new(root.clone());
        session.source_id = Some(snapshot.source_id.clone());
        view.source_sessions = vec![session];
        view.active_source = Some(0);
        view.root = Some(root.clone());
        view.source_registry_loaded = true;
        view.catalog_activation = Some(CatalogActivation {
            source_id: snapshot.source_id.clone(),
            root: root.clone(),
            lifecycle_generation: snapshot.lifecycle_generation,
            registered: true,
            registration_admitted: true,
            root_identity: Some(snapshot.root_identity.clone()),
            audit_finished: true,
            audit_error: None,
            audit_retryable: false,
            force_reload: false,
            fallback_to_scan: false,
        });
        view.entries = snapshot
            .manifest
            .iter()
            .map(|entry| yield_core::AudioFile {
                path: root.join(&entry.relative_path),
                relative_path: entry.relative_path.clone(),
                byte_len: entry.file_size,
                duration_seconds: None,
                sample_rate: None,
                playback_type: None,
                curation: None,
            })
            .collect();
        view.view_model = yield_core::BrowserViewModel::new(&view.entries);
        view.catalog_metadata
            .install_projection(CatalogMetadataContext {
                source_id: snapshot.source_id.clone(),
                lifecycle_generation: snapshot.lifecycle_generation,
                root,
                root_identity: snapshot.root_identity.clone(),
                directory_generation: snapshot.directory_generation,
                revision: snapshot.committed_revision,
                entry_indices: Arc::new(
                    view.entries
                        .iter()
                        .enumerate()
                        .map(|(i, e)| (e.relative_path.clone(), i))
                        .collect(),
                ),
            });
    }
    /// Run the browser's real poll against the real catalog until `done`.
    fn wait_until(
        browser: &gpui::Entity<Browser>,
        cx: &mut gpui::VisualTestContext,
        done: impl Fn(&Browser) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let is_done = browser.update(cx, |view, cx| {
                view.poll_source_registry(cx);
                done(view)
            });
            if is_done {
                break;
            }
            assert!(Instant::now() < deadline, "similarity never settled");
            std::thread::sleep(Duration::from_millis(2));
        }
        cx.run_until_parked();
    }
    fn names(view: &Browser) -> Vec<String> {
        view.view_model
            .rows()
            .iter()
            .map(|row| {
                let path = &view.entries[row.entry_index].relative_path;
                path.to_string_lossy().into_owned()
            })
            .collect()
    }
    fn is_ranked(view: &Browser) -> bool {
        view.view_model.is_similarity_active()
    }
    fn failure(view: &Browser) -> Option<SharedString> {
        view.similarity_list.active.as_ref()?.failure.clone()
    }
    fn open<'a>(
        cx: &'a mut TestAppContext,
    ) -> (
        OwnerFixture,
        gpui::Entity<Browser>,
        &'a mut gpui::VisualTestContext,
    ) {
        let (fixture, service, snapshot) = owner();
        cx.set_global(crate::theme::ActiveTheme::default());
        cx.set_global(SourceRegistryGlobal::for_catalog_fixture(service));
        let (browser, cx) = cx.add_window_view(|_, cx| Browser::new(cx));
        cx.simulate_resize(gpui::size(px(1400.), px(900.)));
        browser.update(cx, |view, cx| {
            install_owned(view, &fixture, &snapshot);
            cx.notify();
        });
        cx.run_until_parked();
        (fixture, browser, cx)
    }
    fn click(cx: &mut gpui::VisualTestContext, selector: &'static str) {
        let target = cx.debug_bounds(selector).expect(selector);
        cx.simulate_click(target.center(), gpui::Modifiers::none());
        cx.run_until_parked();
    }
    fn shutdown(cx: &mut gpui::VisualTestContext) {
        cx.update(|_, app| {
            app.update_global::<SourceRegistryGlobal, _>(|global, _| global.shutdown());
        });
    }

    #[gpui::test]
    fn the_icon_pins_its_sample_and_ranks_the_others_with_aspect_bars(cx: &mut TestAppContext) {
        let (_fixture, browser, cx) = open(cx);
        let before = browser.read_with(cx, |view, _| names(view));
        assert_eq!(
            before,
            ["anchor.wav", "missing.wav", "same.wav", "variant.wav"]
        );
        // Pin the last row, so that reaching the top is the search's doing.
        click(cx, "sample-similarity-anchor-3");
        wait_until(&browser, cx, is_ranked);

        browser.read_with(cx, |view, _| {
            let ranked = names(view);
            assert_eq!(ranked.len(), 3, "the unprepared sample has no rank");
            assert_eq!(ranked[0], "variant.wav");
            let scores = view.similarity_list.active.as_ref().unwrap();
            let score = |name: &str| {
                let index = before.iter().position(|entry| entry == name).unwrap();
                ranking(&view.similarity_list.aspects, &scores.levels[index]).unwrap()
            };
            assert!(score(&ranked[1]) >= score(&ranked[2]));
        });
        // Bars belong to entries: 3 is the pinned sample itself and is full.
        let full = f32::from(
            cx.debug_bounds("sample-similarity-bar-3-0")
                .unwrap()
                .size
                .height,
        );
        let other = f32::from(
            cx.debug_bounds("sample-similarity-bar-0-0")
                .unwrap()
                .size
                .height,
        );
        assert!((full - 16.0).abs() < 0.1, "{full}");
        assert!(other < full, "{other}");
        assert!(cx.debug_bounds("sample-similarity-bar").is_some());

        // Column sorting would break the ranking, and a name filter narrows it.
        browser.update(cx, |view, cx| {
            let ranked = names(view);
            view.toggle_sort(yield_core::SortColumn::Size, cx);
            assert_eq!(names(view), ranked);
            view.view_model.set_query(&view.entries, "same");
            assert_eq!(names(view), ["variant.wav", "same.wav"]);
            view.view_model.set_query(&view.entries, "");
        });
        click(cx, "sample-similarity-close");
        browser.read_with(cx, |view, _| {
            assert!(view.similarity_list.active.is_none());
            assert_eq!(names(view), before);
        });
        shutdown(cx);
    }

    #[gpui::test]
    fn an_unprepared_reference_explains_itself_and_recovers(cx: &mut TestAppContext) {
        use yield_session::SamplePreparationUpdate;
        let (_fixture, browser, cx) = open(cx);
        let report = |view: &mut Browser, state, cx: &mut Context<Browser>| {
            let activation = view.catalog_activation.as_ref().unwrap();
            let update = SamplePreparationUpdate {
                source_id: activation.source_id.clone(),
                lifecycle_generation: activation.lifecycle_generation,
                replaces_all: true,
                changes: vec![("missing.wav".into(), state)],
                ready: 0,
                total: 1,
            };
            view.apply_catalog_event(CatalogEvent::SamplePreparation(update), cx);
        };
        browser.update(cx, |view, cx| {
            report(view, SamplePreparation::Pending, cx);
            view.toggle_similarity_anchor("missing.wav".into(), cx);
        });
        wait_until(&browser, cx, |view| failure(view).is_some());
        browser.update(cx, |view, cx| {
            assert!(failure(view).unwrap().contains("still being prepared"));
            assert_eq!(names(view).len(), 4, "the ordinary list stays usable");
            let context = view.catalog_metadata.context().unwrap();
            let analysis = CatalogCommand::RequestFeatureAnalysis {
                source_id: context.source_id,
                lifecycle_generation: context.lifecycle_generation,
                expected_revision: context.revision,
                request_id: 90,
                relative_path: "missing.wav".into(),
                cancellation: yield_session::FeatureAnalysisCancellation::new(),
            };
            catalog::submit_catalog_command(analysis, cx).unwrap();
            // The catalog handles this search after the analysis above, as it would after
            // announcing that the sample is ready.
            report(view, SamplePreparation::Ready, cx);
        });
        wait_until(&browser, cx, |view| {
            is_ranked(view) || failure(view).is_some_and(|text| !text.contains("prepared"))
        });
        browser.read_with(cx, |view, _| {
            assert_eq!(failure(view), None);
            assert_eq!(names(view)[0], "missing.wav");
            assert_eq!(names(view).len(), 4);
        });
        shutdown(cx);
    }

    #[gpui::test]
    fn a_catalog_update_repeats_the_search_without_dropping_the_ranking(cx: &mut TestAppContext) {
        let (_fixture, browser, cx) = open(cx);
        browser.update(cx, |view, cx| {
            view.toggle_similarity_anchor("same.wav".into(), cx);
        });
        wait_until(&browser, cx, is_ranked);
        browser.update(cx, |view, cx| {
            let ranked = names(view);
            let mut context = view.catalog_metadata.context().unwrap();
            context.revision += 1;
            view.catalog_metadata.install_projection(context);
            view.view_model.set_entries(&view.entries);
            assert!(!poll(view, cx));
            let search = view.similarity_list.active.as_ref().unwrap();
            assert!(search.attempt.is_some(), "the new revision is searched");
            assert_eq!(names(view), ranked);

            // A different file list cannot use the old positions.
            view.entries.pop();
            view.view_model.set_entries(&view.entries);
            assert!(!is_ranked(view));
            close(view);
            assert!(view.similarity_list.active.is_none());
        });
        shutdown(cx);
    }

    #[test]
    fn bar_heights_are_full_when_identical_and_empty_when_unrelated() {
        assert_eq!(level(1.0), 1.0);
        assert!(level(0.0).abs() < 1e-6);
        assert!(level(-0.5).abs() < 1e-6);
        assert!(level(0.9) > level(0.8));
    }

    #[test]
    fn ranking_blends_enabled_aspects_by_weight() {
        let mut aspects = [AspectControl::default(); 5];
        let levels = [Some(0.5), Some(1.0), None, Some(0.0), Some(0.5)];
        assert_eq!(ranking(&aspects, &levels), Some(0.5));
        aspects[3].enabled = false;
        aspects[0].weight = 0.0;
        assert_eq!(ranking(&aspects, &levels), Some(0.75));
        aspects = [AspectControl {
            enabled: false,
            weight: 1.0,
        }; 5];
        assert_eq!(ranking(&aspects, &levels), Some(0.5));
        assert_eq!(ranking(&aspects, &[None; 5]), None);
    }
}
