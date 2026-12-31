#[cfg(test)]
mod fixtures {
    use super::super::*;
    use crate::SamplePreparation::{self, *};
    use std::io::{Seek, SeekFrom, Write};

    /// A WAV beyond the scanner's inline hash limit, sparse so the fixture stays cheap.
    fn write_large_wav(path: &Path) {
        write_test_wav(path, 48_000, 48_000);
        let data_bytes = 9 * 1024 * 1024_u32;
        let mut file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.seek(SeekFrom::Start(4)).unwrap();
        file.write_all(&(data_bytes + 36).to_le_bytes()).unwrap();
        file.seek(SeekFrom::Start(40)).unwrap();
        file.write_all(&data_bytes.to_le_bytes()).unwrap();
        file.set_len(u64::from(data_bytes) + 44).unwrap();
    }

    /// Follow progress until every sample is settled, checking the running counts on the way.
    fn settled(service: &CatalogService) -> (BTreeMap<PathBuf, SamplePreparation>, usize) {
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut states = BTreeMap::new();
        let mut updates = 0;
        loop {
            assert!(Instant::now() < deadline, "preparation stalled: {states:?}");
            let Ok(CatalogEvent::SamplePreparation(update)) =
                service.recv_event_timeout(Duration::from_millis(50))
            else {
                continue;
            };
            assert!(update.replaces_all || updates > 0);
            updates += 1;
            if update.replaces_all {
                states.clear();
            }
            states.extend(update.changes);
            assert_eq!(update.total, states.len());
            let ready = states.values().filter(|state| **state == Ready).count();
            assert_eq!(update.ready, ready);
            if !states.values().any(|state| *state == Pending) {
                return (states, updates);
            }
        }
    }

    fn observer(fixture: &Fixture, source: &SourceId) -> rusqlite::Connection {
        SourceDatabase::open_connection_with_role_and_database_root(
            fixture.root.path(),
            fixture
                .guard
                .profile_root()
                .join(catalog_profile_child(source)),
            yield_library::sample_sources::SourceDatabaseConnectionRole::UiRead,
        )
        .unwrap()
    }

    fn feature_claims(fixture: &Fixture, source: &SourceId) -> i64 {
        observer(fixture, source)
            .query_row(
                "SELECT coalesce(sum(readiness_claim_generation),0) FROM analysis_jobs",
                [],
                |row| row.get(0),
            )
            .unwrap()
    }

    fn expect(entries: &[(&str, SamplePreparation)]) -> BTreeMap<PathBuf, SamplePreparation> {
        entries
            .iter()
            .map(|(path, state)| (PathBuf::from(path), *state))
            .collect()
    }

    #[test]
    fn new_changed_and_reopened_sources_prepare_themselves() {
        let fixture = Fixture::new("sample-preparation");
        let root = fixture.root.path();
        write_test_wav(&root.join("a.wav"), 16_000, 16_000);
        write_test_wav(&root.join("b.wav"), 16_000, 8_000);
        write_large_wav(&root.join("large.wav"));
        fs::write(root.join("broken.wav"), b"not a WAV").unwrap();
        fs::write(root.join("loop.aif"), b"not an AIFF").unwrap();
        let source = SourceId::from_string("sample-preparation");
        let service = CatalogService::start(&fixture.guard).unwrap();
        let snapshot = register_and_audit(&service, root, &source);
        // Off until asked for, and enabled here so no update is consumed by the audit helper.
        assert!(service.try_recv_event().is_err());
        service.enable_sample_preparation(None);
        assert!(
            snapshot
                .manifest
                .iter()
                .any(|entry| entry.content_hash.is_none())
        );
        let mut expected = expect(&[
            ("a.wav", Ready),
            ("b.wav", Ready),
            ("broken.wav", Failed),
            ("large.wav", Ready),
            ("loop.aif", Unsupported),
        ]);
        assert_eq!(settled(&service).0, expected);

        // A later scan prepares only what it found.
        let claims = feature_claims(&fixture, &source);
        write_test_wav(&root.join("new.wav"), 16_000, 4_000);
        service
            .submit(CatalogCommand::RequestAudit {
                source_id: source.clone(),
                lifecycle_generation: 1,
            })
            .unwrap();
        expected.insert("new.wav".into(), Ready);
        assert_eq!(settled(&service).0, expected);
        assert_eq!(feature_claims(&fixture, &source), claims + 1);
        service.shutdown();

        // Losing one stored vector while closed is repaired on reopening, and nothing else runs.
        let database = observer(&fixture, &source).path().unwrap().to_owned();
        let removed = rusqlite::Connection::open(database)
            .unwrap()
            .execute(
                "DELETE FROM source_feature_artifacts WHERE target_key=
                 (SELECT min(target_key) FROM source_feature_artifacts)",
                [],
            )
            .unwrap();
        assert_eq!(removed, 1);
        let service = CatalogService::start(&fixture.guard).unwrap();
        register_and_audit(&service, root, &source);
        service.enable_sample_preparation(None);
        assert_eq!(settled(&service).0, expected);
        assert_eq!(feature_claims(&fixture, &source), claims + 2);
        service.shutdown();
    }

    #[test]
    fn the_first_source_is_prepared_before_the_others() {
        // Both ways round, so map order alone is unlikely to satisfy the assertion.
        for first in 0..2 {
            let fixture = Fixture::new(&format!("sample-preparation-order-{first}"));
            let other_root = tempfile::tempdir().unwrap();
            let service = CatalogService::start(&fixture.guard).unwrap();
            let sources = ["one", "two"].map(SourceId::from_string);
            let roots: [&Path; 2] = [fixture.root.path(), other_root.path()];
            for (root, source) in roots.into_iter().zip(&sources) {
                for index in 0..4 {
                    write_test_wav(&root.join(format!("{index}.wav")), 16_000, 8_000 + index);
                }
                register_and_audit(&service, root, source);
            }
            service.enable_sample_preparation(Some(sources[first].clone()));
            // Progress events are throttled per source, so claims show the order of the work.
            let deadline = Instant::now() + Duration::from_secs(4);
            while feature_claims(&fixture, &sources[1 - first]) == 0 {
                assert!(Instant::now() < deadline, "preparation stalled");
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(feature_claims(&fixture, &sources[first]), 4);
            service.shutdown();
        }
    }
}
