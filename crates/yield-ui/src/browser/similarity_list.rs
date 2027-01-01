//! Similarity search shown inside the sample list.
//!
//! Activating a sample's similarity icon pins it to the top of the browser and ranks the other
//! samples below it. The catalog scores the whole source once; choosing and weighting aspects
//! only reorders those scores.
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::{AnyElement, Context, FontWeight, ScrollStrategy, SharedString, div, prelude::*, px};
use yield_core::AudioFile;
use yield_design::Theme;
use yield_library::sample_sources::SourceId;
use yield_session::{
    AspectScores, CatalogCommand, CatalogEvent, CatalogSubmitError, SamplePreparation,
    SimilarityAspect, SimilarityCancellation, SimilarityDispatchFailure, SourceSimilarityRequest,
};

use super::{Browser, catalog, sample_preparation, toolbar::tooltip};
use crate::theme::color;

const ASPECTS: [(SimilarityAspect, &str, &str); 5] = [
    (
        SimilarityAspect::Overall,
        "Overall",
        "Every measured property together",
    ),
    (
        SimilarityAspect::Spectrum,
        "Spectrum",
        "Broad frequency shape",
    ),
    (SimilarityAspect::Timbre, "Timbre", "Tone color"),
    (
        SimilarityAspect::Pitch,
        "Pitch",
        "Tonal center, estimated from the spectrum",
    ),
    (SimilarityAspect::Amplitude, "Amp", "Loudness and envelope"),
];
const WEIGHT_STEP: f32 = 0.25;
/// Ask again when an accepted request has produced no answer for this long.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);
/// Pause before asking again when the catalog had moved on from the browser's revision.
const STALE_RETRY: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(super) struct SimilarityListState {
    next_generation: u64,
    active: Option<Search>,
    aspects: [AspectControl; 5],
}

#[derive(Clone, Copy)]
struct AspectControl {
    enabled: bool,
    weight: f32,
}

impl Default for AspectControl {
    fn default() -> Self {
        Self {
            enabled: true,
            weight: 1.0,
        }
    }
}

struct Search {
    anchor: PathBuf,
    relative_anchor: PathBuf,
    attempt: Option<Attempt>,
    /// Circumstances the latest answer was computed for.
    answered: Option<Inputs>,
    /// Bar heights from 0 to 1 per entry, in browser entry order.
    levels: Vec<AspectScores>,
    failure: Option<SharedString>,
}

struct Attempt {
    request: SourceSimilarityRequest,
    cancellation: SimilarityCancellation,
    inputs: Inputs,
    retry_at: Instant,
}

