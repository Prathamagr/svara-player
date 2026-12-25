//! Player engine with a persistent control/decoder thread, lock-free sample ring,
//! and real sink output on Android (in-memory paced sink on host platforms).

use crate::decoder::{extension_hint_from_uri, is_eof_error, DecoderSession};
use crate::resampler::Resampler;
use crate::AudioError;
use crossbeam_channel::{Receiver, Sender};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum RepeatMode {
    #[default]
    Off,
    One,
    All,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueueItem {
    pub id: String,
    pub uri: String,
    pub path: String,
    pub title: String,
    pub artist: String,
    pub duration_ms: u64,
}

/// Opens a fresh file handle for a queue item on the decoder thread.
pub type FileOpener = Arc<dyn Fn(&QueueItem) -> Result<File, AudioError> + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlayCommitReason {
    Threshold,
    Completed,
}

#[derive(Debug, Clone)]
pub enum AudioEvent {
    TrackChanged { index: usize, item: QueueItem },
    PlaybackStateChanged { is_playing: bool },
    PositionTick { position_ms: u64, duration_ms: u64 },
    TrackEnded { track_id: String, audible_ms: u64 },
    PlayCommitted { track_id: String, reason: PlayCommitReason },
    Error(String),
    QueueFinished,
}

/// Point-in-time player state. Use `queue.get(current_index)` for the current `QueueItem`
/// (title, artist, id); `current_index` is `usize::MAX` when the queue is empty.
#[derive(Debug, Clone)]
pub struct PlayerSnapshot {
    pub queue: Vec<QueueItem>,
    pub current_index: usize,
    pub is_playing: bool,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub volume: f32,
    pub shuffle: bool,
    pub repeat: RepeatMode,
}

pub(crate) const OUT_SR: u32 = 44_100;
pub(crate) const OUT_CH: usize = 2;
const RING_CAPACITY_SAMPLES: usize = OUT_SR as usize * OUT_CH * 2; // ~2 seconds stereo
/// Free-slot headroom required before decoding another packet (≈0.37s stereo). Must be larger
/// than any single decoded packet (Vorbis peaks at 8192 frames → 16384 interleaved samples).
const RING_DECODE_HEADROOM_SAMPLES: usize = 32_768;
const COMMIT_THRESHOLD_CAP_MS: f64 = 30_000.0;
const COMPLETED_MIN_AUDIBLE_MS: f64 = 5_000.0;

/// Pure, testable play-count accounting for a single track visit.
#[derive(Debug, Clone)]
pub struct PlayTracker {
    duration_ms: u64,
    audible_ms: f64,
    committed: bool,
}

impl PlayTracker {
    pub fn new(duration_ms: u64) -> Self {
        Self {
            duration_ms,
            audible_ms: 0.0,
            committed: false,
        }
    }

    /// Start a new track visit (new track, or a new repeat-one cycle): resets commit flag.
    pub fn start_track(&mut self, duration_ms: u64) {
        self.duration_ms = duration_ms;
        self.audible_ms = 0.0;
        self.committed = false;
    }

    /// Reset the current visit without changing duration.
    pub fn reset_visit(&mut self) {
        self.audible_ms = 0.0;
        self.committed = false;
    }

    pub fn audible_ms(&self) -> u64 {
        self.audible_ms.floor() as u64
    }

    pub fn is_committed(&self) -> bool {
        self.committed
    }

    pub fn threshold_ms(&self) -> f64 {
        if self.duration_ms > 0 {
            COMMIT_THRESHOLD_CAP_MS.min(self.duration_ms as f64 / 2.0)
        } else {
            COMMIT_THRESHOLD_CAP_MS
        }
    }

    /// Record actually-heard playback time (never seek jumps). Returns commit at most once per visit.
    ///
    /// Audible time keeps accumulating after the commit (so `TrackEnded { audible_ms }` reports
    /// the real listened duration), but only the first threshold crossing yields a commit.
    pub fn add_audible_ms(&mut self, delta_ms: f64) -> Option<PlayCommitReason> {
        // `!(x > 0.0)` also rejects NaN, which would otherwise poison `audible_ms` and
        // silently disable all future commits for this visit.
        if !(delta_ms > 0.0) || !delta_ms.is_finite() {
            return None;
        }
        self.audible_ms += delta_ms;
        if self.committed {
            return None;
        }
        if self.audible_ms + 1e-9 >= self.threshold_ms() {
            self.committed = true;
            return Some(PlayCommitReason::Threshold);
        }
        None
    }

    /// Called on natural track completion before threshold was reached.
    pub fn on_natural_end(&mut self) -> Option<PlayCommitReason> {
        if !self.committed && self.audible_ms + 1e-9 >= COMPLETED_MIN_AUDIBLE_MS {
            self.committed = true;
            return Some(PlayCommitReason::Completed);
        }
        None
    }
}

struct EngineState {
    queue: Vec<QueueItem>,
    current_index: usize, // usize::MAX if queue empty
    is_playing: bool,
    position_ms: u64,
    duration_ms: u64,
    volume: f32,
    shuffle: bool,
    repeat: RepeatMode,
    ever_started: bool,
    track_finished: bool,
    last_consumed_frames: u64,
}

impl EngineState {
    fn snapshot(&self, consumed_frames_now: u64) -> PlayerSnapshot {
        let live_pos = if self.is_playing {
            let delta_frames = consumed_frames_now.saturating_sub(self.last_consumed_frames);
            let delta_ms = (delta_frames as f64 * 1000.0 / OUT_SR as f64) as u64;
            self.position_ms.saturating_add(delta_ms)
        } else {
            self.position_ms
        };
        let position_ms = if self.duration_ms > 0 {
            live_pos.min(self.duration_ms)
        } else {
            live_pos
        };
        PlayerSnapshot {
            queue: self.queue.clone(),
            current_index: self.current_index,
            is_playing: self.is_playing,
            position_ms,
            duration_ms: self.duration_ms,
            volume: self.volume,
            shuffle: self.shuffle,
            repeat: self.repeat,
        }
    }
}

#[derive(Debug)]
enum Command {
    OpenCurrent { autoplay: bool, position_ms: u64 },
    Stop,
    Seek(u64),
    QueueEmptied,
    Shutdown,
}

struct PlayerCore {
    state: Arc<Mutex<EngineState>>,
    cmd_tx: Sender<Command>,
    playing_flag: Arc<AtomicBool>,
    volume_bits: Arc<AtomicU32>,
    consumed_samples: Arc<AtomicU64>, // counts interleaved stereo frames consumed by sink
    stop_flag: Arc<AtomicBool>,
    workers: Mutex<Vec<JoinHandle<()>>>,
}

impl Drop for PlayerCore {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        self.playing_flag.store(false, Ordering::Release);
        let _ = self.cmd_tx.send(Command::Shutdown);
        if let Ok(mut workers) = self.workers.lock() {
            for handle in workers.drain(..) {
                if handle.thread().id() != thread::current().id() {
                    let _ = handle.join();
                }
            }
        }
    }
}

