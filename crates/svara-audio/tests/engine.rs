//! Playback engine tests: lifecycle, transport controls, queue mutation and play accounting.

mod common;

use common::write_test_wav;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

use crossbeam_channel::Receiver;
use svara_audio::{
    transcode_path, AudioError, AudioEvent, FileOpener, PlayCommitReason, PlayTracker, PlayerHandle,
    QueueItem, RepeatMode, TranscodeOptions,
};
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn make_mp3(dir: &Path, name: &str, secs: f32) -> PathBuf {
    let wav = dir.join(format!("{name}.wav"));
    let mp3 = dir.join(format!("{name}.mp3"));
    write_test_wav(&wav, 44_100, 2, secs, 440.0);
    let opts = TranscodeOptions {
        sample_rate: 44_100,
        bitrate_kbps: 128,
        ..Default::default()
    };
    let cancel = AtomicBool::new(false);
    transcode_path(&wav, &mp3, &opts, &cancel, &|_| {}).expect("fixture transcode");
    mp3
}

fn item(id: &str, path: &Path) -> QueueItem {
    QueueItem {
        id: id.to_owned(),
        uri: format!("file://{}", path.display()),
        path: path.to_string_lossy().into_owned(),
        title: format!("Title {id}"),
        artist: "Test Artist".to_owned(),
        duration_ms: 2_000,
    }
}

fn new_player() -> (PlayerHandle, Receiver<AudioEvent>) {
    let (tx, rx) = crossbeam_channel::unbounded();
    let opener: FileOpener =
        Arc::new(|item: &QueueItem| File::open(&item.path).map_err(AudioError::Io));
    let handle = PlayerHandle::new(opener, tx);
    (handle, rx)
}

struct Events {
    rx: Receiver<AudioEvent>,
    log: Vec<AudioEvent>,
}

impl Events {
    fn new(rx: Receiver<AudioEvent>) -> Self {
        Self {
            rx,
            log: Vec::new(),
        }
    }

    fn pump(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            self.log.push(ev);
        }
    }

    /// Pump events until `pred` is satisfied or `timeout` elapses.
    fn wait_for<F: Fn(&[AudioEvent]) -> bool>(&mut self, timeout: Duration, pred: F) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            self.pump();
            if pred(&self.log) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            sleep(Duration::from_millis(10));
        }
    }

    fn track_changes(&self) -> Vec<usize> {
        self.log
            .iter()
            .filter_map(|e| match e {
                AudioEvent::TrackChanged { index, .. } => Some(*index),
                _ => None,
            })
            .collect()
    }

    fn playing_events(&self) -> Vec<bool> {
        self.log
            .iter()
            .filter_map(|e| match e {
                AudioEvent::PlaybackStateChanged { is_playing } => Some(*is_playing),
                _ => None,
            })
            .collect()
    }

    fn ended(&self) -> Vec<(String, u64)> {
        self.log
            .iter()
            .filter_map(|e| match e {
                AudioEvent::TrackEnded {
                    track_id,
                    audible_ms,
                } => Some((track_id.clone(), *audible_ms)),
                _ => None,
            })
            .collect()
    }

    fn commits(&self) -> Vec<(String, PlayCommitReason)> {
        self.log
            .iter()
            .filter_map(|e| match e {
                AudioEvent::PlayCommitted { track_id, reason } => {
                    Some((track_id.clone(), *reason))
                }
                _ => None,
            })
            .collect()
    }

    fn queue_finished(&self) -> usize {
        self.log
            .iter()
            .filter(|e| matches!(e, AudioEvent::QueueFinished))
            .count()
    }

    fn errors(&self) -> Vec<String> {
        self.log
            .iter()
            .filter_map(|e| match e {
                AudioEvent::Error(m) => Some(m.clone()),
                _ => None,
            })
            .collect()
    }
}

fn wait_until<F: Fn() -> bool>(timeout: Duration, pred: F) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if pred() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        sleep(Duration::from_millis(10));
    }
}

