use std::marker::PhantomData;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use ringbuf::{HeapRb, traits::*};

use crate::Source;
use crate::output::ResolvedOutput;
use crate::telemetry;

const PRODUCER_BACKOFF: Duration = Duration::from_millis(1);
const PREFILL_POLL: Duration = Duration::from_millis(1);
const DECODER_WORKER_CAPACITY: usize = 512;
const NANOS_PER_SECOND: u128 = 1_000_000_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct UnderrunCounts {
    episodes: u64,
    inserted_frames: u64,
    last_queued_samples: usize,
}

/// The source and its admission owner both retain this report until they finish.
/// An output source is retired on the stream owner, outside the device callback.
pub(crate) struct AsyncDecodeDiagnostics {
    source_kind: &'static str,
    source_rate: u32,
    source_channels: u16,
    ring_capacity_samples: usize,
    prefilled_samples: usize,
    output: ResolvedOutput,
    admitted: AtomicBool,
    retired: OnceLock<UnderrunCounts>,
}

impl AsyncDecodeDiagnostics {
    pub(crate) fn mark_admitted(&self) {
        self.admitted.store(true, Ordering::Relaxed);
    }

    fn reportable_counts(&self) -> Option<&UnderrunCounts> {
        self.retired
            .get()
            .filter(|counts| counts.inserted_frames > 0 && self.admitted.load(Ordering::Relaxed))
    }
}

impl Drop for AsyncDecodeDiagnostics {
    fn drop(&mut self) {
        if let Some(counts) = self.reportable_counts() {
            tracing::warn!(
                target: "perf::audio_start",
                module = "reson_async_source",
                stage = "decode_underrun",
                source_kind = self.source_kind,
                source_rate = self.source_rate,
                source_channels = self.source_channels,
                ring_capacity_samples = self.ring_capacity_samples,
                prefilled_samples = self.prefilled_samples,
                episodes = counts.episodes,
                inserted_source_frames = counts.inserted_frames,
                last_queued_samples = counts.last_queued_samples,
                output_host = self.output.host_id.as_str(),
                output_device = self.output.device_name.as_str(),
                output_rate = self.output.sample_rate,
                output_channels = self.output.channel_count,
                output_buffer_frames = ?self.output.buffer_size_frames,
                "Async decode substituted silence during source playback or preparation"
            );
        }
    }
}

struct DecoderWorkerPool {
    active: AtomicUsize,
    capacity: usize,
}

impl DecoderWorkerPool {
    const fn new(capacity: usize) -> Self {
        Self {
            active: AtomicUsize::new(0),
            capacity,
        }
    }

    fn try_acquire(&'static self) -> Option<DecoderWorkerPermit> {
        let mut active = self.active.load(Ordering::Acquire);
        loop {
            if active >= self.capacity {
                return None;
            }
            match self.active.compare_exchange_weak(
                active,
                active + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(DecoderWorkerPermit { pool: self }),
                Err(latest) => active = latest,
            }
        }
    }
}

static GLOBAL_DECODER_WORKERS: DecoderWorkerPool = DecoderWorkerPool::new(DECODER_WORKER_CAPACITY);

struct DecoderWorkerPermit {
    pool: &'static DecoderWorkerPool,
}

impl Drop for DecoderWorkerPermit {
    fn drop(&mut self) {
        self.pool.active.fetch_sub(1, Ordering::AcqRel);
    }
}

struct DecoderWorkerSource<S> {
    source: Option<S>,
    _permit: DecoderWorkerPermit,
}

impl<S> Drop for DecoderWorkerSource<S> {
    fn drop(&mut self) {
        drop(self.source.take());
    }
}

/// Streams samples from a source on a background thread into a lock-free ring buffer.
///
/// The decoder thread owns `S` and cooperatively checks `stop` between source reads and
/// ring-buffer backpressure waits. Prefill and off-thread destruction join a finished
/// worker; the sample callback never joins. Dropping `AsyncSource` always requests stop,
/// but it only blocks to join if the worker has already finished; otherwise
/// the worker is intentionally left detached so audio teardown never stalls on a blocked
/// decoder backend.
pub(crate) struct AsyncSource<S> {
    consumer: Option<ringbuf::HeapCons<f32>>,
    sample_rate: u32,
    channels: u16,
    total_duration: Option<Duration>,
    worker: Option<thread::JoinHandle<()>>,
    done: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    last_error: Arc<Mutex<Option<String>>>,
    refill_samples: usize,
    output_remaining: usize,
    output_silence: bool,
    underruns: UnderrunCounts,
    silent_frames: Arc<AtomicU64>,
    diagnostics: Option<Arc<AsyncDecodeDiagnostics>>,
    _marker: PhantomData<S>,
}

