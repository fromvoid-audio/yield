//! Audible playhead position, extrapolated between runtime progress samples.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use super::AudioPlayer;

/// Where the playhead is at one instant, and how it moves from there.
///
/// Hosts draw the playhead with [`Self::progress_at`] on every frame, so its
/// position does not depend on when a progress event was delivered. Positions
/// are normalized to the original source file and describe what is being heard,
/// allowing for the output buffering that the audio backend reports.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlaybackPosition {
    /// Normalized source position heard at [`Self::at`].
    pub progress: f64,
    /// Time of this position. It is in the future while the first buffer is
    /// still on its way to the device.
    pub at: Instant,
    /// Normalized source distance played per second.
    pub per_second: f64,
    /// Normalized bounds of the playing span.
    pub span: (f64, f64),
    /// Whether playback wraps at the end of the span.
    pub looping: bool,
}

impl PlaybackPosition {
    /// Return the normalized position heard at `now`.
    ///
    /// The position holds until [`Self::at`], then wraps or stops at the span end.
    pub fn progress_at(&self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.at).as_secs_f64();
        let progress = self.progress + self.per_second * elapsed;
        let (start, end) = self.span;
        let progress = if progress < end {
            progress
        } else if self.looping && end > start {
            start + (progress - start) % (end - start)
        } else {
            end
        };
        progress as f32
    }
}

/// Source frame heard at one instant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct AudibleFrame {
    /// Fractional frame in the player's source coordinates.
    pub(super) frame: f64,
    pub(super) at: Instant,
}

impl AudioPlayer {
    /// Return the source frame being heard, or `None` until audio has been rendered.
    ///
    /// [`Self::progress_frame`] instead reports the frame handed to the device,
    /// which is what a replacement source must continue from.
    pub(super) fn audible_frame(&self) -> Option<AudibleFrame> {
        let handle = self.fade_out.as_ref()?;
        let source_rate = f64::from(self.sample_rate?);
        let output_rate = f64::from(self.sink_format?.0.max(1));
        let (span_start, span_end) = self.play_span_frames?;
        let span_frames = span_end.saturating_sub(span_start).max(1) as f64;
        let ((device_frames, silent_frames), presented_until) =
            self.stream.read_presented(|| {
                (
                    handle.rendered_frames(),
                    self.decode_silence
                        .as_ref()
                        .map_or(0, |frames| frames.load(Ordering::Relaxed)),
                )
            })?;
        let played = device_frames.saturating_sub(self.rendered_base) as f64 * source_rate
            / output_rate
            - silent_frames as f64;
        if played <= 0.0 {
            return None;
        }
        let (played, at) = audible_frames(played, source_rate, presented_until, Instant::now());
        let within_span = match self.active_loop_mode.as_ref() {
            Some(mode)
                if self.active_playback_span.is_none()
                    || self.rendered_source_position.is_some() =>
            {
                mode.offset_after(played)
            }
            _ => {
                let offset = self.loop_offset_frames.unwrap_or(0) as f64 + played;
                if self.looping {
                    offset % span_frames
                } else {
                    offset.min(span_frames)
                }
            }
        };
        Some(AudibleFrame {
            frame: span_start as f64 + within_span,
            at,
        })
    }

    pub(super) fn track_decode_silence(&mut self, frames: Arc<AtomicU64>) {
        self.decode_silence = Some(frames);
    }
}

/// Subtract the frames still queued for the device from those rendered so far.
///
/// Before the first frame is heard this returns zero frames and the future time
/// at which playback becomes audible.
fn audible_frames(
    rendered: f64,
    source_rate: f64,
    presented_until: Instant,
    now: Instant,
) -> (f64, Instant) {
    let queued = presented_until.saturating_duration_since(now).as_secs_f64() * source_rate;
    let audible = rendered - queued;
    if audible < 0.0 {
        (0.0, now + Duration::from_secs_f64(-audible / source_rate))
    } else {
        (audible, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_buffer_holds_the_start_until_it_reaches_the_output() {
        let now = Instant::now();
        // 480 frames (10 ms) were rendered and end 22 ms from now, so they start in 12 ms.
        let (frames, at) = audible_frames(480.0, 48_000.0, now + Duration::from_millis(22), now);
        assert_eq!(frames, 0.0);
        let wait = at.duration_since(now).as_secs_f64();
        assert!((wait - 0.012).abs() < 1e-6, "{wait}");
    }

    #[test]
    fn audible_frames_exclude_queued_output_and_stop_with_a_stalled_device() {
        let now = Instant::now();
        let queued = audible_frames(4_800.0, 48_000.0, now + Duration::from_millis(20), now);
        assert!((queued.0 - 3_840.0).abs() < 1e-3);
        assert_eq!(queued.1, now);

        let stalled = audible_frames(4_800.0, 48_000.0, now, now + Duration::from_secs(1));
        assert_eq!(stalled.0, 4_800.0);
    }

    #[test]
    fn position_advances_in_real_time_then_wraps_or_stops_at_the_span_end() {
        let at = Instant::now();
        let position = PlaybackPosition {
            progress: 0.3,
            at,
            per_second: 0.5,
            span: (0.2, 0.6),
            looping: false,
        };
        let at_ms =
            |position: PlaybackPosition, ms| position.progress_at(at + Duration::from_millis(ms));
        assert_eq!(position.progress_at(at - Duration::from_millis(5)), 0.3);
        assert!((at_ms(position, 200) - 0.4).abs() < 1e-6);
        assert_eq!(at_ms(position, 5_000), 0.6);

        let looping = PlaybackPosition {
            looping: true,
            ..position
        };
        assert!((at_ms(looping, 800) - 0.3).abs() < 1e-6);
    }
}