// ---------------------------------------------------------------------------
// Engine lifecycle
// ---------------------------------------------------------------------------

#[test]
fn engine_play_pause_resume_seek_and_finish() {
    let dir = TempDir::new().unwrap();
    let p1 = make_mp3(dir.path(), "t1", 2.0);
    let p2 = make_mp3(dir.path(), "t2", 2.0);
    let (handle, rx) = new_player();
    let mut ev = Events::new(rx);

    handle
        .set_queue(vec![item("t1", &p1), item("t2", &p2)], 0)
        .unwrap();

    // TrackChanged + playing state event.
    assert!(
        ev.wait_for(Duration::from_secs(5), |l| {
            l.iter()
                .any(|e| matches!(e, AudioEvent::TrackChanged { index: 0, .. }))
                && l.iter()
                    .any(|e| matches!(e, AudioEvent::PlaybackStateChanged { is_playing: true }))
        }),
        "missing TrackChanged/PlaybackStateChanged: {:?}",
        ev.log
    );
    assert!(ev.errors().is_empty(), "unexpected errors: {:?}", ev.errors());

    let snap = handle.snapshot();
    assert!(snap.is_playing);
    assert_eq!(snap.current_index, 0);
    assert_eq!(snap.queue.len(), 2);
    assert!(
        (1_900..=2_200).contains(&snap.duration_ms),
        "duration {} not ~2000",
        snap.duration_ms
    );

    // Position advances while playing.
    assert!(
        wait_until(Duration::from_secs(4), || handle
            .snapshot()
            .position_ms
            > 300),
        "position never advanced past 300ms (got {})",
        handle.snapshot().position_ms
    );
    let a = handle.snapshot().position_ms;
    sleep(Duration::from_millis(400));
    let b = handle.snapshot().position_ms;
    assert!(b > a, "position did not advance while playing: {a} -> {b}");

    // Pause freezes position.
    handle.pause();
    assert!(
        ev.wait_for(Duration::from_secs(2), |l| l
            .iter()
            .any(|e| matches!(e, AudioEvent::PlaybackStateChanged { is_playing: false }))),
        "no paused state event: {:?}",
        ev.log
    );
    sleep(Duration::from_millis(400));
    let paused_a = handle.snapshot().position_ms;
    sleep(Duration::from_millis(500));
    let paused_b = handle.snapshot().position_ms;
    assert_eq!(
        paused_a, paused_b,
        "position advanced while paused: {paused_a} -> {paused_b}"
    );
    assert!(!handle.snapshot().is_playing);

    // Resume continues from where it stopped.
    handle.play();
    assert!(
        ev.wait_for(Duration::from_secs(2), |l| l
            .iter()
            .any(|e| matches!(e, AudioEvent::PlaybackStateChanged { is_playing: true }))),
        "no resumed state event"
    );
    assert!(
        wait_until(Duration::from_secs(3), || handle
            .snapshot()
            .position_ms
            > paused_b + 150),
        "position did not advance after resume: {} -> {}",
        paused_b,
        handle.snapshot().position_ms
    );

    // Seek moves the position near the target.
    handle.seek_ms(1_000);
    let after_seek = handle.snapshot().position_ms;
    assert!(
        (950..=1_250).contains(&after_seek),
        "seek_ms(1000) landed at {after_seek}"
    );
    sleep(Duration::from_millis(300));
    let later = handle.snapshot().position_ms;
    assert!(
        later > after_seek,
        "playback did not continue after seek: {after_seek} -> {later}"
    );

    // First track ends and the queue advances to index 1.
    assert!(
        ev.wait_for(Duration::from_secs(6), |l| l
            .iter()
            .any(|e| matches!(e, AudioEvent::TrackEnded { track_id, .. } if track_id == "t1"))),
        "no TrackEnded for t1: {:?}",
        ev.log
    );
    // The next track is opened right after the end event.
    assert!(
        ev.wait_for(Duration::from_secs(5), |l| l
            .iter()
            .any(|e| matches!(e, AudioEvent::TrackChanged { index: 1, .. }))),
        "did not advance to index 1: {:?}",
        ev.log
    );
    assert_eq!(
        ev.track_changes(),
        vec![0, 1],
        "expected TrackChanged 0 then 1, got {:?}",
        ev.track_changes()
    );

    // Second track ends, queue finishes.
    assert!(
        ev.wait_for(Duration::from_secs(8), |l| l
            .iter()
            .any(|e| matches!(e, AudioEvent::QueueFinished))),
        "no QueueFinished: {:?}",
        ev.log
    );
    let end = handle.snapshot();
    assert!(!end.is_playing, "still playing after QueueFinished");
    // Playing-state transitions: start → pause → resume → stop.
    assert_eq!(
        ev.playing_events(),
        vec![true, false, true, false],
        "unexpected PlaybackStateChanged sequence"
    );
    assert_eq!(ev.queue_finished(), 1, "QueueFinished emitted more than once");
    assert!(ev.errors().is_empty(), "unexpected errors: {:?}", ev.errors());

    // PositionTick events must be monotonic and bounded by the duration.
    let ticks: Vec<(u64, u64)> = ev
        .log
        .iter()
        .filter_map(|e| match e {
            AudioEvent::PositionTick {
                position_ms,
                duration_ms,
            } => Some((*position_ms, *duration_ms)),
            _ => None,
        })
        .collect();
    assert!(ticks.len() >= 2, "expected periodic PositionTick events");
    for w in ticks.windows(2) {
        assert!(
            w[1].0 >= w[0].0 || w[1].0 == 0,
            "position tick went backwards: {:?}",
            ticks
        );
    }
    for (pos, dur) in &ticks {
        assert!(*pos <= *dur + 1, "position {pos} exceeded duration {dur}");
    }

    // Ending events are sane: two TrackEnded, audible time roughly 2s each.
    let ended = ev.ended();
    assert_eq!(ended.len(), 2, "expected 2 TrackEnded, got {ended:?}");
    assert_eq!(ended[0].0, "t1");
    assert_eq!(ended[1].0, "t2");
    for (id, audible) in &ended {
        assert!(
            *audible >= 1_500 && *audible <= 3_000,
            "track {id} audible_ms {audible} out of range"
        );
    }
}

