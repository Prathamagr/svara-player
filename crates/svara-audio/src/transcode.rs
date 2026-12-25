//! Transcode audio files to MP3, direct lossless MP3 copy with tag normalization, and ID3 tags.

use crate::decoder::{extension_hint_from_uri, is_eof_error, DecoderSession};
use crate::resampler::Resampler;
use crate::AudioError;
use lofty::config::WriteOptions;
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::prelude::*;
use lofty::tag::{Tag, TagType};
use serde::{Deserialize, Serialize};
use shine_rs::mp3_encoder::{
    Mp3Encoder, Mp3EncoderConfig, StereoMode, SUPPORTED_SAMPLE_RATES,
};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct TranscodeOptions {
    pub sample_rate: u32,
    pub bitrate_kbps: u32,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub artwork: Vec<u8>,
    pub artwork_mime: String,
}

impl Default for TranscodeOptions {
    fn default() -> Self {
        Self {
            sample_rate: 44_100,
            bitrate_kbps: 192,
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            artwork: Vec::new(),
            artwork_mime: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscodeStats {
    pub duration_ms: u64,
    pub output_bytes: u64,
    pub sample_rate: u32,
    pub channels: u16,
}

fn nearest_supported_sample_rate(requested: u32) -> u32 {
    if SUPPORTED_SAMPLE_RATES.contains(&requested) {
        return requested;
    }
    SUPPORTED_SAMPLE_RATES
        .iter()
        .copied()
        .min_by_key(|&sr| (sr as i64 - requested as i64).unsigned_abs())
        .unwrap_or(44_100)
}

/// Pick a valid (sample_rate, bitrate, channels) combination supported by shine-rs.
pub fn resolve_encoder_config(
    sample_rate: u32,
    bitrate_kbps: u32,
    channels: u16,
) -> Result<Mp3EncoderConfig, AudioError> {
    let sr = nearest_supported_sample_rate(sample_rate);
    let ch: u8 = if channels <= 1 { 1 } else { 2 };
    let stereo_mode = if ch == 1 {
        StereoMode::Mono
    } else {
        StereoMode::Stereo
    };

    let mut candidates = vec![bitrate_kbps];
    candidates.extend_from_slice(&[
        192, 160, 128, 144, 112, 256, 96, 80, 64, 56, 224, 48, 320, 40, 32, 24, 16, 8,
    ]);
    candidates.dedup();

    for bitrate in candidates {
        let cfg = Mp3EncoderConfig {
            sample_rate: sr,
            bitrate,
            channels: ch,
            stereo_mode,
            copyright: false,
            original: true,
        };
        if cfg.validate().is_ok() {
            return Ok(cfg);
        }
    }
    Err(AudioError::Encode(format!(
        "no valid MP3 bitrate found for sample rate {sr}"
    )))
}

fn make_picture(artwork: &[u8], artwork_mime: &str) -> Option<Picture> {
    if artwork.is_empty() {
        return None;
    }
    let declared = artwork_mime.trim().to_ascii_lowercase();
    let mime = match declared.as_str() {
        "image/jpeg" | "image/jpg" => MimeType::Jpeg,
        "image/png" => MimeType::Png,
        "image/webp" => MimeType::from_str("image/webp"),
        "" => {
            // Infer from magic bytes when caller did not supply a MIME type.
            if artwork.starts_with(b"\x89PNG") {
                MimeType::Png
            } else if artwork.starts_with(b"\xff\xd8\xff") {
                MimeType::Jpeg
            } else if artwork.len() >= 12
                && &artwork[0..4] == b"RIFF"
                && &artwork[8..12] == b"WEBP"
            {
                MimeType::from_str("image/webp")
            } else {
                return None;
            }
        }
        _ => return None,
    };
    Some(
        Picture::unchecked(artwork.to_vec())
            .pic_type(PictureType::CoverFront)
            .mime_type(mime)
            .build(),
    )
}

/// Write ID3v2.4 tags (title, artist, album, optional cover art) into an MP3 file.
pub fn save_mp3_tags(
    file: &mut File,
    title: &str,
    artist: &str,
    album: &str,
    artwork: &[u8],
    artwork_mime: &str,
) -> Result<(), AudioError> {
    file.seek(SeekFrom::Start(0))?;
    // Preserve existing tags/frames when updating metadata.
    let mut tag = lofty::read_from(file)
        .ok()
        .and_then(|tf| tf.primary_tag().cloned())
        .unwrap_or_else(|| Tag::new(TagType::Id3v2));

    if !title.is_empty() {
        tag.set_title(title.to_owned());
    }
    if !artist.is_empty() {
        tag.set_artist(artist.to_owned());
    }
    if !album.is_empty() {
        tag.set_album(album.to_owned());
    }
    if let Some(pic) = make_picture(artwork, artwork_mime) {
        tag.remove_picture_type(PictureType::CoverFront);
        tag.push_picture(pic);
    }

    let opts = WriteOptions::new().use_id3v23(false);
    // `TagExt::save_to` re-probes the stream to determine the container format, and the probe
    // reads from the *current* cursor position. `read_from` above left the cursor at an
    // arbitrary offset, so rewind before writing or the write fails with
    // "failed to write to file".
    file.seek(SeekFrom::Start(0))?;
    tag.save_to(file, opts).map_err(tag_write_error)?;
    file.flush()?;
    Ok(())
}

/// Render a lofty write error together with its source chain (lofty's `Display` is terse).
fn tag_write_error(e: lofty::error::FileEncodingError) -> AudioError {
    let mut msg = e.to_string();
    let mut src = std::error::Error::source(&e);
    while let Some(s) = src {
        msg.push_str(": ");
        msg.push_str(&s.to_string());
        src = s.source();
    }
    AudioError::Tag(msg)
}

/// Parse an MPEG-1/2/2.5 Layer III frame header at `i` and return the full frame length.
///
/// Returns `None` unless every header field is legal (sync, version, layer, bitrate, sample
/// rate), which makes accidental sync-word matches in arbitrary PCM data very unlikely.
fn mpeg_layer3_frame_len(bytes: &[u8], i: usize) -> Option<usize> {
    if i + 4 > bytes.len() {
        return None;
    }
    let (b0, b1, b2) = (bytes[i], bytes[i + 1], bytes[i + 2]);
    if b0 != 0xFF || (b1 & 0xE0) != 0xE0 {
        return None;
    }
    let version = (b1 >> 3) & 0x03; // 0 = MPEG 2.5, 2 = MPEG 2, 3 = MPEG 1
    if version == 1 {
        return None; // reserved
    }
    let layer = (b1 >> 1) & 0x03; // 1 = Layer III
    if layer != 1 {
        return None;
    }
    let bitrate_idx = (b2 >> 4) & 0x0F;
    if bitrate_idx == 0 || bitrate_idx == 15 {
        return None; // free / bad
    }
    let sr_idx = ((b2 >> 2) & 0x03) as usize;
    if sr_idx == 3 {
        return None; // reserved
    }
    let padding = ((b2 >> 1) & 0x01) as usize;

    // Layer III bitrate tables (kbps).
    const BR_V1_L3: [u32; 16] = [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
    ];
    const BR_V2_L3: [u32; 16] = [
        0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
    ];
    // Sample rate tables (Hz).
    const SR_V1: [u32; 4] = [44_100, 48_000, 32_000, 0];
    const SR_V2: [u32; 4] = [22_050, 24_000, 16_000, 0];
    const SR_V25: [u32; 4] = [11_025, 12_000, 8_000, 0];

    let (bitrate, sample_rate, samples_per_frame) = match version {
        3 => (BR_V1_L3[bitrate_idx as usize], SR_V1[sr_idx], 1152u32),
        2 => (BR_V2_L3[bitrate_idx as usize], SR_V2[sr_idx], 576u32),
        _ => (BR_V2_L3[bitrate_idx as usize], SR_V25[sr_idx], 576u32),
    };
    if bitrate == 0 || sample_rate == 0 {
        return None;
    }
    let len = (samples_per_frame / 8) as usize * (bitrate as usize * 1000) / sample_rate as usize
        + padding;
    if len < 24 {
        return None;
    }
    Some(len)
}

/// Detect an MP3 byte stream via ID3v2 prefix or a validated pair of MPEG Layer III frames.
///
/// Non-MP3 container magic (WAV/AIFF/FLAC/Ogg/MP4/APE/Matroska) short-circuits to `false`, so
/// arbitrary PCM payloads can never be mistaken for MP3 audio.
pub fn is_mp3_container(bytes: &[u8]) -> bool {
    if bytes.len() < 2 {
        return false;
    }
    if bytes.starts_with(b"ID3") {
        return true;
    }
    // Definitely-not-MP3 container signatures.
    if bytes.starts_with(b"RIFF")
        || bytes.starts_with(b"FORM")
        || bytes.starts_with(b"fLaC")
        || bytes.starts_with(b"OggS")
        || bytes.starts_with(b"MAC ")
        || bytes.starts_with(b"wvpk")
        || bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3])
    {
        return false;
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        return false;
    }

    // Scan a bounded window for two consecutive, fully valid Layer III frames. Requiring the
    // second frame at the exact computed offset rules out random sync words inside PCM data.
    let limit = bytes.len().min(64 * 1024);
    let mut i = 0usize;
    while i + 4 <= limit {
        if let Some(len) = mpeg_layer3_frame_len(bytes, i) {
            let next = i + len;
            if next + 4 <= bytes.len() && mpeg_layer3_frame_len(bytes, next).is_some() {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn atomic_part_path(output_path: &Path) -> PathBuf {
    let parent = output_path.parent().unwrap_or_else(|| Path::new("."));
    let stem = output_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "output.mp3".into());
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    parent.join(format!(".{stem}.{}.{nanos}.part", std::process::id()))
}

fn write_atomic_part<T, F>(output_path: &Path, f: F) -> Result<T, AudioError>
where
    F: FnOnce(&mut File) -> Result<T, AudioError>,
{
    if let Some(parent) = output_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let part_path = atomic_part_path(output_path);
    let mut part = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&part_path)?;

    let result = f(&mut part).and_then(|val| {
        part.flush()?;
        part.seek(SeekFrom::Start(0))?;
        Ok(val)
    });
    drop(part);

    match result {
        Ok(val) => {
            if let Err(e) = std::fs::rename(&part_path, output_path) {
                let _ = std::fs::remove_file(&part_path);
                return Err(AudioError::Io(e));
            }
            Ok(val)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&part_path);
            Err(e)
        }
    }
}

fn write_encoded_frames<W: Write>(writer: &mut W, frames: &[Vec<u8>]) -> Result<u64, AudioError> {
    let mut n = 0u64;
    for frame in frames {
        writer.write_all(frame)?;
        n += frame.len() as u64;
    }
    Ok(n)
}

/// Transcode an audio stream from `input` into MP3 written into `output`, with ID3v2.4 tags.
pub fn transcode_file_to_mp3(
    input: File,
    input_ext_hint: &str,
    output: &File,
    opts: &TranscodeOptions,
    cancel: &AtomicBool,
    on_progress: &dyn Fn(f32),
) -> Result<TranscodeStats, AudioError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(AudioError::Cancelled);
    }

