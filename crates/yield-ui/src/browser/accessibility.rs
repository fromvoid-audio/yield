//! Native accessibility controls owned by the browser window.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use async_channel::Receiver;
use gpui::{Context, FocusHandle, Task, Window, canvas, prelude::*};
use raw_window_handle::HasWindowHandle;
use yield_core::{
    COLLECTION_COUNT, CurationQueueScope, PLAYBACK_AGE_CHIPS, PLAYBACK_TYPE_FILTERS,
    PlaybackAgeChip, RATING_FILTER_LEVELS, SortColumn, SortDirection,
};
use yield_platform::accessibility::{
    AxAction, AxChild, AxEvent, AxFrame, AxRegistry, AxRole, AxSlider,
};

use super::metronome_settings::{
    BEATS as METRONOME_BEATS, OFFBEATS as METRONOME_OFFBEATS, SOUND as METRONOME_SOUND,
    SOUNDS as METRONOME_SOUNDS, VOLUME as METRONOME_VOLUME,
};
use super::{Browser, tag_library};

pub(super) const ADD_SOURCE: &str = "browser-add-source";
pub(super) const FOLDER_SCOPE: &str = "browser-folder-scope";
pub(super) const REFRESH_SOURCE: &str = "browser-refresh-source";
pub(super) const SHOW_EMPTY_FOLDERS: &str = "browser-show-empty-folders";
pub(super) const SEARCH: &str = "browser-search";
pub(super) const TAG_FILTER_INPUT: &str = "browser-tag-filter-input";
pub(super) const TAG_FILTER_TOGGLE: &str = "browser-tag-filter-toggle";
pub(super) const HARVEST_FILTER_TOGGLE: &str = "browser-harvest-filter-toggle";
pub(super) const HARVEST_FILTER_SCOPE: &str = "browser-harvest-filter-scope";
pub(super) const CURATION_QUEUE_TOGGLE: &str = "browser-curation-queue-toggle";
pub(super) const CURATION_QUEUE_SCOPE: &str = "browser-curation-queue-scope";
pub(super) const RANDOM_NAVIGATION: &str = "browser-random-navigation";
pub(super) const NAME_VIEW_MODE: &str = "browser-name-view-mode";
pub(super) const JOB_DETAILS: &str = "status-job-details";
const JOB_DETAILS_PANEL: &str = "status-job-details-panel";
const JOB_RETRY: &str = "status-job-retry";
const JOB_CANCEL: &str = "status-job-cancel";
const PLAY: &str = "transport-play";
const STOP: &str = "transport-stop";
const LOOP: &str = "transport-loop";
const FOCUS_LOADED: &str = "transport-focus-loaded";
const SIMILAR: &str = "transport-similar-sections";
const BPM_SNAP: &str = "transport-bpm-snap";
const ZERO_CROSSING: &str = "transport-zero-crossing";
const BEAT_GUIDES: &str = "transport-beat-guides";
const TRANSIENT_MARKERS: &str = "transport-transient-markers";
const TRANSIENT_SENSITIVITY: &str = "transport-transient-sensitivity";
const BEAT_COUNT: &str = "transport-beat-count";
const METRONOME: &str = "transport-metronome";
const RANDOM_AUDITION: &str = "transport-random-audition";
const NORMALIZED_AUDITION: &str = "transport-normalized-audition";
const VOLUME: &str = "transport-volume";
const WAVEFORM: &str = "transport-waveform";
const PLAYMARK_TIMING: &str = "transport-playmark-timing";
pub(super) const COLLECTION_RENAME: &str = "browser-collection-rename-input";
const SETTINGS_OPEN: &str = "settings-open";
const SETTINGS_CLOSE: &str = "settings-close";
const THEME_CHOOSE: &str = "settings-theme-choose";
const THEME_RELOAD: &str = "settings-theme-reload";
const THEME_RESET: &str = "settings-theme-reset";
const MOTION: &str = "settings-motion";
const TEXT_SCALE: &str = "settings-text-scale";
const AUTOPLAY: &str = "settings-autoplay";
const ANTI_CLICK: &str = "settings-anti-click-toggle";
const ANTI_CLICK_FADE_DECREASE: &str = "settings-anti-click-fade-decrease";
const ANTI_CLICK_FADE_INCREASE: &str = "settings-anti-click-fade-increase";
const HELP_TIPS: &str = "settings-help-tips";
const VISUAL_EFFECT_PRESET: &str = "settings-visual-effect-preset";
const VISUAL_EFFECT_TOGGLE: &str = "settings-visual-effect-toggle";
const VISUAL_EFFECT_STRENGTH_DECREASE: &str = "settings-visual-effect-strength-decrease";
const VISUAL_EFFECT_STRENGTH_INCREASE: &str = "settings-visual-effect-strength-increase";
const USER_SHADER_IMPORT: &str = "settings-user-shader-import";
const USER_SHADER_CANCEL: &str = "settings-user-shader-cancel";
const USER_SHADER_APPROVE: &str = "settings-user-shader-approve";
const USER_SHADER_REVOKE: &str = "settings-user-shader-revoke";
const USER_SHADER_CLEAR: &str = "settings-user-shader-clear";
const USER_SHADER_COPY: &str = "settings-user-shader-copy";
const USER_SHADER_TOGGLE: &str = "settings-user-shader-toggle";
const USER_SHADER_STATUS: &str = "settings-user-shader-status";
const USER_SHADER_PREVIEW: &str = "settings-user-shader-preview";
const RATING_DECAY_DECREASE: &str = "settings-rating-decay-decrease";
const RATING_DECAY_INCREASE: &str = "settings-rating-decay-increase";
const TRASH_CHOOSE: &str = "settings-trash-choose";
const TRASH_CLEAR: &str = "settings-trash-clear";
const STORAGE_REFRESH: &str = "settings-storage-refresh";
const CACHE_CLEAR: &str = "settings-cache-clear";
const PAYLOAD_DOWNLOAD: &str = super::update_payload::DOWNLOAD_ID;
const PAYLOAD_RETIRE: &str = super::update_payload::RETIRE_ID;
const PAYLOAD_STATUS: &str = super::update_payload::STATUS_ID;
const THEME_STATUS: &str = "settings-theme-status";
const GENERAL_STATUS: &str = "settings-general-status";
const MAINTENANCE_STATUS: &str = "settings-maintenance-status";
const LINK: &str = super::link_settings::CONTROL;
const LINK_STATUS: &str = super::link_settings::STATUS;
const AUDITION_TEMPO: &str = super::tempo_audition::CONTROL;

const SETTINGS_ORDER: &[&str] = &[
    THEME_CHOOSE,
    THEME_RELOAD,
    THEME_RESET,
    MOTION,
    TEXT_SCALE,
    AUTOPLAY,
    ANTI_CLICK,
    ANTI_CLICK_FADE_DECREASE,
    ANTI_CLICK_FADE_INCREASE,
    METRONOME_VOLUME,
    METRONOME_BEATS,
    METRONOME_OFFBEATS,
    METRONOME_SOUND,
    METRONOME_SOUNDS[0].0,
    METRONOME_SOUNDS[1].0,
    METRONOME_SOUNDS[2].0,
    METRONOME_SOUNDS[3].0,
    LINK,
    AUDITION_TEMPO,
    HELP_TIPS,
    VISUAL_EFFECT_PRESET,
    VISUAL_EFFECT_TOGGLE,
    VISUAL_EFFECT_STRENGTH_DECREASE,
    VISUAL_EFFECT_STRENGTH_INCREASE,
    USER_SHADER_IMPORT,
    USER_SHADER_CANCEL,
    USER_SHADER_APPROVE,
    USER_SHADER_REVOKE,
    USER_SHADER_CLEAR,
    USER_SHADER_COPY,
    USER_SHADER_TOGGLE,
    SETTINGS_CLOSE,
    RATING_DECAY_DECREASE,
    RATING_DECAY_INCREASE,
    TRASH_CHOOSE,
    TRASH_CLEAR,
    STORAGE_REFRESH,
    CACHE_CLEAR,
    PAYLOAD_DOWNLOAD,
    PAYLOAD_RETIRE,
];

fn button(
    id: &'static str,
    label: impl Into<String>,
    value: Option<String>,
    enabled: bool,
) -> AxChild {
    AxChild {
        id: id.into(),
        role: AxRole::Button,
        label: label.into(),
        value,
        enabled,
    }
}

fn toggle(id: &'static str, label: impl Into<String>, on: bool, enabled: bool) -> AxChild {
    AxChild {
        id: id.into(),
        role: AxRole::CheckBox,
        label: label.into(),
        value: Some(if on { "On" } else { "Off" }.into()),
        enabled,
    }
}

fn text_scale_button(percent: u16, enabled: bool) -> AxChild {
    button(
        TEXT_SCALE,
        "Text size",
        Some(format!("{percent}%")),
        enabled,
    )
}

pub(super) fn sort_id(column: SortColumn) -> &'static str {
    match column {
        SortColumn::Name => "browser-sort-name",
        SortColumn::Rating => "browser-sort-rating",
        SortColumn::PlaybackType => "browser-sort-type",
        SortColumn::Collection => "browser-sort-collection",
        SortColumn::Extension => "browser-sort-extension",
        SortColumn::Size => "browser-sort-size",
        SortColumn::LastPlayed => "browser-sort-last-played",
    }
}

pub(super) fn collection_filter_id(slot: usize) -> String {
    format!("browser-collection-filter-{slot}")
}

pub(super) fn playback_type_filter_id(index: usize) -> String {
    format!("browser-type-filter-{index}")
}

pub(super) fn playback_age_filter_id(index: usize) -> String {
    format!("browser-age-filter-{index}")
}

pub(super) fn rating_filter_id(index: usize) -> String {
    format!("browser-rating-filter-{index}")
}

pub(super) fn harvest_choice_id(index: usize) -> String {
    format!("browser-harvest-filter-choice-{index}")
}

pub(super) fn curation_queue_choice_id(index: usize) -> String {
    format!("browser-curation-queue-choice-{index}")
}

fn visible_sort_columns(
    view: &Browser,
    window: &Window,
    cx: &Context<Browser>,
) -> Vec<(SortColumn, &'static str)> {
    let theme = crate::theme::active(cx);
    let visibility =
        super::view::browser_column_visibility(f32::from(window.bounds().size.width), &theme);
    view.column_layout
        .visible_order(visibility)
        .into_iter()
        .filter_map(|column| {
            column.sort_column().map(|sort| {
                let label = match column {
                    super::column_layout::BrowserColumn::Collection => "Collection",
                    super::column_layout::BrowserColumn::Extension => "Extension",
                    _ => column.label(),
                };
                (sort, label)
            })
        })
        .collect()
}

pub(super) fn source_id(root: &Path) -> String {
    format!("browser-source:{:?}", root.as_os_str())
}

pub(super) fn forget_id(root: &Path) -> String {
    format!("browser-forget-source:{:?}", root.as_os_str())
}

