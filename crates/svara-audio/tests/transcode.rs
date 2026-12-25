//! Transcoding (WAV → MP3), lossless MP3 copy, tag writing and cancellation tests.

mod common;

use common::{decode_file, mp3_audio_payload, read_tags, tiny_png, write_test_wav};
use std::cell::RefCell;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use svara_audio::{
    copy_mp3_with_tags, is_mp3_container, save_mp3_tags, transcode_path, AudioError,
    TranscodeOptions,
};
use tempfile::TempDir;

fn opts(sample_rate: u32, bitrate: u32, title: &str, artist: &str, album: &str) -> TranscodeOptions {
    TranscodeOptions {
        sample_rate,
        bitrate_kbps: bitrate,
        title: title.to_owned(),
        artist: artist.to_owned(),
        album: album.to_owned(),
        artwork: tiny_png(),
        artwork_mime: "image/png".to_owned(),
    }
}

fn part_files(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".part"))
        .collect()
}

#[test]
fn transcode_wav_to_mp3_roundtrip() {
    let dir = TempDir::new().unwrap();
    let wav = dir.path().join("input.wav");
    let mp3 = dir.path().join("output.mp3");
    write_test_wav(&wav, 48_000, 2, 3.0, 440.0);

    let o = opts(44_100, 192, "Test Title", "Test Artist", "Test Album");
    let cancel = AtomicBool::new(false);
    let progress: RefCell<Vec<f32>> = RefCell::new(Vec::new());
    let cb = |f: f32| progress.borrow_mut().push(f);

    let stats = transcode_path(&wav, &mp3, &o, &cancel, &cb).expect("transcode ok");

    // Progress callback was invoked, monotonically non-decreasing, reaching 1.0.
    let prog = progress.borrow();
    assert!(prog.len() >= 2, "progress cb should fire, got {prog:?}");
    assert!(prog.iter().all(|&p| (0.0..=1.0).contains(&p)), "{prog:?}");
    assert_eq!(*prog.last().unwrap(), 1.0);
    for w in prog.windows(2) {
        assert!(w[1] >= w[0] - 1e-6, "progress went backwards: {prog:?}");
    }

    // Stats.
    assert!(
        (2600..=3400).contains(&stats.duration_ms),
        "duration_ms {} not within 3000±400",
        stats.duration_ms
    );
    assert_eq!(stats.sample_rate, 44_100);
    assert_eq!(stats.channels, 2);

    // File exists, is big enough, and looks like MP3.
    let bytes = fs::read(&mp3).unwrap();
    assert_eq!(stats.output_bytes, bytes.len() as u64);
    assert!(bytes.len() > 20 * 1024, "output only {} bytes", bytes.len());
    assert!(
        bytes.starts_with(b"ID3") || is_mp3_container(&bytes),
        "output does not start with ID3 or MPEG sync"
    );
    assert_eq!(part_files(dir.path()), Vec::<String>::new());

    // Decode back with Symphonia.
    let decoded = decode_file(&mp3, "mp3");
    assert_eq!(decoded.channels, 2, "should be stereo");
    assert_eq!(decoded.sample_rate, 44_100);
    assert!(decoded.nonzero_count() > decoded.samples.len() / 2, "mostly silence");
    assert!(decoded.max_abs() > 5_000, "peak too low: {}", decoded.max_abs());
    assert!(decoded.left_rms() > 2_000.0, "rms too low: {}", decoded.left_rms());
    let dur = decoded.duration_ms();
    assert!(
        (2600..=3400).contains(&dur),
        "decoded duration {dur} not within 3000±400"
    );
    // The 48k → 44.1k resampler must preserve pitch (440 Hz on the left channel).
    let freq = decoded.left_freq_hz();
    assert!(
        (400.0..=480.0).contains(&freq),
        "resampled pitch drifted: {freq:.1} Hz (expected ~440)"
    );

    // Tags.
    let tags = read_tags(&mp3);
    assert_eq!(tags.title.as_deref(), Some("Test Title"));
    assert_eq!(tags.artist.as_deref(), Some("Test Artist"));
    assert_eq!(tags.album.as_deref(), Some("Test Album"));
    assert_eq!(tags.picture_len, tiny_png().len(), "artwork not embedded");
}

