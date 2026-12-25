use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Instant, UNIX_EPOCH};

use walkdir::{DirEntry, WalkDir};

use crate::tags;
use crate::types::{now_unix, PlayRecord, ScanCandidate, ScanReport, Track};
use crate::CoreResult;

const MAX_SCAN_DEPTH: usize = 32;
const CANCEL_CHECK_INTERVAL: usize = 16;
const PROGRESS_INTERVAL: usize = 25;

/// Result of a filesystem scan: indexed tracks plus scan statistics.
#[derive(Debug, Clone, Default)]
pub struct ScanOutput {
    pub tracks: Vec<Track>,
    pub report: ScanReport,
}

/// Returns `true` only for names with a case-insensitive `.mp3` extension
/// (rejects `.mp3.tmp`, `.m4a`, bare `mp3`, etc.).
pub fn is_mp3_file_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("mp3"))
}

fn is_android_skip_dir(entry: &DirEntry) -> bool {
    let name = entry.file_name().to_string_lossy();
    let is_data_or_obb = name.eq_ignore_ascii_case("data") || name.eq_ignore_ascii_case("obb");
    if !is_data_or_obb {
        return false;
    }
    entry
        .path()
        .parent()
        .and_then(|p| p.file_name())
        .is_some_and(|parent| parent.to_string_lossy().eq_ignore_ascii_case("android"))
}

fn should_visit_entry(entry: &DirEntry) -> bool {
    if !entry.file_type().is_dir() {
        return true;
    }
    // Never filter out the root itself even if its folder name starts with a dot.
    if entry.depth() == 0 {
        return true;
    }
    let name = entry.file_name().to_string_lossy();
    if name.starts_with('.') {
        return false;
    }
    if is_android_skip_dir(entry) {
        return false;
    }
    // Skip directories carrying a .nomedia marker file.
    if entry.path().join(".nomedia").exists() {
        return false;
    }
    true
}

fn system_time_unix(secs: std::io::Result<std::time::SystemTime>) -> i64 {
    secs.ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Recursively scans `roots` for `.mp3` files longer than 1 minute.
///
/// Hidden dot-directories (except roots themselves), `.git`, `.nomedia` directories, and
/// `Android/data` / `Android/obb` directories are skipped. `cancel` is polled frequently and
/// partial results are returned if cancellation is requested.
pub fn scan_filesystem<F: Fn(usize, usize)>(
    roots: &[PathBuf],
    cancel: &AtomicBool,
    progress: F,
) -> ScanOutput {
    let start = Instant::now();
    let mut tracks = Vec::new();
    let mut report = ScanReport::default();

    'outer: for root in roots {
        let walker = WalkDir::new(root)
            .max_depth(MAX_SCAN_DEPTH)
            .follow_links(false)
            .into_iter()
            .filter_entry(should_visit_entry);

        for entry in walker {
            if report.candidates_seen % CANCEL_CHECK_INTERVAL == 0 && cancel.load(Ordering::Relaxed)
            {
                break 'outer;
            }
            let entry = match entry {
                Ok(e) => e,
                Err(_) => continue,
            };
            if !entry.file_type().is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy();
            if !is_mp3_file_name(&name) {
                report.non_mp3_skipped += 1;
                continue;
            }

            report.candidates_seen += 1;
            let canonical =
                fs::canonicalize(entry.path()).unwrap_or_else(|_| entry.path().to_path_buf());
            let path_string = canonical.to_string_lossy().into_owned();

            let (size_bytes, date_added_unix, date_modified_unix) = match entry.metadata() {
                Ok(md) => {
                    let modified = system_time_unix(md.modified());
                    let added = match md.created() {
                        Ok(created) => system_time_unix(Ok(created)),
                        Err(_) => modified,
                    };
                    (md.len(), added, modified)
                }
                Err(_) => (0, 0, 0),
            };

            let candidate = ScanCandidate {
                uri: path_string.clone(),
                path: path_string,
                size_bytes,
                duration_hint_ms: 0,
                date_added_unix,
                date_modified_unix,
            };

            match candidate_to_track(&candidate) {
                Ok(Some(track)) => tracks.push(track),
                Ok(None) => report.short_skipped += 1,
                Err(_) => report.metadata_errors += 1,
            }

            if report.candidates_seen % PROGRESS_INTERVAL == 0 {
                progress(report.candidates_seen, tracks.len());
            }
        }

        if cancel.load(Ordering::Relaxed) {
            break 'outer;
        }
    }

    report.tracks_indexed = tracks.len();
    report.elapsed_ms = start.elapsed().as_millis() as u64;
    progress(report.candidates_seen, tracks.len());

    ScanOutput { tracks, report }
}