pub(super) fn folder_id(root: &Path, folder: &Path) -> String {
    format!(
        "browser-folder:{:?}:{:?}",
        root.as_os_str(),
        folder.as_os_str()
    )
}

pub(super) fn folder_toggle_id(root: &Path, folder: &Path) -> String {
    format!(
        "browser-folder-toggle:{:?}:{:?}",
        root.as_os_str(),
        folder.as_os_str()
    )
}

pub(super) fn sample_id(path: &Path) -> String {
    format!("browser-sample:{:?}", path.as_os_str())
}

pub(super) struct BrowserAccessibility {
    registry: Rc<RefCell<AxRegistry>>,
    last_controls: RefCell<Vec<AxChild>>,
    last_volume: Cell<Option<f32>>,
    last_metronome_volume: Cell<Option<f32>>,
    visible_sources: Vec<PathBuf>,
    visible_folders: Vec<PathBuf>,
    visible_samples: Vec<PathBuf>,
    recent_sample_focus_ids: VecDeque<String>,
    recent_sample_focus_set: HashSet<String>,
    control_focus: HashMap<String, FocusHandle>,
    add_focus: FocusHandle,
    scope_focus: FocusHandle,
    refresh_focus: FocusHandle,
    _events: Task<()>,
    _activation: gpui::Subscription,
}

