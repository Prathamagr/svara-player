//! Real Android audio output sink via `cpal` (AAudio backend).
//!
//! cpal's AAudio backend resolves the JVM / `android.content.Context` through `ndk_context`
//! (`ndk_context::android_context()`), which **panics** with
//! `android context was not initialized` when the host never called
//! `ndk_context::initialize_android_context`. The Android layer (`svara-android`) must call it
//! before constructing `PlayerHandle`.
//!
//! So that a missing context cannot take down the player thread, every cpal call is wrapped in
//! `catch_unwind` and reported as [`AudioError::Output`] (which the manager forwards as an
//! `AudioEvent::Error`). Note that the release profile sets `panic = "abort"`, where unwinding
//! is impossible — the host contract above is therefore mandatory for release builds.

use crate::engine::drain_consumer;
use crate::AudioError;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, SampleRate, StreamConfig};
use std::any::Any;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

/// Sample rate of the interleaved stereo stream the engine writes into the ring buffer.
pub const SINK_SAMPLE_RATE: u32 = crate::engine::OUT_SR;
/// Channel count of that stream.
pub const SINK_CHANNELS: u16 = crate::engine::OUT_CH as u16;

pub struct CpalSink {
    // Kept alive for as long as the manager lives: dropping the stream stops playback.
    _stream: cpal::Stream,
}

impl CpalSink {
    pub fn new(
        consumer: rtrb::Consumer<f32>,
        playing_flag: Arc<AtomicBool>,
        volume_bits: Arc<AtomicU32>,
        consumed_samples: Arc<AtomicU64>,
        flush_seq: Arc<AtomicU64>,
        flushed_seq: Arc<AtomicU64>,
    ) -> Result<Self, AudioError> {
        let built = catch_unwind(AssertUnwindSafe(|| {
            Self::build(
                consumer,
                playing_flag,
                volume_bits,
                consumed_samples,
                flush_seq,
                flushed_seq,
            )
        }));
        match built {
            Ok(result) => result,
            Err(payload) => Err(AudioError::Output(format!(
                "audio output unavailable (was ndk_context::initialize_android_context called \
                 before PlayerHandle::new?): {}",
                panic_message(payload.as_ref())
            ))),
        }
    }

    fn build(
        mut consumer: rtrb::Consumer<f32>,
        playing_flag: Arc<AtomicBool>,
        volume_bits: Arc<AtomicU32>,
        consumed_samples: Arc<AtomicU64>,
        flush_seq: Arc<AtomicU64>,
        flushed_seq: Arc<AtomicU64>,
    ) -> Result<Self, AudioError> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| AudioError::Output("no default audio output device".into()))?;

        let config = StreamConfig {
            channels: SINK_CHANNELS,
            sample_rate: SampleRate(SINK_SAMPLE_RATE),
            buffer_size: BufferSize::Default,
        };

        let mut seen_flush = flush_seq.load(Ordering::Acquire);
        let callback = move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
            data.fill(0.0);

            let seq = flush_seq.load(Ordering::Acquire);
            if seq != seen_flush {
                drain_consumer(&mut consumer);
                seen_flush = seq;
                flushed_seq.store(seq, Ordering::Release);
            }

            if !playing_flag.load(Ordering::Relaxed) {
                return;
            }

            let volume = f32::from_bits(volume_bits.load(Ordering::Relaxed));
            let channels = SINK_CHANNELS as usize;
            let out_frames = data.len() / channels;
            let mut played_frames = 0u64;

            for frame in 0..out_frames {
                if consumer.slots() < 2 {
                    break;
                }
                let l = consumer.pop().unwrap_or(0.0);
                let r = consumer.pop().unwrap_or(0.0);
                if l.is_nan() {
                    continue;
                }
                let base = frame * channels;
                data[base] = l * volume;
                if channels > 1 {
                    data[base + 1] = r * volume;
                }
                played_frames += 1;
            }
            if played_frames > 0 {
                consumed_samples.fetch_add(played_frames, Ordering::Relaxed);
            }
        };

        let stream = device
            .build_output_stream::<f32, _, _>(
                &config,
                callback,
                |_err| {
                    // Stream errors are non-fatal to the engine loop; playback keeps state clean.
                },
                None,
            )
            .map_err(|e| AudioError::Output(format!("build_output_stream failed: {e}")))?;

        stream
            .play()
            .map_err(|e| AudioError::Output(format!("stream.play failed: {e}")))?;

        Ok(Self { _stream: stream })
    }
}

fn panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&'static str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_owned()
    }
}
