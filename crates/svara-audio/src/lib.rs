//! Pure-Rust audio playback, transcoding-to-MP3, and resumable download pipeline for Svara.

pub mod decoder;
pub mod download;
pub mod engine;
pub mod transcode;

#[cfg(target_os = "android")]
pub mod cpal_sink;

mod resampler;

use std::io;

/// Errors produced by audio decoding, playback, encoding, and download operations.
#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("decode/demux error: {0}")]
    Symphonia(#[from] symphonia::core::errors::Error),
    #[error("audio encoding error: {0}")]
    Encode(String),
    #[error("unsupported or invalid audio format: {0}")]
    Format(String),
    #[error("tag read/write error: {0}")]
    Tag(String),
    #[error("HTTP download error: {0}")]
    Http(String),
    #[error("invalid or disallowed URL: {0}")]
    InvalidUrl(String),
    #[error("operation cancelled")]
    Cancelled,
    #[error("audio output error: {0}")]
    Output(String),
    #[error("player error: {0}")]
    Player(String),
}

impl From<shine_rs::error::EncoderError> for AudioError {
    fn from(e: shine_rs::error::EncoderError) -> Self {
        AudioError::Encode(e.to_string())
    }
}

pub use download::{download_and_convert, sanitize_filename, DownloadEvent, DownloadRequest};
pub use engine::{
    AudioEvent, FileOpener, PlayCommitReason, PlayTracker, PlayerHandle, PlayerSnapshot, QueueItem,
    RepeatMode,
};
pub use transcode::{
    copy_mp3_with_tags, is_mp3_container, save_mp3_tags, transcode_file_to_mp3, transcode_path,
    TranscodeOptions, TranscodeStats,
};