impl Drop for Attempt {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

/// Everything that can change a search's answer. A search is repeated when this changes.
#[derive(Clone, PartialEq)]
struct Inputs {
    source_id: SourceId,
    lifecycle: u64,
    revision: u64,
    entry_count: usize,
    anchor: Option<SamplePreparation>,
    source_is_preparing: bool,
}

impl Inputs {
    /// Return `None` until the catalog has confirmed the browser's current file list.
    fn current(browser: &Browser, anchor: &Path) -> Option<Self> {
        let context = browser.catalog_metadata.context_ref()?;
        let preparation = &browser.sample_preparation;
        (context.entry_indices.len() == browser.entries.len()).then(|| Self {
            source_id: context.source_id.clone(),
            lifecycle: context.lifecycle_generation,
            revision: context.revision,
            entry_count: browser.entries.len(),
            anchor: preparation.sample(&context.source_id, anchor),
            source_is_preparing: preparation.source_progress(&context.source_id).is_some(),
        })
    }
}

/// Convert a cosine to a bar height: 1 for the same direction, 0 for nothing in common.
///
/// Cosines of real samples crowd towards 1 (the median pair scores 0.8 for spectrum), so the
/// angle between the descriptors is used instead. It keeps both ends and the order of results
/// while making near matches distinguishable.
fn level(cosine: f32) -> f32 {
    1.0 - cosine.clamp(0.0, 1.0).acos() / std::f32::consts::FRAC_PI_2
}

/// Weighted mean of the available levels. With nothing enabled, `Overall` decides.
fn ranking(aspects: &[AspectControl; 5], levels: &AspectScores) -> Option<f32> {
    let weight = |control: &AspectControl| {
        if control.enabled { control.weight } else { 0.0 }
    };
    if aspects.iter().all(|control| weight(control) <= 0.0) {
        return levels[SimilarityAspect::Overall.index()];
    }
    let (sum, total) = aspects
        .iter()
        .zip(levels)
        .filter_map(|(control, level)| level.map(|level| (level, weight(control))))
        .fold((0.0, 0.0), |(sum, total), (level, weight)| {
            (sum + level * weight, total + weight)
        });
    (total > 0.0).then(|| sum / total)
}

/// Return to the ordinary list without touching focus; for use when the source goes away.
pub(super) fn close(browser: &mut Browser) {
    browser.similarity_list.active = None;
    browser.view_model.clear_similarity(&browser.entries);
}

/// Repeat the search when its inputs changed or its answer went missing.
pub(super) fn poll(browser: &mut Browser, cx: &mut Context<Browser>) -> bool {
    let Some(search) = browser.similarity_list.active.as_ref() else {
        return false;
    };
    let Some(inputs) = Inputs::current(browser, &search.relative_anchor) else {
        return false;
    };
    let is_waiting = search
        .attempt
        .as_ref()
        .is_some_and(|attempt| attempt.inputs == inputs && Instant::now() < attempt.retry_at);
    let is_answered = search.answered.as_ref() == Some(&inputs)
        && (search.failure.is_some() || browser.view_model.is_similarity_active());
    if is_waiting || (is_answered && search.attempt.is_none()) {
        return false;
    }
    if !browser
        .entries
        .iter()
        .any(|entry| entry.path == search.anchor)
    {
        browser.close_similarity(cx);
        browser.set_playback_status("The similarity search ended because its sample is gone");
        return true;
    }
    submit(browser, inputs, cx)
}

fn submit(browser: &mut Browser, inputs: Inputs, cx: &mut Context<Browser>) -> bool {
    let state = &mut browser.similarity_list;
    let Some(search) = state.active.as_mut() else {
        return false;
    };
    search.attempt = None;
    state.next_generation += 1;
    let request = search
        .relative_anchor
        .to_str()
        .ok_or(SimilarityDispatchFailure::InvalidInput)
        .and_then(|anchor| {
            SourceSimilarityRequest::new(
                inputs.source_id.clone(),
                inputs.lifecycle,
                inputs.revision,
                state.next_generation,
                anchor.to_owned(),
                inputs.entry_count,
            )
        });
    let Ok(request) = request else {
        search.failure = Some("This sample or source is outside the search limits".into());
        search.answered = Some(inputs);
        return true;
    };
    let cancellation = SimilarityCancellation::new();
    let submitted = catalog::submit_catalog_command(
        CatalogCommand::RequestSimilarity {
            request: request.clone(),
            cancellation: cancellation.clone(),
        },
        cx,
    );
    match submitted {
        Ok(()) => {
            search.attempt = Some(Attempt {
                request,
                cancellation,
                inputs,
                retry_at: Instant::now() + ANSWER_TIMEOUT,
            });
            false
        }
        // The next poll asks again.
        Err(CatalogSubmitError::Full | CatalogSubmitError::NotReady) => false,
        Err(error) => {
            search.failure = Some(format!("The catalog is unavailable: {error}").into());
            search.answered = Some(inputs);
            true
        }
    }
}

/// Install the answer to the current request and ignore every other one.
pub(super) fn apply_catalog_event(
    browser: &mut Browser,
    event: &CatalogEvent,
    cx: &mut Context<Browser>,
) -> bool {
    let CatalogEvent::SimilarityCompleted {
        request, result, ..
    } = event
    else {
        return false;
    };
    let Some(search) = browser.similarity_list.active.as_ref() else {
        return true;
    };
    let current = Inputs::current(browser, &search.relative_anchor);
    let Some(search) = browser.similarity_list.active.as_mut() else {
        return true;
    };
    let Some(attempt) = search
        .attempt
        .take_if(|attempt| attempt.request == *request)
    else {
        return true;
    };
    // Scores are positional, so they may only meet the file list they were computed for.
    let same_files = current.as_ref().is_some_and(|inputs| {
        inputs.source_id == attempt.inputs.source_id
            && inputs.lifecycle == attempt.inputs.lifecycle
            && inputs.revision == attempt.inputs.revision
            && inputs.entry_count == attempt.inputs.entry_count
    });
    if !same_files {
        return true;
    }
    match result {
        Ok(scores) => {
            let is_first = search.levels.is_empty();
            search.levels = scores
                .iter()
                .map(|scores| scores.map(|score| score.map(level)))
                .collect();
            search.answered = Some(attempt.inputs.clone());
            search.failure = None;
            browser.rank_by_similarity(cx);
            if is_first {
                browser
                    .list_scroll_handle
                    .scroll_to_item(0, ScrollStrategy::Top);
            }
        }
        Err(SimilarityDispatchFailure::StaleSource | SimilarityDispatchFailure::Cancelled) => {
            let mut attempt = attempt;
            attempt.retry_at = Instant::now() + STALE_RETRY;
            search.attempt = Some(attempt);
        }
        Err(error) => {
            search.failure = Some(failure_message(*error, attempt.inputs.anchor).into());
            search.answered = Some(attempt.inputs.clone());
            // Results for earlier content of this sample no longer describe it.
            search.levels.clear();
            browser.show_ordinary_list(cx);
        }
    }
    cx.notify();
    true
}

fn failure_message(
    error: SimilarityDispatchFailure,
    anchor: Option<SamplePreparation>,
) -> &'static str {
    match error {
        SimilarityDispatchFailure::AnchorUnavailable => match anchor {
            None | Some(SamplePreparation::Pending) => {
                "This sample is still being prepared. Results will appear when it is ready."
            }
            settled => sample_preparation::problem(settled)
                .unwrap_or("This sample's similarity data could not be read"),
        },
        _ => "Similarity data could not be read",
    }
}