impl BrowserAccessibility {
    pub(super) fn new(
        window: &mut Window,
        cx: &mut Context<Browser>,
        job_details_focus: FocusHandle,
        metronome_focus: [(&'static str, FocusHandle); 4],
    ) -> Option<Self> {
        let handle = match window.window_handle() {
            Ok(handle) => handle,
            Err(error) => {
                eprintln!("browser accessibility window handle: {error}");
                return None;
            }
        };
        let (registry, receiver) = match AxRegistry::new(handle) {
            Ok(result) => result,
            Err(error) => {
                eprintln!("browser accessibility registry: {error:?}");
                return None;
            }
        };
        let activation = cx.observe_window_activation(window, |view, window, cx| {
            view.sync_browser_accessibility(window, cx);
            window.refresh();
            cx.notify();
        });
        let mut control_focus = HashMap::new();
        for id in [
            RANDOM_NAVIGATION,
            SHOW_EMPTY_FOLDERS,
            NAME_VIEW_MODE,
            TAG_FILTER_TOGGLE,
            HARVEST_FILTER_TOGGLE,
            HARVEST_FILTER_SCOPE,
            CURATION_QUEUE_TOGGLE,
            CURATION_QUEUE_SCOPE,
            PLAY,
            STOP,
            LOOP,
            FOCUS_LOADED,
            SIMILAR,
            BPM_SNAP,
            ZERO_CROSSING,
            BEAT_GUIDES,
            TRANSIENT_MARKERS,
            TRANSIENT_SENSITIVITY,
            METRONOME,
            RANDOM_AUDITION,
            NORMALIZED_AUDITION,
        ] {
            control_focus.insert(id.to_owned(), cx.focus_handle());
        }
        for family in super::filter_family::FAMILIES {
            control_focus.insert(
                super::filter_family::id(family).to_owned(),
                cx.focus_handle(),
            );
        }
        control_focus.insert(JOB_DETAILS.to_owned(), job_details_focus);
        for id in SETTINGS_ORDER.iter().copied().chain([SETTINGS_OPEN]) {
            control_focus.insert(id.to_owned(), cx.focus_handle());
        }
        control_focus.extend(metronome_focus.map(|(id, focus)| (id.to_owned(), focus)));
        for column in [
            SortColumn::Name,
            SortColumn::Rating,
            SortColumn::PlaybackType,
            SortColumn::Collection,
            SortColumn::Extension,
            SortColumn::Size,
            SortColumn::LastPlayed,
        ] {
            control_focus.insert(sort_id(column).to_owned(), cx.focus_handle());
        }
        for slot in 0..COLLECTION_COUNT {
            control_focus.insert(collection_filter_id(slot), cx.focus_handle());
        }
        for index in 0..PLAYBACK_TYPE_FILTERS.len() {
            control_focus.insert(playback_type_filter_id(index), cx.focus_handle());
        }
        for index in 0..PLAYBACK_AGE_CHIPS.len() {
            control_focus.insert(playback_age_filter_id(index), cx.focus_handle());
        }
        for index in 0..RATING_FILTER_LEVELS.len() {
            control_focus.insert(rating_filter_id(index), cx.focus_handle());
        }
        for index in 0..9 {
            control_focus.insert(harvest_choice_id(index), cx.focus_handle());
        }
        for index in 0..3 {
            control_focus.insert(curation_queue_choice_id(index), cx.focus_handle());
        }
        Some(Self {
            registry: Rc::new(RefCell::new(registry)),
            last_controls: RefCell::new(Vec::new()),
            last_volume: Cell::new(None),
            last_metronome_volume: Cell::new(None),
            visible_sources: Vec::new(),
            visible_folders: Vec::new(),
            visible_samples: Vec::new(),
            recent_sample_focus_ids: VecDeque::new(),
            recent_sample_focus_set: HashSet::new(),
            control_focus,
            add_focus: cx.focus_handle(),
            scope_focus: cx.focus_handle(),
            refresh_focus: cx.focus_handle(),
            _events: Self::receive(receiver, window, cx),
            _activation: activation,
        })
    }

    fn receive(
        receiver: Receiver<AxEvent>,
        window: &Window,
        cx: &mut Context<Browser>,
    ) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = receiver.recv().await {
                if this
                    .update_in(cx, |view, window, cx| {
                        if tag_library::is_open(view)
                            || view
                                .accessibility
                                .as_ref()
                                .is_none_or(|ax| !ax.registry.borrow().contains(&event.id))
                        {
                            return;
                        }
                        if super::unsupported_entries::handle_accessibility(
                            view, &event, window, cx,
                        ) {
                            return;
                        }
                        let Some(ax) = view.accessibility.as_ref() else {
                            return;
                        };
                        let focus = if event.id == SEARCH {
                            view.search_input.read(cx).focus_handle()
                        } else if event.id == TAG_FILTER_INPUT {
                            view.tag_filter_input.read(cx).focus_handle()
                        } else if event.id == BEAT_COUNT {
                            view.beat_count_input.read(cx).focus_handle()
                        } else if event.id == PLAYMARK_TIMING {
                            view.playmark_timing_input.read(cx).focus_handle()
                        } else if event.id == AUDITION_TEMPO {
                            view.tempo_audition.input.read(cx).focus_handle()
                        } else if event.id == COLLECTION_RENAME {
                            view.collection_rename_input.read(cx).focus_handle()
                        } else if event.id == VOLUME {
                            view.volume_focus_handle.clone()
                        } else if event.id == WAVEFORM {
                            view.waveform_focus_handle.clone()
                        } else if matches!(event.id.as_str(), JOB_RETRY | JOB_CANCEL) {
                            view.job_details_focus_handle.clone()
                        } else if let Some(focus) = ax.focus_handle(&event.id) {
                            focus
                        } else {
                            return;
                        };
                        let source_action =
                            view.source_rows()
                                .into_iter()
                                .find_map(|(index, root, _, _, _)| {
                                    ax.visible_sources
                                        .contains(&root)
                                        .then(|| {
                                            if event.id == source_id(&root) {
                                                Some((index, false))
                                            } else if event.id == forget_id(&root) {
                                                Some((index, true))
                                            } else {
                                                None
                                            }
                                        })
                                        .flatten()
                                });
                        let folder_action = view.root.as_deref().and_then(|root| {
                            view.folder_rows().into_iter().find_map(|row| {
                                if !ax.visible_folders.contains(&row.path) {
                                    return None;
                                }
                                if event.id == folder_id(root, &row.path) {
                                    Some((row.path.clone(), false))
                                } else if row.has_children
                                    && row.path != Path::new(".")
                                    && event.id == folder_toggle_id(root, &row.path)
                                {
                                    Some((row.path.clone(), true))
                                } else {
                                    None
                                }
                            })
                        });
                        let sample_action = view.view_model.rows().iter().find_map(|row| {
                            let entry = view.entries.get(row.entry_index)?;
                            (ax.visible_samples.contains(&entry.path)
                                && event.id == sample_id(&entry.path))
                            .then_some(row.entry_index)
                        });
                        let sort_action =
                            visible_sort_columns(view, window, cx).into_iter().find_map(
                                |(column, _)| (event.id == sort_id(column)).then_some(column),
                            );
                        let collection_action = (0..COLLECTION_COUNT)
                            .find(|&slot| event.id == collection_filter_id(slot));
                        let playback_type_action = PLAYBACK_TYPE_FILTERS
                            .iter()
                            .enumerate()
                            .find_map(|(index, &kind)| {
                                (event.id == playback_type_filter_id(index)).then_some(kind)
                            });
                        let playback_age_action =
                            PLAYBACK_AGE_CHIPS
                                .iter()
                                .enumerate()
                                .find_map(|(index, &chip)| {
                                    (event.id == playback_age_filter_id(index)).then_some(chip)
                                });
                        let rating_action =
                            RATING_FILTER_LEVELS
                                .iter()
                                .enumerate()
                                .find_map(|(index, &level)| {
                                    (event.id == rating_filter_id(index)).then_some(level)
                                });
                        let harvest_choice_action = view
                            .harvest_filter
                            .menu_open
                            .then(|| {
                                yield_session::HarvestFilterChoice::ALL
                                    .into_iter()
                                    .enumerate()
                                    .find_map(|(i, c)| {
                                        (event.id == harvest_choice_id(i)).then_some(c)
                                    })
                            })
                            .flatten();
                        let curation_scope_action = super::curation_queue::scope_menu_open(view)
                            .then(|| {
                                [
                                    CurationQueueScope::All,
                                    CurationQueueScope::Ratings,
                                    CurationQueueScope::Tags,
                                ]
                                .into_iter()
                                .enumerate()
                                .find_map(|(index, scope)| {
                                    (event.id == curation_queue_choice_id(index)).then_some(scope)
                                })
                            })
                            .flatten();
                        let filter_family_action = super::filter_family::FAMILIES
                            .into_iter()
                            .find(|family| event.id == super::filter_family::id(*family));
                        let extra_action = matches!(
                            event.id.as_str(),
                            TAG_FILTER_INPUT
                                | COLLECTION_RENAME
                                | TAG_FILTER_TOGGLE
                                | HARVEST_FILTER_TOGGLE
                                | HARVEST_FILTER_SCOPE
                                | CURATION_QUEUE_TOGGLE
                                | CURATION_QUEUE_SCOPE
                                | RANDOM_NAVIGATION
                                | NAME_VIEW_MODE
                                | JOB_DETAILS
                                | JOB_RETRY
                                | JOB_CANCEL
                        ) || sort_action.is_some()
                            || collection_action.is_some()
                            || playback_type_action.is_some()
                            || playback_age_action.is_some()
                            || rating_action.is_some();
                        let extra_action = extra_action
                            || harvest_choice_action.is_some()
                            || curation_scope_action.is_some()
                            || filter_family_action.is_some();
                        let transport_action = matches!(
                            event.id.as_str(),
                            PLAY | STOP
                                | LOOP
                                | FOCUS_LOADED
                                | SIMILAR
                                | BPM_SNAP
                                | ZERO_CROSSING
                                | BEAT_GUIDES
                                | TRANSIENT_MARKERS
                                | TRANSIENT_SENSITIVITY
                                | BEAT_COUNT
                                | METRONOME
                                | RANDOM_AUDITION
                                | NORMALIZED_AUDITION
                                | VOLUME
                                | WAVEFORM
                                | PLAYMARK_TIMING
                        );
                        let settings_action = event.id == SETTINGS_OPEN
                            || SETTINGS_ORDER.contains(&event.id.as_str());
                        if !matches!(
                            event.id.as_str(),
                            ADD_SOURCE
                                | FOLDER_SCOPE
                                | REFRESH_SOURCE
                                | SHOW_EMPTY_FOLDERS
                                | SEARCH
                        ) && source_action.is_none()
                            && folder_action.is_none()
                            && sample_action.is_none()
                            && !extra_action
                            && !transport_action
                            && !settings_action
                        {
                            return;
                        }
                        if view.active_source.is_none()
                            && (collection_action.is_some()
                                || playback_type_action.is_some()
                                || rating_action.is_some()
                                || harvest_choice_action.is_some()
                                || curation_scope_action.is_some())
                        {
                            return;
                        }
                        if sample_action.is_some() && super::tag_filter::scope_pending(view) {
                            return;
                        }
                        if settings_action && !view.settings_control_enabled(&event.id, cx) {
                            return;
                        }
                        if matches!(
                            event.id.as_str(),
                            LOOP | ZERO_CROSSING | METRONOME | NORMALIZED_AUDITION | VOLUME
                        ) && !view.preferences_editable()
                        {
                            return;
                        }
                        if event.id == RANDOM_AUDITION && !view.random_audition_available() {
                            return;
                        }
                        if event.id == PLAY
                            && view.selected.is_none()
                            && view.playing_path.is_none()
                        {
                            return;
                        }
                        if event.id == WAVEFORM && view.waveform.is_none() {
                            return;
                        }
                        if matches!(
                            event.id.as_str(),
                            BPM_SNAP
                                | BEAT_GUIDES
                                | BEAT_COUNT
                                | TRANSIENT_MARKERS
                                | TRANSIENT_SENSITIVITY
                        ) && view.waveform.is_none()
                        {
                            return;
                        }
                        if event.id == SIMILAR
                            && (view.waveform.is_none() || view.waveform_play_region.is_none())
                        {
                            return;
                        }
                        if event.id == STOP
                            && view.playing_path.is_none()
                            && view.playback_init_intent.is_none()
                        {
                            return;
                        }
                        if event.id == PLAYMARK_TIMING
                            && !view.playmark_timing_editor.as_ref().is_some_and(|editor| {
                                view.playmark_timing_editor_is_current(editor)
                            })
                        {
                            return;
                        }
                        if event.id == SETTINGS_OPEN
                            && event.action == AxAction::Press
                            && !view.theme_settings_open
                        {
                            view.general_settings.previous_focus = window.focused(cx);
                        }
                        if event.id == COLLECTION_RENAME
                            && !view
                                .collection_rename_editor
                                .as_ref()
                                .is_some_and(|editor| {
                                    view.collection_rename_is_current(editor.slot)
                                })
                        {
                            return;
                        }
                        cx.activate(true);
                        window.activate_window();
                        window.focus(&focus);
                        if event.action == AxAction::Focus
                            && let Some((path, false)) = folder_action.as_ref()
                        {
                            view.mark_folder_keyboard_focus(path.clone());
                        }
                        if event.id == METRONOME_VOLUME {
                            let value = match event.action {
                                AxAction::SetValue(value) => value
                                    .parse::<f32>()
                                    .ok()
                                    .filter(|value| (0.0..=1.0).contains(value)),
                                AxAction::Increment | AxAction::Decrement => {
                                    let key = if event.action == AxAction::Increment {
                                        "right"
                                    } else {
                                        "left"
                                    };
                                    super::volume::keyboard_volume(
                                        view.metronome_settings.mix.volume,
                                        key,
                                        false,
                                    )
                                }
                                AxAction::Focus => None,
                                AxAction::Press => return,
                            };
                            if let Some(value) = value {
                                view.set_metronome_volume(value, cx);
                            }
                        } else if settings_action && event.id != AUDITION_TEMPO {
                            match event.action {
                                AxAction::Focus => {}
                                AxAction::Press => {
                                    view.perform_settings_action(&event.id, window, cx)
                                }
                                _ => return,
                            }
                        } else if event.id == SEARCH
                            || event.id == TAG_FILTER_INPUT
                            || event.id == PLAYMARK_TIMING
                            || event.id == COLLECTION_RENAME
                            || event.id == AUDITION_TEMPO
                        {
                            match event.action {
                                AxAction::SetValue(value) => {
                                    let search_input = if event.id == SEARCH {
                                        view.search_input.clone()
                                    } else if event.id == PLAYMARK_TIMING {
                                        view.playmark_timing_input.clone()
                                    } else if event.id == COLLECTION_RENAME {
                                        view.collection_rename_input.clone()
                                    } else if event.id == AUDITION_TEMPO {
                                        view.tempo_audition.input.clone()
                                    } else {
                                        view.tag_filter_input.clone()
                                    };
                                    window.defer(cx, move |_, cx| {
                                        search_input
                                            .update(cx, |input, cx| input.set_content(value, cx));
                                    });
                                }
                                AxAction::Focus => {}
                                AxAction::Press | AxAction::Increment | AxAction::Decrement => {
                                    return;
                                }
                            }
                        } else if event.id == BEAT_COUNT {
                            match event.action {
                                AxAction::SetValue(value) => {
                                    let input = view.beat_count_input.clone();
                                    window.defer(cx, move |_, cx| {
                                        input.update(cx, |input, cx| input.set_content(value, cx));
                                    });
                                }
                                AxAction::Focus => {}
                                _ => return,
                            }
                        } else if event.id == VOLUME {
                            match event.action {
                                AxAction::SetValue(value) => {
                                    let Ok(value) = value.parse::<f32>() else {
                                        return;
                                    };
                                    if !view.set_volume_from_accessibility(value, cx) {
                                        return;
                                    }
                                }
                                AxAction::Increment => {
                                    view.change_volume_from_key("arrowright", false, cx);
                                }
                                AxAction::Decrement => {
                                    view.change_volume_from_key("arrowleft", false, cx);
                                }
                                AxAction::Focus => {}
                                AxAction::Press => return,
                            }
                        } else if event.id == WAVEFORM {
                            if event.action != AxAction::Focus {
                                return;
                            }
                        } else if event.action == AxAction::Press {
                            match event.id.as_str() {
                                PLAY => view.toggle_playback(cx),
                                STOP => {
                                    view.stop_playback();
                                    cx.notify();
                                }
                                LOOP => view.toggle_loop(cx),
                                FOCUS_LOADED => view.focus_loaded_sample_in_browser(window, cx),
                                SIMILAR => super::similar_sections::toggle(view, cx),
                                BPM_SNAP => view.toggle_bpm_snap(cx),
                                ZERO_CROSSING => super::zero_crossing::toggle_from_accessibility(
                                    view, window, cx,
                                ),
                                BEAT_GUIDES => {
                                    view.beat_guides_enabled = !view.beat_guides_enabled;
                                    cx.notify();
                                }
                                TRANSIENT_MARKERS => super::transient_markers::toggle(view, cx),
                                TRANSIENT_SENSITIVITY => {
                                    super::transient_markers::cycle_sensitivity(view, cx)
                                }
                                METRONOME => view.toggle_metronome(cx),
                                RANDOM_AUDITION => view.request_random_audition(false, cx),
                                NORMALIZED_AUDITION => view.toggle_normalized_audition(cx),
                                ADD_SOURCE => view.prompt_for_source(cx),
                                FOLDER_SCOPE => view.toggle_folder_scope(cx),
                                REFRESH_SOURCE => view.refresh_active_source(cx),
                                SHOW_EMPTY_FOLDERS => view.toggle_empty_folder_visibility(cx),
                                TAG_FILTER_TOGGLE => super::tag_filter::toggle(view, cx),
                                HARVEST_FILTER_TOGGLE => super::harvest_filter::toggle(view, cx),
                                HARVEST_FILTER_SCOPE => {
                                    super::harvest_filter::toggle_menu(view, cx)
                                }
                                CURATION_QUEUE_TOGGLE => super::curation_queue::toggle(view, cx),
                                CURATION_QUEUE_SCOPE => {
                                    super::curation_queue::toggle_scope_menu(view, cx)
                                }
                                RANDOM_NAVIGATION => view.toggle_random_navigation(cx),
                                NAME_VIEW_MODE => view.toggle_sample_name_view_mode(cx),
                                JOB_DETAILS => {
                                    view.job_details_open = !view.job_details_open;
                                    cx.notify();
                                }
                                JOB_RETRY => {
                                    view.retry_current_job(cx);
                                    window.focus(&view.job_details_focus_handle);
                                }
                                JOB_CANCEL => {
                                    view.cancel_job_audit(cx);
                                    window.focus(&view.job_details_focus_handle);
                                }
                                _ if filter_family_action.is_some() => {
                                    view.toggle_filter_family(
                                        filter_family_action.expect("validated family action"),
                                        cx,
                                    );
                                }
                                _ => match source_action {
                                    Some((index, true)) => {
                                        view.forget_source(index, window, cx);
                                        if let Some(add_focus) = view.ax_focus(ADD_SOURCE) {
                                            window.focus(&add_focus);
                                        }
                                    }
                                    Some((index, false)) => {
                                        view.select_source(index, window, cx);
                                        window.focus(&focus);
                                    }
                                    None => match folder_action {
                                        Some((path, true)) => view.toggle_folder_expanded(path, cx),
                                        Some((path, false)) => {
                                            view.select_folder(path, window, cx);
                                            window.focus(&focus);
                                        }
                                        None => match sample_action {
                                            Some(index) => {
                                                view.select_entry_from_accessibility(index, cx)
                                            }
                                            _ => {
                                                if let Some(column) = sort_action {
                                                    view.toggle_sort(column, cx);
                                                } else if let Some(slot) = collection_action {
                                                    view.toggle_collection_filter(slot, cx);
                                                } else if let Some(kind) = playback_type_action {
                                                    view.toggle_playback_type_filter(kind, cx);
                                                } else if let Some(chip) = playback_age_action {
                                                    view.toggle_playback_age_filter(
                                                        chip, false, cx,
                                                    );
                                                } else if let Some(level) = rating_action {
                                                    view.toggle_rating_filter(level, cx);
                                                } else if let Some(choice) = harvest_choice_action {
                                                    super::harvest_filter::select(view, choice, cx);
                                                    if let Some(focus) =
                                                        view.ax_focus(HARVEST_FILTER_SCOPE)
                                                    {
                                                        window.focus(&focus);
                                                    }
                                                } else if let Some(scope) = curation_scope_action {
                                                    super::curation_queue::set_scope(
                                                        view, scope, cx,
                                                    );
                                                    if let Some(scope_focus) =
                                                        view.ax_focus(CURATION_QUEUE_SCOPE)
                                                    {
                                                        window.focus(&scope_focus);
                                                    }
                                                } else {
                                                    return;
                                                }
                                            }
                                        },
                                    },
                                },
                            }
                        }
                        view.sync_browser_accessibility(window, cx);
                        window.refresh();
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
    }

    fn focus_handle(&self, id: &str) -> Option<FocusHandle> {
        match id {
            ADD_SOURCE => Some(self.add_focus.clone()),
            FOLDER_SCOPE => Some(self.scope_focus.clone()),
            REFRESH_SOURCE => Some(self.refresh_focus.clone()),
            _ => self.control_focus.get(id).cloned(),
        }
    }
}

impl Browser {
    pub(super) fn handle_settings_accessibility_key(
        &mut self,
        key: &str,
        shift: bool,
        is_held: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.theme_settings_open {
            return false;
        }
        let Some(ax) = self.accessibility.as_ref() else {
            return false;
        };
        let focus_for = |id| {
            if id == AUDITION_TEMPO {
                Some(self.tempo_audition.input.read(cx).focus_handle())
            } else {
                ax.focus_handle(id)
            }
        };
        let current = SETTINGS_ORDER
            .iter()
            .copied()
            .find(|id| focus_for(id).is_some_and(|focus| focus.is_focused(window)));
        if key.eq_ignore_ascii_case("tab") {
            let available = SETTINGS_ORDER
                .iter()
                .copied()
                .filter(|id| self.settings_control_enabled(id, cx))
                .collect::<Vec<_>>();
            if available.is_empty() {
                return false;
            }
            let next = current
                .and_then(|id| available.iter().position(|item| *item == id))
                .map(|index| {
                    if shift {
                        (index + available.len() - 1) % available.len()
                    } else {
                        (index + 1) % available.len()
                    }
                })
                .unwrap_or(if shift { available.len() - 1 } else { 0 });
            if let Some(focus) = focus_for(available[next]) {
                window.focus(&focus);
                cx.notify();
                return true;
            }
        }
        if matches!(
            key.to_ascii_lowercase().as_str(),
            "enter" | "return" | "space"
        ) {
            if let Some(id) = current.filter(|id| *id != AUDITION_TEMPO) {
                if id != LINK || !is_held {
                    self.perform_settings_action(id, window, cx);
                }
                return true;
            }
        }
        false
    }

    fn settings_control_enabled(&self, id: &str, cx: &Context<Self>) -> bool {
        if id == SETTINGS_OPEN {
            return true;
        }
        if !self.theme_settings_open {
            return false;
        }
        let editable = self.preferences_editable();
        let busy = self.general_settings.maintenance_busy();
        let diagnostic_override = cx
            .try_global::<crate::theme::DebugPostEffectOverride>()
            .is_some_and(|state| state.enabled);
        match id {
            METRONOME_VOLUME | METRONOME_BEATS | METRONOME_OFFBEATS | METRONOME_SOUND => editable,
            id if METRONOME_SOUNDS.iter().any(|(option, _, _)| *option == id) => {
                editable && self.metronome_settings.menu_open()
            }
            SETTINGS_CLOSE | THEME_RESET | LINK | AUDITION_TEMPO => true,
            THEME_CHOOSE | MOTION | TEXT_SCALE | AUTOPLAY | ANTI_CLICK | HELP_TIPS => editable,
            ANTI_CLICK_FADE_DECREASE => editable && self.preferences.anti_click_settings().1 > 0.0,
            ANTI_CLICK_FADE_INCREASE => {
                editable
                    && self.preferences.anti_click_settings().1
                        < yield_session::MAX_ANTI_CLICK_FADE_MS
            }
            USER_SHADER_IMPORT => {
                editable
                    && self.preferences.ready_for_maintenance()
                    && !self.general_settings.user_shader_picker_open()
            }
            USER_SHADER_CANCEL => self.general_settings.user_shader_import_busy(),
            USER_SHADER_APPROVE => {
                let reviewed = self
                    .general_settings
                    .reviewed_user_shader_fingerprint
                    .as_deref();
                let confirmed = self.preferences.confirmed_snapshot();
                let current = confirmed
                    .and_then(|preferences| preferences.user_shader.as_ref())
                    .and_then(|shader| {
                        yield_session::user_shader_content_fingerprint(&shader.source).ok()
                    });
                editable
                    && !self.general_settings.user_shader_import_busy()
                    && current.as_deref().is_some_and(|fingerprint| {
                        reviewed == Some(fingerprint)
                            && confirmed
                                .and_then(|preferences| preferences.user_shader.as_ref())
                                .is_some_and(|shader| {
                                    shader.approved_fingerprint.as_deref() != Some(fingerprint)
                                })
                    })
            }
            USER_SHADER_REVOKE => self.preferences.effective().user_shader.is_some(),
            USER_SHADER_CLEAR => self.preferences.effective().user_shader.is_some(),
            USER_SHADER_COPY => self.preferences.effective().user_shader.is_some(),
            USER_SHADER_TOGGLE => {
                let has_source = self.preferences.effective().user_shader.is_some();
                let selected = self.user_shader_selected_for_controls();
                let debug_override = cx
                    .try_global::<crate::theme::DebugPostEffectOverride>()
                    .is_some_and(|state| state.enabled);
                has_source
                    && (selected
                        || (cfg!(target_os = "macos")
                            && !debug_override
                            && self.preferences.ready_for_maintenance()))
            }
            VISUAL_EFFECT_PRESET
            | VISUAL_EFFECT_STRENGTH_DECREASE
            | VISUAL_EFFECT_STRENGTH_INCREASE => editable && !diagnostic_override,
            VISUAL_EFFECT_TOGGLE => !diagnostic_override,
            THEME_RELOAD => editable && self.theme_load.pending_path.is_none(),
            RATING_DECAY_DECREASE => {
                editable
                    && self.general_settings.rating_decay_weeks
                        > yield_session::MIN_RATING_DECAY_WEEKS
            }
            RATING_DECAY_INCREASE => {
                editable
                    && self.general_settings.rating_decay_weeks
                        < yield_session::MAX_RATING_DECAY_WEEKS
            }
            TRASH_CHOOSE => editable && !busy && !self.general_settings.picking(),
            TRASH_CLEAR => editable && !busy,
            STORAGE_REFRESH => !busy,
            PAYLOAD_DOWNLOAD | PAYLOAD_RETIRE => {
                self.payload_control_enabled(id, cx).unwrap_or(false)
            }
            CACHE_CLEAR => {
                !busy && self.preferences.loaded() && editable && !self.preferences.has_pending()
            }
            _ => false,
        }
    }

    fn perform_settings_action(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.settings_control_enabled(id, cx) {
            return;
        }
        match id {
            SETTINGS_OPEN => self.toggle_theme_settings_from_accessibility(window, cx),
            SETTINGS_CLOSE => self.close_general_settings(window, cx),
            THEME_CHOOSE => self.choose_theme_from_accessibility(cx),
            THEME_RELOAD => self.reload_theme_from_accessibility(cx),
            THEME_RESET => self.reset_theme_from_accessibility(window, cx),
            MOTION => self.toggle_motion_from_accessibility(cx),
            TEXT_SCALE => self.toggle_text_scale_from_accessibility(cx),
            AUTOPLAY => self.toggle_autoplay_from_accessibility(cx),
            ANTI_CLICK => self.toggle_anti_click(cx),
            ANTI_CLICK_FADE_DECREASE => self.change_anti_click_fade(-1.0, cx),
            ANTI_CLICK_FADE_INCREASE => self.change_anti_click_fade(1.0, cx),
            METRONOME_BEATS => self.toggle_metronome_layer(false, cx),
            METRONOME_OFFBEATS => self.toggle_metronome_layer(true, cx),
            METRONOME_SOUND => self.toggle_metronome_sound_menu(window, cx),
            LINK => self.toggle_link(cx),
            HELP_TIPS => self.toggle_help_tooltips_from_accessibility(cx),
            VISUAL_EFFECT_PRESET => self.cycle_visual_effect_preset(cx),
            VISUAL_EFFECT_TOGGLE => self.toggle_visual_effect_from_accessibility(window, cx),
            VISUAL_EFFECT_STRENGTH_DECREASE => self.change_visual_effect_strength(-10, cx),
            VISUAL_EFFECT_STRENGTH_INCREASE => self.change_visual_effect_strength(10, cx),
            RATING_DECAY_DECREASE => self.change_rating_decay(-1, cx),
            RATING_DECAY_INCREASE => self.change_rating_decay(1, cx),
            TRASH_CHOOSE => self.choose_trash_folder_from_accessibility(cx),
            TRASH_CLEAR => self.clear_trash_folder_from_accessibility(cx),
            STORAGE_REFRESH => self.refresh_global_storage(cx),
            PAYLOAD_DOWNLOAD | PAYLOAD_RETIRE => {
                self.perform_payload_action(id, cx);
            }
            CACHE_CLEAR => self.clear_rebuildable_cache(cx),
            USER_SHADER_IMPORT => self.choose_user_shader_from_accessibility(window, cx),
            USER_SHADER_CANCEL => self.cancel_user_shader_import(cx),
            USER_SHADER_APPROVE => self.approve_user_shader_from_accessibility(cx),
            USER_SHADER_REVOKE => self.revoke_user_shader_approval(window, cx),
            USER_SHADER_CLEAR => self.clear_user_shader(window, cx),
            USER_SHADER_COPY => self.copy_user_shader_source(cx),
            USER_SHADER_TOGGLE => self.toggle_user_shader_from_accessibility(window, cx),
            _ => {
                if let Some((_, _, sound)) =
                    METRONOME_SOUNDS.iter().find(|(option, _, _)| *option == id)
                {
                    self.select_metronome_sound(*sound, window, cx);
                }
            }
        }
    }

    pub(super) fn ax_source_ids(&self, root: &Path) -> (Option<String>, Option<String>) {
        if self.accessibility.is_some() {
            (Some(source_id(root)), Some(forget_id(root)))
        } else {
            (None, None)
        }
    }

    pub(super) fn ax_folder_ids(&self, folder: &Path) -> (Option<String>, Option<String>) {
        match (self.accessibility.as_ref(), self.root.as_deref()) {
            (Some(_), Some(root)) => (
                Some(folder_id(root, folder)),
                Some(folder_toggle_id(root, folder)),
            ),
            _ => (None, None),
        }
    }

    pub(super) fn ax_sample_id(&self, path: &Path) -> Option<String> {
        self.accessibility.as_ref().map(|_| sample_id(path))
    }

    pub(super) fn update_ax_source_range(
        &mut self,
        range: std::ops::Range<usize>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.source_rows();
        let Some(ax) = self.accessibility.as_mut() else {
            return;
        };
        let visible_sources = range
            .filter_map(|position| rows.get(position).map(|row| row.1.clone()))
            .collect::<Vec<_>>();
        let mut visible_ids = HashSet::new();
        for root in &visible_sources {
            for id in [source_id(root), forget_id(root)] {
                visible_ids.insert(id.clone());
                ax.control_focus
                    .entry(id)
                    .or_insert_with(|| cx.focus_handle());
            }
        }
        ax.control_focus.retain(|id, _| {
            (!id.starts_with("browser-source:") && !id.starts_with("browser-forget-source:"))
                || visible_ids.contains(id)
        });
        ax.visible_sources = visible_sources;
        self.sync_browser_accessibility(window, cx);
    }

    pub(super) fn update_ax_folder_range(
        &mut self,
        range: std::ops::Range<usize>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self.folder_rows().to_vec();
        let Some(root) = self.root.as_deref() else {
            return;
        };
        let Some(ax) = self.accessibility.as_mut() else {
            return;
        };
        let visible_folders = range
            .filter_map(|position| rows.get(position).map(|row| row.path.clone()))
            .collect::<Vec<_>>();
        let focused_folder = self.folder_keyboard.as_ref().and_then(|state| {
            (state.root() == root && rows.iter().any(|row| row.path == state.focused()))
                .then(|| state.focused().to_path_buf())
        });
        let mut visible_ids = HashSet::new();
        for folder in &visible_folders {
            let has_toggle = rows
                .iter()
                .any(|row| row.path == *folder && row.has_children && row.path != Path::new("."));
            let id = folder_id(root, folder);
            visible_ids.insert(id.clone());
            ax.control_focus
                .entry(id)
                .or_insert_with(|| cx.focus_handle());
            if has_toggle {
                let id = folder_toggle_id(root, folder);
                visible_ids.insert(id.clone());
                ax.control_focus
                    .entry(id)
                    .or_insert_with(|| cx.focus_handle());
            }
        }
        // A transient empty virtual-list range must not retire the keyboard target's handle.
        if let Some(path) = focused_folder {
            let id = folder_id(root, &path);
            visible_ids.insert(id.clone());
            ax.control_focus
                .entry(id)
                .or_insert_with(|| cx.focus_handle());
        }
        ax.control_focus.retain(|id, _| {
            (!id.starts_with("browser-folder:") && !id.starts_with("browser-folder-toggle:"))
                || visible_ids.contains(id)
        });
        ax.visible_folders = visible_folders;
        self.sync_browser_accessibility(window, cx);
    }

    pub(super) fn update_ax_sample_range(
        &mut self,
        range: std::ops::Range<usize>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let focused_sample_id = self
            .browser_focus_id()
            .as_ref()
            .and_then(|id| self.view_model.visible_position_for(id))
            .and_then(|position| self.view_model.rows().get(position))
            .and_then(|row| self.entries.get(row.entry_index))
            .map(|entry| sample_id(&entry.path));
        let visible_samples = range
            .filter_map(|position| {
                let row = self.view_model.rows().get(position)?;
                self.entries
                    .get(row.entry_index)
                    .map(|entry| entry.path.clone())
            })
            .collect::<Vec<_>>();
        let Some(ax) = self.accessibility.as_mut() else {
            return;
        };
        let mut visible_ids = HashSet::new();
        for path in &visible_samples {
            let id = sample_id(path);
            visible_ids.insert(id.clone());
            if let std::collections::hash_map::Entry::Vacant(entry) =
                ax.control_focus.entry(id.clone())
            {
                entry.insert(cx.focus_handle());
                if ax.recent_sample_focus_set.insert(id.clone()) {
                    ax.recent_sample_focus_ids.push_back(id);
                }
            }
        }
        // The virtual list reports overlapping ranges during one paint. Keep a
        // bounded recent set so a row's focus handle survives those range changes.
        while ax.recent_sample_focus_ids.len() > 128 {
            let Some(id) = ax.recent_sample_focus_ids.pop_front() else {
                break;
            };
            ax.recent_sample_focus_set.remove(&id);
            if !visible_ids.contains(&id) && focused_sample_id.as_ref() != Some(&id) {
                ax.control_focus.remove(&id);
            }
        }
        ax.control_focus.retain(|id, _| {
            !id.starts_with("browser-sample:")
                || visible_ids.contains(id)
                || focused_sample_id.as_ref() == Some(id)
                || ax.recent_sample_focus_set.contains(id)
        });
        ax.visible_samples = visible_samples;
        self.sync_browser_accessibility(window, cx);
    }

    pub(super) fn sync_browser_accessibility(&self, window: &Window, cx: &mut Context<Self>) {
        let Some(ax) = self.accessibility.as_ref() else {
            return;
        };
        let controls = if tag_library::is_open(self) {
            Vec::new()
        } else {
            let mut controls = vec![
                AxChild {
                    id: SEARCH.into(),
                    role: AxRole::TextField,
                    label: "Search samples".into(),
                    value: Some(self.search_input.read(cx).content().to_owned()),
                    enabled: true,
                },
                AxChild {
                    id: ADD_SOURCE.into(),
                    role: AxRole::Button,
                    label: "Add source folder".into(),
                    value: None,
                    enabled: true,
                },
            ];
            let has_waveform = self.waveform.is_some();
            let can_play = self.selected.is_some() || self.playing_path.is_some();
            controls.extend([
                button(
                    PLAY,
                    "Play or pause sample",
                    Some(
                        if self.playing_path.is_some() {
                            "Playing"
                        } else {
                            "Stopped"
                        }
                        .into(),
                    ),
                    can_play,
                ),
                button(
                    STOP,
                    "Stop playback",
                    None,
                    self.playing_path.is_some() || self.playback_init_intent.is_some(),
                ),
                toggle(
                    LOOP,
                    self.loop_toolbar_label(),
                    self.loop_toolbar_enabled(),
                    self.preferences_editable(),
                ),
                button(FOCUS_LOADED, "Focus loaded sample in browser", None, true),
                toggle(
                    SIMILAR,
                    "Find similar sections",
                    self.similar_sections.enabled(),
                    has_waveform && self.waveform_play_region.is_some(),
                ),
                toggle(
                    BPM_SNAP,
                    "Snap selection to beats",
                    self.bpm_snap_enabled,
                    has_waveform,
                ),
                toggle(
                    ZERO_CROSSING,
                    "Snap to zero crossing",
                    self.zero_crossing.enabled(),
                    self.preferences_editable(),
                ),
                toggle(
                    BEAT_GUIDES,
                    "Beat guides",
                    self.beat_guides_enabled,
                    has_waveform,
                ),
                toggle(
                    TRANSIENT_MARKERS,
                    "Transient markers",
                    self.transient_markers.enabled(),
                    has_waveform,
                ),
                button(
                    TRANSIENT_SENSITIVITY,
                    "Transient sensitivity",
                    Some(self.transient_markers.sensitivity_label().into()),
                    has_waveform,
                ),
                toggle(
                    METRONOME,
                    "Metronome",
                    self.metronome_toolbar_enabled(),
                    self.preferences_editable(),
                ),
                button(
                    RANDOM_AUDITION,
                    "Audition random sample",
                    None,
                    self.random_audition_available(),
                ),
                toggle(
                    NORMALIZED_AUDITION,
                    "Normalize audition volume",
                    self.normalized_audition.enabled(),
                    self.preferences_editable(),
                ),
                AxChild {
                    id: VOLUME.into(),
                    role: AxRole::Slider,
                    label: "Audition volume".into(),
                    value: None,
                    enabled: self.preferences_editable(),
                },
                AxChild {
                    id: WAVEFORM.into(),
                    role: AxRole::Group,
                    label: "Sample waveform and selection".into(),
                    value: self.selected_audio_path().map(|path| {
                        let sample = path.file_name().unwrap_or_default().to_string_lossy();
                        match self.waveform_play_region {
                            Some(region) => format!(
                                "{sample}, selection {:.1}% to {:.1}%",
                                region.start * 100.0,
                                region.end * 100.0
                            ),
                            None => format!("{sample}, no selection"),
                        }
                    }),
                    enabled: has_waveform,
                },
            ]);
            if self
                .playmark_timing_editor
                .as_ref()
                .is_some_and(|editor| self.playmark_timing_editor_is_current(editor))
            {
                controls.push(AxChild {
                    id: PLAYMARK_TIMING.into(),
                    role: AxRole::TextField,
                    label: "Selection timing".into(),
                    value: Some(self.playmark_timing_input.read(cx).content().to_owned()),
                    enabled: true,
                });
            }
            controls.push(AxChild {
                id: BEAT_COUNT.into(),
                role: AxRole::TextField,
                label: "Beats per selection".into(),
                value: Some(self.beat_count_input.read(cx).content(cx)),
                enabled: has_waveform,
            });
            controls.push(button(
                SETTINGS_OPEN,
                "General settings",
                Some(
                    if self.theme_settings_open {
                        "Open"
                    } else {
                        "Closed"
                    }
                    .into(),
                ),
                true,
            ));
            let jobs = super::job_details::snapshot(self, cx);
            controls.push(button(
                JOB_DETAILS,
                "Job Details",
                Some(format!(
                    "{}, {}",
                    if self.job_details_open {
                        "Open"
                    } else {
                        "Closed"
                    },
                    jobs.status_label()
                )),
                true,
            ));
            if self.job_details_open {
                let mut details = if jobs.rows.is_empty() {
                    "No active jobs".to_string()
                } else {
                    jobs.rows
                        .iter()
                        .map(|row| {
                            format!(
                                "{} for {}: {}, {}{}",
                                row.kind.label(),
                                row.source_label(),
                                row.state_label(),
                                row.work,
                                row.blocked_label()
                                    .map(|error| format!(", {error}"))
                                    .unwrap_or_default()
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("; ")
                };
                if let Some(error) = self.job_action_error.as_ref() {
                    details.push_str("; ");
                    details.push_str(error);
                }
                controls.push(AxChild {
                    id: JOB_DETAILS_PANEL.into(),
                    role: AxRole::Group,
                    label: "Job Details panel".into(),
                    value: Some(details),
                    enabled: true,
                });
                if jobs.rows.iter().any(|row| row.can_retry) {
                    controls.push(button(JOB_RETRY, "Retry current job", None, true));
                }
                if jobs.rows.iter().any(|row| row.can_cancel) {
                    controls.push(button(JOB_CANCEL, "Cancel source audit", None, true));
                }
            }
            if self.theme_settings_open {
                let editable = self.preferences_editable();
                let busy = self.general_settings.maintenance_busy();
                let weeks = self.general_settings.rating_decay_weeks;
                let weeks_value = Some(format!("{weeks} weeks"));
                let (anti_click_enabled, anti_click_fade_ms) =
                    self.preferences.anti_click_settings();
                let metronome = self.metronome_settings.mix;
                let theme = crate::theme::active(cx);
                let effect = self.visual_effect_config();
                let debug_effect_override = cx
                    .try_global::<crate::theme::DebugPostEffectOverride>()
                    .is_some_and(|state| state.enabled);
                let user_shader_effective = self.preferences.effective();
                let user_shader_preview = user_shader_effective.user_shader.as_ref();
                let user_shader_fingerprint = user_shader_preview.and_then(|shader| {
                    yield_session::user_shader_content_fingerprint(&shader.source).ok()
                });
                let user_shader_review_status = super::general_settings::user_shader_review_status(
                    self.preferences.confirmed_snapshot(),
                    user_shader_preview,
                    self.preferences.has_pending_user_shader_patch(),
                    self.general_settings.user_shader_import_busy(),
                    &self.general_settings.user_shader_status,
                    self.preference_status(),
                );
                let general_status = if debug_effect_override {
                    "Shipped effects paused by the debug post effect override".to_string()
                } else {
                    [
                        self.general_settings.status(),
                        self.general_settings.visual_effect_status.as_str(),
                        self.general_settings
                            .visual_effect_persistence_status
                            .as_str(),
                    ]
                    .into_iter()
                    .filter(|status| !status.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ")
                };
                controls.extend([
                    button(THEME_CHOOSE, "Choose theme file", None, editable),
                    button(
                        THEME_RELOAD,
                        "Reload theme file",
                        None,
                        editable && self.theme_load.pending_path.is_none(),
                    ),
                    button(
                        THEME_RESET,
                        if editable {
                            "Reset theme"
                        } else {
                            "Reset saved settings"
                        },
                        None,
                        true,
                    ),
                    toggle(MOTION, "Animations", theme.motion.enabled, editable),
                    text_scale_button(self.general_settings.text_scale_percent, editable),
                    toggle(
                        AUTOPLAY,
                        "Autoplay selection",
                        self.autoplay_selection,
                        editable,
                    ),
                    toggle(ANTI_CLICK, "Anti-click fades", anti_click_enabled, editable),
                    button(
                        ANTI_CLICK_FADE_DECREASE,
                        "Decrease anti-click fade",
                        None,
                        editable && anti_click_fade_ms > 0.0,
                    ),
                    AxChild {
                        id: "settings-anti-click-fade-value".into(),
                        role: AxRole::StaticText,
                        label: "Anti-click fade duration".into(),
                        value: Some(format!("{anti_click_fade_ms} ms")),
                        enabled: true,
                    },
                    button(
                        ANTI_CLICK_FADE_INCREASE,
                        "Increase anti-click fade",
                        None,
                        editable && anti_click_fade_ms < yield_session::MAX_ANTI_CLICK_FADE_MS,
                    ),
                    AxChild {
                        id: METRONOME_VOLUME.into(),
                        role: AxRole::Slider,
                        label: "Metronome volume".into(),
                        value: None,
                        enabled: editable,
                    },
                    toggle(METRONOME_BEATS, "Metronome beats", metronome.beats, editable),
                    toggle(METRONOME_OFFBEATS, "Metronome offbeats", metronome.offbeats, editable),
                    button(
                        METRONOME_SOUND,
                        "Metronome sound",
                        Some(super::metronome_settings::sound_label(metronome.sound).to_owned()),
                        editable,
                    ),
                    toggle(LINK, "Ableton Link", self.link_settings.enabled(), true),
                    AxChild {
                        id: LINK_STATUS.into(),
                        role: AxRole::StaticText,
                        label: "Ableton Link status".into(),
                        value: Some(self.link_settings.label()),
                        enabled: true,
                    },
                    AxChild {
                        id: AUDITION_TEMPO.into(),
                        role: AxRole::TextField,
                        label: "Audition target BPM".into(),
                        value: Some(self.tempo_audition.input.read(cx).content().to_owned()),
                        enabled: true,
                    },
                    toggle(HELP_TIPS, "Help tips", self.help_tooltips_enabled, editable),
                    button(
                        VISUAL_EFFECT_PRESET,
                        "Visual effect",
                        Some(
                            super::general_settings::visual_effect_preset_label(effect.preset)
                                .to_string(),
                        ),
                        editable && !debug_effect_override,
                    ),
                    toggle(
                        VISUAL_EFFECT_TOGGLE,
                        "Visual effect enabled",
                        effect.enabled,
                        !debug_effect_override,
                    ),
                    button(
                        VISUAL_EFFECT_STRENGTH_DECREASE,
                        "Decrease visual effect strength",
                        Some(super::general_settings::visual_effect_strength_label(effect)),
                        editable && !debug_effect_override && effect.strength_percent > 0,
                    ),
                    button(
                        VISUAL_EFFECT_STRENGTH_INCREASE,
                        "Increase visual effect strength",
                        Some(super::general_settings::visual_effect_strength_label(effect)),
                        editable
                            && !debug_effect_override
                            && effect.strength_percent
                                < yield_session::MAX_VISUAL_EFFECT_STRENGTH_PERCENT,
                    ),
                    button(
                        USER_SHADER_IMPORT,
                        if self.general_settings.user_shader_import_busy() {
                            "Choose another WGSL source"
                        } else {
                            "Import WGSL source"
                        },
                        None,
                        self.settings_control_enabled(USER_SHADER_IMPORT, cx),
                    ),
                    button(
                        USER_SHADER_CANCEL,
                        "Cancel WGSL import",
                        None,
                        self.settings_control_enabled(USER_SHADER_CANCEL, cx),
                    ),
                    button(
                        USER_SHADER_APPROVE,
                        "Approve displayed WGSL source",
                        user_shader_fingerprint.clone(),
                        self.settings_control_enabled(USER_SHADER_APPROVE, cx),
                    ),
                    button(
                        USER_SHADER_REVOKE,
                        "Revoke WGSL approval",
                        None,
                        self.settings_control_enabled(USER_SHADER_REVOKE, cx),
                    ),
                    button(
                        USER_SHADER_CLEAR,
                        "Clear imported WGSL source",
                        None,
                        self.settings_control_enabled(USER_SHADER_CLEAR, cx),
                    ),
                    button(
                        USER_SHADER_COPY,
                        "Copy exact WGSL source",
                        None,
                        self.settings_control_enabled(USER_SHADER_COPY, cx),
                    ),
                    button(
                        USER_SHADER_TOGGLE,
                        if user_shader_fingerprint.is_some()
                            && self.user_shader_selected_for_controls()
                        {
                            "Disable custom shader"
                        } else {
                            "Enable custom shader"
                        },
                        Some(if user_shader_fingerprint.is_some() {
                            "single-pass WGSL over the composed window; replaces shipped effects while enabled".into()
                        } else {
                            String::from("No custom source is saved")
                        }),
                        self.settings_control_enabled(USER_SHADER_TOGGLE, cx),
                    ),
                    button(SETTINGS_CLOSE, "Close general settings", None, true),
                    button(
                        RATING_DECAY_DECREASE,
                        "Decrease rating decay",
                        weeks_value.clone(),
                        editable && weeks > yield_session::MIN_RATING_DECAY_WEEKS,
                    ),
                    button(
                        RATING_DECAY_INCREASE,
                        "Increase rating decay",
                        weeks_value,
                        editable && weeks < yield_session::MAX_RATING_DECAY_WEEKS,
                    ),
                    button(
                        TRASH_CHOOSE,
                        "Choose trash folder",
                        Some(
                            self.general_settings
                                .trash_folder
                                .as_ref()
                                .map(|path| path.display().to_string())
                                .unwrap_or_else(|| "None".into()),
                        ),
                        editable && !busy && !self.general_settings.picking(),
                    ),
                    button(TRASH_CLEAR, "Clear trash folder", None, editable && !busy),
                    button(
                        STORAGE_REFRESH,
                        "Refresh global storage usage",
                        Some(self.general_settings.storage_label()),
                        !busy,
                    ),
                    button(
                        CACHE_CLEAR,
                        "Clear rebuildable caches",
                        None,
                        !busy
                            && self.preferences.loaded()
                            && editable
                            && !self.preferences.has_pending(),
                    ),
                    AxChild {
                        id: THEME_STATUS.into(),
                        role: AxRole::Group,
                        label: "Theme status".into(),
                        value: Some(format!(
                            "{} · {}",
                            self.theme_status,
                            self.preference_status()
                        )),
                        enabled: true,
                    },
                ]);
                if editable
                    && self.metronome_settings.menu_open()
                    && let Some(index) = controls
                        .iter()
                        .position(|control| control.id == METRONOME_SOUND)
                {
                    controls.splice(
                        index + 1..index + 1,
                        METRONOME_SOUNDS.map(|(id, label, sound)| {
                            toggle(id, label, sound == metronome.sound, true)
                        }),
                    );
                }
                controls.push(button(
                    PAYLOAD_DOWNLOAD,
                    "Download and Verify Update",
                    None,
                    self.settings_control_enabled(PAYLOAD_DOWNLOAD, cx),
                ));
                controls.push(button(
                    PAYLOAD_RETIRE,
                    if self.general_settings.payload.phase()
                        == Some(yield_platform::payload_selection::PayloadStagePhase::Staged)
                    {
                        "Discard Download"
                    } else {
                        "Cancel Download"
                    },
                    None,
                    self.settings_control_enabled(PAYLOAD_RETIRE, cx),
                ));
                controls.push(AxChild {
                    id: PAYLOAD_STATUS.into(),
                    role: AxRole::Group,
                    label: "Update download status".into(),
                    value: Some(self.general_settings.payload.message(
                        cx.try_global::<crate::update_payload_service::UpdatePayloadService>(),
                        self.theme_settings_open,
                    )),
                    enabled: true,
                });
                controls.push(AxChild {
                    id: USER_SHADER_STATUS.into(),
                    role: AxRole::Group,
                    label: "Custom WGSL approval status".into(),
                    value: Some(format!("{user_shader_review_status} {}", {
                        #[cfg(target_os = "macos")]
                        {
                            self.general_settings.user_shader_runtime_status()
                        }
                        #[cfg(not(target_os = "macos"))]
                        {
                            ""
                        }
                    })),
                    enabled: true,
                });
                if let Some(shader) = user_shader_preview {
                    let preview = user_shader_fingerprint
                        .map(|fingerprint| {
                            format!("Fingerprint: {fingerprint}\n\n{}", shader.source)
                        })
                        .unwrap_or_else(|| shader.source.clone());
                    controls.push(AxChild {
                        id: USER_SHADER_PREVIEW.into(),
                        role: AxRole::Group,
                        label: "Exact custom WGSL source text and fingerprint".into(),
                        value: Some(preview),
                        enabled: true,
                    });
                }
                for (id, label, status) in [
                    (
                        GENERAL_STATUS,
                        "General settings status",
                        general_status.as_str(),
                    ),
                    (
                        MAINTENANCE_STATUS,
                        "Maintenance status",
                        self.general_settings.maintenance_status(),
                    ),
                ] {
                    if !status.is_empty() {
                        controls.push(AxChild {
                            id: id.into(),
                            role: AxRole::Group,
                            label: label.into(),
                            value: Some(status.into()),
                            enabled: true,
                        });
                    }
                }
            }
            let source_rows = self.source_rows();
            for root in &ax.visible_sources {
                let Some((_, _, label, selected, error)) =
                    source_rows.iter().find(|row| &row.1 == root)
                else {
                    continue;
                };
                let value = match (*selected, error.as_deref()) {
                    (true, Some(error)) => format!("Selected, error: {error}"),
                    (false, Some(error)) => format!("Error: {error}"),
                    (true, None) => "Selected".into(),
                    (false, None) => "Not selected".into(),
                };
                controls.push(AxChild {
                    id: source_id(root),
                    role: AxRole::Row,
                    label: label.clone(),
                    value: Some(value),
                    enabled: true,
                });
                controls.push(AxChild {
                    id: forget_id(root),
                    role: AxRole::Button,
                    label: format!("Forget source {label}"),
                    value: None,
                    enabled: true,
                });
            }
            if let Some(root) = self.root.as_deref() {
                let folder_rows = self.folder_rows();
                for path in &ax.visible_folders {
                    let Some(row) = folder_rows.iter().find(|row| &row.path == path) else {
                        continue;
                    };
                    let label = if row.path == Path::new(".") {
                        "All folders".to_owned()
                    } else {
                        row.path
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_else(|| row.path.display().to_string())
                    };
                    controls.push(AxChild {
                        id: folder_id(root, path),
                        role: AxRole::Row,
                        label: label.clone(),
                        value: Some(format!(
                            "{}, {} audio {}",
                            if self.folder_is_selected(&row.path) {
                                "Selected"
                            } else {
                                "Not selected"
                            },
                            row.audio_file_count,
                            if row.audio_file_count == 1 {
                                "file"
                            } else {
                                "files"
                            }
                        )),
                        enabled: true,
                    });
                    if row.has_children && row.path != Path::new(".") {
                        controls.push(AxChild {
                            id: folder_toggle_id(root, path),
                            role: AxRole::Button,
                            label: format!(
                                "{} folder {label}",
                                if row.expanded { "Collapse" } else { "Expand" }
                            ),
                            value: Some(
                                if row.expanded {
                                    "Expanded"
                                } else {
                                    "Collapsed"
                                }
                                .into(),
                            ),
                            enabled: true,
                        });
                    }
                }
            }
            controls.push(AxChild {
                id: FOLDER_SCOPE.into(),
                role: AxRole::Button,
                label: "Folder scope".into(),
                value: Some(self.folder_scope.label().into()),
                enabled: true,
            });
            controls.push(AxChild {
                id: REFRESH_SOURCE.into(),
                role: AxRole::Button,
                label: "Refresh source".into(),
                value: None,
                enabled: true,
            });
            controls.push(AxChild {
                id: SHOW_EMPTY_FOLDERS.into(),
                role: AxRole::CheckBox,
                label: "Show Empty Folders".into(),
                value: Some(if self.show_empty_folders { "On" } else { "Off" }.into()),
                enabled: true,
            });
            let active_source = self.active_source.is_some();
            for slot in 0..COLLECTION_COUNT {
                controls.push(AxChild {
                    id: collection_filter_id(slot),
                    role: AxRole::CheckBox,
                    label: format!("{} filter", self.collection_name(slot)),
                    value: Some(
                        if self.view_model.collection_filter() == Some(slot) {
                            "On"
                        } else {
                            "Off"
                        }
                        .into(),
                    ),
                    enabled: active_source,
                });
                if self.collection_rename_is_current(slot) {
                    controls.push(AxChild {
                        id: COLLECTION_RENAME.into(),
                        role: AxRole::TextField,
                        label: format!("Rename {}", self.collection_name(slot)),
                        value: Some(self.collection_rename_input.read(cx).content().to_owned()),
                        enabled: true,
                    });
                }
            }
            for family in super::filter_family::FAMILIES {
                controls.push(AxChild {
                    id: super::filter_family::id(family).into(),
                    role: AxRole::CheckBox,
                    label: format!("{} filter family", super::filter_family::label(family)),
                    value: Some(
                        if self.view_model.filter_family_enabled(family) {
                            "On"
                        } else {
                            "Off"
                        }
                        .into(),
                    ),
                    enabled: active_source,
                });
            }
            for (index, kind) in PLAYBACK_TYPE_FILTERS.iter().enumerate() {
                controls.push(AxChild {
                    id: playback_type_filter_id(index),
                    role: AxRole::CheckBox,
                    label: format!("{} filter", if index == 0 { "1-Shot" } else { "Loop" }),
                    value: Some(
                        if self.view_model.playback_type_filter().contains_type(*kind) {
                            "On"
                        } else {
                            "Off"
                        }
                        .into(),
                    ),
                    enabled: active_source,
                });
            }
            for (index, chip) in PLAYBACK_AGE_CHIPS.iter().enumerate() {
                let label = match chip {
                    PlaybackAgeChip::NeverPlayed => "Never played",
                    PlaybackAgeChip::OlderThanMonth => "Older than 30 days",
                    PlaybackAgeChip::OlderThanWeek => "Older than 7 days",
                };
                controls.push(AxChild {
                    id: playback_age_filter_id(index),
                    role: AxRole::CheckBox,
                    label: format!("{label} filter"),
                    value: Some(
                        if self.view_model.playback_age_filter().contains(*chip) {
                            "On"
                        } else {
                            "Off"
                        }
                        .into(),
                    ),
                    enabled: active_source,
                });
            }
            for (index, level) in RATING_FILTER_LEVELS.iter().enumerate() {
                controls.push(AxChild {
                    id: rating_filter_id(index),
                    role: AxRole::CheckBox,
                    label: format!("Rating {level} filter"),
                    value: Some(
                        if self.view_model.rating_filter().contains_level(*level) {
                            "On"
                        } else {
                            "Off"
                        }
                        .into(),
                    ),
                    enabled: active_source,
                });
            }
            controls.push(AxChild {
                id: CURATION_QUEUE_TOGGLE.into(),
                role: AxRole::CheckBox,
                label: "Curation queue".into(),
                value: Some(
                    if self.view_model.curation_queue().enabled {
                        "On"
                    } else {
                        "Off"
                    }
                    .into(),
                ),
                enabled: active_source,
            });
            controls.push(AxChild {
                id: CURATION_QUEUE_SCOPE.into(),
                role: AxRole::Button,
                label: "Curation queue scope".into(),
                value: Some(
                    super::curation_queue::scope_label(self.view_model.curation_queue().scope)
                        .into(),
                ),
                enabled: active_source,
            });
            if super::curation_queue::scope_menu_open(self) {
                for (index, scope) in [
                    CurationQueueScope::All,
                    CurationQueueScope::Ratings,
                    CurationQueueScope::Tags,
                ]
                .into_iter()
                .enumerate()
                {
                    controls.push(AxChild {
                        id: curation_queue_choice_id(index),
                        role: AxRole::Button,
                        label: format!(
                            "Curation queue {} scope",
                            super::curation_queue::scope_label(scope)
                        ),
                        value: Some(
                            if self.view_model.curation_queue().scope == scope {
                                "Selected"
                            } else {
                                "Not selected"
                            }
                            .into(),
                        ),
                        enabled: active_source,
                    });
                }
            }
            let harvest = super::harvest_filter::mode(self);
            controls.push(AxChild {
                id: HARVEST_FILTER_TOGGLE.into(),
                role: AxRole::CheckBox,
                label: "Harvest filter".into(),
                value: Some(if harvest.enabled { "On" } else { "Off" }.into()),
                enabled: active_source,
            });
            controls.push(AxChild {
                id: HARVEST_FILTER_SCOPE.into(),
                role: AxRole::Button,
                label: "Choose the Harvest queue to show".into(),
                value: Some(harvest.choice.label().into()),
                enabled: active_source,
            });
            if self.harvest_filter.menu_open {
                for (index, choice) in yield_session::HarvestFilterChoice::ALL
                    .into_iter()
                    .enumerate()
                {
                    controls.push(AxChild {
                        id: harvest_choice_id(index),
                        role: AxRole::Button,
                        label: format!("Harvest {}", choice.label()),
                        value: Some(
                            if harvest.choice == choice {
                                "Selected"
                            } else {
                                "Not selected"
                            }
                            .into(),
                        ),
                        enabled: active_source,
                    });
                }
            }
            controls.push(AxChild {
                id: TAG_FILTER_TOGGLE.into(),
                role: AxRole::CheckBox,
                label: "Tag filter".into(),
                value: Some(
                    if self.tag_filter.desired_enabled {
                        "On"
                    } else {
                        "Off"
                    }
                    .into(),
                ),
                enabled: true,
            });
            controls.push(AxChild {
                id: TAG_FILTER_INPUT.into(),
                role: AxRole::TextField,
                label: "Filter tags".into(),
                value: Some(self.tag_filter_input.read(cx).content().to_owned()),
                enabled: true,
            });
            for (column, label) in visible_sort_columns(self, window, cx) {
                let sort = self.view_model.sort();
                controls.push(AxChild {
                    id: sort_id(column).into(),
                    role: AxRole::Button,
                    label: format!("Sort by {label}"),
                    value: Some(
                        if sort.column == column {
                            match sort.direction {
                                SortDirection::Ascending => "Ascending",
                                SortDirection::Descending => "Descending",
                            }
                        } else {
                            "Not sorted"
                        }
                        .into(),
                    ),
                    enabled: true,
                });
            }
            controls.push(AxChild {
                id: RANDOM_NAVIGATION.into(),
                role: AxRole::CheckBox,
                label: "Random sample navigation".into(),
                value: Some(
                    if self.random_navigation.enabled() {
                        "On"
                    } else {
                        "Off"
                    }
                    .into(),
                ),
                enabled: true,
            });
            controls.push(AxChild {
                id: NAME_VIEW_MODE.into(),
                role: AxRole::Button,
                label: "Sample name view".into(),
                value: Some(self.sample_name_view_mode.label().into()),
                enabled: true,
            });
            let browser_focus_id = self.browser_focus_id();
            for path in &ax.visible_samples {
                let Some(row) = self.view_model.rows().iter().find(|row| {
                    self.entries
                        .get(row.entry_index)
                        .is_some_and(|entry| &entry.path == path)
                }) else {
                    continue;
                };
                let Some(entry) = self.entries.get(row.entry_index) else {
                    continue;
                };
                let (label, _) = self.sample_name_display(&entry.relative_path);
                let selected =
                    self.sample_row_is_selected_with_focus(&row.id, browser_focus_id.as_ref());
                let value = format!(
                    "{}, {}",
                    if selected { "Selected" } else { "Not selected" },
                    yield_core::format_duration(entry.duration_seconds)
                );
                controls.push(AxChild {
                    id: sample_id(path),
                    role: AxRole::Row,
                    label,
                    value: Some(value),
                    enabled: !super::tag_filter::scope_pending(self),
                });
            }
            if let Some(modal_controls) = super::unsupported_entries::accessibility_controls(self) {
                controls = modal_controls;
            } else {
                controls.push(button(
                    "open-unsupported-entries",
                    "Open unsupported files",
                    None,
                    true,
                ));
            }
            controls
        };
        let controls_changed = *ax.last_controls.borrow() != controls;
        if controls_changed {
            if let Err(error) = ax.registry.borrow_mut().reconcile(controls.clone()) {
                eprintln!("browser accessibility reconcile: {error:?}");
                return;
            }
            *ax.last_controls.borrow_mut() = controls;
        }
        if let Some((id, focused)) = super::unsupported_entries::accessibility_focus(self, window) {
            let _ = ax.registry.borrow().set_focused(&id, focused);
        }
        let registry = ax.registry.borrow();
        for (id, volume, last) in [
            (
                VOLUME,
                super::volume::quantize_volume(self.volume),
                &ax.last_volume,
            ),
            (
                METRONOME_VOLUME,
                self.metronome_settings.mix.volume,
                &ax.last_metronome_volume,
            ),
        ] {
            if !registry.contains(id) {
                last.set(None);
            } else if (controls_changed || last.get() != Some(volume))
                && registry
                    .set_slider(
                        id,
                        AxSlider {
                            value: f64::from(volume),
                            min: 0.0,
                            max: 1.0,
                        },
                    )
                    .is_ok()
            {
                last.set(Some(volume));
            }
        }
        for (id, focus) in [
            (BEAT_COUNT, self.beat_count_input.read(cx).focus_handle()),
            (
                PLAYMARK_TIMING,
                self.playmark_timing_input.read(cx).focus_handle(),
            ),
            (VOLUME, self.volume_focus_handle.clone()),
            (
                AUDITION_TEMPO,
                self.tempo_audition.input.read(cx).focus_handle(),
            ),
            (WAVEFORM, self.waveform_focus_handle.clone()),
        ] {
            if registry.contains(id) {
                let _ =
                    registry.set_focused(id, focus.is_focused(window) && window.is_window_active());
            }
        }
        for (id, focus) in [
            (ADD_SOURCE, &ax.add_focus),
            (FOLDER_SCOPE, &ax.scope_focus),
            (REFRESH_SOURCE, &ax.refresh_focus),
        ] {
            if registry.contains(id) {
                let _ =
                    registry.set_focused(id, focus.is_focused(window) && window.is_window_active());
            }
        }
        if registry.contains(SEARCH) {
            let search_focus = self.search_input.read(cx).focus_handle();
            let _ = registry.set_focused(
                SEARCH,
                search_focus.is_focused(window) && window.is_window_active(),
            );
        }
        if registry.contains(TAG_FILTER_INPUT) {
            let focus = self.tag_filter_input.read(cx).focus_handle();
            let _ = registry.set_focused(
                TAG_FILTER_INPUT,
                focus.is_focused(window) && window.is_window_active(),
            );
        }
        for (id, focus) in &ax.control_focus {
            if registry.contains(id) {
                let _ =
                    registry.set_focused(id, focus.is_focused(window) && window.is_window_active());
            }
        }
    }

    pub(super) fn ax_focus(&self, id: &str) -> Option<FocusHandle> {
        #[cfg(test)]
        if let Some((control, focus)) = &self.test_control_focus
            && *control == id
        {
            return Some(focus.clone());
        }
        self.accessibility.as_ref()?.focus_handle(id)
    }

    pub(super) fn ax_marker(&self, id: impl Into<String>) -> Option<gpui::AnyElement> {
        let registry = self.accessibility.as_ref()?.registry.clone();
        let id = id.into();
        Some(
            canvas(
                move |bounds, _, _| {
                    let _ = registry.borrow().set_frame(
                        &id,
                        AxFrame {
                            x: f64::from(f32::from(bounds.origin.x)),
                            y: f64::from(f32::from(bounds.origin.y)),
                            width: f64::from(f32::from(bounds.size.width)),
                            height: f64::from(f32::from(bounds.size.height)),
                        },
                    );
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
            .into_any_element(),
        )
    }

    pub(super) fn ax_frame_setter(
        &self,
        id: impl Into<String>,
    ) -> Option<Rc<dyn Fn(gpui::Bounds<gpui::Pixels>)>> {
        let registry = self.accessibility.as_ref()?.registry.clone();
        let id = id.into();
        Some(Rc::new(move |bounds| {
            let _ = registry.borrow().set_frame(
                &id,
                AxFrame {
                    x: f64::from(f32::from(bounds.origin.x)),
                    y: f64::from(f32::from(bounds.origin.y)),
                    width: f64::from(f32::from(bounds.size.width)),
                    height: f64::from(f32::from(bounds.size.height)),
                },
            );
        }))
    }
}

impl Drop for BrowserAccessibility {
    fn drop(&mut self) {
        let _ = self.registry.borrow_mut().reconcile(Vec::new());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_text_scale_exposes_keyboard_order_and_readable_ax_values() {
        let position = SETTINGS_ORDER
            .iter()
            .position(|id| *id == TEXT_SCALE)
            .expect("text scale participates in settings keyboard navigation");
        assert_eq!(SETTINGS_ORDER[position - 1], MOTION);
        assert_eq!(SETTINGS_ORDER[position + 1], AUTOPLAY);

        for (percent, enabled) in [(100, true), (200, false)] {
            let control = text_scale_button(percent, enabled);
            assert_eq!(control.id, TEXT_SCALE);
            assert_eq!(control.role, AxRole::Button);
            assert_eq!(control.label, "Text size");
            assert_eq!(
                control.value.as_deref(),
                Some(format!("{percent}%").as_str())
            );
            assert_eq!(control.enabled, enabled);
        }
    }

    #[test]
    fn shipped_effect_controls_have_named_ax_actions_and_keyboard_order() {
        let preset = SETTINGS_ORDER
            .iter()
            .position(|id| *id == VISUAL_EFFECT_PRESET)
            .expect("preset participates in settings keyboard navigation");
        assert_eq!(SETTINGS_ORDER[preset + 1], VISUAL_EFFECT_TOGGLE);
        assert_eq!(SETTINGS_ORDER[preset + 2], VISUAL_EFFECT_STRENGTH_DECREASE);
        assert_eq!(SETTINGS_ORDER[preset + 3], VISUAL_EFFECT_STRENGTH_INCREASE);

        let choice = button(
            VISUAL_EFFECT_PRESET,
            "Visual effect",
            Some("Invert".into()),
            true,
        );
        assert_eq!(choice.role, AxRole::Button);
        assert_eq!(choice.value.as_deref(), Some("Invert"));
        let enabled = toggle(VISUAL_EFFECT_TOGGLE, "Visual effect enabled", true, false);
        assert_eq!(enabled.role, AxRole::CheckBox);
        assert_eq!(enabled.value.as_deref(), Some("On"));
        assert!(!enabled.enabled);
        let strength = button(
            VISUAL_EFFECT_STRENGTH_INCREASE,
            "Increase visual effect strength",
            Some("90%".into()),
            true,
        );
        assert_eq!(strength.value.as_deref(), Some("90%"));
    }

    #[test]
    fn user_shader_review_actions_have_named_keyboard_controls() {
        let import = SETTINGS_ORDER
            .iter()
            .position(|id| *id == USER_SHADER_IMPORT)
            .expect("source import participates in settings keyboard navigation");
        assert_eq!(SETTINGS_ORDER[import + 1], USER_SHADER_CANCEL);
        assert_eq!(SETTINGS_ORDER[import + 2], USER_SHADER_APPROVE);
        assert_eq!(SETTINGS_ORDER[import + 3], USER_SHADER_REVOKE);
        assert_eq!(SETTINGS_ORDER[import + 4], USER_SHADER_CLEAR);
        assert_eq!(SETTINGS_ORDER[import + 5], USER_SHADER_COPY);
        assert_eq!(SETTINGS_ORDER[import + 6], USER_SHADER_TOGGLE);

        let toggle = button(
            USER_SHADER_TOGGLE,
            "Enable custom shader",
            Some("single-pass WGSL over the composed window".into()),
            true,
        );
        assert_eq!(toggle.role, AxRole::Button);
        assert_eq!(toggle.label, "Enable custom shader");
        assert!(toggle.enabled);

        let approve = button(
            USER_SHADER_APPROVE,
            "Approve displayed WGSL source",
            Some("exact-source-fingerprint".into()),
            true,
        );
        assert_eq!(approve.role, AxRole::Button);
        assert_eq!(approve.value.as_deref(), Some("exact-source-fingerprint"));
        assert!(approve.enabled);
    }
}

#[cfg(test)]
mod payload_actions {
    use super::*;
    use crate::update_payload_service::tests::{OWNER_TEST, install, responses, serve};
    use yield_platform::{payload_selection::PayloadStagePhase, update_catalog::Channel};
    #[gpui::test]
    fn actual_settings_ax_action_download_and_retire_share_guarded_payload_owner(
        cx: &mut gpui::TestAppContext,
    ) {
        let _guard = OWNER_TEST.lock().unwrap();
        cx.set_global(crate::theme::ActiveTheme::default());
        let (browser, cx) = cx.add_window_view(|_, cx| Browser::new(cx));
        let (service, server) = serve(responses("0.19.2", Channel::Stable, false), Channel::Stable);
        cx.update(|window, app| {
            install(app, service);
            browser.update(app, |view, cx| {
                view.theme_settings_open = true;
                assert!(view.settings_control_enabled(PAYLOAD_DOWNLOAD, cx));
                assert!(!view.settings_control_enabled(PAYLOAD_RETIRE, cx));
                view.perform_settings_action(PAYLOAD_DOWNLOAD, window, cx);
                assert!(!view.settings_control_enabled(PAYLOAD_DOWNLOAD, cx));
                assert!(view.settings_control_enabled(PAYLOAD_RETIRE, cx));
                view.perform_settings_action(PAYLOAD_DOWNLOAD, window, cx);
            });
        });
        for phase in [PayloadStagePhase::Staged, PayloadStagePhase::Unstaged] {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                cx.executor().allow_parking();
                cx.executor()
                    .advance_clock(std::time::Duration::from_millis(60));
                cx.run_until_parked();
                if cx.update(|_, app| browser.read(app).general_settings.payload.phase())
                    == Some(phase)
                {
                    break;
                }
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            if phase == PayloadStagePhase::Staged {
                cx.update(|window, app| {
                    browser.update(app, |view, cx| {
                        view.perform_settings_action(PAYLOAD_RETIRE, window, cx)
                    })
                });
            }
        }
        assert_eq!(server.join().unwrap().len(), 5);
        cx.update(|_, app| {
            browser.update(app, |view, cx| {
                assert!(view.settings_control_enabled(PAYLOAD_DOWNLOAD, cx));
                assert!(!view.settings_control_enabled(PAYLOAD_RETIRE, cx));
                let order = SETTINGS_ORDER
                    .iter()
                    .position(|id| *id == PAYLOAD_DOWNLOAD)
                    .unwrap();
                assert_eq!(SETTINGS_ORDER[order + 1], PAYLOAD_RETIRE);
            })
        });
    }
}