    let mut session = DecoderSession::open_file(input, input_ext_hint)?;
    let out_channels: u16 = 2;
    let enc_cfg = resolve_encoder_config(opts.sample_rate, opts.bitrate_kbps, out_channels)?;
    let target_sr = enc_cfg.sample_rate;
    let mut encoder = Mp3Encoder::new(enc_cfg)?;

    let mut out = output.try_clone()?;
    out.set_len(0)?;
    out.seek(SeekFrom::Start(0))?;

    let mut resampler = Resampler::new(session.sample_rate, target_sr, out_channels);
    let mut total_out_frames: u64 = 0;
    let mut last_progress_pct = -1i32;
    on_progress(0.0);

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(AudioError::Cancelled);
        }
        match session.decode_next_i16() {
            Ok(Some(chunk)) => {
                if chunk.sample_rate != resampler_in_rate(&resampler) {
                    resampler = Resampler::new(chunk.sample_rate, target_sr, out_channels);
                }
                let pcm = resampler.process_i16(&chunk.samples, chunk.channels);
                if !pcm.is_empty() {
                    total_out_frames += (pcm.len() / out_channels as usize) as u64;
                    let frames = encoder.encode_interleaved(&pcm)?;
                    write_encoded_frames(&mut out, &frames)?;
                }
                let frac = if session.duration_ms > 0 {
                    let pos_ms = chunk
                        .ts_ms
                        .unwrap_or(total_out_frames * 1000 / target_sr as u64);
                    (pos_ms as f64 / session.duration_ms as f64).clamp(0.0, 0.99) as f32
                } else {
                    0.0
                };
                let pct = (frac * 100.0) as i32;
                if pct != last_progress_pct {
                    last_progress_pct = pct;
                    on_progress(frac);
                }
            }
            Ok(None) => continue,
            Err(e) => {
                if is_eof_error(&e) {
                    break;
                }
                // Corrupt trailing data or unrecoverable demux error: finish what we have.
                break;
            }
        }
    }

    let tail = resampler.flush_i16();
    if !tail.is_empty() {
        total_out_frames += (tail.len() / out_channels as usize) as u64;
        let frames = encoder.encode_interleaved(&tail)?;
        write_encoded_frames(&mut out, &frames)?;
    }
    let final_bytes = encoder.finish()?;
    out.write_all(&final_bytes)?;
    out.flush()?;

    save_mp3_tags(
        &mut out,
        &opts.title,
        &opts.artist,
        &opts.album,
        &opts.artwork,
        &opts.artwork_mime,
    )?;

    let output_bytes = out.metadata()?.len();
    let duration_ms = if total_out_frames > 0 {
        total_out_frames * 1000 / target_sr as u64
    } else {
        session.duration_ms
    };
    on_progress(1.0);

    Ok(TranscodeStats {
        duration_ms,
        output_bytes,
        sample_rate: target_sr,
        channels: out_channels,
    })
}