/// Cloneable handle to the audio player.
pub struct PlayerHandle {
    core: Arc<PlayerCore>,
}

impl Clone for PlayerHandle {
    fn clone(&self) -> Self {
        Self {
            core: self.core.clone(),
        }
    }
}

impl PlayerHandle {
    pub fn new(opener: FileOpener, event_tx: Sender<AudioEvent>) -> Self {
        let (cmd_tx, cmd_rx) = crossbeam_channel::unbounded();
        let (producer, consumer) = rtrb::RingBuffer::<f32>::new(RING_CAPACITY_SAMPLES);

        let state = Arc::new(Mutex::new(EngineState {
            queue: Vec::new(),
            current_index: usize::MAX,
            is_playing: false,
            position_ms: 0,
            duration_ms: 0,
            volume: 1.0,
            shuffle: false,
            repeat: RepeatMode::Off,
            ever_started: false,
            track_finished: false,
            last_consumed_frames: 0,
        }));
        let playing_flag = Arc::new(AtomicBool::new(false));
        let volume_bits = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let consumed_samples = Arc::new(AtomicU64::new(0));
        let flush_seq = Arc::new(AtomicU64::new(0));
        let flushed_seq = Arc::new(AtomicU64::new(0));
        let stop_flag = Arc::new(AtomicBool::new(false));

        let core = Arc::new(PlayerCore {
            state: state.clone(),
            cmd_tx,
            playing_flag: playing_flag.clone(),
            volume_bits: volume_bits.clone(),
            consumed_samples: consumed_samples.clone(),
            stop_flag: stop_flag.clone(),
            workers: Mutex::new(Vec::new()),
        });

        #[cfg(not(target_os = "android"))]
        {
            let consumer_stop = stop_flag.clone();
            let consumer_playing = playing_flag.clone();
            let consumer_consumed = consumed_samples.clone();
            let consumer_flush = flush_seq.clone();
            let consumer_flushed = flushed_seq.clone();
            let mock_handle = thread::Builder::new()
                .name("svara-mock-sink".into())
                .spawn(move || {
                    run_mock_sink(
                        consumer,
                        consumer_playing,
                        consumer_consumed,
                        consumer_flush,
                        consumer_flushed,
                        consumer_stop,
                    )
                })
                .expect("spawn mock sink thread");
            if let Ok(mut w) = core.workers.lock() {
                w.push(mock_handle);
            }
            let manager_consumer_for_android = (); // cfg separation clarity
            let _ = manager_consumer_for_android;
            let manager_core_state = state;
            let manager_playing = playing_flag;
            let manager_consumed = consumed_samples;
            let manager_flush = flush_seq;
            let manager_flushed = flushed_seq;
            let manager_stop = stop_flag;
            let manager = thread::Builder::new()
                .name("svara-player-manager".into())
                .spawn(move || {
                    run_manager(
                        ManagerArgs {
                            state: manager_core_state,
                            opener,
                            event_tx,
                            cmd_rx,
                            producer,
                            consumer_for_sink: None,
                            playing_flag: manager_playing,
                            volume_bits,
                            consumed_samples: manager_consumed,
                            flush_seq: manager_flush,
                            flushed_seq: manager_flushed,
                            stop_flag: manager_stop,
                        },
                    )
                })
                .expect("spawn player manager thread");
            if let Ok(mut w) = core.workers.lock() {
                w.push(manager);
            }
        }

        #[cfg(target_os = "android")]
        {
            let manager_core_state = state;
            let manager_playing = playing_flag;
            let manager_consumed = consumed_samples;
            let manager_flush = flush_seq;
            let manager_flushed = flushed_seq;
            let manager_stop = stop_flag;
            let manager = thread::Builder::new()
                .name("svara-player-manager".into())
                .spawn(move || {
                    run_manager(
                        ManagerArgs {
                            state: manager_core_state,
                            opener,
                            event_tx,
                            cmd_rx,
                            producer,
                            consumer_for_sink: Some(consumer),
                            playing_flag: manager_playing,
                            volume_bits,
                            consumed_samples: manager_consumed,
                            flush_seq: manager_flush,
                            flushed_seq: manager_flushed,
                            stop_flag: manager_stop,
                        },
                    )
                })
                .expect("spawn player manager thread");
            if let Ok(mut w) = core.workers.lock() {
                w.push(manager);
            }
        }

        Self { core }
    }