#[test]
fn transcode_mono_32k_to_stereo_44k() {
    let dir = TempDir::new().unwrap();
    let wav = dir.path().join("mono.wav");
    let mp3 = dir.path().join("mono.mp3");
    write_test_wav(&wav, 32_000, 1, 2.0, 440.0);

    let o = opts(44_100, 128, "Mono", "Artist", "");
    let cancel = AtomicBool::new(false);
    let stats = transcode_path(&wav, &mp3, &o, &cancel, &|_| {}).expect("transcode ok");

    assert_eq!(stats.sample_rate, 44_100);
    assert_eq!(stats.channels, 2);
    assert!(
        (1600..=2400).contains(&stats.duration_ms),
        "duration {} not within 2000±400",
        stats.duration_ms
    );

    let decoded = decode_file(&mp3, "mp3");
    assert_eq!(decoded.channels, 2, "mono must be upmixed to stereo");
    assert_eq!(decoded.sample_rate, 44_100);
    let dur = decoded.duration_ms();
    assert!((1600..=2400).contains(&dur), "decoded duration {dur}");
    // 32k → 44.1k must not change pitch either.
    let freq = decoded.left_freq_hz();
    assert!(
        (400.0..=480.0).contains(&freq),
        "up/resampled pitch drifted: {freq:.1} Hz (expected ~440)"
    );

    // Both channels must carry the upmixed signal.
    let ch = decoded.channels as usize;
    let left: i32 = decoded.samples.iter().step_by(ch).map(|&s| s as i32).sum();
    let right: i32 = decoded
        .samples
        .iter()
        .skip(1)
        .step_by(ch)
        .map(|&s| s as i32)
        .sum();
    assert!(left.abs() > 1000, "left channel silent");
    assert!(right.abs() > 1000, "right channel silent");
    // Upmix duplicates the mono signal, so the two channels must be near-identical.
    let diff: i64 = decoded
        .samples
        .chunks_exact(ch)
        .map(|f| (f[0] as i64 - f[1] as i64).abs())
        .sum();
    let n = decoded.frames.max(1) as i64;
    assert!(
        diff / n < 200,
        "upmixed channels differ too much (avg {} per frame)",
        diff / n
    );
}

#[test]
fn transcode_mp3_input_takes_lossless_copy_path() {
    let dir = TempDir::new().unwrap();
    let wav = dir.path().join("src.wav");
    let first = dir.path().join("first.mp3");
    let second = dir.path().join("second.mp3");
    write_test_wav(&wav, 44_100, 2, 2.0, 440.0);

    let o1 = opts(44_100, 192, "Original", "Artist One", "Album One");
    let cancel = AtomicBool::new(false);
    let stats1 = transcode_path(&wav, &first, &o1, &cancel, &|_| {}).expect("first transcode");

    let o2 = opts(44_100, 192, "Renamed", "Artist Two", "Album Two");
    let copy_progress: RefCell<Vec<f32>> = RefCell::new(Vec::new());
    let stats2 = transcode_path(&first, &second, &o2, &cancel, &|f| {
        copy_progress.borrow_mut().push(f)
    })
    .expect("lossless copy");
    let copy_progress = copy_progress.into_inner();

    assert!(copy_progress.len() >= 2);
    assert_eq!(*copy_progress.last().unwrap(), 1.0);

    // Duration and channel layout preserved (the MP3 carries encoder delay/padding, so the
    // probed duration of the copy is within a frame-ish tolerance of the source stats).
    assert!(
        stats1.duration_ms.abs_diff(stats2.duration_ms) <= 100,
        "duration changed on copy: {} vs {}",
        stats1.duration_ms,
        stats2.duration_ms
    );
    assert_eq!(stats2.sample_rate, 44_100);
    assert_eq!(stats2.channels, 2);

    // Audio frames preserved byte-for-byte (tag rewrite must not corrupt frames).
    let a = fs::read(&first).unwrap();
    let b = fs::read(&second).unwrap();
    let pa = mp3_audio_payload(&a);
    let pb = mp3_audio_payload(&b);
    assert!(!pa.is_empty());
    assert_eq!(pa.len(), pb.len(), "audio payload length changed");
    assert!(pa == pb, "audio payload bytes changed on lossless copy");

    // Tags updated on the copy, original untouched.
    let t2 = read_tags(&second);
    assert_eq!(t2.title.as_deref(), Some("Renamed"));
    assert_eq!(t2.artist.as_deref(), Some("Artist Two"));
    assert_eq!(t2.album.as_deref(), Some("Album Two"));
    assert_eq!(t2.picture_len, tiny_png().len());
    let t1 = read_tags(&first);
    assert_eq!(t1.title.as_deref(), Some("Original"));

    // Still decodes to the same number of frames.
    let d1 = decode_file(&first, "mp3");
    let d2 = decode_file(&second, "mp3");
    assert_eq!(d1.frames, d2.frames);
    assert!(d2.nonzero_count() > d2.samples.len() / 2);
    assert!(part_files(dir.path()).is_empty());
}