impl Browser {
    /// Start a search from one sample, or end it when that sample is already the reference.
    pub(super) fn toggle_similarity_anchor(
        &mut self,
        relative_path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        if self
            .similarity_list
            .active
            .as_ref()
            .is_some_and(|search| search.relative_anchor == relative_path)
        {
            self.close_similarity(cx);
            return;
        }
        let Some(entry) = self
            .entries
            .iter()
            .find(|entry| entry.relative_path == relative_path)
        else {
            self.set_playback_status("This sample is no longer in the source");
            cx.notify();
            return;
        };
        self.similarity_list.active = Some(Search {
            anchor: entry.path.clone(),
            relative_anchor: relative_path,
            attempt: None,
            answered: None,
            levels: Vec::new(),
            failure: None,
        });
        // An earlier sample's ranking must not appear under this one.
        self.show_ordinary_list(cx);
        poll(self, cx);
        self.start_source_registry_poll(cx);
        cx.notify();
    }

    fn close_similarity(&mut self, cx: &mut Context<Self>) {
        self.similarity_list.active = None;
        self.show_ordinary_list(cx);
        cx.notify();
    }

    fn show_ordinary_list(&mut self, cx: &mut Context<Self>) {
        if self.view_model.is_similarity_active() {
            self.reorder_samples(cx, |view| {
                view.view_model.clear_similarity(&view.entries);
            });
        }
    }

    fn rank_by_similarity(&mut self, cx: &mut Context<Self>) {
        self.reorder_samples(cx, |view| {
            let state = &view.similarity_list;
            if let Some(search) = state.active.as_ref() {
                let scores = search
                    .levels
                    .iter()
                    .map(|levels| ranking(&state.aspects, levels))
                    .collect();
                view.view_model
                    .set_similarity(&view.entries, &search.anchor, scores);
            }
        });
    }

    /// Change the list order while keeping the focused sample focused.
    fn reorder_samples(&mut self, cx: &mut Context<Self>, reorder: impl FnOnce(&mut Self)) {
        self.invalidate_file_handoff();
        let focused = self.browser_focus_id();
        let position = self.selected_visible_position();
        self.reset_browser_focus_state();
        self.context_menu = None;
        reorder(self);
        self.reconcile_selection();
        self.restore_explicit_projection_focus(focused, position, cx);
    }

