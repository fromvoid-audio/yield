//! Shows which samples are fully prepared, from the catalog's background progress.
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use gpui::Hsla;
use yield_design::Theme;
use yield_library::sample_sources::SourceId;
use yield_session::{SamplePreparation, SamplePreparationUpdate};

use crate::theme::color;

/// Last known preparation of each Source seen this session.
#[derive(Default)]
pub(super) struct SamplePreparationState {
    sources: HashMap<SourceId, SourcePreparation>,
}

struct SourcePreparation {
    lifecycle_generation: u64,
    states: HashMap<PathBuf, SamplePreparation>,
    pending: bool,
    ready: usize,
    total: usize,
}

impl SourcePreparation {
    fn update_pending(&mut self) {
        self.pending = self
            .states
            .values()
            .any(|state| *state == SamplePreparation::Pending);
    }
}

impl SamplePreparationState {
    pub(super) fn apply(&mut self, update: &SamplePreparationUpdate) {
        if update.replaces_all {
            let mut source = SourcePreparation {
                lifecycle_generation: update.lifecycle_generation,
                states: update.changes.iter().cloned().collect(),
                pending: false,
                ready: update.ready,
                total: update.total,
            };
            source.update_pending();
            self.sources.insert(update.source_id.clone(), source);
            return;
        }
        let Some(source) = self.sources.get_mut(&update.source_id) else {
            return;
        };
        if source.lifecycle_generation != update.lifecycle_generation {
            return;
        }
        source.states.extend(update.changes.iter().cloned());
        source.ready = update.ready;
        source.total = update.total;
        source.update_pending();
    }

    /// State of one listed sample. A file listed before the catalog has planned it is pending;
    /// `None` means the Source has not reported at all, so nothing can be said about it.
    pub(super) fn sample(&self, source_id: &SourceId, path: &Path) -> Option<SamplePreparation> {
        let source = self.sources.get(source_id)?;
        Some(
            source
                .states
                .get(path)
                .copied()
                .unwrap_or(SamplePreparation::Pending),
        )
    }

    /// "3,200 / 5,223" while samples are outstanding, and nothing once every one is settled.
    pub(super) fn source_progress(&self, source_id: &SourceId) -> Option<String> {
        let source = self.sources.get(source_id)?;
        source
            .pending
            .then(|| format!("{} / {}", grouped(source.ready), grouped(source.total)))
    }
}

/// Grey until prepared. Failed and unsupported samples are as finished as they will get, so they
/// use normal text with a mark instead of looking stuck.
pub(super) fn name_color(state: Option<SamplePreparation>, theme: &Theme) -> Hsla {
    color(match state {
        Some(SamplePreparation::Pending) => theme.colors.text_disabled,
        _ => theme.colors.text_primary,
    })
}

/// Why a settled sample cannot be used for similarity.
pub(super) fn problem(state: Option<SamplePreparation>) -> Option<&'static str> {
    match state? {
        SamplePreparation::Failed => Some("Similarity analysis failed for this file"),
        SamplePreparation::Unsupported => {
            Some("Similarity analysis does not support this file's format or size")
        }
        SamplePreparation::Pending | SamplePreparation::Ready => None,
    }
}

fn grouped(count: usize) -> String {
    let digits = count.to_string();
    let mut text = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update(
        replaces_all: bool,
        lifecycle_generation: u64,
        changes: &[(&str, SamplePreparation)],
        ready: usize,
    ) -> SamplePreparationUpdate {
        SamplePreparationUpdate {
            source_id: SourceId::from_string("source"),
            lifecycle_generation,
            replaces_all,
            changes: changes
                .iter()
                .map(|(path, state)| (PathBuf::from(path), *state))
                .collect(),
            ready,
            total: 1_002,
        }
    }

    #[test]
    fn progress_turns_grey_samples_normal_and_disappears_when_settled() {
        use SamplePreparation::*;
        let source = SourceId::from_string("source");
        let mut state = SamplePreparationState::default();
        assert_eq!(state.sample(&source, Path::new("a.wav")), None);
        state.apply(&update(
            true,
            1,
            &[("a.wav", Pending), ("b.wav", Ready)],
            1_000,
        ));
        assert_eq!(state.sample(&source, Path::new("a.wav")), Some(Pending));
        assert_eq!(state.sample(&source, Path::new("new.wav")), Some(Pending));
        assert_eq!(
            state.source_progress(&source).as_deref(),
            Some("1,000 / 1,002")
        );
        // A late update from a retired registration must not change the current one.
        state.apply(&update(false, 0, &[("a.wav", Ready)], 1_001));
        assert_eq!(state.sample(&source, Path::new("a.wav")), Some(Pending));
        state.apply(&update(false, 1, &[("a.wav", Failed)], 1_000));
        assert_eq!(state.source_progress(&source), None);
        let failed = state.sample(&source, Path::new("a.wav"));
        assert!(problem(failed).is_some());
        let theme = Theme::default();
        assert_eq!(name_color(failed, &theme), name_color(Some(Ready), &theme));
        assert_ne!(
            name_color(Some(Pending), &theme),
            name_color(failed, &theme)
        );
    }
}