impl<S> AsyncSource<S>
where
    S: Source + 'static,
{
    /// Spawn a decoder thread with a buffer sized to `buffer_seconds`.
    ///
    /// Non-finite or tiny buffer sizes are sanitized through [`buffer_samples`].
    pub(crate) fn with_buffer_seconds(source: S, buffer_seconds: f32) -> Self {
        Self::with_buffer_seconds_from_pool(source, buffer_seconds, &GLOBAL_DECODER_WORKERS)
    }

    fn with_buffer_seconds_from_pool(
        source: S,
        buffer_seconds: f32,
        pool: &'static DecoderWorkerPool,
    ) -> Self {
        let construct_started_at = telemetry::playback_telemetry_enabled().then(Instant::now);
        let sample_rate = source.sample_rate();
        let channels = source.channels();
        let total_duration = source.total_duration();
        let Some(worker_permit) = pool.try_acquire() else {
            drop(source);
            return Self {
                consumer: None,
                sample_rate,
                channels,
                total_duration,
                worker: None,
                done: Arc::new(AtomicBool::new(true)),
                stop: Arc::new(AtomicBool::new(true)),
                last_error: Arc::new(Mutex::new(Some(String::from(
                    "Async decode worker capacity reached",
                )))),
                refill_samples: 0,
                output_remaining: 0,
                output_silence: false,
                underruns: UnderrunCounts::default(),
                silent_frames: Arc::default(),
                diagnostics: None,
                _marker: PhantomData,
            };
        };
        let mut worker_source = DecoderWorkerSource {
            source: Some(source),
            _permit: worker_permit,
        };
        let buffer_samples =
            buffer_samples(sample_rate, channels, buffer_seconds).max(usize::from(channels.max(1)));

        let rb = HeapRb::<f32>::new(buffer_samples);
        let (mut producer, consumer) = rb.split();

        let done = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let last_error = Arc::new(Mutex::new(None));
        let thread_done = Arc::clone(&done);
        let thread_stop = Arc::clone(&stop);
        let thread_error = Arc::clone(&last_error);

        let spawn_result = thread::Builder::new()
            .name("audio-decode".to_string())
            .spawn(move || {
                let source_guard = &mut worker_source;
                let worker_started_at = telemetry::playback_telemetry_enabled().then(Instant::now);
                let mut produced_samples = 0usize;
                let decode_result = panic::catch_unwind(AssertUnwindSafe(|| {
                    let mut source = source_guard
                        .source
                        .take()
                        .expect("decoder worker source is present at spawn");
                    loop {
                        if thread_stop.load(Ordering::Relaxed) {
                            break;
                        }
                        match source.next() {
                            Some(sample) => {
                                let mut sample = sample;
                                loop {
                                    if thread_stop.load(Ordering::Relaxed) {
                                        break;
                                    }
                                    match producer.try_push(sample) {
                                        Ok(()) => {
                                            produced_samples = produced_samples.saturating_add(1);
                                            break;
                                        }
                                        Err(returned) => {
                                            sample = returned;
                                            thread::sleep(PRODUCER_BACKOFF);
                                        }
                                    }
                                }
                            }
                            None => {
                                if let Some(err) = source.last_error()
                                    && let Ok(mut slot) = thread_error.lock()
                                {
                                    *slot = Some(err);
                                }
                                break;
                            }
                        }
                    }
                }));
                if let Err(payload) = decode_result
                    && let Ok(mut slot) = thread_error.lock()
                {
                    *slot = Some(format!(
                        "Async decode thread panicked: {}",
                        panic_payload_message(&payload)
                    ));
                }
                thread_done.store(true, Ordering::Release);
                if let Some(worker_started_at) = worker_started_at {
                    tracing::info!(
                        target: "perf::audio_start",
                        module = "reson_async_source",
                        stage = "worker_finished",
                        produced_samples,
                        elapsed_ms = telemetry::elapsed_ms(worker_started_at.elapsed()),
                        "Async decode stage"
                    );
                }
            });

        let worker = match spawn_result {
            Ok(worker) => Some(worker),
            Err(err) => {
                if let Ok(mut slot) = last_error.lock() {
                    *slot = Some(format!("Async decode thread failed to start: {err}"));
                }
                done.store(true, Ordering::Release);
                None
            }
        };

        let created = Self {
            consumer: Some(consumer),
            sample_rate,
            channels,
            total_duration,
            worker,
            done,
            stop,
            last_error,
            refill_samples: 0,
            output_remaining: 0,
            output_silence: false,
            underruns: UnderrunCounts::default(),
            silent_frames: Arc::default(),
            diagnostics: None,
            _marker: PhantomData,
        };
        if let Some(construct_started_at) = construct_started_at {
            tracing::info!(
                target: "perf::audio_start",
                module = "reson_async_source",
                stage = "construct",
                sample_rate,
                channels,
                buffer_samples,
                worker_started = created.worker.is_some(),
                elapsed_ms = telemetry::elapsed_ms(construct_started_at.elapsed()),
                "Async decode stage"
            );
        }
        created
    }

    /// Share the count of silent source frames inserted while the decoder was behind.
    pub(crate) fn silent_frames(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.silent_frames)
    }

    pub(crate) fn attach_diagnostics(
        &mut self,
        source_kind: &'static str,
        prefilled_samples: usize,
        output: &ResolvedOutput,
    ) -> Option<Arc<AsyncDecodeDiagnostics>> {
        let consumer = self.consumer.as_ref()?;
        let diagnostics = Arc::new(AsyncDecodeDiagnostics {
            source_kind,
            source_rate: self.sample_rate,
            source_channels: self.channels,
            ring_capacity_samples: consumer.capacity().get(),
            prefilled_samples,
            output: output.clone(),
            admitted: AtomicBool::new(false),
            retired: OnceLock::new(),
        });
        self.diagnostics = Some(Arc::clone(&diagnostics));
        Some(diagnostics)
    }

    /// Join the worker once it is known to be finished.
    ///
    /// This is intentionally non-blocking for active workers so real-time audio teardown can
    /// request stop without waiting for arbitrary decoder backends to return.
    fn join_finished_worker(&mut self) {
        let can_join = self.done.load(Ordering::Acquire)
            || self
                .worker
                .as_ref()
                .is_some_and(thread::JoinHandle::is_finished);
        if !can_join {
            return;
        }

        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
            && let Ok(mut slot) = self.last_error.lock()
            && slot.is_none()
        {
            *slot = Some(String::from("Async decode thread panicked"));
        }
    }

    /// Prefill up to the ring capacity and use the same watermark after starvation.
    /// Only startup waits here. Recovery on the sample consumer substitutes silence.
    pub(crate) fn prefill_for_duration(&mut self, duration: Duration, timeout: Duration) -> usize {
        let capacity = self
            .consumer
            .as_ref()
            .map_or(0, |ring| ring.capacity().get());
        let target_samples = prefill_samples(self.sample_rate, self.channels, duration, capacity);
        self.refill_samples = target_samples;
        self.prefill_samples(target_samples, timeout)
    }

    fn prefill_samples(&mut self, target_samples: usize, timeout: Duration) -> usize {
        let started_at = telemetry::playback_telemetry_enabled().then(Instant::now);
        if target_samples == 0 {
            let available = self
                .consumer
                .as_ref()
                .map_or(0, |consumer| consumer.occupied_len());
            if let Some(started_at) = started_at {
                tracing::info!(
                    target: "perf::audio_start",
                    module = "reson_async_source",
                    stage = "prefill",
                    target_samples,
                    available_samples = available,
                    done = self.done.load(Ordering::Acquire),
                    timeout_ms = timeout.as_secs_f64() * 1_000.0,
                    elapsed_ms = telemetry::elapsed_ms(started_at.elapsed()),
                    "Async decode stage"
                );
            }
            return available;
        }
        let deadline = Instant::now() + timeout;
        loop {
            let available = self
                .consumer
                .as_ref()
                .map_or(0, |consumer| consumer.occupied_len());
            if available >= target_samples {
                if let Some(started_at) = started_at {
                    tracing::info!(
                        target: "perf::audio_start",
                        module = "reson_async_source",
                        stage = "prefill",
                        target_samples,
                        available_samples = available,
                        done = self.done.load(Ordering::Acquire),
                        timeout_ms = timeout.as_secs_f64() * 1_000.0,
                        elapsed_ms = telemetry::elapsed_ms(started_at.elapsed()),
                        "Async decode stage"
                    );
                }
                return available;
            }
            if self.done.load(Ordering::Acquire) {
                self.join_finished_worker();
                let available = self
                    .consumer
                    .as_ref()
                    .map_or(0, |consumer| consumer.occupied_len());
                if let Some(started_at) = started_at {
                    tracing::info!(
                        target: "perf::audio_start",
                        module = "reson_async_source",
                        stage = "prefill",
                        target_samples,
                        available_samples = available,
                        done = true,
                        timeout_ms = timeout.as_secs_f64() * 1_000.0,
                        elapsed_ms = telemetry::elapsed_ms(started_at.elapsed()),
                        "Async decode stage"
                    );
                }
                return available;
            }
            if Instant::now() >= deadline {
                if let Some(started_at) = started_at {
                    tracing::info!(
                        target: "perf::audio_start",
                        module = "reson_async_source",
                        stage = "prefill_timeout",
                        target_samples,
                        available_samples = available,
                        done = self.done.load(Ordering::Acquire),
                        timeout_ms = timeout.as_secs_f64() * 1_000.0,
                        elapsed_ms = telemetry::elapsed_ms(started_at.elapsed()),
                        "Async decode stage"
                    );
                }
                return available;
            }
            thread::sleep(PREFILL_POLL);
        }
    }
}