    fn change_similarity_aspect(
        &mut self,
        index: usize,
        change: impl FnOnce(&mut AspectControl),
        cx: &mut Context<Self>,
    ) {
        change(&mut self.similarity_list.aspects[index]);
        // Before the first results there is nothing to reorder; they will use the new choice.
        if self.view_model.is_similarity_active() {
            self.rank_by_similarity(cx);
        }
        cx.notify();
    }
}

/// Leading icon that makes one row the similarity reference, separate from row selection.
pub(super) fn anchor_button(
    browser: &Browser,
    entry: &AudioFile,
    index: usize,
    theme: &Theme,
    cx: &mut Context<Browser>,
) -> AnyElement {
    let is_anchor = browser
        .similarity_list
        .active
        .as_ref()
        .is_some_and(|search| search.anchor == entry.path);
    let path = entry.path.clone();
    div()
        .id(("sample-similarity-anchor", index))
        .debug_selector(move || format!("sample-similarity-anchor-{index}"))
        .flex_none()
        .w(px(20.))
        .cursor_pointer()
        .when(is_anchor, |icon| {
            icon.text_color(color(theme.colors.accent))
        })
        .tooltip(tooltip(
            if is_anchor {
                "Close the similarity search"
            } else {
                "Find similar samples"
            }
            .into(),
        ))
        .child(if is_anchor { "●" } else { "○" })
        .on_click(cx.listener(move |view, _, _, cx| {
            cx.stop_propagation();
            // The list may have been replaced since this row was drawn.
            if let Some(entry) = view.entries.get(index).filter(|entry| entry.path == path) {
                view.toggle_similarity_anchor(entry.relative_path.clone(), cx);
            }
        }))
        .into_any_element()
}

/// One vertical bar per aspect: full when identical, empty when nothing is shared.
pub(super) fn bars_cell(browser: &Browser, index: usize, width: f32, theme: &Theme) -> AnyElement {
    let levels = browser
        .similarity_list
        .active
        .as_ref()
        .and_then(|search| search.levels.get(index).copied())
        .unwrap_or_default();
    let height = (theme.spacing.row_height - 6.0).max(4.0);
    let description = ASPECTS
        .iter()
        .zip(levels)
        .map(|((_, name, _), level)| match level {
            Some(level) => format!("{name} {:.0}%", level * 100.0),
            None => format!("{name} –"),
        })
        .collect::<Vec<_>>()
        .join("  ");
    div()
        .id(("sample-similarity-bars", index))
        .debug_selector(move || format!("sample-similarity-bars-{index}"))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(3.))
        .w(px(width))
        .h_full()
        .overflow_hidden()
        .pl(px(theme.spacing.control_gap))
        .tooltip(tooltip(description.into()))
        .children(
            browser
                .similarity_list
                .aspects
                .iter()
                .zip(levels)
                .enumerate()
                .map(|(aspect, (control, level))| {
                    div()
                        .flex()
                        .flex_col()
                        .justify_end()
                        .flex_none()
                        .w(px(8.))
                        .h(px(height))
                        .bg(color(theme.colors.border))
                        // Aspects that do not affect the order stay readable but step back.
                        .when(!control.enabled, |bar| bar.opacity(0.35))
                        .child(
                            div()
                                .debug_selector(move || {
                                    format!("sample-similarity-bar-{index}-{aspect}")
                                })
                                .w_full()
                                .h(px(height * level.unwrap_or(0.0)))
                                .bg(color(theme.colors.similarity_aspects[aspect])),
                        )
                }),
        )
        .into_any_element()
}

