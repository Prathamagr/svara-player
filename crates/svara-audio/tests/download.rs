//! Downloader tests: HTTP fetch, resume via `Range`, tag application and URL/filename hygiene.

mod common;

use common::{decode_file, read_tags, wav_bytes};
use std::cell::RefCell;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use svara_audio::{
    download_and_convert, sanitize_filename, AudioError, DownloadEvent, DownloadRequest,
};
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Tiny single-threaded HTTP server
// ---------------------------------------------------------------------------

struct TestServer {
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl TestServer {
    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn read_request_head(stream: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    // Read until the blank line terminating the header block.
    while stream.read(&mut byte).unwrap_or(0) == 1 {
        buf.push(byte[0]);
        if buf.len() >= 4 && &buf[buf.len() - 4..] == b"\r\n\r\n" {
            break;
        }
        if buf.len() > 64 * 1024 {
            break;
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// Parse `Range: bytes=<n>-` out of a raw request head.
fn parse_range_start(head: &str) -> Option<u64> {
    for line in head.lines() {
        let lower = line.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("range:") {
            let rest = rest.trim();
            let rest = rest.strip_prefix("bytes=")?;
            let start = rest.split('-').next()?;
            return start.trim().parse::<u64>().ok();
        }
    }
    None
}

fn respond(mut stream: TcpStream, body: &[u8], head: &str, support_range: bool, chunk: usize) {
    let mut start = 0usize;
    let mut partial = false;
    if support_range {
        if let Some(n) = parse_range_start(head) {
            let n = n as usize;
            if n < body.len() {
                start = n;
                partial = true;
            }
        }
    }
    let slice = &body[start..];
    let header = if partial {
        format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\n\
             Content-Range: bytes {}-{}/{}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
            slice.len(),
            start,
            body.len() - 1,
            body.len()
        )
    } else {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\n\
             Accept-Ranges: bytes\r\nConnection: close\r\n\r\n",
            slice.len()
        )
    };
    if stream.write_all(header.as_bytes()).is_err() {
        return;
    }
    // Dribble the body out so the client emits multiple progress events and can cancel midway.
    for part in slice.chunks(chunk.max(1)) {
        if stream.write_all(part).is_err() {
            return;
        }
        let _ = stream.flush();
        thread::sleep(Duration::from_millis(1));
    }
}

fn spawn_server(body: Vec<u8>, support_range: bool, chunk: usize) -> TestServer {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));

    let reqs = requests.clone();
    let stop_flag = stop.clone();
    let handle = thread::spawn(move || {
        while !stop_flag.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let head = read_request_head(&mut stream);
                    reqs.lock().unwrap().push(head.clone());
                    respond(stream, &body, &head, support_range, chunk);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    TestServer {
        addr,
        requests,
        stop,
        handle: Some(handle),
    }
}

fn request(url: &str, dir: &TempDir, name: &str) -> DownloadRequest {
    DownloadRequest {
        url: url.to_owned(),
        output_dir: dir.path().to_path_buf(),
        suggested_file_name: name.to_owned(),
        title: "DL Title".to_owned(),
        artist: "DL Artist".to_owned(),
        album: "DL Album".to_owned(),
        artwork_url: None,
        artwork: Vec::new(),
        bitrate_kbps: 192,
        headers: vec![("X-Test".to_owned(), "1".to_owned())],
    }
}

fn part_dir_files(dir: &TempDir) -> Vec<PathBuf> {
    let parts = dir.path().join(".svara-parts");
    match std::fs::read_dir(&parts) {
        Ok(rd) => rd
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().map(|x| x == "part").unwrap_or(false))
            .collect(),
        Err(_) => Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn download_wav_converts_to_tagged_mp3() {
    let body = wav_bytes(44_100, 2, 2.0, 440.0);
    let srv = spawn_server(body, true, 16 * 1024);
    let dir = TempDir::new().unwrap();

    let req = request(&srv.url("/song.wav"), &dir, "song");
    let cancel = AtomicBool::new(false);
    let events: RefCell<Vec<DownloadEvent>> = RefCell::new(Vec::new());
    let cb = |e: DownloadEvent| events.borrow_mut().push(e);

    let out = download_and_convert(&req, &cancel, &cb).expect("download ok");
    let events = events.into_inner();

    // Event stream.
    assert!(
        matches!(events.first(), Some(DownloadEvent::Started { .. })),
        "first event should be Started, got {:?}",
        events.first()
    );
    let progress = events
        .iter()
        .filter(|e| matches!(e, DownloadEvent::Progress { .. }))
        .count();
    assert!(progress >= 1, "no Progress events: {events:?}");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, DownloadEvent::Converting { .. })),
        "no Converting events: {events:?}"
    );
    assert!(
        matches!(events.last(), Some(DownloadEvent::Completed { .. })),
        "last event should be Completed, got {:?}",
        events.last()
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, DownloadEvent::Failed(_) | DownloadEvent::Cancelled)),
        "unexpected failure event: {events:?}"
    );
    match events.last().unwrap() {
        DownloadEvent::Completed { final_path } => {
            assert_eq!(PathBuf::from(final_path), out);
        }
        _ => unreachable!(),
    }

    // Output file.
    assert!(out.exists(), "output missing: {}", out.display());
    assert_eq!(out.file_name().unwrap().to_string_lossy(), "song.mp3");
    let bytes = std::fs::read(&out).unwrap();
    assert!(bytes.len() > 20 * 1024, "output too small: {}", bytes.len());
    assert!(bytes.starts_with(b"ID3"), "no ID3 tag written");

    // Decodes to ~2s stereo.
    let decoded = decode_file(&out, "mp3");
    assert_eq!(decoded.channels, 2);
    assert_eq!(decoded.sample_rate, 44_100);
    assert!(decoded.nonzero_count() > decoded.samples.len() / 2);
    let dur = decoded.duration_ms();
    assert!((1_600..=2_400).contains(&dur), "duration {dur}ms");

    // Tags.
    let tags = read_tags(&out);
    assert_eq!(tags.title.as_deref(), Some("DL Title"));
    assert_eq!(tags.artist.as_deref(), Some("DL Artist"));
    assert_eq!(tags.album.as_deref(), Some("DL Album"));

    // The .part file is cleaned up on success.
    assert!(
        part_dir_files(&dir).is_empty(),
        "part file left behind: {:?}",
        part_dir_files(&dir)
    );

    // A second download of the same name must not clobber the first.
    let out2 = download_and_convert(&req, &cancel, &|_| {}).expect("second download ok");
    assert_ne!(out2, out);
    assert_eq!(
        out2.file_name().unwrap().to_string_lossy(),
        "song (2).mp3"
    );
    assert!(out.exists() && out2.exists());
}

