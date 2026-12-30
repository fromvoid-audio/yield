//! Presentation time shared by the device callback and the playback owner.

use std::sync::atomic::{AtomicU64, Ordering, fence};
use std::thread;
use std::time::{Duration, Instant};

const READ_ATTEMPTS: usize = 50;
const READ_BACKOFF: Duration = Duration::from_micros(100);

/// Records when the audio rendered so far will have finished playing.
///
/// The callback is the only writer. A sequence counter lets the owner pair that
/// time with frame counters the same callback advanced, without locking.
pub(crate) struct OutputClock {
    origin: Instant,
    /// Odd while a callback is rendering, zero before the first callback.
    sequence: AtomicU64,
    presented_until_nanos: AtomicU64,
}

impl OutputClock {
    pub(crate) fn new() -> Self {
        Self {
            origin: Instant::now(),
            sequence: AtomicU64::new(0),
            presented_until_nanos: AtomicU64::new(0),
        }
    }

    /// Render one device buffer and publish when its last frame has been heard.
    pub(crate) fn render(&self, presented_until: Instant, render: impl FnOnce()) {
        self.sequence.fetch_add(1, Ordering::Relaxed);
        fence(Ordering::Release);
        render();
        let nanos = presented_until
            .saturating_duration_since(self.origin)
            .as_nanos();
        self.presented_until_nanos
            .store(nanos.try_into().unwrap_or(u64::MAX), Ordering::Relaxed);
        self.sequence.fetch_add(1, Ordering::Release);
    }

    /// Read callback-owned counters together with the time their audio ends.
    ///
    /// Returns `None` before the first callback, or if a callback stays in
    /// progress for the whole bounded wait. Never call this from the callback.
    pub(crate) fn read<T>(&self, mut counters: impl FnMut() -> T) -> Option<(T, Instant)> {
        for _ in 0..READ_ATTEMPTS {
            let before = self.sequence.load(Ordering::Acquire);
            if before == 0 {
                return None;
            }
            if before.is_multiple_of(2) {
                let value = counters();
                let nanos = self.presented_until_nanos.load(Ordering::Relaxed);
                fence(Ordering::Acquire);
                if self.sequence.load(Ordering::Relaxed) == before {
                    return Some((value, self.origin + Duration::from_nanos(nanos)));
                }
            }
            thread::sleep(READ_BACKOFF);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_pairs_counters_with_the_buffer_that_advanced_them() {
        let clock = OutputClock::new();
        let frames = AtomicU64::new(0);
        assert!(clock.read(|| ()).is_none(), "nothing has been rendered");

        let until = clock.origin + Duration::from_millis(20);
        clock.render(until, || {
            frames.store(512, Ordering::Relaxed);
            assert!(
                clock.read(|| ()).is_none(),
                "a buffer in progress must not be paired with the previous time"
            );
        });

        assert_eq!(
            clock.read(|| frames.load(Ordering::Relaxed)),
            Some((512, until))
        );
    }
}
