//! Shared pure-Rust Symphonia demux/decode helpers.

use crate::AudioError;
use std::fs::File;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{Decoder, DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;

/// An open demuxer + decoder pair for one audio track.
pub struct DecoderSession {
    pub format: Box<dyn FormatReader>,
    pub decoder: Box<dyn Decoder>,
    pub track_id: u32,
    pub sample_rate: u32,
    pub channels: u16,
    pub duration_ms: u64,
    pub input_len: u64,
}

/// Extension hint helper: strips leading dots, lowercases.
pub fn normalize_ext_hint(ext: &str) -> String {
    ext.trim().trim_start_matches('.').to_ascii_lowercase()
}

/// Guess a useful extension hint from a path or URI string.
pub fn extension_hint_from_uri(path_or_uri: &str) -> String {
    let clean = path_or_uri.split(['?', '#']).next().unwrap_or(path_or_uri);
    std::path::Path::new(clean)
        .extension()
        .map(|s| normalize_ext_hint(&s.to_string_lossy()))
        .unwrap_or_default()
}

impl DecoderSession {
    pub fn open_file(file: File, ext_hint: &str) -> Result<Self, AudioError> {
        let input_len = file.metadata().map(|m| m.len()).unwrap_or(0);
        let mss = MediaSourceStream::new(Box::new(file), MediaSourceStreamOptions::default());
        let mut hint = Hint::new();
        let ext = normalize_ext_hint(ext_hint);
        if !ext.is_empty() {
            hint.with_extension(&ext);
        }
        let probed = symphonia::default::get_probe().format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )?;
        let format = probed.format;

        let track = format
            .default_track()
            .filter(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            .or_else(|| format.tracks().iter().find(|t| t.codec_params.codec != CODEC_TYPE_NULL))
            .ok_or_else(|| AudioError::Format("no supported audio track found".into()))?;

        let track_id = track.id;
        let sample_rate = track.codec_params.sample_rate.unwrap_or(44_100).max(1);
        let channels = track
            .codec_params
            .channels
            .map(|c| c.count() as u16)
            .unwrap_or(2)
            .clamp(1, 32);

        let duration_ms = match (track.codec_params.n_frames, track.codec_params.time_base) {
            (Some(n_frames), Some(tb)) => {
                let t = tb.calc_time(n_frames as u64);
                t.seconds * 1000 + (t.frac * 1000.0) as u64
            }
            (Some(n_frames), None) => (n_frames as u128 * 1000 / sample_rate as u128) as u64,
            _ => 0,
        };

        let decoder = symphonia::default::get_codecs()
            .make(&track.codec_params, &DecoderOptions::default())?;

        Ok(Self {
            format,
            decoder,
            track_id,
            sample_rate,
            channels,
            duration_ms,
            input_len,
        })
    }

    /// Seek to a timestamp in milliseconds and reset decoder state.
    pub fn seek_to_ms(&mut self, ms: u64) -> Result<(), AudioError> {
        let secs = ms as f64 / 1000.0;
        self.format.seek(
            SeekMode::Accurate,
            SeekTo::Time {
                time: Time::from(secs),
                track_id: Some(self.track_id),
            },
        )?;
        self.decoder.reset();
        Ok(())
    }

    /// Decode the next packet for the selected track.
    ///
    /// Returns `Ok(Some(samples))` for an interleaved i16 chunk, `Ok(None)` when the track
    /// should be skipped (non-selected track or corrupt packet), and `Err` only for fatal EOF.
    pub fn decode_next_i16(&mut self) -> Result<Option<DecodedChunk>, AudioError> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(p) => p,
                Err(e) => return Err(AudioError::Symphonia(e)),
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            let ts_ms = self
                .format
                .tracks()
                .iter()
                .find(|t| t.id == self.track_id)
                .and_then(|t| t.codec_params.time_base)
                .map(|tb| {
                    let t = tb.calc_time(packet.ts());
                    t.seconds * 1000 + (t.frac * 1000.0) as u64
                });
            match self.decoder.decode(&packet) {
                Ok(decoded) => {
                    if decoded.frames() == 0 {
                        return Ok(None);
                    }
                    let spec = *decoded.spec();
                    let mut sb = SampleBuffer::<i16>::new(decoded.capacity() as u64, spec);
                    sb.copy_interleaved_ref(decoded);
                    return Ok(Some(DecodedChunk {
                        samples: sb.samples().to_vec(),
                        sample_rate: spec.rate,
                        channels: spec.channels.count() as u16,
                        ts_ms,
                    }));
                }
                Err(SymError::DecodeError(_)) | Err(SymError::IoError(_)) => {
                    // Corrupt packet: skip it and try the next one.
                    continue;
                }
                Err(SymError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(e) => return Err(AudioError::Symphonia(e)),
            }
        }
    }

    /// Progress estimate 0.0..=1.0 from the last packet timestamp or total frame count.
    pub fn estimate_progress(&self, position_ms: u64) -> f32 {
        if self.duration_ms > 0 {
            (position_ms as f64 / self.duration_ms as f64).clamp(0.0, 1.0) as f32
        } else {
            0.0
        }
    }
}

pub struct DecodedChunk {
    pub samples: Vec<i16>,
    pub sample_rate: u32,
    pub channels: u16,
    pub ts_ms: Option<u64>,
}

/// Returns true when an error represents end-of-stream.
pub fn is_eof_error(e: &AudioError) -> bool {
    match e {
        AudioError::Symphonia(SymError::IoError(io_err)) => {
            io_err.kind() == std::io::ErrorKind::UnexpectedEof
        }
        AudioError::Symphonia(SymError::ResetRequired) => true,
        _ => false,
    }
}