/// Opens `c.path` from the local filesystem and converts it into a `Track` if eligible.
pub fn candidate_to_track(c: &ScanCandidate) -> CoreResult<Option<Track>> {
    candidate_to_track_with_reader(c, || {
        let file = fs::File::open(&c.path)?;
        Ok(Box::new(file) as Box<dyn tags::ReadSeek>)
    })
}

/// Converts a `ScanCandidate` into a `Track` using a caller-supplied seekable reader.
///
/// This supports Android MediaStore `content://` items where `c.path` is not a local file.
/// `duration_hint_ms` (from MediaStore, which is exact) takes precedence over lofty's header
/// estimate when non-zero; otherwise lofty's tag duration is used. Tracks with final duration
/// `<= DEFAULT_MIN_DURATION_MS` (strictly greater than 60s required) return `Ok(None)`.
pub fn candidate_to_track_with_reader<F>(c: &ScanCandidate, open: F) -> CoreResult<Option<Track>>
where
    F: FnOnce() -> CoreResult<Box<dyn tags::ReadSeek>>,
{
    let reader = open()?;
    let info = tags::read_mp3_reader(reader)?;

    let duration_ms = if c.duration_hint_ms > 0 {
        c.duration_hint_ms
    } else {
        info.duration_ms
    };
    if duration_ms <= crate::DEFAULT_MIN_DURATION_MS {
        return Ok(None);
    }

    let now = now_unix();
    let mut sources = BTreeMap::new();
    if info.tag_plays > 0 {
        sources.insert(
            crate::source_keys::TAGS.to_string(),
            tags::tag_info_to_source_count(&info, now),
        );
    }

    let file_name = extract_file_name(c);
    let title = if info.title.trim().is_empty() {
        Path::new(&file_name)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| file_name.clone())
    } else {
        info.title.clone()
    };

    let id_source = if c.path.is_empty() { &c.uri } else { &c.path };
    let content_hash = if !c.path.is_empty() && Path::new(&c.path).is_file() {
        crate::matcher::compute_content_hash(Path::new(&c.path))
    } else {
        None
    };

    Ok(Some(Track {
        id: crate::matcher::stable_track_id(id_source),
        uri: c.uri.clone(),
        path: c.path.clone(),
        file_name,
        size_bytes: c.size_bytes,
        title,
        artist: info.artist,
        album: info.album,
        duration_ms,
        date_added_unix: if c.date_added_unix == 0 {
            now
        } else {
            c.date_added_unix
        },
        date_modified_unix: c.date_modified_unix,
        play: PlayRecord {
            local_plays: 0,
            sources,
        },
        last_played_unix: None,
        has_artwork: info.has_artwork,
        content_hash,
        present: true,
    }))
}

