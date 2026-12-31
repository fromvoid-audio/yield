#![deny(missing_docs)]
#![deny(warnings)]

//! Main toolbar: icon controls grouped by function.
//!
//! Groups run left to right as transport, timing, waveform analysis, search, library, output and
//! application. Each group stays whole when a narrow window wraps the toolbar.

use gpui::{
    AnyView, App, Context, Div, MouseButton, Render, SharedString, Stateful, Window,
    WindowControlArea, div, prelude::*, px,
};
use yield_core::BrowserFilterFamily;
use yield_design::Theme;

use super::{Browser, filter_family, similar_sections, transient_markers, view, volume};
use crate::icons::{Icon, icon};
use crate::theme::{active, color};

/// Space between controls in the same group.
const CONTROL_SPACING: f32 = 2.0;
const CONTROL_RADIUS: f32 = 4.0;
/// Icon edge as a fraction of the control height: 16px in the default 26px control.
const ICON_FRACTION: f32 = 16.0 / 26.0;
const ACTIVE_FILL_OPACITY: f32 = 0.14;
const UNAVAILABLE_OPACITY: f32 = 0.4;
const MIN_SEARCH_WIDTH: f32 = 140.0;
const MAX_SEARCH_WIDTH: f32 = 340.0;

/// Visual state of one toolbar control.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Tone {
    /// Available and off, or a momentary action.
    Idle,
    /// Switched on.
    Active,
    /// Waiting for confirmation, or working in a degraded state.
    Warning,
    /// Failed.
    Danger,
}

impl Tone {
    fn toggle(enabled: bool) -> Self {
        if enabled { Self::Active } else { Self::Idle }
    }

    fn pending_toggle(pending: bool, enabled: bool) -> Self {
        if pending {
            Self::Warning
        } else {
            Self::toggle(enabled)
        }
    }

    fn color(self, theme: &Theme) -> yield_design::Color {
        match self {
            Self::Idle => theme.colors.text_muted,
            Self::Active => theme.colors.accent,
            Self::Warning => theme.colors.warning,
            Self::Danger => theme.colors.danger,
        }
    }
}

struct ToolbarTooltip(SharedString);

impl Render for ToolbarTooltip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = active(cx);
        div()
            .p(px(theme.spacing.control_gap))
            .bg(color(theme.colors.surface_raised))
            .border(px(theme.spacing.border_width))
            .border_color(color(theme.colors.border_emphasis))
            .rounded(px(CONTROL_RADIUS))
            .text_size(px(theme.typography.small_size))
            .text_color(color(theme.colors.text_primary))
            .child(self.0.clone())
    }
}

fn tooltip(text: SharedString) -> impl Fn(&mut Window, &mut App) -> AnyView {
    move |_, cx| cx.new(|_| ToolbarTooltip(text.clone())).into()
}

/// Return the space between toolbar groups and wrapped rows.
fn gap(window_width: f32, theme: &Theme) -> f32 {
    if window_width < crate::WINDOW_WIDTH {
        theme.spacing.control_gap.min(4.0)
    } else {
        theme.spacing.control_gap
    }
}

fn row_count(window_width: f32, enlarged: bool, has_waveform: bool) -> u8 {
    match (enlarged, window_width < crate::WINDOW_WIDTH) {
        (true, true) if has_waveform => 3,
        (true, _) | (false, true) => 2,
        (false, false) => 1,
    }
}

/// Return the toolbar height for the current window, including wrapped rows.
pub(super) fn height(window_width: f32, theme: &Theme, enlarged: bool, has_waveform: bool) -> f32 {
    let rows = row_count(window_width, enlarged, has_waveform);
    if rows == 1 {
        return theme.spacing.toolbar_height;
    }
    let rows = f32::from(rows);
    let edge_space = if enlarged {
        theme.spacing.panel_padding * 2.0
    } else {
        theme.spacing.border_width * 2.0
    };
    (theme.spacing.control_height * rows + gap(window_width, theme) * (rows - 1.0) + edge_space)
        .max(theme.spacing.toolbar_height)
}

/// Return the icon size that matches the current control height.
pub(super) fn icon_size(theme: &Theme) -> f32 {
    (theme.spacing.control_height * ICON_FRACTION).round()
}

fn control_group() -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(CONTROL_SPACING))
}

