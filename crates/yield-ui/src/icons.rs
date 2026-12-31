#![deny(missing_docs)]
#![deny(warnings)]

//! Embedded monochrome icon set, drawn on a shared 16×16 grid.
//!
//! GPUI uses only an SVG's alpha channel, so callers choose the color when rendering.

use std::borrow::Cow;

use gpui::{AssetSource, Hsla, SharedString, Styled, Svg, px, svg};

macro_rules! icons {
    ($($variant:ident => $file:literal,)*) => {
        /// One icon from the embedded set.
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub(crate) enum Icon {
            $($variant,)*
        }

        impl Icon {
            const ALL: &[Self] = &[$(Self::$variant,)*];

            const fn path(self) -> &'static str {
                match self {
                    $(Self::$variant => concat!("icons/", $file, ".svg"),)*
                }
            }

            const fn bytes(self) -> &'static [u8] {
                match self {
                    $(Self::$variant => include_bytes!(
                        concat!("../../../assets/icons/", $file, ".svg")
                    ),)*
                }
            }
        }
    };
}

icons! {
    AudioOutput => "audio-output",
    BeatGuides => "beat-guides",
    FileUnsupported => "file-unsupported",
    FolderAdd => "folder-add",
    FolderReveal => "folder-reveal",
    Help => "help",
    Locate => "locate",
    Loop => "loop",
    LoopLocked => "loop-locked",
    Metronome => "metronome",
    Normalize => "normalize",
    Play => "play",
    Random => "random",
    Search => "search",
    SearchOff => "search-off",
    SensitivityHigh => "sensitivity-high",
    SensitivityLow => "sensitivity-low",
    SensitivityNormal => "sensitivity-normal",
    Settings => "settings",
    Similar => "similar",
    Stop => "stop",
    TempoSnap => "tempo-snap",
    Transients => "transients",
    VolumeHigh => "volume-high",
    VolumeLow => "volume-low",
    VolumeMuted => "volume-muted",
    ZeroCrossing => "zero-crossing",
}

/// Render an icon as a square of `size` logical pixels.
pub(crate) fn icon(icon: Icon, size: f32, tint: Hsla) -> Svg {
    svg()
        .path(icon.path())
        .flex_none()
        .size(px(size))
        .text_color(tint)
}

/// Serves the embedded icon set to GPUI.
pub(crate) struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        Ok(Icon::ALL
            .iter()
            .find(|icon| icon.path() == path)
            .map(|icon| Cow::Borrowed(icon.bytes())))
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(Icon::ALL
            .iter()
            .map(|icon| icon.path())
            .filter(|icon| icon.starts_with(path))
            .map(SharedString::from)
            .collect())
    }
}
