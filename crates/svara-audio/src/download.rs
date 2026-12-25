//! Resumable HTTP download with cancellation and automatic conversion to MP3.

use crate::transcode::{
    copy_mp3_with_tags, is_mp3_container, transcode_path, TranscodeOptions,
};
use crate::AudioError;
use reqwest::blocking::{Client, RequestBuilder, Response};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, RANGE};
use reqwest::{StatusCode, Url};
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::collections::hash_map::DefaultHasher;
use std::fs::{self, OpenOptions};
use std::hash::{Hash, Hasher};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct DownloadRequest {
    pub url: String,
    pub output_dir: PathBuf,
    pub suggested_file_name: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub artwork_url: Option<String>,
    pub artwork: Vec<u8>,
    pub bitrate_kbps: u32,
    pub headers: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DownloadEvent {
    Started {
        total_bytes: Option<u64>,
        resumed_from: u64,
    },
    Progress {
        downloaded_bytes: u64,
        total_bytes: Option<u64>,
        percent: f32,
    },
    Converting {
        percent: f32,
    },
    Completed {
        final_path: String,
    },
    Cancelled,
    Failed(String),
}

/// Strip path separators, `..`, and control characters; trim and cap at 100 characters.
pub fn sanitize_filename(name: &str) -> String {
    // Take only the final path component if a path was passed.
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let mut cleaned: String = base
        .chars()
        .map(|c| if c.is_control() || c == '/' || c == '\\' { '_' } else { c })
        .collect();
    while cleaned.contains("..") {
        cleaned = cleaned.replace("..", "_");
    }
    cleaned = cleaned.trim().trim_matches('.').trim().to_owned();
    let mut capped: String = cleaned.chars().take(100).collect();
    while capped.ends_with('.') || capped.ends_with(' ') {
        capped.pop();
    }
    if capped.is_empty() {
        "audio".to_owned()
    } else {
        capped
    }
}

/// Audio container extensions that the output name should replace with `.mp3`
/// (so a `suggested_file_name` of `song.wav` yields `song.mp3`, not `song.wav.mp3`).
const AUDIO_EXTENSIONS: &[&str] = &[
    "wav", "wave", "m4a", "m4b", "mp4", "aac", "flac", "ogg", "oga", "opus", "webm", "aiff",
    "aif", "wma", "mp3", "mpeg", "mpga", "mka", "ape", "wv",
];

fn ensure_mp3_name(name: &str) -> String {
    if name.to_ascii_lowercase().ends_with(".mp3") {
        return name.to_owned();
    }
    if let Some((stem, ext)) = name.rsplit_once('.') {
        let ext_lower = ext.to_ascii_lowercase();
        if !stem.is_empty() && AUDIO_EXTENSIONS.contains(&ext_lower.as_str()) {
            return format!("{stem}.mp3");
        }
    }
    format!("{name}.mp3")
}

fn unique_mp3_path(dir: &Path, file_name: &str) -> PathBuf {
    let mp3_name = ensure_mp3_name(file_name);
    let stem = mp3_name
        .strip_suffix(".mp3")
        .or_else(|| mp3_name.strip_suffix(".MP3"))
        .unwrap_or(&mp3_name);
    let direct = dir.join(format!("{stem}.mp3"));
    if !direct.exists() {
        return direct;
    }
    for n in 2..10_000u32 {
        let candidate = dir.join(format!("{stem} ({n}).mp3"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem}-{}.mp3", std::process::id()))
}

fn validate_http_url(raw: &str) -> Result<Url, AudioError> {
    let url = Url::parse(raw).map_err(|e| AudioError::InvalidUrl(format!("{raw}: {e}")))?;
    match url.scheme() {
        "http" | "https" => Ok(url),
        other => Err(AudioError::InvalidUrl(format!(
            "unsupported URL scheme '{other}'; only http/https allowed"
        ))),
    }
}

fn build_header_map(headers: &[(String, String)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (k, v) in headers {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            map.insert(name, val);
        }
    }
    map
}

fn build_client() -> Result<Client, AudioError> {
    Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30 * 60))
        .redirect(reqwest::redirect::Policy::limited(5))
        .user_agent("SvaraAudio/0.1")
        .build()
        .map_err(|e| AudioError::Http(format!("failed to build HTTP client: {e}")))
}

fn part_file_name(url: &str, file_name: &str) -> String {
    let mut hasher = DefaultHasher::new();
    (url, file_name).hash(&mut hasher);
    format!("{:016x}.part", hasher.finish())
}

struct DownloadedPart {
    part_path: PathBuf,
}

fn apply_custom_headers(mut req: RequestBuilder, map: &HeaderMap) -> RequestBuilder {
    for (name, value) in map.iter() {
        req = req.header(name, value);
    }
    req
}

fn parse_content_range_total(resp: &Response) -> Option<u64> {
    let val = resp.headers().get(CONTENT_RANGE)?.to_str().ok()?;
    // Format: "bytes start-end/total"
    let slash = val.rfind('/')?;
    val[slash + 1..].trim().parse::<u64>().ok()
}

fn download_to_part(
    client: &Client,
    req: &DownloadRequest,
    url: &Url,
    headers: &HeaderMap,
    part_path: &Path,
    cancel: &AtomicBool,
    on_event: &dyn Fn(DownloadEvent),
) -> Result<DownloadedPart, AudioError> {
    let mut part_file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(part_path)?;
    let mut existing = part_file.metadata()?.len();

    for attempt in 0..2 {
        if cancel.load(Ordering::Relaxed) {
            return Err(AudioError::Cancelled);
        }
        let use_range = existing > 0 && attempt == 0;
        let mut rb = client.get(url.clone());
        rb = apply_custom_headers(rb, headers);
        if use_range {
            rb = rb.header(RANGE, format!("bytes={existing}-"));
        }

        let mut resp = rb.send().map_err(|e| AudioError::Http(e.to_string()))?;
        let status = resp.status();

        let (resumed_from, mut total_bytes) = if status == StatusCode::PARTIAL_CONTENT && use_range {
            let total = parse_content_range_total(&resp)
                .or_else(|| resp.headers().get(CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|s| s.parse::<u64>().ok()).map(|cl| cl + existing));
            part_file.seek(SeekFrom::Start(existing))?;
            (existing, total)
        } else if status == StatusCode::OK {
            part_file.set_len(0)?;
            part_file.seek(SeekFrom::Start(0))?;
            let total = resp
                .headers()
                .get(CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .or_else(|| resp.content_length());
            (0, total)
        } else if use_range && (status == StatusCode::RANGE_NOT_SATISFIABLE || attempt == 0) {
            // Server rejected our range: retry once without Range from byte 0.
            part_file.set_len(0)?;
            part_file.seek(SeekFrom::Start(0))?;
            existing = 0;
            continue;
        } else {
            return Err(AudioError::Http(format!(
                "server returned HTTP status {status} for {}",
                req.url
            )));
        };

        on_event(DownloadEvent::Started {
            total_bytes,
            resumed_from,
        });

        let mut downloaded = resumed_from;
        let mut buf = vec![0u8; 64 * 1024];
        let mut last_emit = Instant::now()
            .checked_sub(Duration::from_millis(400))
            .unwrap_or_else(Instant::now);
        loop {
            if cancel.load(Ordering::Relaxed) {
                let _ = part_file.flush();
                return Err(AudioError::Cancelled);
            }
            let n = resp.read(&mut buf).map_err(|e| AudioError::Http(format!("read body: {e}")))?;
            if n == 0 {
                break;
            }
            part_file.write_all(&buf[..n])?;
            downloaded += n as u64;
            if last_emit.elapsed() >= Duration::from_millis(250) {
                last_emit = Instant::now();
                let percent = total_bytes
                    .filter(|&t| t > 0)
                    .map(|t| (downloaded as f64 * 100.0 / t as f64).min(100.0) as f32)
                    .unwrap_or(0.0);
                on_event(DownloadEvent::Progress {
                    downloaded_bytes: downloaded,
                    total_bytes,
                    percent,
                });
            }
        }
        part_file.flush()?;
        if total_bytes.is_none() {
            total_bytes = Some(downloaded);
        }
        on_event(DownloadEvent::Progress {
            downloaded_bytes: downloaded,
            total_bytes,
            percent: 100.0,
        });
        return Ok(DownloadedPart {
            part_path: part_path.to_path_buf(),
        });
    }

    Err(AudioError::Http("download failed after range retry".into()))
}

fn fetch_artwork(client: &Client, url_str: &str) -> Option<(Vec<u8>, String)> {
    let url = validate_http_url(url_str).ok()?;
    let art_client = Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::limited(3))
        .user_agent("SvaraAudio/0.1")
        .build()
        .ok()?;
    let mut resp = art_client.get(url).send().ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let header_mime = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let mut data = Vec::new();
    (&mut resp)
        .take(5 * 1024 * 1024 + 1)
        .read_to_end(&mut data)
        .ok()?;
    if data.len() > 5 * 1024 * 1024 || data.is_empty() {
        return None;
    }
    let _ = client;
    Some((data, header_mime))
}

fn mime_from_magic(data: &[u8]) -> String {
    if data.starts_with(b"\x89PNG") {
        "image/png".to_owned()
    } else if data.starts_with(b"\xff\xd8\xff") {
        "image/jpeg".to_owned()
    } else if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        "image/webp".to_owned()
    } else {
        String::new()
    }
}