#[test]
fn download_replaces_source_extension_with_mp3() {
    let body = wav_bytes(44_100, 2, 1.2, 440.0);
    let srv = spawn_server(body, true, 16 * 1024);
    let dir = TempDir::new().unwrap();

    // `suggested_file_name` carries the source container extension.
    let req = request(&srv.url("/track.wav"), &dir, "My Track.wav");
    let cancel = AtomicBool::new(false);
    let out = download_and_convert(&req, &cancel, &|_| {}).expect("download ok");
    assert_eq!(
        out.file_name().unwrap().to_string_lossy(),
        "My Track.mp3",
        "source extension should be replaced, not appended"
    );
    assert!(out.exists());
    let decoded = decode_file(&out, "mp3");
    assert_eq!(decoded.channels, 2);
    assert!(decoded.duration_ms() >= 900);
}

#[test]
fn download_resumes_with_range_header() {
    let body = wav_bytes(44_100, 2, 2.0, 330.0);
    let total_len = body.len();
    let srv = spawn_server(body, true, 8 * 1024);
    let dir = TempDir::new().unwrap();

    let req = request(&srv.url("/resume.wav"), &dir, "resume");

    // First attempt: cancel as soon as any progress is reported.
    let cancel = AtomicBool::new(false);
    let first_events: RefCell<Vec<DownloadEvent>> = RefCell::new(Vec::new());
    let cb = |e: DownloadEvent| {
        if let DownloadEvent::Progress {
            downloaded_bytes, ..
        } = &e
        {
            if *downloaded_bytes > 0 {
                cancel.store(true, Ordering::SeqCst);
            }
        }
        first_events.borrow_mut().push(e);
    };
    let err = download_and_convert(&req, &cancel, &cb).unwrap_err();
    assert!(matches!(err, AudioError::Cancelled), "got {err:?}");
    assert!(
        first_events
            .borrow()
            .iter()
            .any(|e| matches!(e, DownloadEvent::Cancelled)),
        "no Cancelled event: {:?}",
        first_events.borrow()
    );
    assert!(
        !first_events
            .borrow()
            .iter()
            .any(|e| matches!(e, DownloadEvent::Completed { .. })),
        "completed despite cancellation"
    );

    // The partial download must be preserved.
    let parts = part_dir_files(&dir);
    assert_eq!(parts.len(), 1, "expected one .part file, got {parts:?}");
    let partial_len = std::fs::metadata(&parts[0]).unwrap().len();
    assert!(
        partial_len > 0 && (partial_len as usize) < total_len,
        "partial size {partial_len} of {total_len} is not a partial download"
    );
    assert!(!dir.path().join("resume.mp3").exists());

    // Second attempt resumes from the partial byte count.
    let cancel2 = AtomicBool::new(false);
    let second_events: RefCell<Vec<DownloadEvent>> = RefCell::new(Vec::new());
    let cb2 = |e: DownloadEvent| second_events.borrow_mut().push(e);
    let out = download_and_convert(&req, &cancel2, &cb2).expect("resumed download ok");

    // The server must have seen a Range request starting at the partial length.
    let reqs = srv.requests();
    assert!(reqs.len() >= 2, "expected 2 requests, got {}", reqs.len());
    let expected_range = format!("range: bytes={partial_len}-");
    assert!(
        reqs.iter().any(|r| r.to_ascii_lowercase().contains(&expected_range)),
        "no Range header matching {expected_range:?} in {reqs:#?}"
    );
    // ... and the resume must be reported to the caller.
    assert!(
        second_events.borrow().iter().any(|e| matches!(
            e,
            DownloadEvent::Started {
                resumed_from,
                ..
            } if *resumed_from == partial_len
        )),
        "Started{{resumed_from}} not {partial_len}: {:?}",
        second_events.borrow()
    );

    // Result is a complete, valid, tagged MP3.
    let bytes = std::fs::read(&out).unwrap();
    assert!(bytes.len() > 20 * 1024, "output too small: {}", bytes.len());
    let decoded = decode_file(&out, "mp3");
    assert_eq!(decoded.channels, 2);
    let dur = decoded.duration_ms();
    assert!((1_600..=2_400).contains(&dur), "duration {dur}ms");
    let tags = read_tags(&out);
    assert_eq!(tags.title.as_deref(), Some("DL Title"));
    assert_eq!(tags.artist.as_deref(), Some("DL Artist"));
    assert!(
        part_dir_files(&dir).is_empty(),
        "part file left behind after resume"
    );
}