#[test]
fn copy_mp3_with_tags_save_mp3_tags_and_container_detection() {
    let dir = TempDir::new().unwrap();
    let wav = dir.path().join("src.wav");
    let src = dir.path().join("src.mp3");
    let dst = dir.path().join("dst.mp3");
    write_test_wav(&wav, 44_100, 2, 1.5, 330.0);

    let o = opts(44_100, 128, "A", "B", "C");
    let cancel = AtomicBool::new(false);
    transcode_path(&wav, &src, &o, &cancel, &|_| {}).expect("transcode");

    let src_bytes = fs::read(&src).unwrap();
    assert!(is_mp3_container(&src_bytes));

    // Container detection sanity.
    assert!(is_mp3_container(b"ID3\x04\x00\x00\x00\x00\x00\x00"));
    assert!(!is_mp3_container(b""));
    assert!(!is_mp3_container(b"R"));
    // Two consecutive valid MPEG-1 Layer III 128kbps/44.1kHz frames (417 bytes each).
    let mut synthetic = vec![0u8; 417 * 2 + 8];
    synthetic[0..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
    synthetic[417..421].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
    assert!(is_mp3_container(&synthetic));
    // A single stray sync word must not be enough.
    assert!(!is_mp3_container(&[0xFF, 0xFB, 0x90, 0x00]));
    let wav_bytes = fs::read(&wav).unwrap();
    assert!(
        !is_mp3_container(&wav_bytes),
        "WAV must not be detected as MP3"
    );
    // Regression: loud full-scale PCM contains 0xFF bytes and used to be misdetected.
    let loud = dir.path().join("loud.wav");
    common::write_test_wav_amp(&loud, 48_000, 2, 3.0, 440.0, 1.0);
    let loud_bytes = fs::read(&loud).unwrap();
    assert!(
        loud_bytes[44..].contains(&0xFF),
        "fixture must contain 0xFF bytes"
    );
    assert!(
        !is_mp3_container(&loud_bytes),
        "full-scale PCM WAV misdetected as MP3"
    );
    // ... and transcoding it must really encode rather than copy.
    let loud_mp3 = dir.path().join("loud.mp3");
    let loud_stats = transcode_path(&loud, &loud_mp3, &o, &cancel, &|_| {}).expect("loud transcode");
    assert_eq!(loud_stats.sample_rate, 44_100, "must be encoded, not copied");
    assert!(loud_stats.duration_ms > 2_000);

    // copy_mp3_with_tags into a fresh destination.
    let o2 = opts(44_100, 128, "Copied", "Artist", "Album");
    let stats = copy_mp3_with_tags(&src, &dst, &o2, &cancel, &|_| {}).expect("copy");
    assert!(stats.duration_ms > 1_000, "duration {}", stats.duration_ms);
    let dst_bytes = fs::read(&dst).unwrap();
    assert_eq!(stats.output_bytes, dst_bytes.len() as u64);
    assert!(mp3_audio_payload(&dst_bytes) == mp3_audio_payload(&src_bytes));
    let t = read_tags(&dst);
    assert_eq!(t.title.as_deref(), Some("Copied"));

    // save_mp3_tags on an already-open file handle rewrites tags in place.
    {
        let mut f = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&dst)
            .unwrap();
        save_mp3_tags(&mut f, "InPlace", "IP Artist", "IP Album", &[], "").unwrap();
    }
    let t = read_tags(&dst);
    assert_eq!(t.title.as_deref(), Some("InPlace"));
    assert_eq!(t.artist.as_deref(), Some("IP Artist"));
    assert_eq!(t.album.as_deref(), Some("IP Album"));
    // Audio payload survived the in-place tag rewrite.
    let dst_bytes2 = fs::read(&dst).unwrap();
    assert!(mp3_audio_payload(&dst_bytes2) == mp3_audio_payload(&src_bytes));

    // Empty strings do not clobber existing fields.
    {
        let mut f = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&dst)
            .unwrap();
        save_mp3_tags(&mut f, "", "", "", &[], "").unwrap();
    }
    let t = read_tags(&dst);
    assert_eq!(t.title.as_deref(), Some("InPlace"));
}