impl<S> Iterator for AsyncSource<S>
where
    S: Source + 'static,
{
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        let consumer = self.consumer.as_mut()?;
        if self.output_remaining == 0 {
            let channels = usize::from(self.channels.max(1));
            let available = consumer.occupied_len();
            let was_silent = self.output_silence;
            let watermark = if was_silent {
                self.refill_samples.max(channels)
            } else {
                channels
            };
            self.output_silence = false;
            self.output_remaining = if available >= watermark {
                // The producer can only append. These complete frames remain available
                // to the sole consumer, so we can drain them without another size probe.
                available - available % channels
            } else if self.done.load(Ordering::Acquire) {
                // Re-read after observing completion so a final concurrent push is visible.
                // Preserve the existing drain behavior for a decoder's partial terminal frame.
                consumer.occupied_len()
            } else {
                // Leave the queued data in place so a slow producer can rebuild a cushion.
                // Finish this silent frame even if the buffer refills in the meantime.
                // These counters belong to the consumer until it retires off-thread.
                self.underruns.inserted_frames = self.underruns.inserted_frames.saturating_add(1);
                self.silent_frames
                    .store(self.underruns.inserted_frames, Ordering::Relaxed);
                if !was_silent {
                    self.underruns.episodes = self.underruns.episodes.saturating_add(1);
                }
                self.underruns.last_queued_samples = available;
                self.output_silence = true;
                channels
            };
            if self.output_remaining == 0 {
                return None;
            }
        }
        self.output_remaining -= 1;
        if self.output_silence {
            Some(0.0)
        } else {
            consumer.try_pop()
        }
    }
}