fn extract_file_name(c: &ScanCandidate) -> String {
    if !c.path.is_empty() {
        if let Some(name) = Path::new(&c.path).file_name() {
            return name.to_string_lossy().into_owned();
        }
    }
    c.uri
        .rsplit('/')
        .next()
        .unwrap_or(&c.uri)
        .split('?')
        .next()
        .unwrap_or(&c.uri)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tags::tests::make_test_mp3;
    use lofty::file::TaggedFileExt;
    use lofty::tag::{Accessor, TagExt};
    use std::io::Cursor;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;
    use tempfile::TempDir;

    #[test]
    fn mp3_extension_checks() {
        assert!(is_mp3_file_name("song.mp3"));
        assert!(is_mp3_file_name("SONG.MP3"));
        assert!(is_mp3_file_name("Song.Mp3"));
        assert!(!is_mp3_file_name("song.mp3.tmp"));
        assert!(!is_mp3_file_name("song.m4a"));
        assert!(!is_mp3_file_name("song.mp3.part"));
        assert!(!is_mp3_file_name("mp3"));
        assert!(!is_mp3_file_name(".mp3"));
    }

    #[test]
    fn duration_boundary_is_strictly_over_60s() {
        let mut track = Track {
            id: "t1".into(),
            uri: "t1".into(),
            path: String::new(),
            file_name: "t1.mp3".into(),
            size_bytes: 1,
            title: "t".into(),
            artist: String::new(),
            album: String::new(),
            duration_ms: 60_000,
            date_added_unix: 0,
            date_modified_unix: 0,
            play: PlayRecord::default(),
            last_played_unix: None,
            has_artwork: false,
            content_hash: None,
            present: true,
        };
        assert!(!track.passes_duration(crate::DEFAULT_MIN_DURATION_MS));
        track.duration_ms = 60_001;
        assert!(track.passes_duration(crate::DEFAULT_MIN_DURATION_MS));
    }

    #[test]
    fn candidate_duration_and_reader_paths() {
        let dir = TempDir::new().unwrap();
        let short_path = make_test_mp3(dir.path(), "short.mp3", 2, "");
        let long_path = make_test_mp3(dir.path(), "long.mp3", 61, "Long Song");

        let short_cand = ScanCandidate {
            uri: short_path.to_string_lossy().into_owned(),
            path: short_path.to_string_lossy().into_owned(),
            size_bytes: fs::metadata(&short_path).unwrap().len(),
            duration_hint_ms: 0,
            date_added_unix: 0,
            date_modified_unix: 0,
        };
        assert!(candidate_to_track(&short_cand).unwrap().is_none());

        let long_cand = ScanCandidate {
            uri: long_path.to_string_lossy().into_owned(),
            path: long_path.to_string_lossy().into_owned(),
            size_bytes: fs::metadata(&long_path).unwrap().len(),
            duration_hint_ms: 0,
            date_added_unix: 0,
            date_modified_unix: 0,
        };
        let track = candidate_to_track(&long_cand)
            .unwrap()
            .expect("61s included");
        assert!(
            track.duration_ms > 60_000,
            "duration_ms={}",
            track.duration_ms
        );
        assert_eq!(track.title, "Long Song");
        assert_eq!(track.artist, "Svara Artist");
        assert!(track.passes_duration(crate::DEFAULT_MIN_DURATION_MS));
        assert!(track.content_hash.is_some());
        assert!(track.play.sources.get(crate::source_keys::TAGS).is_none());
        assert!(track.date_added_unix > 0);

        // Title fallback to file stem when tag title is missing.
        let dir2 = TempDir::new().unwrap();
        let untitled = make_test_mp3(dir2.path(), "my_favorite_track.mp3", 61, "");
        // Strip TIT2 via lofty to test empty-title fallback robustly.
        {
            let file = fs::File::open(&untitled).unwrap();
            let mut tagged = lofty::probe::Probe::new(file)
                .guess_file_type()
                .unwrap()
                .read()
                .unwrap();
            let tag = tagged.primary_tag_mut().unwrap();
            tag.set_title(String::new());
            tag.save_to_path(&untitled, lofty::config::WriteOptions::default())
                .unwrap();
        }
        let untitled_cand = ScanCandidate {
            uri: untitled.to_string_lossy().into_owned(),
            path: untitled.to_string_lossy().into_owned(),
            size_bytes: 1,
            duration_hint_ms: 0,
            date_added_unix: 123,
            date_modified_unix: 456,
        };
        let t = candidate_to_track(&untitled_cand).unwrap().unwrap();
        assert_eq!(t.title, "my_favorite_track");
        assert_eq!(t.date_added_unix, 123);
        assert_eq!(t.date_modified_unix, 456);

        // Reader-only path (like Android content://) with MediaStore duration hint.
        let bytes = fs::read(&short_path).unwrap();
        let media_cand = ScanCandidate {
            uri: "content://media/external/audio/media/42".into(),
            path: String::new(),
            size_bytes: bytes.len() as u64,
            duration_hint_ms: 125_000,
            date_added_unix: 0,
            date_modified_unix: 0,
        };
        let t = candidate_to_track_with_reader(&media_cand, || {
            Ok(Box::new(Cursor::new(bytes.clone())))
        })
        .unwrap()
        .expect("hint > 60s included even if tag says 2s");
        assert_eq!(t.duration_ms, 125_000);
        assert_eq!(t.file_name, "42");
        assert_eq!(t.title, "42");
        assert_eq!(t.content_hash, None);
        assert_eq!(t.date_added_unix, now_unix());
        assert_eq!(t.id, crate::matcher::stable_track_id(&t.uri));

        // Exact hint <= 60s excludes even when tag duration is longer.
        let long_bytes = fs::read(&long_path).unwrap();
        let mut exact_short = media_cand.clone();
        exact_short.duration_hint_ms = 60_000;
        let out = candidate_to_track_with_reader(&exact_short, || {
            Ok(Box::new(Cursor::new(long_bytes.clone())))
        })
        .unwrap();
        assert!(out.is_none());

        // Missing file returns Err rather than panicking or returning Ok(None).
        let missing = ScanCandidate {
            uri: "/nonexistent/file.mp3".into(),
            path: "/nonexistent/file.mp3".into(),
            size_bytes: 0,
            duration_hint_ms: 0,
            date_added_unix: 0,
            date_modified_unix: 0,
        };
        assert!(candidate_to_track(&missing).is_err());
    }

    #[test]
    fn scan_filesystem_filters_directories_and_handles_corrupt_files() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();

        let good = make_test_mp3(root, "good.mp3", 61, "Good Track");
        let short = make_test_mp3(root, "short.mp3", 2, "Short Track");

        // Non-MP3 files ignored (counted as non_mp3_skipped).
        fs::write(root.join("notes.txt"), b"hello").unwrap();
        fs::write(root.join("partial.mp3.tmp"), b"partial").unwrap();

        // Corrupt MP3: random non-MP3 bytes.
        fs::write(
            root.join("broken.mp3"),
            b"this is definitely not mpeg audio frame data....",
        )
        .unwrap();

        // Skipped directories.
        fs::create_dir_all(root.join(".hidden")).unwrap();
        fs::copy(&good, root.join(".hidden/hidden.mp3")).unwrap();

        fs::create_dir_all(root.join("nomedia_sub")).unwrap();
        fs::write(root.join("nomedia_sub/.nomedia"), b"").unwrap();
        fs::copy(&good, root.join("nomedia_sub/inside.mp3")).unwrap();

        fs::create_dir_all(root.join("Android/data")).unwrap();
        fs::copy(&good, root.join("Android/data/app.mp3")).unwrap();

        fs::create_dir_all(root.join("Android/obb")).unwrap();
        fs::copy(&good, root.join("Android/obb/app.mp3")).unwrap();

        fs::create_dir_all(root.join(".git")).unwrap();
        fs::copy(&good, root.join(".git/blob.mp3")).unwrap();

        let progress_calls = Arc::new(AtomicUsize::new(0));
        let pc = Arc::clone(&progress_calls);
        let out = scan_filesystem(
            &[root.to_path_buf()],
            &AtomicBool::new(false),
            move |_, _| {
                pc.fetch_add(1, Ordering::Relaxed);
            },
        );

        assert_eq!(
            out.tracks.len(),
            1,
            "only good.mp3 should be indexed: {out:?}"
        );
        assert_eq!(out.report.tracks_indexed, 1);
        assert_eq!(out.report.candidates_seen, 3, "good, short, broken");
        assert_eq!(out.report.short_skipped, 1);
        // Corrupt file is either rejected as metadata error or yields 0 duration (short).
        assert!(
            out.report.metadata_errors >= 1 || out.report.short_skipped >= 2,
            "broken.mp3 must be accounted for: {:?}",
            out.report
        );
        assert!(
            out.report.non_mp3_skipped >= 2,
            "non_mp3_skipped={}",
            out.report.non_mp3_skipped
        );
        assert_eq!(out.tracks[0].title, "Good Track");
        assert_eq!(
            PathBuf::from(&out.tracks[0].path),
            fs::canonicalize(&good).unwrap()
        );
        let _ = short;
        assert!(progress_calls.load(Ordering::Relaxed) >= 1);
        assert!(out.report.elapsed_ms < 60_000);
    }

    #[test]
    fn cancellation_returns_partial_results_without_hanging() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let base = make_test_mp3(root, "base.mp3", 61, "Base");
        let total = 48;
        for i in 0..total {
            fs::hard_link(&base, root.join(format!("track_{i:03}.mp3"))).unwrap();
        }

        // Pre-cancelled: immediate return, no tracks.
        let pre_cancelled = AtomicBool::new(true);
        let start = Instant::now();
        let out = scan_filesystem(&[root.to_path_buf()], &pre_cancelled, |_, _| {});
        assert_eq!(out.tracks.len(), 0);
        assert!(start.elapsed().as_millis() < 2000);

        // Cancel from the progress callback after some tracks are indexed.
        let cancel = AtomicBool::new(false);
        let start = Instant::now();
        let out = scan_filesystem(&[root.to_path_buf()], &cancel, |seen, _| {
            if seen >= 25 {
                cancel.store(true, Ordering::Relaxed);
            }
        });
        assert!(
            out.tracks.len() < total + 1,
            "cancelled scan should not index everything"
        );
        assert!(out.report.candidates_seen < total + 1);
        assert!(start.elapsed().as_millis() < 10_000);

        // Also verify embedded PCNT imported from tags lands in PlayRecord.sources["tags"].
        let tagged_mp3 = root.join("counted.mp3");
        fs::copy(&base, &tagged_mp3).unwrap();
        crate::tags::write_play_count_path(&tagged_mp3, 1234).unwrap();
        let c = ScanCandidate {
            uri: tagged_mp3.to_string_lossy().into_owned(),
            path: tagged_mp3.to_string_lossy().into_owned(),
            size_bytes: fs::metadata(&tagged_mp3).unwrap().len(),
            duration_hint_ms: 0,
            date_added_unix: 0,
            date_modified_unix: 0,
        };
        let t = candidate_to_track(&c).unwrap().unwrap();
        let tag_source = t.play.sources.get(crate::source_keys::TAGS).unwrap();
        assert_eq!(tag_source.count, 1234);
        assert_eq!(tag_source.last_played_unix, None);
        assert!(tag_source.enabled);
    }
}