#[test]
fn engine_next_advances_to_next_index() {
    let dir = TempDir::new().unwrap();
    let p1 = make_mp3(dir.path(), "n1", 2.0);
    let p2 = make_mp3(dir.path(), "n2", 2.0);
    let (handle, rx) = new_player();
    let mut ev = Events::new(rx);

    handle
        .set_queue(vec![item("n1", &p1), item("n2", &p2)], 0)
        .unwrap();
    assert!(ev.wait_for(Duration::from_secs(5), |l| l
        .iter()
        .any(|e| matches!(e, AudioEvent::TrackChanged { index: 0, .. }))));

    handle.next();
    assert!(
        ev.wait_for(Duration::from_secs(5), |l| l
            .iter()
            .any(|e| matches!(e, AudioEvent::TrackChanged { index: 1, .. }))),
        "next() did not advance: {:?}",
        ev.log
    );
    let snap = handle.snapshot();
    assert_eq!(snap.current_index, 1);
    assert_eq!(snap.queue[1].id, "n2");
    assert!(snap.is_playing);
    assert!(snap.position_ms < 600, "position not reset: {}", snap.position_ms);

    // previous() from index 1 goes back to index 0.
    handle.previous();
    assert!(
        ev.wait_for(Duration::from_secs(5), |l| l
            .iter()
            .filter(|e| matches!(e, AudioEvent::TrackChanged { index: 0, .. }))
            .count()
            >= 2),
        "previous() did not return to index 0: {:?}",
        ev.log
    );
    assert_eq!(handle.snapshot().current_index, 0);
    assert!(ev.errors().is_empty(), "unexpected errors: {:?}", ev.errors());
}

