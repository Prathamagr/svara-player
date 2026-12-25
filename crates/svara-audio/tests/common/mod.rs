//! Shared test helpers: WAV synthesis, decoding, tag reading.
#![allow(dead_code)]

use std::f64::consts::PI;
use std::fs;
use std::path::Path;

use svara_audio::decoder::DecoderSession;

/// Write a 16-bit PCM WAV file with a proper RIFF header.
///
/// `channels == 1` → sine at `freq_hz`; `channels == 2` → left `freq_hz`, right `freq_hz * 1.5`.
pub fn write_test_wav(path: &Path, sample_rate: u32, channels: u16, secs: f32, freq_hz: f64) {
    write_test_wav_amp(path, sample_rate, channels, secs, freq_hz, 0.45);
}

/// Same as [`write_test_wav`] but with an explicit peak amplitude (0.0..=1.0).
pub fn write_test_wav_amp(
    path: &Path,
    sample_rate: u32,
    channels: u16,
    secs: f32,
    freq_hz: f64,
    amp: f64,
) {
    let buf = wav_bytes_amp(sample_rate, channels, secs, freq_hz, amp);
    fs::write(path, &buf).expect("write wav");
}

/// In-memory 16-bit PCM WAV with a proper RIFF header (peak amplitude 0.45).
pub fn wav_bytes(sample_rate: u32, channels: u16, secs: f32, freq_hz: f64) -> Vec<u8> {
    wav_bytes_amp(sample_rate, channels, secs, freq_hz, 0.45)
}

pub fn wav_bytes_amp(
    sample_rate: u32,
    channels: u16,
    secs: f32,
    freq_hz: f64,
    amp: f64,
) -> Vec<u8> {
    let n_frames = (sample_rate as f64 * secs as f64).round() as usize;
    let data_len = (n_frames * channels as usize * 2) as u32;
    let mut buf = Vec::with_capacity(44 + data_len as usize);

    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&(36 + data_len).to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
    buf.extend_from_slice(&channels.to_le_bytes());
    buf.extend_from_slice(&sample_rate.to_le_bytes());
    buf.extend_from_slice(&(sample_rate * channels as u32 * 2).to_le_bytes());
    buf.extend_from_slice(&(channels * 2).to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_len.to_le_bytes());

    for i in 0..n_frames {
        let t = i as f64 / sample_rate as f64;
        for c in 0..channels {
            let f = if c == 0 { freq_hz } else { freq_hz * 1.5 };
            let s = (amp * (2.0 * PI * f * t).sin() * 32767.0).round() as i16;
            buf.extend_from_slice(&s.to_le_bytes());
        }
    }

    buf
}

pub struct DecodedPcm {
    pub samples: Vec<i16>,
    pub sample_rate: u32,
    pub channels: u16,
    pub frames: usize,
}

impl DecodedPcm {
    pub fn duration_ms(&self) -> u64 {
        if self.sample_rate == 0 {
            return 0;
        }
        self.frames as u64 * 1000 / self.sample_rate as u64
    }

    pub fn max_abs(&self) -> i32 {
        self.samples.iter().map(|&s| (s as i32).abs()).max().unwrap_or(0)
    }

    pub fn nonzero_count(&self) -> usize {
        self.samples.iter().filter(|&&s| s != 0).count()
    }

    /// RMS of the left channel only.
    pub fn left_rms(&self) -> f64 {
        let ch = self.channels.max(1) as usize;
        let mut sum = 0.0f64;
        let mut n = 0usize;
        for frame in self.samples.chunks_exact(ch) {
            sum += (frame[0] as f64) * (frame[0] as f64);
            n += 1;
        }
        if n == 0 {
            0.0
        } else {
            (sum / n as f64).sqrt()
        }
    }

    /// Estimate the fundamental frequency of the left channel from positive-going zero
    /// crossings (ignores the first/last 5% to dodge codec ramp-in/out).
    pub fn left_freq_hz(&self) -> f64 {
        let ch = self.channels.max(1) as usize;
        let left: Vec<i16> = self.samples.chunks_exact(ch).map(|f| f[0]).collect();
        let n = left.len();
        if n < 100 || self.sample_rate == 0 {
            return 0.0;
        }
        let lo = n / 20;
        let hi = n - n / 20;
        let mut crossings = 0usize;
        for i in (lo + 1)..hi {
            if left[i - 1] <= 0 && left[i] > 0 {
                crossings += 1;
            }
        }
        let secs = (hi - lo) as f64 / self.sample_rate as f64;
        crossings as f64 / secs
    }
}

/// Decode a file through the crate's own Symphonia session helper.
pub fn decode_file(path: &Path, ext: &str) -> DecodedPcm {
    let f = fs::File::open(path).expect("open audio file");
    let mut session = DecoderSession::open_file(f, ext).expect("probe audio file");
    let sample_rate = session.sample_rate;
    let channels = session.channels.max(1);
    let mut samples = Vec::new();
    loop {
        match session.decode_next_i16() {
            Ok(Some(chunk)) => samples.extend_from_slice(&chunk.samples),
            Ok(None) => continue,
            Err(_) => break,
        }
    }
    let frames = samples.len() / channels as usize;
    DecodedPcm {
        samples,
        sample_rate,
        channels,
        frames,
    }
}

pub struct Tags {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub picture_len: usize,
}

pub fn read_tags(path: &Path) -> Tags {
    use lofty::prelude::*;
    let tagged = lofty::read_from_path(path).expect("lofty read");
    let tag = tagged
        .primary_tag()
        .or_else(|| tagged.first_tag())
        .expect("no tag found");
    Tags {
        title: tag.title().map(|c| c.to_string()),
        artist: tag.artist().map(|c| c.to_string()),
        album: tag.album().map(|c| c.to_string()),
        picture_len: tag.pictures().iter().map(|p| p.data().len()).sum(),
    }
}

/// A minimal, valid 1x1 RGBA PNG.
pub fn tiny_png() -> Vec<u8> {
    vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ]
}

/// Slice out the MPEG audio payload of an MP3 file (skipping any leading ID3v2 tag).
pub fn mp3_audio_payload(bytes: &[u8]) -> &[u8] {
    if bytes.len() >= 10 && &bytes[0..3] == b"ID3" {
        let size = ((bytes[6] as usize & 0x7f) << 21)
            | ((bytes[7] as usize & 0x7f) << 14)
            | ((bytes[8] as usize & 0x7f) << 7)
            | (bytes[9] as usize & 0x7f);
        let mut start = 10 + size;
        if bytes[5] & 0x10 != 0 {
            start += 10;
        }
        &bytes[start.min(bytes.len())..]
    } else {
        bytes
    }
}