    /// Replace queue and immediately start playing `items[start_index]`.
    pub fn set_queue(&self, items: Vec<QueueItem>, start_index: usize) -> Result<(), AudioError> {
        if items.is_empty() || start_index >= items.len() {
            return Err(AudioError::Player(format!(
                "set_queue: invalid start_index {start_index} for {} items",
                items.len()
            )));
        }
        {
            let mut st = self.core.state.lock().unwrap();
            let dur = items[start_index].duration_ms;
            st.queue = items;
            st.current_index = start_index;
            st.is_playing = true;
            st.position_ms = 0;
            st.duration_ms = dur;
            st.ever_started = false;
            st.track_finished = false;
            let now = self.core.consumed_samples.load(Ordering::Relaxed);
            st.last_consumed_frames = now;
        }
        self.core.playing_flag.store(true, Ordering::Release);
        let _ = self.core.cmd_tx.send(Command::OpenCurrent {
            autoplay: true,
            position_ms: 0,
        });
        Ok(())
    }

    /// Set queue and prepare `items[start_index]` without starting playback until `play()`.
    pub fn load_queue(&self, items: Vec<QueueItem>, start_index: usize) -> Result<(), AudioError> {
        if items.is_empty() || start_index >= items.len() {
            return Err(AudioError::Player(format!(
                "load_queue: invalid start_index {start_index} for {} items",
                items.len()
            )));
        }
        {
            let mut st = self.core.state.lock().unwrap();
            let dur = items[start_index].duration_ms;
            st.queue = items;
            st.current_index = start_index;
            st.is_playing = false;
            st.position_ms = 0;
            st.duration_ms = dur;
            st.ever_started = false;
            st.track_finished = false;
            let now = self.core.consumed_samples.load(Ordering::Relaxed);
            st.last_consumed_frames = now;
        }
        self.core.playing_flag.store(false, Ordering::Release);
        let _ = self.core.cmd_tx.send(Command::OpenCurrent {
            autoplay: false,
            position_ms: 0,
        });
        Ok(())
    }

    pub fn play(&self) {
        let cmd = {
            let mut st = self.core.state.lock().unwrap();
            if st.queue.is_empty() {
                return;
            }
            if st.current_index == usize::MAX || st.current_index >= st.queue.len() {
                st.current_index = 0;
            }
            let need_open = !st.ever_started || st.track_finished;
            let pos = if st.track_finished { 0 } else { st.position_ms };
            st.is_playing = true;
            st.track_finished = false;
            let now = self.core.consumed_samples.load(Ordering::Relaxed);
            st.last_consumed_frames = now;
            if need_open {
                Some(Command::OpenCurrent {
                    autoplay: true,
                    position_ms: pos,
                })
            } else {
                None
            }
        };
        self.core.playing_flag.store(true, Ordering::Release);
        if let Some(cmd) = cmd {
            let _ = self.core.cmd_tx.send(cmd);
        }
    }

    pub fn pause(&self) {
        {
            let mut st = self.core.state.lock().unwrap();
            st.is_playing = false;
        }
        self.core.playing_flag.store(false, Ordering::Release);
    }

    pub fn toggle_pause(&self) {
        if self.snapshot().is_playing {
            self.pause();
        } else {
            self.play();
        }
    }

    pub fn stop(&self) {
        {
            let mut st = self.core.state.lock().unwrap();
            st.is_playing = false;
            st.position_ms = 0;
        }
        self.core.playing_flag.store(false, Ordering::Release);
        let _ = self.core.cmd_tx.send(Command::Stop);
    }