#[test]
fn engine_repeat_one_replays_the_same_track() {
    let dir = TempDir::new().unwrap();
    let p1 = make_mp3(dir.path(), "r1", 2.0);
    let (handle, rx) = new_player();
    let mut ev = Events::new(rx);

    handle.set_repeat(RepeatMode::One);
    assert_eq!(handle.snapshot().repeat, RepeatMode::One);
    handle.set_queue(vec![item("r1", &p1)], 0).unwrap();

    // The 2s track must end and be re-opened at index 0 (TrackChanged index 0 twice).
    assert!(
        ev.wait_for(Duration::from_secs(8), |l| {
            l.iter()
                .filter(|e| matches!(e, AudioEvent::TrackChanged { index: 0, .. }))
                .count()
                >= 2
        }),
        "repeat-one did not replay: {:?}",
        ev.log
    );
    assert!(
        !ev.ended().is_empty(),
        "no TrackEnded before the repeat: {:?}",
        ev.log
    );
    // Still playing, still index 0.
    let snap = handle.snapshot();
    assert!(snap.is_playing, "stopped after repeat-one");
    assert_eq!(snap.current_index, 0);
    assert!(ev.queue_finished() == 0, "QueueFinished during repeat-one");

    handle.set_repeat(RepeatMode::Off);
    handle.stop();
    assert!(ev.wait_for(Duration::from_secs(2), |l| l
        .iter()
        .any(|e| matches!(e, AudioEvent::PlaybackStateChanged { is_playing: false }))));
}

#[test]
fn engine_seek_forward_is_not_counted_as_audible_time() {
    let dir = TempDir::new().unwrap();
    let p1 = make_mp3(dir.path(), "s1", 2.0);
    let (handle, rx) = new_player();
    let mut ev = Events::new(rx);

    handle.set_queue(vec![item("s1", &p1)], 0).unwrap();
    assert!(ev.wait_for(Duration::from_secs(5), |l| l
        .iter()
        .any(|e| matches!(e, AudioEvent::TrackChanged { index: 0, .. }))));
    sleep(Duration::from_millis(200));

    // Jump almost to the end: the remaining ~100ms is all that can still be heard.
    handle.seek_ms(1_900);
    assert!(
        ev.wait_for(Duration::from_secs(6), |l| l
            .iter()
            .any(|e| matches!(e, AudioEvent::TrackEnded { .. }))),
        "track never ended after seek: {:?}",
        ev.log
    );
    let ended = ev.ended();
    let audible = ended[0].1;
    assert!(
        audible < 1_000,
        "seek counted as audible time: audible_ms={audible} (should be ~200-400)"
    );
    // 2s track → commit threshold is 1s of audible time; a seek must not trigger it.
    assert!(
        ev.commits().is_empty(),
        "unexpected play commit after seek: {:?}",
        ev.commits()
    );
}