#[test]
fn transcode_cancelled_before_start_leaves_nothing() {
    let dir = TempDir::new().unwrap();
    let wav = dir.path().join("input.wav");
    let mp3 = dir.path().join("out.mp3");
    write_test_wav(&wav, 44_100, 2, 1.0, 440.0);

    let o = opts(44_100, 192, "T", "A", "L");
    let cancel = AtomicBool::new(true);
    let err = transcode_path(&wav, &mp3, &o, &cancel, &|_| {}).unwrap_err();
    assert!(matches!(err, AudioError::Cancelled), "got {err:?}");
    assert!(!mp3.exists(), "output must not exist");
    assert!(part_files(dir.path()).is_empty(), "no .part left behind");
}

#[test]
fn transcode_cancelled_midway_leaves_nothing() {
    let dir = TempDir::new().unwrap();
    let wav = dir.path().join("input.wav");
    let mp3 = dir.path().join("out.mp3");
    write_test_wav(&wav, 44_100, 2, 4.0, 440.0);

    let o = opts(44_100, 192, "T", "A", "L");
    let cancel = AtomicBool::new(false);
    let err = transcode_path(&wav, &mp3, &o, &cancel, &|frac: f32| {
        if frac > 0.05 {
            cancel.store(true, Ordering::Relaxed);
        }
    })
    .unwrap_err();
    assert!(matches!(err, AudioError::Cancelled), "got {err:?}");
    assert!(!mp3.exists(), "partial output must not exist");
    assert!(
        part_files(dir.path()).is_empty(),
        "temp .part file left behind: {:?}",
        part_files(dir.path())
    );
}

#[test]
fn transcode_rejects_missing_input() {
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("nope.wav");
    let out = dir.path().join("out.mp3");
    let o = TranscodeOptions::default();
    let cancel = AtomicBool::new(false);
    let err = transcode_path(&missing, &out, &o, &cancel, &|_| {}).unwrap_err();
    assert!(matches!(err, AudioError::Io(_)), "got {err:?}");
    assert!(!out.exists());
}

#[test]
fn default_transcode_options_are_sane() {
    let o = TranscodeOptions::default();
    assert_eq!(o.sample_rate, 44_100);
    assert_eq!(o.bitrate_kbps, 192);
    assert!(o.artwork.is_empty());
}

#[test]
fn resolve_encoder_config_sanitizes_requests() {
    use svara_audio::transcode::resolve_encoder_config;

    // A plain valid request is honoured verbatim.
    let cfg = resolve_encoder_config(44_100, 192, 2).expect("valid config");
    assert_eq!(cfg.sample_rate, 44_100);
    assert_eq!(cfg.bitrate, 192);
    assert_eq!(cfg.channels, 2);
    assert!(cfg.validate().is_ok());

    // An unsupported sample rate snaps to the nearest supported one.
    let cfg = resolve_encoder_config(12_345, 192, 2).expect("snapped config");
    assert_eq!(cfg.sample_rate, 12_000);
    assert!(
        cfg.validate().is_ok(),
        "snapped config invalid: {cfg:?}"
    );
    // MPEG-2.5 rates cannot take high bitrates, so the bitrate must have been reduced.
    assert!(cfg.bitrate <= 64, "bitrate {} not reduced", cfg.bitrate);

    // An unsupported bitrate falls back to a legal one for the rate.
    let cfg = resolve_encoder_config(44_100, 999, 2).expect("bitrate fallback");
    assert_eq!(cfg.sample_rate, 44_100);
    assert!(cfg.validate().is_ok(), "config invalid: {cfg:?}");
    assert!(cfg.bitrate <= 320);

    // Mono input stays mono.
    let cfg = resolve_encoder_config(44_100, 128, 1).expect("mono config");
    assert_eq!(cfg.channels, 1);
    assert!(cfg.validate().is_ok(), "mono config invalid: {cfg:?}");

    // Absurd sample rates still resolve to something encodable.
    let cfg = resolve_encoder_config(1, 192, 2).expect("clamped config");
    assert_eq!(cfg.sample_rate, 8_000);
    assert!(cfg.validate().is_ok(), "config invalid: {cfg:?}");
}