/// Strip above the column headers: the reference sample, aspect controls and a close button.
pub(super) fn render_bar(
    browser: &Browser,
    theme: &Theme,
    cx: &mut Context<Browser>,
) -> Option<AnyElement> {
    let search = browser.similarity_list.active.as_ref()?;
    let name = search.anchor.file_name()?.to_string_lossy().into_owned();
    let status = if let Some(failure) = &search.failure {
        failure.clone()
    } else if search.levels.is_empty() {
        "Finding similar samples…".into()
    } else if search
        .answered
        .as_ref()
        .is_some_and(|inputs| inputs.source_is_preparing)
    {
        "More results will appear when this source is fully prepared".into()
    } else {
        SharedString::default()
    };
    // One line that scrolls sideways, so narrow windows and large text keep room for samples.
    let mut content = div()
        .id("sample-similarity-bar-content")
        .flex()
        .flex_1()
        .min_w_0()
        .items_center()
        .gap(px(theme.spacing.control_gap))
        .overflow_x_scroll()
        .whitespace_nowrap()
        .child(div().flex_none().child("Similar to"))
        .child(
            div()
                .flex_none()
                .max_w(px(280.))
                .overflow_hidden()
                .text_ellipsis()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color(theme.colors.text_primary))
                .child(name),
        );
    for (index, (_, name, help)) in ASPECTS.into_iter().enumerate() {
        content = content.child(aspect_control(browser, index, name, help, theme, cx));
    }
    let close = div()
        .id("sample-similarity-close")
        .debug_selector(|| "sample-similarity-close".into())
        .flex_none()
        .px(px(4.))
        .cursor_pointer()
        .tooltip(tooltip("Close the similarity search".into()))
        .child("✕")
        .on_click(cx.listener(|view, _, _, cx| view.close_similarity(cx)));
    let bar = div()
        .debug_selector(|| "sample-similarity-bar".into())
        .flex()
        .flex_none()
        .items_center()
        .gap(px(theme.spacing.control_gap))
        .w_full()
        .min_w_0()
        .px(px(theme.spacing.row_padding_x))
        .py(px(3.))
        .bg(color(theme.colors.surface_raised))
        .border_b(px(theme.spacing.border_width))
        .border_color(color(theme.colors.border))
        .text_size(px(theme.typography.small_size))
        .text_color(color(theme.colors.text_muted))
        .child(content.child(div().flex_none().child(status)))
        .child(close);
    Some(bar.into_any_element())
}

fn aspect_control(
    browser: &Browser,
    index: usize,
    name: &'static str,
    help: &'static str,
    theme: &Theme,
    cx: &mut Context<Browser>,
) -> impl IntoElement + use<> {
    let control = browser.similarity_list.aspects[index];
    let step = |label: &'static str, sign: &'static str, delta: f32| {
        div()
            .id((label, index))
            .debug_selector(move || format!("sample-similarity-weight-{label}-{index}"))
            .px(px(3.))
            .cursor_pointer()
            .child(sign)
            .on_click(cx.listener(move |view, _, _, cx| {
                let change = |control: &mut AspectControl| {
                    control.weight = (control.weight + delta).clamp(0.0, 1.0);
                };
                view.change_similarity_aspect(index, change, cx);
            }))
    };
    let decrease = step("minus", "−", -WEIGHT_STEP);
    let increase = step("plus", "+", WEIGHT_STEP);
    div()
        .flex()
        .flex_none()
        .items_center()
        .px(px(4.))
        .border(px(theme.spacing.border_width))
        .border_color(color(theme.colors.border))
        .when(!control.enabled, |chip| chip.opacity(0.5))
        .child(
            div()
                .id(("sample-similarity-enable", index))
                .debug_selector(move || format!("sample-similarity-enable-{index}"))
                .flex()
                .items_center()
                .gap(px(4.))
                .cursor_pointer()
                .tooltip(tooltip(
                    format!("{help}. Click to include or exclude it from the ranking.").into(),
                ))
                .child(
                    div()
                        .w(px(8.))
                        .h(px(8.))
                        .bg(color(theme.colors.similarity_aspects[index])),
                )
                .child(name)
                .on_click(cx.listener(move |view, _, _, cx| {
                    let change = |control: &mut AspectControl| control.enabled = !control.enabled;
                    view.change_similarity_aspect(index, change, cx);
                })),
        )
        .child(decrease)
        .child(format!("{:.0}%", control.weight * 100.0))
        .child(increase)
}

#[cfg(test)]
#[path = "similarity_list_tests.rs"]
mod tests;