impl Browser {
    /// Build one square icon control. `help` names the control when hover help is on.
    fn toolbar_button(
        &self,
        theme: &Theme,
        id: &'static str,
        glyph: Icon,
        tone: Tone,
        help: impl Into<SharedString>,
    ) -> Stateful<Div> {
        let hover = color(theme.interaction.hover_fill);
        let pressed = color(theme.interaction.pressed_fill);
        let tint = color(tone.color(theme));
        div()
            .id(id)
            .debug_selector(move || id.into())
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(theme.spacing.control_height))
            .rounded(px(CONTROL_RADIUS))
            .cursor_pointer()
            .when(tone != Tone::Idle, |control| {
                control.bg(tint.opacity(ACTIVE_FILL_OPACITY))
            })
            .hover(move |style| style.bg(hover))
            .active(move |style| style.bg(pressed))
            .when(self.hover_help_visible(), |control| {
                control.tooltip(tooltip(help.into()))
            })
            .child(icon(glyph, icon_size(theme), tint))
    }

    /// Connect a control to its accessibility focus handle and bounds marker.
    fn with_ax(&self, control: Stateful<Div>, ax_id: &str) -> Stateful<Div> {
        control
            .when_some(self.ax_focus(ax_id), |control, focus| {
                control.track_focus(&focus)
            })
            .when_some(self.ax_marker(ax_id), |control, marker| {
                control.child(marker)
            })
    }

    /// Render the main toolbar.
    pub(super) fn render_toolbar(
        &self,
        theme: &Theme,
        enlarged: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let window_width = f32::from(window.bounds().size.width);
        let has_waveform = self.waveform.is_some();
        let wrap = row_count(window_width, enlarged, has_waveform) > 1;
        let gap = gap(window_width, theme);
        // A divider would dangle at the edge of a wrapped row, so those rows use wider gaps.
        let divided = |group: Div| {
            group.when(!wrap, |group| {
                group
                    .pl(px(gap))
                    .border_l(px(theme.spacing.border_width))
                    .border_color(color(theme.colors.border_emphasis))
            })
        };
        div()
            .debug_selector(|| "main-toolbar".into())
            .flex()
            .flex_none()
            .items_center()
            .h(px(height(window_width, theme, enlarged, has_waveform)))
            .when(wrap, |toolbar| toolbar.flex_wrap().content_start())
            .gap_x(px(if wrap { gap * 3.0 } else { gap }))
            .gap_y(px(gap))
            .px(px(theme.spacing.panel_padding))
            .bg(color(theme.colors.surface_raised))
            .border_b(px(theme.spacing.border_width))
            .border_color(color(theme.colors.border))
            .child(
                // Keep the transport beside the traffic lights when the toolbar wraps.
                control_group()
                    .child(
                        div()
                            .flex_none()
                            .w(px((theme.spacing.toolbar_leading_inset
                                - theme.spacing.panel_padding)
                                .max(0.0)))
                            .h(px(theme.spacing.control_height))
                            .window_control_area(WindowControlArea::Drag)
                            .on_mouse_down(MouseButton::Left, |event, window, _| {
                                view::trace_toolbar_drag_strip(event.position);
                                window.start_window_move();
                            }),
                    )
                    .child(self.render_transport_group(theme, cx)),
            )
            .child(divided(self.render_timing_group(theme, enlarged, cx)))
            .child(divided(self.render_analysis_group(theme, cx)))
            .child(div().flex_1())
            .child(self.render_search_group(theme, cx))
            .child(divided(self.render_library_group(theme, cx)))
            .child(divided(self.render_output_group(theme, cx)))
            .child(divided(self.render_application_group(theme, cx)))
    }

    fn render_transport_group(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let playing = self.playing_path.is_some();
        let can_play = playing || self.selected.is_some();
        let can_stop = playing || self.playback_init_intent.is_some();
        control_group()
            .child(
                self.with_ax(
                    self.toolbar_button(
                        theme,
                        "play-toolbar",
                        Icon::Play,
                        Tone::toggle(playing),
                        "Play the selected sample or play selection (Space)",
                    ),
                    "transport-play",
                )
                .when(!can_play, |control| control.opacity(UNAVAILABLE_OPACITY))
                .on_click(cx.listener(Self::toggle_playback_from_toolbar)),
            )
            .child(
                self.with_ax(
                    self.toolbar_button(
                        theme,
                        "stop-toolbar",
                        Icon::Stop,
                        Tone::Idle,
                        "Stop playback (Esc)",
                    ),
                    "transport-stop",
                )
                .when(!can_stop, |control| control.opacity(UNAVAILABLE_OPACITY))
                .on_click(cx.listener(Self::stop_playback_from_toolbar)),
            )
            .child(
                self.with_ax(
                    self.toolbar_button(
                        theme,
                        "loop-toolbar",
                        if self.playback_policy.locked_override().is_some() {
                            Icon::LoopLocked
                        } else {
                            Icon::Loop
                        },
                        Tone::toggle(self.loop_toolbar_enabled()),
                        format!("{} (L)", self.loop_toolbar_label()),
                    ),
                    "transport-loop",
                )
                .on_click(cx.listener(Self::toggle_loop_from_toolbar)),
            )
            .child(
                self.with_ax(
                    self.toolbar_button(
                        theme,
                        "random-audition-toolbar",
                        Icon::Random,
                        Tone::toggle(self.random_audition_sticky),
                        "Play random section (R)\nClick: play a random section now.\nShift-click: pick a random listed sample first.\nCommand-click: make Space use random sections.",
                    ),
                    "transport-random-audition",
                )
                .when(!self.random_audition_available(), |control| {
                    control.opacity(UNAVAILABLE_OPACITY)
                })
                .on_click(cx.listener(Self::random_audition_from_toolbar)),
            )
    }

    fn render_timing_group(&self, theme: &Theme, enlarged: bool, cx: &mut Context<Self>) -> Div {
        control_group()
            .child(
                self.with_ax(
                    self.toolbar_button(
                        theme,
                        "bpm-snap-toolbar",
                        Icon::TempoSnap,
                        Tone::toggle(self.bpm_snap_enabled),
                        "Snap to tempo\nPaint new playmarks in whole beats when a BPM is set.\nSnap resized selections to whole BPM values.",
                    ),
                    "transport-bpm-snap",
                )
                .on_click(cx.listener(Self::toggle_bpm_snap_from_toolbar)),
            )
            .when(self.waveform.is_some(), |group| {
                group.child(
                    div()
                        .id("bpm-snap-tempo-toolbar")
                        .debug_selector(|| "bpm-snap-tempo-toolbar".into())
                        .flex_none()
                        .w(px(if enlarged { 128.0 } else { 72.0 }))
                        .child(self.bpm_snap_entry.input.clone()),
                )
            })
            .child(
                self.with_ax(
                    self.toolbar_button(
                        theme,
                        "beat-guides-toolbar",
                        Icon::BeatGuides,
                        Tone::toggle(self.beat_guides_enabled),
                        "Show beat guide lines inside the play selection",
                    ),
                    "transport-beat-guides",
                )
                .on_click(cx.listener(Self::toggle_beat_guides_from_toolbar)),
            )
            .child(
                // The input owns its focus, so only the bounds marker belongs here.
                div()
                    .id("bpm-beat-count-toolbar")
                    .relative()
                    .flex_none()
                    .when_some(self.ax_marker("transport-beat-count"), |element, marker| {
                        element.child(marker)
                    })
                    .when(self.hover_help_visible(), |control| {
                        control.tooltip(tooltip(
                            "Beat guide divisions. Drag up or down to adjust.".into(),
                        ))
                    })
                    .child(self.beat_count_input.clone()),
            )
            .child(
                self.with_ax(
                    self.toolbar_button(
                        theme,
                        "metronome-toolbar",
                        Icon::Metronome,
                        Tone::pending_toggle(
                            self.metronome_toolbar_pending(),
                            self.metronome_toolbar_enabled(),
                        ),
                        "Play a metronome from the beat guide divisions",
                    ),
                    "transport-metronome",
                )
                .on_click(cx.listener(Self::toggle_metronome_from_toolbar)),
            )
    }

    fn render_analysis_group(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        control_group()
            .child(
                self.with_ax(
                    self.toolbar_button(
                        theme,
                        "zero-crossing-toolbar",
                        Icon::ZeroCrossing,
                        Tone::toggle(self.zero_crossing.enabled()),
                        "Snap selection edges to nearby zero crossings",
                    ),
                    "transport-zero-crossing",
                )
                .on_click(cx.listener(Self::toggle_zero_crossing_from_toolbar)),
            )
            .child(
                self.with_ax(
                    self.toolbar_button(
                        theme,
                        "transient-markers-toolbar",
                        Icon::Transients,
                        Tone::toggle(self.transient_markers.enabled()),
                        "Show transient markers",
                    ),
                    "transport-transient-markers",
                )
                .on_click(cx.listener(Self::toggle_transient_markers_from_toolbar)),
            )
            .when(self.waveform.is_some(), |group| {
                group.child(
                    self.with_ax(
                        self.toolbar_button(
                            theme,
                            "transient-sensitivity-toolbar",
                            self.transient_markers.sensitivity_icon(),
                            Tone::Idle,
                            format!(
                                "Transient sensitivity: {}\nClick to cycle Low, Normal and High.",
                                self.transient_markers.sensitivity_label()
                            ),
                        ),
                        "transport-transient-sensitivity",
                    )
                    .on_click(cx.listener(|view, _, _, cx| {
                        transient_markers::cycle_sensitivity(view, cx);
                    })),
                )
            })
            .child(
                self.with_ax(
                    self.toolbar_button(
                        theme,
                        "similar-sections-toolbar",
                        Icon::Similar,
                        Tone::pending_toggle(
                            self.similar_sections.pending(),
                            self.similar_sections.enabled(),
                        ),
                        "Mark sections similar to the playmark selection\nSet a playmark first, then toggle this to scan the loaded sample.",
                    ),
                    "transport-similar-sections",
                )
                .on_click(cx.listener(|view, _, _, cx| similar_sections::toggle(view, cx))),
            )
    }

    fn render_search_group(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let family = BrowserFilterFamily::Name;
        let enabled = self.view_model.filter_family_enabled(family);
        let (glyph, help) = if enabled {
            (
                Icon::Search,
                "Filename filter on\nClick to list every name without clearing the search.",
            )
        } else {
            (
                Icon::SearchOff,
                "Filename filter off\nClick to apply the search again.",
            )
        };
        control_group()
            .flex_1()
            .min_w(px(theme.spacing.control_height
                + CONTROL_SPACING
                + MIN_SEARCH_WIDTH))
            .max_w(px(MAX_SEARCH_WIDTH))
            .child(
                self.with_ax(
                    self.toolbar_button(
                        theme,
                        filter_family::id(family),
                        glyph,
                        // Color marks a name filter that is narrowing the list.
                        Tone::toggle(enabled && !self.view_model.query().is_empty()),
                        help,
                    ),
                    filter_family::id(family),
                )
                .when(self.active_source.is_none(), |control| {
                    control.opacity(UNAVAILABLE_OPACITY)
                })
                .on_click(cx.listener(move |view, _, _, cx| view.toggle_filter_family(family, cx))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .debug_selector(|| "browser-search-toolbar".into())
                    .relative()
                    .overflow_hidden()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(Self::invalidate_file_handoff_from_search_mouse),
                    )
                    .child(self.search_input.clone())
                    .when_some(self.ax_marker("browser-search"), |element, marker| {
                        element.child(marker)
                    }),
            )
    }

    fn render_library_group(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let add_help = match &self.root {
            Some(root) => format!("Add a source folder\nCurrent: {}", root.display()),
            None => "Add a source folder".to_string(),
        };
        control_group()
            .child(
                self.with_ax(
                    self.toolbar_button(
                        theme,
                        "focus-loaded-toolbar",
                        Icon::Locate,
                        Tone::Idle,
                        "Focus the loaded sample in the browser (F)",
                    ),
                    "transport-focus-loaded",
                )
                .on_click(cx.listener(|view, _, window, cx| {
                    view.focus_loaded_sample_in_browser(window, cx);
                })),
            )
            .child(
                self.toolbar_button(
                    theme,
                    "reveal-toolbar",
                    Icon::FolderReveal,
                    Tone::Idle,
                    "Reveal the focused file in the file manager",
                )
                .on_click(cx.listener(Self::reveal_focused_file)),
            )
            .child(
                self.toolbar_button(
                    theme,
                    "open-unsupported-entries",
                    Icon::FileUnsupported,
                    Tone::Idle,
                    "Show unsupported files",
                )
                .on_click(cx.listener(Self::open_unsupported_from_toolbar)),
            )
            .child(
                self.toolbar_button(
                    theme,
                    "choose-folder-toolbar",
                    Icon::FolderAdd,
                    Tone::Idle,
                    add_help,
                )
                .on_click(cx.listener(Self::choose_folder)),
            )
    }

    fn render_output_group(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let (output_tone, output_help) = self.audio_output_toolbar_state();
        control_group()
            .child(volume::render_slider(self, theme.clone(), cx))
            .child(
                self.with_ax(
                    self.toolbar_button(
                        theme,
                        "normalized-audition-toolbar",
                        Icon::Normalize,
                        Tone::pending_toggle(
                            self.normalized_audition_is_preparing(),
                            self.normalized_audition.enabled(),
                        ),
                        "Normalize audition volume",
                    ),
                    "transport-normalized-audition",
                )
                .on_click(cx.listener(Self::toggle_normalized_audition_from_toolbar)),
            )
            .child(
                self.toolbar_button(
                    theme,
                    "audio-output-settings-toolbar",
                    Icon::AudioOutput,
                    output_tone,
                    output_help,
                )
                .on_click(cx.listener(Self::toggle_audio_output_settings)),
            )
    }

    fn render_application_group(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let focus_color = color(theme.interaction.focus_outline);
        let focus_width = theme.interaction.focus_outline_width;
        control_group()
            .child(
                self.with_ax(
                    self.toolbar_button(
                        theme,
                        "theme-settings",
                        Icon::Settings,
                        Tone::toggle(self.theme_settings_open),
                        "Settings",
                    ),
                    "settings-open",
                )
                .focus(move |style| style.border(px(focus_width)).border_color(focus_color))
                // Keep the input focused until the click handler records it for
                // General Settings' Escape restoration. Without this, GPUI's
                // focus-tracked Browser root claims focus for the pointer press.
                .on_mouse_down(MouseButton::Left, |_, window, _| {
                    window.prevent_default();
                })
                .on_click(cx.listener(Self::toggle_theme_settings)),
            )
            .child(
                self.toolbar_button(
                    theme,
                    "shortcut-help-toolbar",
                    Icon::Help,
                    Tone::Idle,
                    "Show shortcuts and issue reporting (Cmd/Ctrl-/)",
                )
                .on_click(cx.listener(Self::toggle_shortcut_help_from_toolbar)),
            )
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use gpui::{KeyUpEvent, Keystroke, Modifiers, TestAppContext, VisualTestContext};

    use super::*;
    use crate::browser::source_registry::SourceRegistryGlobal;

    #[gpui::test]
    fn space_plays_without_pressing_the_focused_loop_button(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().expect("isolated profile");
        cx.set_global(crate::theme::ActiveTheme::default());
        cx.set_global(SourceRegistryGlobal::for_preferences_fixture(
            profile.path().join("profiles").join("gpui-development"),
        ));
        let (browser, cx) = cx.add_window_view(|_, cx| {
            let mut browser = Browser::new(cx);
            browser.test_control_focus = Some(("transport-loop", cx.focus_handle()));
            browser
        });
        let press = |cx: &mut VisualTestContext, key: &str| {
            cx.simulate_keystrokes(key);
            cx.simulate_event(KeyUpEvent {
                keystroke: Keystroke::parse(key).expect("key"),
            });
        };
        let looped =
            |cx: &VisualTestContext| cx.read(|app| browser.read(app).playback_policy.enabled());
        let button = cx.debug_bounds("loop-toolbar").expect("loop button");

        cx.simulate_click(button.center(), Modifiers::none());
        assert!(looped(cx));
        cx.simulate_click(button.center(), Modifiers::none());
        assert!(!looped(cx));

        press(cx, "space");
        assert!(!looped(cx), "Space belongs to playback");
        cx.read(|app| assert_eq!(browser.read(app).playback_status, "Select a sample first"));

        press(cx, "enter");
        assert!(looped(cx), "Enter still presses the focused button");
        cx.update(|_, app| {
            app.update_global::<SourceRegistryGlobal, _>(|service, _| service.shutdown());
        });
    }
}