#[test]
fn engine_controls_and_queue_mutation() {
    let dir = TempDir::new().unwrap();
    let p1 = make_mp3(dir.path(), "c1", 1.0);
    let p2 = make_mp3(dir.path(), "c2", 1.0);
    let p3 = make_mp3(dir.path(), "c3", 1.0);
    let (handle, rx) = new_player();
    let mut ev = Events::new(rx);

    // Invalid set_queue arguments are rejected.
    assert!(handle.set_queue(vec![], 0).is_err());
    assert!(handle.set_queue(vec![item("c1", &p1)], 3).is_err());
    assert!(handle.load_queue(vec![], 0).is_err());
    assert_eq!(handle.snapshot().current_index, usize::MAX);
    assert!(!handle.snapshot().is_playing);

    // Volume clamping.
    handle.set_volume(0.42);
    assert!((handle.snapshot().volume - 0.42).abs() < 1e-6);
    handle.set_volume(9.0);
    assert_eq!(handle.snapshot().volume, 1.0);
    handle.set_volume(-9.0);
    assert_eq!(handle.snapshot().volume, 0.0);
    handle.set_volume(f32::NAN);
    assert_eq!(handle.snapshot().volume, 0.0);
    handle.set_volume(1.0);

    // Flags round-trip into the snapshot.
    handle.set_shuffle(true);
    assert!(handle.snapshot().shuffle);
    handle.set_shuffle(false);
    assert!(!handle.snapshot().shuffle);
    handle.set_repeat(RepeatMode::All);
    assert_eq!(handle.snapshot().repeat, RepeatMode::All);
    handle.set_repeat(RepeatMode::Off);

    // enqueue on an empty queue.
    handle.enqueue(item("c1", &p1));
    assert_eq!(handle.snapshot().queue.len(), 1);
    assert_eq!(handle.snapshot().current_index, 0);
    handle.enqueue(item("c2", &p2));
    assert_eq!(handle.snapshot().queue.len(), 2);

    // play_next_in_queue inserts right after the current index.
    handle.play_next_in_queue(item("c3", &p3));
    let ids: Vec<String> = handle.snapshot().queue.iter().map(|i| i.id.clone()).collect();
    assert_eq!(ids, vec!["c1", "c3", "c2"]);

    // Removing an out-of-range index is a no-op.
    handle.remove_at(usize::MAX);
    handle.remove_at(99);
    assert_eq!(handle.snapshot().queue.len(), 3);

    // Removing the current index keeps the queue consistent.
    handle.remove_at(0);
    let snap = handle.snapshot();
    assert_eq!(snap.queue.len(), 2);
    assert_eq!(snap.current_index, 0);
    assert_eq!(snap.queue[0].id, "c3");

    // Removing an index before the current one shifts current_index down.
    handle.play_index(1); // c2
    assert!(ev.wait_for(Duration::from_secs(4), |l| l
        .iter()
        .any(|e| matches!(e, AudioEvent::TrackChanged { index: 1, .. }))));
    assert_eq!(handle.snapshot().current_index, 1);
    handle.remove_at(0);
    let snap = handle.snapshot();
    assert_eq!(snap.queue.len(), 1);
    assert_eq!(snap.current_index, 0);
    assert_eq!(snap.queue[0].id, "c2");

    // Removing the last item empties the queue cleanly.
    handle.remove_at(0);
    let snap = handle.snapshot();
    assert!(snap.queue.is_empty());
    assert_eq!(snap.current_index, usize::MAX);
    assert!(!snap.is_playing);
    assert_eq!(snap.position_ms, 0);
    assert_eq!(snap.duration_ms, 0);

    // Operations on an empty queue must not panic.
    handle.play();
    handle.pause();
    handle.toggle_pause();
    handle.next();
    handle.previous();
    handle.seek_ms(500);
    handle.stop();
    assert!(handle.snapshot().queue.is_empty());
}

#[test]
fn engine_removing_currently_playing_index_does_not_panic() {
    let dir = TempDir::new().unwrap();
    let p1 = make_mp3(dir.path(), "d1", 2.0);
    let p2 = make_mp3(dir.path(), "d2", 2.0);
    let (handle, rx) = new_player();
    let mut ev = Events::new(rx);

    handle
        .set_queue(vec![item("d1", &p1), item("d2", &p2)], 0)
        .unwrap();
    assert!(ev.wait_for(Duration::from_secs(5), |l| l
        .iter()
        .any(|e| matches!(e, AudioEvent::TrackChanged { index: 0, .. }))));
    assert!(wait_until(Duration::from_secs(4), || handle
        .snapshot()
        .position_ms
        > 200));

    // Remove the playing track: the engine must move on to the next one.
    handle.remove_at(0);
    assert!(
        ev.wait_for(Duration::from_secs(5), |l| {
            l.iter()
                .filter(|e| matches!(e, AudioEvent::TrackChanged { .. }))
                .count()
                >= 2
        }),
        "no TrackChanged after removing the playing item: {:?}",
        ev.log
    );
    let snap = handle.snapshot();
    assert_eq!(snap.queue.len(), 1);
    assert_eq!(snap.current_index, 0);
    assert_eq!(snap.queue[0].id, "d2");
    assert!(snap.is_playing);

    // A bogus opener error is surfaced as an event, not a panic.
    let (tx, rx) = crossbeam_channel::unbounded();
    let bad_opener: FileOpener = Arc::new(|_| Err(AudioError::Player("nope".into())));
    let bad = PlayerHandle::new(bad_opener, tx);
    let mut bad_ev = Events::new(rx);
    bad.set_queue(vec![item("missing", &dir.path().join("missing.mp3"))], 0)
        .unwrap();
    assert!(
        bad_ev.wait_for(Duration::from_secs(4), |l| l
            .iter()
            .any(|e| matches!(e, AudioEvent::Error(_)))),
        "no Error event for a failing opener: {:?}",
        bad_ev.log
    );
    assert!(!bad.snapshot().is_playing);
}