#[test]
fn download_falls_back_when_server_ignores_range() {
    let body = wav_bytes(44_100, 2, 1.5, 500.0);
    // Server always answers 200 with the whole body, ignoring any Range header.
    let srv = spawn_server(body, false, 8 * 1024);
    let dir = TempDir::new().unwrap();

    let req = request(&srv.url("/norange.wav"), &dir, "norange");
    let cancel = AtomicBool::new(false);
    let err = download_and_convert(&req, &cancel, &|e| {
        if let DownloadEvent::Progress {
            downloaded_bytes, ..
        } = &e
        {
            if *downloaded_bytes > 0 {
                cancel.store(true, Ordering::SeqCst);
            }
        }
    })
    .unwrap_err();
    assert!(matches!(err, AudioError::Cancelled), "got {err:?}");

    let partial_len = std::fs::metadata(&part_dir_files(&dir)[0]).unwrap().len();
    assert!(partial_len > 0);

    // Second attempt sends a Range header, gets 200, and must restart from byte 0 cleanly.
    let cancel2 = AtomicBool::new(false);
    let out = download_and_convert(&req, &cancel2, &|_| {}).expect("fallback download ok");
    let reqs = srv.requests();
    assert!(
        reqs.iter()
            .any(|r| r.to_ascii_lowercase().contains(&format!("range: bytes={partial_len}-"))),
        "no Range header sent: {reqs:#?}"
    );

    let decoded = decode_file(&out, "mp3");
    assert_eq!(decoded.channels, 2);
    assert!(decoded.nonzero_count() > decoded.samples.len() / 2);
    let dur = decoded.duration_ms();
    assert!(
        (1_100..=1_900).contains(&dur),
        "duration {dur}ms (body was probably concatenated instead of restarted)"
    );
    let tags = read_tags(&out);
    assert_eq!(tags.title.as_deref(), Some("DL Title"));
}