fn download_and_convert_inner(
    req: &DownloadRequest,
    cancel: &AtomicBool,
    on_event: &dyn Fn(DownloadEvent),
) -> Result<PathBuf, AudioError> {
    let url = validate_http_url(&req.url)?;
    fs::create_dir_all(&req.output_dir)?;
    let partial_dir = req.output_dir.join(".svara-parts");
    fs::create_dir_all(&partial_dir)?;

    let sanitized = sanitize_filename(&req.suggested_file_name);
    let final_name = ensure_mp3_name(&sanitized);
    let part_path = partial_dir.join(part_file_name(&req.url, &final_name));

    let client = build_client()?;
    let headers = build_header_map(&req.headers);
    let part = download_to_part(&client, req, &url, &headers, &part_path, cancel, on_event)?;

    if cancel.load(Ordering::Relaxed) {
        return Err(AudioError::Cancelled);
    }

    let (artwork, mut artwork_mime) = if !req.artwork.is_empty() {
        (req.artwork.clone(), String::new())
    } else if let Some(art_url) = req.artwork_url.as_deref() {
        fetch_artwork(&client, art_url).unwrap_or_default()
    } else {
        (Vec::new(), String::new())
    };
    if artwork_mime.is_empty() {
        artwork_mime = mime_from_magic(&artwork);
    }
    let artwork_mime = if artwork_mime.starts_with("image/jpeg") {
        "image/jpeg".to_owned()
    } else if artwork_mime.starts_with("image/png") {
        "image/png".to_owned()
    } else if artwork_mime.starts_with("image/webp") {
        "image/webp".to_owned()
    } else {
        mime_from_magic(&artwork)
    };

    let bitrate = if req.bitrate_kbps == 0 {
        192
    } else {
        req.bitrate_kbps
    };
    let opts = TranscodeOptions {
        sample_rate: 44_100,
        bitrate_kbps: bitrate,
        title: req.title.clone(),
        artist: req.artist.clone(),
        album: req.album.clone(),
        artwork,
        artwork_mime,
    };

    let final_path = unique_mp3_path(&req.output_dir, &final_name);
    let conv_started = Cell::new(Instant::now());
    let last_pct = Cell::new(-1i32);
    on_event(DownloadEvent::Converting { percent: 0.0 });
    let conv_cb = |frac: f32| {
        let pct = (frac.clamp(0.0, 1.0) * 100.0) as i32;
        if (pct != last_pct.get() && conv_started.get().elapsed() >= Duration::from_millis(120)) || pct >= 100 {
            last_pct.set(pct);
            conv_started.set(Instant::now());
            on_event(DownloadEvent::Converting { percent: pct as f32 });
        }
    };

    let result = {
        let mut head = Vec::new();
        let mut f = fs::File::open(&part.part_path)?;
        (&mut f).take(64 * 1024).read_to_end(&mut head)?;
        if is_mp3_container(&head) {
            copy_mp3_with_tags(&part.part_path, &final_path, &opts, cancel, &conv_cb)
        } else {
            transcode_path(&part.part_path, &final_path, &opts, cancel, &conv_cb)
        }
    };

    match result {
        Ok(_) => {
            let _ = fs::remove_file(&part.part_path);
            let _ = fs::remove_dir(&partial_dir); // only removes if empty
            on_event(DownloadEvent::Converting { percent: 100.0 });
            Ok(final_path)
        }
        Err(AudioError::Cancelled) => {
            // Remove the half-written final output (transcode already cleaned it); keep download .part.
            Err(AudioError::Cancelled)
        }
        Err(e) => {
            // Keep downloaded part so transient errors can be retried quickly if desired.
            Err(e)
        }
    }
}

/// Download an audio URL (resuming partial data when available) and produce a tagged MP3.
pub fn download_and_convert(
    req: &DownloadRequest,
    cancel: &AtomicBool,
    on_event: &dyn Fn(DownloadEvent),
) -> Result<PathBuf, AudioError> {
    match download_and_convert_inner(req, cancel, on_event) {
        Ok(final_path) => {
            on_event(DownloadEvent::Completed {
                final_path: final_path.to_string_lossy().into_owned(),
            });
            Ok(final_path)
        }
        Err(e) => {
            if matches!(e, AudioError::Cancelled) {
                on_event(DownloadEvent::Cancelled);
            } else {
                on_event(DownloadEvent::Failed(e.to_string()));
            }
            Err(e)
        }
    }
}