#[test]
fn engine_load_queue_play_and_stop() {
    let dir = TempDir::new().unwrap();
    let p1 = make_mp3(dir.path(), "l1", 2.0);
    let (handle, rx) = new_player();
    let mut ev = Events::new(rx);

    // load_queue prepares the track without starting playback.
    handle.load_queue(vec![item("l1", &p1)], 0).unwrap();
    assert!(ev.wait_for(Duration::from_secs(5), |l| l
        .iter()
        .any(|e| matches!(e, AudioEvent::TrackChanged { index: 0, .. }))));
    let snap = handle.snapshot();
    assert!(!snap.is_playing, "load_queue must not autoplay");
    assert_eq!(snap.current_index, 0);
    sleep(Duration::from_millis(300));
    assert_eq!(
        handle.snapshot().position_ms,
        0,
        "position advanced while merely loaded"
    );

    // play() starts decoding without re-opening the track.
    handle.play();
    assert!(
        wait_until(Duration::from_secs(3), || handle
            .snapshot()
            .position_ms
            > 200),
        "play() after load_queue did not start playback"
    );
    assert_eq!(
        ev.track_changes(),
        vec![0],
        "play() should not emit a second TrackChanged"
    );

    // toggle_pause flips state both ways.
    handle.toggle_pause();
    assert!(!handle.snapshot().is_playing);
    handle.toggle_pause();
    assert!(handle.snapshot().is_playing);

    // stop() rewinds to 0 and stops.
    handle.stop();
    assert!(
        ev.wait_for(Duration::from_secs(3), |l| l
            .iter()
            .any(|e| matches!(e, AudioEvent::PlaybackStateChanged { is_playing: false }))),
        "stop() emitted no state change: {:?}",
        ev.log
    );
    let snap = handle.snapshot();
    assert!(!snap.is_playing);
    assert_eq!(snap.position_ms, 0, "stop() did not rewind");
}

#[test]
fn engine_repeat_all_wraps_the_queue() {
    let dir = TempDir::new().unwrap();
    let p1 = make_mp3(dir.path(), "ra1", 1.0);
    let p2 = make_mp3(dir.path(), "ra2", 1.0);
    let (handle, rx) = new_player();
    let mut ev = Events::new(rx);

    handle.set_repeat(RepeatMode::All);
    handle
        .set_queue(vec![item("ra1", &p1), item("ra2", &p2)], 0)
        .unwrap();

    // 0 → 1 → 0 (wrap) must happen, and the queue must not finish.
    assert!(
        ev.wait_for(Duration::from_secs(12), |l| {
            let changes: Vec<usize> = l
                .iter()
                .filter_map(|e| match e {
                    AudioEvent::TrackChanged { index, .. } => Some(*index),
                    _ => None,
                })
                .collect();
            changes.len() >= 3 && changes[..3] == [0, 1, 0]
        }),
        "repeat-all did not wrap: {:?}",
        ev.track_changes()
    );
    assert_eq!(
        ev.queue_finished(),
        0,
        "QueueFinished emitted despite RepeatMode::All"
    );
    assert!(handle.snapshot().is_playing);
    handle.stop();
}