fn resampler_in_rate(r: &Resampler) -> u32 {
    r.in_rate_value()
}

/// Lossless MP3 copy with tag normalization into `dst_path` (atomic via `.part` rename).
pub fn copy_mp3_with_tags(
    src_path: &Path,
    dst_path: &Path,
    opts: &TranscodeOptions,
    cancel: &AtomicBool,
    on_progress: &dyn Fn(f32),
) -> Result<TranscodeStats, AudioError> {
    on_progress(0.0);
    let mut src = File::open(src_path)?;
    let total_len = src.metadata()?.len();

    // Probe metadata for stats (non-fatal if probing fails).
    let probe_meta = File::open(src_path).ok().and_then(|f| {
        DecoderSession::open_file(f, "mp3")
            .ok()
            .map(|s| (s.duration_ms, s.sample_rate, s.channels))
    });

    write_atomic_part(dst_path, |dst| {
        let mut buf = vec![0u8; 64 * 1024];
        let mut copied = 0u64;
        let mut last_pct = -1i32;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(AudioError::Cancelled);
            }
            let n = src.read(&mut buf)?;
            if n == 0 {
                break;
            }
            dst.write_all(&buf[..n])?;
            copied += n as u64;
            if total_len > 0 {
                let pct = ((copied as f64 / total_len as f64) * 100.0) as i32;
                if pct != last_pct {
                    last_pct = pct;
                    on_progress((copied as f32 / total_len as f32).min(1.0));
                }
            }
        }
        dst.flush()?;
        save_mp3_tags(
            dst,
            &opts.title,
            &opts.artist,
            &opts.album,
            &opts.artwork,
            &opts.artwork_mime,
        )?;
        Ok(())
    })?;

    on_progress(1.0);
    let meta = std::fs::metadata(dst_path)?;
    let (duration_ms, sample_rate, channels) = probe_meta.unwrap_or((0, 44_100, 2));
    Ok(TranscodeStats {
        duration_ms,
        output_bytes: meta.len(),
        sample_rate,
        channels,
    })
}

/// Transcode a file to `output_path` atomically (or losslessly copy when input is already MP3).
pub fn transcode_path(
    input_path: &Path,
    output_path: &Path,
    opts: &TranscodeOptions,
    cancel: &AtomicBool,
    on_progress: &dyn Fn(f32),
) -> Result<TranscodeStats, AudioError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(AudioError::Cancelled);
    }
    let mut head = Vec::new();
    {
        let mut f = File::open(input_path)?;
        (&mut f).take(64 * 1024).read_to_end(&mut head)?;
    }
    if is_mp3_container(&head) {
        return copy_mp3_with_tags(input_path, output_path, opts, cancel, on_progress);
    }

    let ext_hint = extension_hint_from_uri(&input_path.to_string_lossy());
    write_atomic_part(output_path, |part_file| {
        let input = File::open(input_path)?;
        transcode_file_to_mp3(input, &ext_hint, part_file, opts, cancel, on_progress)
    })
}