    pub fn play_index(&self, index: usize) {
        {
            let mut st = self.core.state.lock().unwrap();
            if index >= st.queue.len() {
                return;
            }
            let dur = st.queue[index].duration_ms;
            st.current_index = index;
            st.position_ms = 0;
            st.duration_ms = dur;
            st.is_playing = true;
            st.track_finished = false;
            let now = self.core.consumed_samples.load(Ordering::Relaxed);
            st.last_consumed_frames = now;
        }
        self.core.playing_flag.store(true, Ordering::Release);
        let _ = self.core.cmd_tx.send(Command::OpenCurrent {
            autoplay: true,
            position_ms: 0,
        });
    }

    pub fn next(&self) {
        let idx = {
            let st = self.core.state.lock().unwrap();
            let n = st.queue.len();
            if n == 0 {
                return;
            }
            let cur = st.current_index;
            if st.shuffle && n > 1 {
                let mut seed = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(42);
                seed ^= (cur as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
                seed = xorshift(seed);
                let mut cand = (seed % n as u64) as usize;
                if cand == cur {
                    cand = (cur + 1) % n;
                }
                cand
            } else if cur == usize::MAX || cur + 1 >= n {
                0
            } else {
                cur + 1
            }
        };
        self.play_index(idx);
    }

    pub fn previous(&self) {
        let target = {
            let st = self.core.state.lock().unwrap();
            let n = st.queue.len();
            if n == 0 {
                return;
            }
            if st.position_ms > 3_000 {
                None
            } else {
                let cur = st.current_index;
                let idx = if cur == usize::MAX || cur == 0 {
                    if st.repeat != RepeatMode::Off {
                        n - 1
                    } else {
                        0
                    }
                } else {
                    cur - 1
                };
                Some(idx)
            }
        };
        match target {
            None => self.seek_ms(0),
            Some(idx) => {
                if self.snapshot().current_index == idx && idx == self.core_current_index() {
                    // At first track and already there: restart from beginning.
                    self.seek_ms(0);
                } else {
                    self.play_index(idx);
                }
            }
        }
    }

    fn core_current_index(&self) -> usize {
        self.core.state.lock().map(|s| s.current_index).unwrap_or(usize::MAX)
    }

    pub fn seek_ms(&self, ms: u64) {
        {
            let mut st = self.core.state.lock().unwrap();
            if st.queue.is_empty() || st.current_index == usize::MAX {
                return;
            }
            let clamped = if st.duration_ms > 0 { ms.min(st.duration_ms) } else { ms };
            st.position_ms = clamped;
            let now = self.core.consumed_samples.load(Ordering::Relaxed);
            st.last_consumed_frames = now;
        }
        let _ = self.core.cmd_tx.send(Command::Seek(ms));
    }

    pub fn set_volume(&self, v: f32) {
        let clamped = if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) };
        if let Ok(mut st) = self.core.state.lock() {
            st.volume = clamped;
        }
        self.core
            .volume_bits
            .store(clamped.to_bits(), Ordering::Release);
    }

    pub fn set_shuffle(&self, on: bool) {
        if let Ok(mut st) = self.core.state.lock() {
            st.shuffle = on;
        }
    }

    pub fn set_repeat(&self, mode: RepeatMode) {
        if let Ok(mut st) = self.core.state.lock() {
            st.repeat = mode;
        }
    }

    pub fn snapshot(&self) -> PlayerSnapshot {
        let consumed = self.core.consumed_samples.load(Ordering::Relaxed);
        match self.core.state.lock() {
            Ok(st) => st.snapshot(consumed),
            Err(_) => PlayerSnapshot {
                queue: Vec::new(),
                current_index: usize::MAX,
                is_playing: false,
                position_ms: 0,
                duration_ms: 0,
                volume: 1.0,
                shuffle: false,
                repeat: RepeatMode::Off,
            },
        }
    }

    pub fn enqueue(&self, item: QueueItem) {
        if let Ok(mut st) = self.core.state.lock() {
            let was_empty = st.queue.is_empty();
            st.queue.push(item);
            if was_empty {
                st.current_index = 0;
            }
        }
    }

    pub fn play_next_in_queue(&self, item: QueueItem) {
        if let Ok(mut st) = self.core.state.lock() {
            if st.queue.is_empty() {
                st.queue.push(item);
                st.current_index = 0;
            } else {
                let insert_at = if st.current_index == usize::MAX {
                    0
                } else {
                    (st.current_index + 1).min(st.queue.len())
                };
                st.queue.insert(insert_at, item);
            }
        }
    }

    pub fn remove_at(&self, index: usize) {
        let cmd = {
            let mut st = self.core.state.lock().unwrap();
            if index >= st.queue.len() {
                return;
            }
            st.queue.remove(index);
            if st.queue.is_empty() {
                st.current_index = usize::MAX;
                st.is_playing = false;
                st.position_ms = 0;
                st.duration_ms = 0;
                st.ever_started = false;
                st.track_finished = true;
                Some(Command::QueueEmptied)
            } else if index == st.current_index {
                let new_idx = if index >= st.queue.len() { 0 } else { index };
                let dur = st.queue[new_idx].duration_ms;
                st.current_index = new_idx;
                st.position_ms = 0;
                st.duration_ms = dur;
                st.ever_started = false;
                st.track_finished = false;
                let autoplay = st.is_playing;
                let _ = autoplay;
                Some(Command::OpenCurrent {
                    autoplay: st.is_playing,
                    position_ms: 0,
                })
            } else {
                if index < st.current_index {
                    st.current_index -= 1;
                }
                None
            }
        };
        if let Some(cmd) = cmd {
            if matches!(cmd, Command::QueueEmptied) {
                self.core.playing_flag.store(false, Ordering::Release);
            }
            let _ = self.core.cmd_tx.send(cmd);
        }
    }
}