impl<S> Source for AsyncSource<S>
where
    S: Source + 'static,
{
    fn current_frame_len(&self) -> Option<usize> {
        if self.done.load(Ordering::Acquire) {
            let silence = if self.output_silence {
                self.output_remaining
            } else {
                0
            };
            Some(
                self.consumer
                    .as_ref()
                    .map_or(0, |consumer| consumer.occupied_len())
                    .saturating_add(silence),
            )
        } else {
            None
        }
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn total_duration(&self) -> Option<Duration> {
        self.total_duration
    }

    fn last_error(&self) -> Option<String> {
        self.last_error.lock().ok().and_then(|slot| slot.clone())
    }
}

impl<S> Drop for AsyncSource<S> {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(diagnostics) = self.diagnostics.take() {
            let _ = diagnostics.retired.set(self.underruns);
        }
        let can_join = self.done.load(Ordering::Acquire)
            || self
                .worker
                .as_ref()
                .is_some_and(thread::JoinHandle::is_finished);
        if !can_join {
            return;
        }

        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
            && let Ok(mut slot) = self.last_error.lock()
            && slot.is_none()
        {
            *slot = Some(String::from("Async decode thread panicked"));
        }
    }
}

/// Convert the requested buffering window into a sample count for the source format.
fn buffer_samples(sample_rate: u32, channels: u16, buffer_seconds: f32) -> usize {
    let channels = channels.max(1) as f32;
    let sample_rate = sample_rate.max(1) as f32;
    let buffer_seconds = if buffer_seconds.is_finite() {
        buffer_seconds.max(0.01)
    } else {
        1.0
    };
    (sample_rate * channels * buffer_seconds).ceil() as usize
}

/// Round to a complete source frame, bounded by the ring's whole-frame capacity.
fn prefill_samples(sample_rate: u32, channels: u16, duration: Duration, capacity: usize) -> usize {
    let channels = usize::from(channels.max(1));
    let frames = (u128::from(sample_rate.max(1)) * duration.as_nanos()).div_ceil(NANOS_PER_SECOND);
    frames.min((capacity / channels) as u128) as usize * channels
}

/// Render a human-readable panic payload for the decoder worker.
fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&'static str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        String::from("unknown panic payload")
    }
}

#[cfg(test)]
mod tests;