#[test]
fn invalid_urls_are_rejected_without_network_or_disk_side_effects() {
    let dir = TempDir::new().unwrap();
    let out_dir = dir.path().join("should-not-exist");
    let cancel = AtomicBool::new(false);

    for url in [
        "file:///etc/passwd",
        "javascript:alert(1)",
        "ftp://example.com/song.mp3",
        "data:audio/wav;base64,AAAA",
        "not a url",
        "",
    ] {
        let mut req = request(url, &dir, "evil");
        req.output_dir = out_dir.clone();
        let events: RefCell<Vec<DownloadEvent>> = RefCell::new(Vec::new());
        let err = download_and_convert(&req, &cancel, &|e| events.borrow_mut().push(e))
            .expect_err("URL must be rejected");
        assert!(
            matches!(err, AudioError::InvalidUrl(_)),
            "url {url:?} produced {err:?}"
        );
        assert!(
            events
                .borrow()
                .iter()
                .any(|e| matches!(e, DownloadEvent::Failed(_))),
            "no Failed event for {url:?}"
        );
        assert!(
            !events
                .borrow()
                .iter()
                .any(|e| matches!(e, DownloadEvent::Started { .. })),
            "network call attempted for {url:?}"
        );
    }
    assert!(
        !out_dir.exists(),
        "output dir was created for an invalid URL"
    );
}

#[test]
fn sanitize_filename_strips_paths_and_traversal() {
    let s = sanitize_filename("../../evil name?.mp3");
    assert!(!s.contains('/'), "{s}");
    assert!(!s.contains('\\'), "{s}");
    assert!(!s.contains(".."), "{s}");
    assert!(s.ends_with(".mp3"), "{s}");
    assert!(s.contains("evil"), "{s}");

    // Empty / separator-only input falls back.
    assert_eq!(sanitize_filename(""), "audio");
    assert_eq!(sanitize_filename("/"), "audio");
    assert_eq!(sanitize_filename("   "), "audio");
    assert_eq!(sanitize_filename("..."), "_");

    // Only the final path component is kept.
    assert_eq!(sanitize_filename("a/b/c.mp3"), "c.mp3");
    assert_eq!(sanitize_filename(r"C:\Music\track.mp3"), "track.mp3");
    assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");

    // Control characters are replaced, not passed through.
    let s = sanitize_filename("bad\u{0}name\n.mp3");
    assert!(!s.contains('\u{0}') && !s.contains('\n'), "{s:?}");

    // Length is capped and trailing dots/spaces trimmed.
    let long = format!("{}.mp3", "x".repeat(300));
    let s = sanitize_filename(&long);
    assert!(s.chars().count() <= 100, "len {}", s.chars().count());
    assert!(!s.ends_with(' ') && !s.ends_with('.'));

    // No traversal escapes remain even after aggressive `..` expansion.
    for evil in ["..", "....", "a/../../b", "..%2f..%2fx"] {
        let s = sanitize_filename(evil);
        assert!(!s.contains('/'), "{evil:?} -> {s:?}");
        assert!(!s.contains(".."), "{evil:?} -> {s:?}");
        assert!(!s.is_empty());
    }
}