fn xorshift(mut x: u64) -> u64 {
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    x
}

pub(crate) fn drain_consumer(consumer: &mut rtrb::Consumer<f32>) {
    while let Ok(_) = consumer.pop() {}
}

/// Host mock sink: paced consumption of stereo f32 samples from the ring while playing.
#[cfg(not(target_os = "android"))]
fn run_mock_sink(
    mut consumer: rtrb::Consumer<f32>,
    playing: Arc<AtomicBool>,
    consumed_frames: Arc<AtomicU64>,
    flush_seq: Arc<AtomicU64>,
    flushed_seq: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
) {
    let mut seen_flush = flush_seq.load(Ordering::Acquire);
    let mut credit = 0.0f64;
    let mut last = Instant::now();
    while !stop.load(Ordering::Acquire) {
        let now = Instant::now();
        let dt = now.duration_since(last).as_secs_f64().min(0.05);
        last = now;

        let seq = flush_seq.load(Ordering::Acquire);
        if seq != seen_flush {
            drain_consumer(&mut consumer);
            seen_flush = seq;
            flushed_seq.store(seq, Ordering::Release);
            credit = 0.0;
        }

        if !playing.load(Ordering::Acquire) {
            credit = 0.0;
            thread::sleep(Duration::from_millis(2));
            continue;
        }

        credit = (credit + dt * OUT_SR as f64).min(OUT_SR as f64 * 0.02);
        let mut want = credit.floor() as usize;
        let mut popped = 0usize;
        while want > 0 && consumer.slots() >= OUT_CH {
            let l = consumer.pop().unwrap();
            let r = consumer.pop().unwrap();
            if l.is_nan() {
                continue;
            }
            let _ = (l, r);
            popped += 1;
            want -= 1;
        }
        credit -= popped as f64;
        if popped > 0 {
            consumed_frames.fetch_add(popped as u64, Ordering::Relaxed);
        }
        thread::sleep(Duration::from_millis(5));
    }
}

struct ManagerArgs {
    state: Arc<Mutex<EngineState>>,
    opener: FileOpener,
    event_tx: Sender<AudioEvent>,
    cmd_rx: Receiver<Command>,
    producer: rtrb::Producer<f32>,
    #[cfg(target_os = "android")]
    consumer_for_sink: Option<rtrb::Consumer<f32>>,
    #[cfg(not(target_os = "android"))]
    consumer_for_sink: Option<()>,
    playing_flag: Arc<AtomicBool>,
    /// Only read on Android, when the cpal sink is constructed.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    volume_bits: Arc<AtomicU32>,
    consumed_samples: Arc<AtomicU64>,
    flush_seq: Arc<AtomicU64>,
    flushed_seq: Arc<AtomicU64>,
    stop_flag: Arc<AtomicBool>,
}

struct Manager {
    state: Arc<Mutex<EngineState>>,
    opener: FileOpener,
    event_tx: Sender<AudioEvent>,
    cmd_rx: Receiver<Command>,
    producer: rtrb::Producer<f32>,
    session: Option<DecoderSession>,
    resampler: Option<Resampler>,
    decoder_eof: bool,
    play_tracker: PlayTracker,
    last_emitted_playing: bool,
    last_tick: Instant,
    rng_state: u64,
    /// Holds the AAudio stream open; never read again after construction.
    #[allow(dead_code)]
    #[cfg(target_os = "android")]
    cpal_sink: Option<crate::cpal_sink::CpalSink>,
    playing_flag: Arc<AtomicBool>,
    consumed_samples: Arc<AtomicU64>,
    flush_seq: Arc<AtomicU64>,
    flushed_seq: Arc<AtomicU64>,
    stop_flag: Arc<AtomicBool>,
}

