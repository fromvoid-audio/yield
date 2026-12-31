#![deny(missing_docs)]
#![deny(warnings)]

//! Main toolbar: icon controls grouped by function.
//!
//! Groups run left to right as transport, timing, waveform analysis, search, library, output and
//! application. Each group stays whole when a narrow window wraps the toolbar.
//!
//! The layout never depends on the loaded sample, and brief loading states do not recolor controls,
//! so stepping through samples leaves the toolbar still.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    AnyView, App, Context, Div, MouseButton, MouseUpEvent, Render, SharedString, Stateful, Window,
    WindowControlArea, div, prelude::*, px,
};
use yield_core::BrowserFilterFamily;
use yield_design::Theme;

use super::{Browser, filter_family, similar_sections, transient_markers, view, volume};
use crate::icons::{Icon, icon};
use crate::theme::{active, color};

/// Space between controls in the same group.
const CONTROL_SPACING: f32 = 2.0;
/// Corner radius of compact icon controls.
pub(super) const CONTROL_RADIUS: f32 = 4.0;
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

/// Build hover help for a compact control.
pub(super) fn tooltip(text: SharedString) -> impl Fn(&mut Window, &mut App) -> AnyView {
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

fn row_count(window_width: f32, enlarged: bool) -> u8 {
    match (enlarged, window_width < crate::WINDOW_WIDTH) {
        (true, true) => 3,
        (true, false) | (false, true) => 2,
        (false, false) => 1,
    }
}

/// Return the toolbar height for the current window, including wrapped rows.
pub(super) fn height(window_width: f32, theme: &Theme, enlarged: bool) -> f32 {
    let rows = row_count(window_width, enlarged);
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
        let wrap = row_count(window_width, enlarged) > 1;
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
        // Mouse listeners run from the innermost element out, so a control group marks its own
        // release before the toolbar decides whether the release was over unused space.
        let over_control = Rc::new(Cell::new(false));
        let controls = |group: Div| {
            let over_control = over_control.clone();
            group.on_mouse_up(MouseButton::Left, move |_, _, _| over_control.set(true))
        };
        div()
            .debug_selector(|| "main-toolbar".into())
            // Act on release: the native window is pinned in place while the button is down.
            .on_mouse_up(MouseButton::Left, {
                let over_control = over_control.clone();
                cx.listener(move |view, event: &MouseUpEvent, window, _| {
                    if !over_control.take() && event.click_count == 2 {
                        view.double_click_unused_toolbar(window);
                    }
                })
            })
            .flex()
            .flex_none()
            .items_center()
            .h(px(height(window_width, theme, enlarged)))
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
                                if event.click_count == 2 {
                                    return;
                                }
                                view::trace_toolbar_drag_strip(event.position);
                                window.start_window_move();
                            }),
                    )
                    .child(controls(self.render_transport_group(theme, cx))),
            )
            .child(controls(divided(
                self.render_timing_group(theme, enlarged, cx),
            )))
            .child(controls(divided(self.render_analysis_group(theme, cx))))
            .child(div().flex_1())
            .child(controls(self.render_search_group(theme, cx)))
            .child(controls(divided(self.render_library_group(theme, cx))))
            .child(controls(divided(self.render_output_group(theme, cx))))
            .child(controls(divided(self.render_application_group(theme, cx))))
    }

    /// Zoom the window, or follow the user's title bar double-click preference on macOS.
    fn double_click_unused_toolbar(&mut self, window: &Window) {
        #[cfg(test)]
        {
            self.toolbar_double_clicks += 1;
        }
        if cfg!(target_os = "macos") {
            window.titlebar_double_click();
        } else {
            window.zoom_window();
        }
    }

    fn render_transport_group(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let playing = self.playing_path.is_some();
        let can_play = playing || self.selected.is_some();
        // Playback that is still being prepared counts, so moving between samples does not blink.
        let started = playing || self.playback_init_intent.is_some();
        control_group()
            .child(
                self.with_ax(
                    self.toolbar_button(
                        theme,
                        "play-toolbar",
                        Icon::Play,
                        Tone::toggle(started),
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
                .when(!started, |control| control.opacity(UNAVAILABLE_OPACITY))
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
            .child(
                div()
                    .id("bpm-snap-tempo-toolbar")
                    .debug_selector(|| "bpm-snap-tempo-toolbar".into())
                    .flex_none()
                    .w(px(if enlarged { 128.0 } else { 72.0 }))
                    .child(self.bpm_snap_entry.input.clone()),
            )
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
                        // Every new playback confirms the metronome again; keep the requested state.
                        Tone::toggle(if self.metronome_toolbar_pending() {
                            self.metronome_enabled
                        } else {
                            self.metronome_toolbar_enabled()
                        }),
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
            .child(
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
                        Tone::toggle(self.normalized_audition.enabled()),
                        if self.normalized_audition_is_preparing() {
                            "Normalize audition volume: preparing…"
                        } else {
                            "Normalize audition volume"
                        },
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
    use gpui::{
        KeyUpEvent, Keystroke, Modifiers, MouseDownEvent, TestAppContext, VisualTestContext, point,
    };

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

    #[gpui::test]
    fn double_click_zooms_only_from_unused_toolbar_space(cx: &mut TestAppContext) {
        let profile = tempfile::tempdir().expect("isolated profile");
        cx.set_global(crate::theme::ActiveTheme::default());
        cx.set_global(SourceRegistryGlobal::for_preferences_fixture(
            profile.path().join("profiles").join("gpui-development"),
        ));
        let (browser, cx) = cx.add_window_view(|_, cx| Browser::new(cx));
        let double_click = |cx: &mut VisualTestContext, position| {
            for click_count in 1..=2 {
                cx.simulate_event(MouseDownEvent {
                    button: MouseButton::Left,
                    position,
                    modifiers: Modifiers::none(),
                    click_count,
                    first_mouse: false,
                });
                cx.simulate_event(MouseUpEvent {
                    button: MouseButton::Left,
                    position,
                    modifiers: Modifiers::none(),
                    click_count,
                });
            }
        };
        let zooms = |cx: &VisualTestContext| cx.read(|app| browser.read(app).toolbar_double_clicks);
        let button = cx.debug_bounds("similar-sections-toolbar").expect("button");
        let search = cx.debug_bounds("browser-search-toolbar").expect("search");

        double_click(cx, button.center());
        double_click(cx, search.center());
        assert_eq!(zooms(cx), 0, "controls keep their own double-clicks");

        let toolbar = cx.debug_bounds("main-toolbar").expect("toolbar");
        double_click(cx, point(toolbar.right() - px(2.0), toolbar.center().y));
        assert_eq!(zooms(cx), 1);
        cx.update(|_, app| {
            app.update_global::<SourceRegistryGlobal, _>(|service, _| service.shutdown());
        });
    }

    #[gpui::test]
    fn loading_a_sample_never_moves_toolbar_controls(cx: &mut TestAppContext) {
        const CONTROLS: [&str; 22] = [
            "main-toolbar",
            "play-toolbar",
            "loop-toolbar",
            "random-audition-toolbar",
            "bpm-snap-toolbar",
            "bpm-snap-tempo-toolbar",
            "beat-guides-toolbar",
            "metronome-toolbar",
            "zero-crossing-toolbar",
            "transient-markers-toolbar",
            "transient-sensitivity-toolbar",
            "similar-sections-toolbar",
            "browser-name-filter-toggle",
            "browser-search-toolbar",
            "focus-loaded-toolbar",
            "reveal-toolbar",
            "choose-folder-toolbar",
            "volume-slider",
            "normalized-audition-toolbar",
            "audio-output-settings-toolbar",
            "theme-settings",
            "shortcut-help-toolbar",
        ];
        cx.set_global(crate::theme::ActiveTheme::default());
        let (browser, cx) = cx.add_window_view(|_, cx| Browser::new(cx));
        let positions = |cx: &mut VisualTestContext| {
            cx.refresh().expect("render toolbar");
            CONTROLS.map(|control| (control, cx.debug_bounds(control).expect(control)))
        };
        let preview = || yield_media::WaveformPreview {
            peaks: vec![0.5; 8],
            bands: Vec::new(),
            duration_seconds: 4.0,
            sample_rate: 48_000,
            total_frames: 192_000,
            detail_context: None,
        };
        let tempo = |cx: &VisualTestContext| {
            cx.read(|app| {
                let input = &browser.read(app).bpm_snap_entry.input;
                input.read(app).content().to_owned()
            })
        };

        for (width, text_scale) in [(1440.0, 100), (960.0, 100), (960.0, 200)] {
            cx.simulate_resize(gpui::size(px(width), px(720.0)));
            browser.update(cx, |view, cx| {
                view.general_settings.text_scale_percent = text_scale;
                view.waveform = None;
                cx.notify();
            });
            let empty = positions(cx);

            browser.update(cx, |view, cx| {
                view.waveform = Some(preview());
                view.bpm_snap_entry.tempo =
                    yield_library::sample_sources::SourcePlaymarkGridTempo::parse("120.5");
                cx.notify();
            });
            assert_eq!(positions(cx), empty, "loaded at {width} and {text_scale}%");
            assert_eq!(tempo(cx), "120.5");

            browser.update(cx, |view, cx| {
                view.waveform = None;
                view.waveform_pending = true;
                view.invalidate_waveform_generation();
                cx.notify();
            });
            assert_eq!(positions(cx), empty, "loading at {width} and {text_scale}%");
            assert_eq!(tempo(cx), "120.5", "the tempo waits for the next sample");

            browser.update(cx, |view, cx| {
                view.waveform_pending = false;
                cx.notify();
            });
            assert_eq!(positions(cx), empty);
            assert_eq!(tempo(cx), "", "a failed load leaves no stale tempo");
        }
    }
}