// ---------------------------------------------------------------------------
// PlayTracker unit tests
// ---------------------------------------------------------------------------

#[test]
fn play_tracker_threshold_commits_exactly_once() {
    // 60s track → threshold capped at 30s.
    let mut t = PlayTracker::new(60_000);
    assert_eq!(t.threshold_ms(), 30_000.0);
    assert_eq!(t.audible_ms(), 0);
    assert!(!t.is_committed());

    // 29.9s is not enough.
    assert_eq!(t.add_audible_ms(29_900.0), None);
    assert!(!t.is_committed());
    assert_eq!(t.audible_ms(), 29_900);

    // Reaching 30.0s commits, exactly once.
    assert_eq!(t.add_audible_ms(100.0), Some(PlayCommitReason::Threshold));
    assert!(t.is_committed());

    // Further playback never commits a second time.
    assert_eq!(t.add_audible_ms(5_000.0), None);
    assert_eq!(t.add_audible_ms(5_000.0), None);
    assert_eq!(t.on_natural_end(), None, "already committed");
}

#[test]
fn play_tracker_natural_end_rules() {
    // Short track: threshold is half the duration.
    let t = PlayTracker::new(8_000);
    assert_eq!(t.threshold_ms(), 4_000.0);

    // Completed before the threshold, with >= 5s audible → Completed.
    let mut t = PlayTracker::new(20_000); // threshold 10s
    assert_eq!(t.add_audible_ms(5_000.0), None);
    assert!(!t.is_committed());
    assert_eq!(t.on_natural_end(), Some(PlayCommitReason::Completed));
    assert!(t.is_committed());
    assert_eq!(t.on_natural_end(), None, "must not commit twice");

    // Less than 5s audible → no commit at all.
    let mut t = PlayTracker::new(20_000);
    assert_eq!(t.add_audible_ms(4_999.0), None);
    assert_eq!(t.on_natural_end(), None);
    assert!(!t.is_committed());
    assert_eq!(t.audible_ms(), 4_999);

    // Unknown duration (0) still uses the 30s cap.
    let mut t = PlayTracker::new(0);
    assert_eq!(t.threshold_ms(), 30_000.0);
    assert_eq!(t.add_audible_ms(6_000.0), None);
    assert_eq!(t.on_natural_end(), Some(PlayCommitReason::Completed));

    // A brand new visit resets audible time and the commit flag.
    t.start_track(60_000);
    assert!(!t.is_committed());
    assert_eq!(t.audible_ms(), 0);
    assert_eq!(t.threshold_ms(), 30_000.0);
    assert_eq!(t.add_audible_ms(30_000.0), Some(PlayCommitReason::Threshold));

    // reset_visit() resets the visit but keeps the duration.
    t.reset_visit();
    assert!(!t.is_committed());
    assert_eq!(t.audible_ms(), 0);
    assert_eq!(t.threshold_ms(), 30_000.0);
}

#[test]
fn play_tracker_ignores_non_positive_deltas() {
    let mut t = PlayTracker::new(10_000);
    assert_eq!(t.add_audible_ms(0.0), None);
    assert_eq!(t.add_audible_ms(-1_000.0), None);
    assert_eq!(t.add_audible_ms(f64::NAN), None);
    assert_eq!(t.audible_ms(), 0);
    assert!(!t.is_committed());

    // A pause/resume sequence only accumulates the audible slices.
    assert_eq!(t.add_audible_ms(1_500.0), None);
    assert_eq!(t.add_audible_ms(0.0), None);
    assert_eq!(t.add_audible_ms(1_500.0), None);
    assert_eq!(t.audible_ms(), 3_000);
    assert!(!t.is_committed());
    // 10s track → threshold 5s.
    assert_eq!(t.add_audible_ms(2_000.0), Some(PlayCommitReason::Threshold));
}