fn run_manager(args: ManagerArgs) {
    #[cfg(target_os = "android")]
    let cpal_sink = {
        if let Some(consumer) = args.consumer_for_sink {
            crate::cpal_sink::CpalSink::new(
                consumer,
                args.playing_flag.clone(),
                args.volume_bits.clone(),
                args.consumed_samples.clone(),
                args.flush_seq.clone(),
                args.flushed_seq.clone(),
            )
            .map(Some)
            .unwrap_or_else(|e| {
                let _ = args.event_tx.send(AudioEvent::Error(e.to_string()));
                None
            })
        } else {
            None
        }
    };
    #[cfg(not(target_os = "android"))]
    let consumer_for_sink = args.consumer_for_sink;
    #[cfg(not(target_os = "android"))]
    let _ = consumer_for_sink;

    let mut mgr = Manager {
        state: args.state,
        opener: args.opener,
        event_tx: args.event_tx,
        cmd_rx: args.cmd_rx,
        producer: args.producer,
        session: None,
        resampler: None,
        decoder_eof: false,
        play_tracker: PlayTracker::new(0),
        last_emitted_playing: false,
        last_tick: Instant::now(),
        rng_state: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(1)
            | 1,
        #[cfg(target_os = "android")]
        cpal_sink,
        playing_flag: args.playing_flag,
        consumed_samples: args.consumed_samples,
        flush_seq: args.flush_seq,
        flushed_seq: args.flushed_seq,
        stop_flag: args.stop_flag,
    };

    mgr.flush_ring();
    loop {
        if mgr.stop_flag.load(Ordering::Acquire) {
            break;
        }
        // Block briefly for commands, then drain all queued commands.
        let first = mgr.cmd_rx.recv_timeout(Duration::from_millis(5));
        match first {
            Ok(Command::Shutdown) => break,
            Ok(cmd) => {
                if mgr.handle_command(cmd) {
                    break;
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }
        loop {
            match mgr.cmd_rx.try_recv() {
                Ok(cmd) => {
                    if mgr.handle_command(cmd) {
                        return;
                    }
                }
                Err(crossbeam_channel::TryRecvError::Empty) => break,
                Err(crossbeam_channel::TryRecvError::Disconnected) => return,
            }
        }

        mgr.sync_playing_event();

        if mgr.is_playing() && !mgr.decoder_eof {
            mgr.pump_decoder();
        }
        // Sample the sink's consumed-frame counter every iteration (~5ms) so pause/resume/seek
        // never discard a 250ms slice of audible time. `do_tick` only emits position events.
        if let Some((track_id, reason)) = mgr.accumulate_audible() {
            let _ = mgr
                .event_tx
                .send(AudioEvent::PlayCommitted { track_id, reason });
        }
        mgr.check_natural_end();

        if mgr.last_tick.elapsed() >= Duration::from_millis(250) {
            mgr.do_tick();
        }
    }
}

impl Manager {
    fn is_playing(&self) -> bool {
        self.state.lock().map(|s| s.is_playing).unwrap_or(false)
    }

    fn sync_playing_event(&mut self) {
        let playing = self.is_playing();
        if playing != self.last_emitted_playing {
            self.last_emitted_playing = playing;
            let _ = self
                .event_tx
                .send(AudioEvent::PlaybackStateChanged { is_playing: playing });
        }
    }

    fn flush_ring(&mut self) {
        let target = self.flush_seq.fetch_add(1, Ordering::AcqRel) + 1;
        let start = Instant::now();
        while self.flushed_seq.load(Ordering::Acquire) < target
            && start.elapsed() < Duration::from_millis(100)
        {
            thread::sleep(Duration::from_millis(1));
        }
        // Also drop cached producer free-slot state by touching slots().
        let _ = self.producer.slots();
    }

    fn push_ring_samples(&mut self, samples: &[f32]) {
        for pair in samples.chunks_exact(OUT_CH) {
            if self.producer.slots() < OUT_CH {
                break;
            }
            let _ = self.producer.push(pair[0]);
            let _ = self.producer.push(pair[1]);
        }
    }

    fn emit_position(&self, pos: u64, dur: u64) {
        let _ = self.event_tx.send(AudioEvent::PositionTick {
            position_ms: pos,
            duration_ms: dur,
        });
    }

    fn handle_command(&mut self, cmd: Command) -> bool {
        match cmd {
            Command::Shutdown => return true,
            Command::OpenCurrent {
                autoplay,
                position_ms,
            } => {
                self.open_current(autoplay, position_ms);
            }
            Command::Stop => {
                self.flush_ring();
                if let Some(session) = self.session.as_mut() {
                    let _ = session.seek_to_ms(0);
                }
                if let (Some(res), Some(session)) = (self.resampler.as_mut(), self.session.as_ref()) {
                    res.reset();
                    let _ = session.sample_rate;
                }
                self.decoder_eof = false;
                let now = self.consumed_samples.load(Ordering::Relaxed);
                let (pos, dur) = {
                    let mut st = self.state.lock().unwrap();
                    st.is_playing = false;
                    st.position_ms = 0;
                    st.last_consumed_frames = now;
                    (st.position_ms, st.duration_ms)
                };
                self.playing_flag.store(false, Ordering::Release);
                self.sync_playing_event();
                self.emit_position(pos, dur);
            }
            Command::Seek(ms) => {
                if self.session.is_some() {
                    let clamped = {
                        let st = self.state.lock().unwrap();
                        if st.duration_ms > 0 {
                            ms.min(st.duration_ms)
                        } else {
                            ms
                        }
                    };
                    if let Some(session) = self.session.as_mut() {
                        if let Err(e) = session.seek_to_ms(clamped) {
                            let _ = self.event_tx.send(AudioEvent::Error(format!("seek failed: {e}")));
                        }
                    }
                    self.flush_ring();
                    if let Some(res) = self.resampler.as_mut() {
                        res.reset();
                    }
                    self.decoder_eof = false;
                    let now = self.consumed_samples.load(Ordering::Relaxed);
                    let (pos, dur) = {
                        let mut st = self.state.lock().unwrap();
                        st.position_ms = clamped;
                        st.last_consumed_frames = now;
                        if st.track_finished {
                            st.track_finished = false;
                            st.ever_started = true;
                        }
                        (st.position_ms, st.duration_ms)
                    };
                    self.emit_position(pos, dur);
                }
            }
            Command::QueueEmptied => {
                self.session = None;
                self.resampler = None;
                self.decoder_eof = false;
                self.flush_ring();
                self.sync_playing_event();
            }
        }
        false
    }

    fn open_current(&mut self, autoplay: bool, position_ms: u64) {
        let item_info = {
            let st = self.state.lock().unwrap();
            if st.queue.is_empty() || st.current_index == usize::MAX {
                None
            } else {
                let idx = st.current_index.min(st.queue.len() - 1);
                Some((idx, st.queue[idx].clone()))
            }
        };
        let Some((index, item)) = item_info else {
            self.session = None;
            return;
        };

        // Release previous decoder/file handle before opening a new one.
        self.session = None;
        let file = match (self.opener)(&item) {
            Ok(f) => f,
            Err(e) => {
                self.fail_track(format!("open '{}': {e}", item.title), autoplay);
                return;
            }
        };
        let ext = extension_hint_from_uri(if !item.path.is_empty() { &item.path } else { &item.uri });
        let mut session = match DecoderSession::open_file(file, &ext) {
            Ok(s) => s,
            Err(e) => {
                self.fail_track(format!("decode '{}': {e}", item.title), autoplay);
                return;
            }
        };

        let dur = if session.duration_ms > 0 {
            session.duration_ms
        } else {
            item.duration_ms
        };
        let start_ms = if dur > 0 {
            position_ms.min(dur)
        } else {
            position_ms
        };
        if start_ms > 0 {
            let _ = session.seek_to_ms(start_ms);
        }

        let sample_rate = session.sample_rate;
        self.resampler = Some(Resampler::new(sample_rate, OUT_SR, OUT_CH as u16));
        self.flush_ring();
        self.decoder_eof = false;
        self.session = Some(session);
        self.play_tracker.start_track(dur);

        let now = self.consumed_samples.load(Ordering::Relaxed);
        {
            let mut st = self.state.lock().unwrap();
            st.current_index = index;
            st.duration_ms = dur;
            st.position_ms = start_ms;
            st.last_consumed_frames = now;
            st.ever_started = true;
            st.track_finished = false;
            st.is_playing = autoplay;
        }
        self.playing_flag.store(autoplay, Ordering::Release);
        let _ = self.event_tx.send(AudioEvent::TrackChanged {
            index,
            item: item.clone(),
        });
        self.sync_playing_event();
        self.emit_position(start_ms, dur);
    }

    fn fail_track(&mut self, msg: String, was_autoplay: bool) {
        let _ = self.event_tx.send(AudioEvent::Error(msg));
        if was_autoplay {
            let mut st = self.state.lock().unwrap();
            st.is_playing = false;
            st.track_finished = true;
            self.playing_flag.store(false, Ordering::Release);
        }
        self.sync_playing_event();
    }

    fn pump_decoder(&mut self) {
        // Only decode when the ring has enough free space for a worst-case decoded packet,
        // otherwise `push_ring_samples` would silently drop the tail of a chunk (an audible
        // glitch for large-packet codecs such as Vorbis). ~0.37s of stereo headroom.
        if self.producer.slots() < RING_DECODE_HEADROOM_SAMPLES {
            return;
        }
        for _ in 0..6 {
            if self.producer.slots() < RING_DECODE_HEADROOM_SAMPLES {
                break;
            }
            let decoded = match self.session.as_mut() {
                Some(s) => s.decode_next_i16(),
                None => {
                    self.decoder_eof = true;
                    return;
                }
            };
            match decoded {
                Ok(Some(chunk)) => {
                    let need_new = self
                        .resampler
                        .as_ref()
                        .map(|r| r.in_rate_value() != chunk.sample_rate)
                        .unwrap_or(true);
                    if need_new {
                        self.resampler = Some(Resampler::new(
                            chunk.sample_rate,
                            OUT_SR,
                            OUT_CH as u16,
                        ));
                    }
                    if let Some(res) = self.resampler.as_mut() {
                        let f32_in: Vec<f32> = chunk
                            .samples
                            .iter()
                            .map(|&s| s as f32 / 32768.0)
                            .collect();
                        let out = res.process(&f32_in, chunk.channels);
                        self.push_ring_samples(&out);
                    }
                }
                Ok(None) => continue,
                Err(e) => {
                    if !is_eof_error(&e) {
                        // Report only non-EOF demux errors; still wind down cleanly.
                        let pos_zero = self
                            .state
                            .lock()
                            .map(|s| s.position_ms == 0)
                            .unwrap_or(false);
                        if pos_zero {
                            let _ = self.event_tx.send(AudioEvent::Error(e.to_string()));
                        }
                    }
                    self.decoder_eof = true;
                    break;
                }
            }
        }
    }

    fn check_natural_end(&mut self) {
        if !self.decoder_eof || self.session.is_none() {
            return;
        }
        if !self.is_playing() {
            return;
        }
        // Wait until the sink has consumed everything already in the ring.
        let ring_used = RING_CAPACITY_SAMPLES - self.producer.slots();
        if ring_used > 2 {
            return;
        }

        let (cur_idx, n, repeat, shuffle, track_id) = {
            let st = self.state.lock().unwrap();
            if st.queue.is_empty() || st.current_index == usize::MAX {
                (usize::MAX, 0, st.repeat, st.shuffle, String::new())
            } else {
                let item = st.queue[st.current_index].clone();
                (st.current_index, st.queue.len(), st.repeat, st.shuffle, item.id)
            }
        };
        if n == 0 || cur_idx == usize::MAX {
            self.decoder_eof = false;
            return;
        }

        if let Some(reason) = self.play_tracker.on_natural_end() {
            let _ = self.event_tx.send(AudioEvent::PlayCommitted {
                track_id: track_id.clone(),
                reason,
            });
        }
        let _ = self.event_tx.send(AudioEvent::TrackEnded {
            track_id,
            audible_ms: self.play_tracker.audible_ms(),
        });

        let next_index = match repeat {
            RepeatMode::One => Some(cur_idx),
            RepeatMode::All if shuffle && n > 1 => {
                self.rng_state = xorshift(self.rng_state);
                let mut cand = (self.rng_state % n as u64) as usize;
                if cand == cur_idx {
                    cand = (cur_idx + 1) % n;
                }
                Some(cand)
            }
            RepeatMode::All => Some(if cur_idx + 1 < n { cur_idx + 1 } else { 0 }),
            RepeatMode::Off => {
                if shuffle && n > 1 {
                    self.rng_state = xorshift(self.rng_state);
                    let mut cand = (self.rng_state % n as u64) as usize;
                    if cand == cur_idx {
                        cand = (cur_idx + 1) % n;
                    }
                    Some(cand)
                } else if cur_idx + 1 < n {
                    Some(cur_idx + 1)
                } else {
                    None
                }
            }
        };

        match next_index {
            Some(idx) => {
                {
                    let mut st = self.state.lock().unwrap();
                    st.current_index = idx;
                    st.position_ms = 0;
                    st.track_finished = false;
                    st.ever_started = false;
                }
                self.open_current(true, 0);
            }
            None => {
                {
                    let mut st = self.state.lock().unwrap();
                    st.is_playing = false;
                    st.track_finished = true;
                    st.position_ms = st.duration_ms;
                    st.last_consumed_frames =
                        self.consumed_samples.load(Ordering::Relaxed);
                }
                self.playing_flag.store(false, Ordering::Release);
                self.sync_playing_event();
                let _ = self.event_tx.send(AudioEvent::QueueFinished);
            }
        }
    }

    /// Fold the sink's consumed-frame delta into the position and the play tracker.
    ///
    /// Only time actually consumed by the sink counts as audible, so seek jumps (which reset
    /// `last_consumed_frames`) never inflate the play count.
    fn accumulate_audible(&mut self) -> Option<(String, PlayCommitReason)> {
        let consumed_now = self.consumed_samples.load(Ordering::Relaxed);
        let mut commit_info = None;
        {
            let mut st = self.state.lock().unwrap();
            let delta_frames = consumed_now.saturating_sub(st.last_consumed_frames);
            st.last_consumed_frames = consumed_now;
            if st.is_playing {
                let delta_ms = delta_frames as f64 * 1000.0 / OUT_SR as f64;
                if let Some(reason) = self.play_tracker.add_audible_ms(delta_ms) {
                    if let Some(item) = st.queue.get(st.current_index) {
                        commit_info = Some((item.id.clone(), reason));
                    }
                }
                st.position_ms = st.position_ms.saturating_add(delta_ms.round() as u64);
            }
        }
        commit_info
    }

    fn do_tick(&mut self) {
        self.last_tick = Instant::now();
        let (pos, dur, is_playing) = {
            let st = self.state.lock().unwrap();
            let pos = if st.duration_ms > 0 {
                st.position_ms.min(st.duration_ms)
            } else {
                st.position_ms
            };
            (pos, st.duration_ms, st.is_playing)
        };
        if is_playing {
            self.emit_position(pos, dur);
        }
    }
}
