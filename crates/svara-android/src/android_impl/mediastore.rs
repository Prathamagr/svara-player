//! Android platform I/O: MediaStore scanning, SAF/content URI reads, Xiaomi provider access,
//! artwork thumbnails and MediaStore insertion of finished downloads.

use crate::android_impl::state::{JAVA_VM};
use jni::objects::{GlobalRef, JByteArray, JObject, JString, JValue};
use jni::sys::jint;
use jni::{JNIEnv, JavaVM};
use serde::Deserialize;
use std::fs::File;
use std::os::unix::io::FromRawFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use svara_core::scanner::{candidate_to_track_with_reader, is_mp3_file_name};
use svara_core::types::{ScanCandidate, ScanReport, Track};
use svara_core::{tags, CoreError, CoreResult};

const TOOLS: &str = "dev/svara/player/bridge/AndroidTools";

fn with_env<R>(f: impl FnOnce(&mut JNIEnv) -> jni::errors::Result<R>) -> Result<R, String> {
    let vm: &JavaVM = JAVA_VM.get().ok_or_else(|| "JVM not initialised".to_string())?;
    let mut guard = vm.attach_current_thread().map_err(|e| e.to_string())?;
    let env: &mut JNIEnv = &mut guard;
    let pushed = env.push_local_frame(32).is_ok();
    if !pushed {
        let _ = env.exception_clear();
    }
    let res = f(env).map_err(|e| e.to_string());
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_clear();
    }
    if pushed {
        unsafe {
            let _ = env.pop_local_frame(&JObject::null());
        }
    }
    res
}

fn call_ctx_string(ctx: &GlobalRef, method: &str) -> Result<String, String> {
    with_env(|env| {
        let v = env.call_static_method(
            TOOLS,
            method,
            "(Landroid/content/Context;)Ljava/lang/String;",
            &[JValue::Object(ctx.as_obj())],
        )?;
        let obj = v.l()?;
        let js: JString = obj.into();
        let s: String = env.get_string(&js)?.into();
        Ok(s)
    })
}

#[derive(Debug, Clone, Deserialize, Default)]
struct MediaRow {
    #[serde(default)]
    id: i64,
    #[serde(default)]
    uri: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    file_name: String,
    #[serde(default)]
    duration_ms: u64,
    #[serde(default)]
    size_bytes: u64,
    #[serde(default)]
    date_added: i64,
    #[serde(default)]
    date_modified: i64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    artist: String,
    #[serde(default)]
    album: String,
}

pub fn query_audio_rows(ctx: &GlobalRef) -> Result<Vec<MediaRow>, String> {
    let text = call_ctx_string(ctx, "queryAudioJson")?;
    if text.trim_start().starts_with('{') {
        return Err(text);
    }
    let rows: Vec<MediaRow> = serde_json::from_str(&text).map_err(|e| format!("MediaStore JSON: {e}"))?;
    Ok(rows)
}

/// Opens a `content://` URI read-only and returns the detached file descriptor.
pub fn open_content_fd(ctx: &GlobalRef, uri: &str) -> Result<i32, String> {
    with_env(|env| {
        let juri = env.new_string(uri)?;
        let v = env.call_static_method(
            TOOLS,
            "openContentFd",
            "(Landroid/content/Context;Ljava/lang/String;)I",
            &[JValue::Object(ctx.as_obj()), JValue::Object(&juri)],
        )?;
        Ok(v.i()?)
    })
}

fn open_track_reader(ctx: &GlobalRef, c: &ScanCandidate) -> CoreResult<Box<dyn tags::ReadSeek>> {
    if !c.path.is_empty() {
        if let Ok(f) = File::open(&c.path) {
            return Ok(Box::new(f));
        }
    }
    if c.uri.starts_with("content://") {
        let fd = open_content_fd(ctx, &c.uri)
            .map_err(|e| CoreError::Io(std::io::Error::new(std::io::ErrorKind::NotFound, e)))?;
        if fd < 0 {
            return Err(CoreError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "content fd unavailable",
            )));
        }
        let f = unsafe { File::from_raw_fd(fd) };
        return Ok(Box::new(f));
    }
    if !c.uri.is_empty() {
        let f = File::open(&c.uri)?;
        return Ok(Box::new(f));
    }
    Err(CoreError::Io(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "track has no readable source",
    )))
}

/// Scans MediaStore audio rows and turns them into library tracks.
pub fn scan_media_store(
    ctx: &GlobalRef,
    cancel: &AtomicBool,
    progress: &dyn Fn(usize, usize),
) -> Result<(Vec<Track>, ScanReport), String> {
    let rows = query_audio_rows(ctx)?;
    let mut tracks: Vec<Track> = Vec::new();
    let mut report = ScanReport::default();

    for (i, row) in rows.into_iter().enumerate() {
        if i % 16 == 0 && cancel.load(Ordering::Relaxed) {
            break;
        }
        let name = if row.file_name.is_empty() {
            Path::new(&row.path)
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default()
        } else {
            row.file_name.clone()
        };
        if !is_mp3_file_name(&name) {
            report.non_mp3_skipped += 1;
            continue;
        }
        if row.uri.is_empty() && row.path.is_empty() {
            continue;
        }
        report.candidates_seen += 1;

        let cand = ScanCandidate {
            uri: if row.uri.is_empty() {
                row.path.clone()
            } else {
                row.uri.clone()
            },
            path: row.path.clone(),
            size_bytes: row.size_bytes,
            duration_hint_ms: row.duration_ms,
            date_added_unix: row.date_added,
            date_modified_unix: row.date_modified,
        };
        match candidate_to_track_with_reader(&cand, || open_track_reader(ctx, &cand)) {
            Ok(Some(track)) => tracks.push(track),
            Ok(None) => report.short_skipped += 1,
            Err(_) => report.metadata_errors += 1,
        }
        if (i + 1) % 25 == 0 {
            progress(i + 1, tracks.len());
        }
    }
    report.tracks_indexed = tracks.len();
    progress(report.candidates_seen, tracks.len());
    Ok((tracks, report))
}

/// Copies a SAF URI into the app cache and returns the local path (empty on failure).
pub fn read_uri_to_cache_path(ctx: &GlobalRef, uri: &str) -> Result<String, String> {
    with_env(|env| {
        let juri = env.new_string(uri)?;
        let v = env.call_static_method(
            TOOLS,
            "readUriToCacheFile",
            "(Landroid/content/Context;Ljava/lang/String;)Ljava/lang/String;",
            &[JValue::Object(ctx.as_obj()), JValue::Object(&juri)],
        )?;
        let obj = v.l()?;
        let js: JString = obj.into();
        let s: String = env.get_string(&js)?.into();
        Ok(s)
    })
}

pub fn read_uri_bytes(ctx: &GlobalRef, uri: &str) -> Result<Vec<u8>, String> {
    let path = read_uri_to_cache_path(ctx, uri)?;
    if path.is_empty() {
        return Err("Could not read the selected file".into());
    }
    std::fs::read(&path).map_err(|e| format!("Could not read selected file: {e}"))
}

pub fn read_uri_text(ctx: &GlobalRef, uri: &str) -> Result<String, String> {
    let path = read_uri_to_cache_path(ctx, uri)?;
    if path.is_empty() {
        return Err("Could not read the selected file".into());
    }
    let bytes = std::fs::read(&path).map_err(|e| format!("Could not read selected file: {e}"))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn query_xiaomi_provider(ctx: &GlobalRef) -> Result<String, String> {
    call_ctx_string(ctx, "queryXiaomiProviderJson")
}

pub fn tree_uri_to_path(ctx: &GlobalRef, uri: &str) -> Result<String, String> {
    let _ = ctx;
    with_env(|env| {
        let juri = env.new_string(uri)?;
        let v = env.call_static_method(
            TOOLS,
            "treeUriToFsPath",
            "(Ljava/lang/String;)Ljava/lang/String;",
            &[JValue::Object(&juri)],
        )?;
        let obj = v.l()?;
        let js: JString = obj.into();
        let s: String = env.get_string(&js)?.into();
        Ok(s)
    })
}

pub fn export_backup_to_uri(ctx: &GlobalRef, src_path: &str, dest_uri: &str) -> Result<String, String> {
    with_env(|env| {
        let jsrc = env.new_string(src_path)?;
        let jdest = env.new_string(dest_uri)?;
        let v = env.call_static_method(
            TOOLS,
            "exportFileToUri",
            "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
            &[
                JValue::Object(ctx.as_obj()),
                JValue::Object(&jsrc),
                JValue::Object(&jdest),
            ],
        )?;
        let obj = v.l()?;
        let js: JString = obj.into();
        let s: String = env.get_string(&js)?.into();
        Ok(s)
    })
}

/// Inserts a finished MP3 into `Music/Svara` through MediaStore. Returns the new URI on success.
pub fn insert_mp3_to_library(ctx: &GlobalRef, src_path: &str, display_name: &str) -> Result<String, String> {
    with_env(|env| {
        let jsrc = env.new_string(src_path)?;
        let jname = env.new_string(display_name)?;
        let v = env.call_static_method(
            TOOLS,
            "insertMp3ToMusicLibrary",
            "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
            &[
                JValue::Object(ctx.as_obj()),
                JValue::Object(&jsrc),
                JValue::Object(&jname),
            ],
        )?;
        let obj = v.l()?;
        let js: JString = obj.into();
        let s: String = env.get_string(&js)?.into();
        Ok(s)
    })
}

pub fn load_artwork(ctx: &GlobalRef, uri: &str, max_px: i32) -> Vec<u8> {
    let r = with_env(|env| {
        let juri = env.new_string(uri)?;
        let v = env.call_static_method(
            TOOLS,
            "loadArtworkThumb",
            "(Landroid/content/Context;Ljava/lang/String;I)[B",
            &[
                JValue::Object(ctx.as_obj()),
                JValue::Object(&juri),
                JValue::Int(max_px),
            ],
        )?;
        let obj = v.l()?;
        if obj.as_raw().is_null() {
            return Ok(Vec::new());
        }
        let arr = JByteArray::from(obj);
        env.convert_byte_array(&arr)
    });
    r.unwrap_or_default()
}

pub fn has_audio_permission(ctx: &GlobalRef) -> bool {
    let r: Result<bool, String> = with_env(|env| {
        let v = env.call_static_method(
            TOOLS,
            "hasAudioPermission",
            "(Landroid/content/Context;)Z",
            &[JValue::Object(ctx.as_obj())],
        )?;
        Ok(v.z()?)
    });
    r.unwrap_or(false)
}

pub fn is_all_files_access_granted() -> bool {
    let r: Result<bool, String> = with_env(|env| {
        let v = env.call_static_method(TOOLS, "isAllFilesAccessGranted", "()Z", &[])?;
        Ok(v.z()?)
    });
    r.unwrap_or(false)
}

#[allow(dead_code)]
pub fn open_content_file(ctx: &GlobalRef, uri: &str) -> Option<File> {
    let fd = open_content_fd(ctx, uri).ok()?;
    if fd < 0 {
        return None;
    }
    Some(unsafe { File::from_raw_fd(fd) })
}

#[allow(dead_code)]
pub fn data_uri_from_intent(env: &mut JNIEnv, intent: &JObject) -> String {
    if intent.as_raw().is_null() {
        return String::new();
    }
    let r = (|| -> jni::errors::Result<String> {
        let uri = env.call_method(intent, "getData", "()Landroid/net/Uri;", &[])?.l()?;
        if uri.as_raw().is_null() {
            return Ok(String::new());
        }
        let s = env.call_method(&uri, "toString", "()Ljava/lang/String;", &[])?.l()?;
        let js: JString = s.into();
        let text: String = env.get_string(&js)?.into();
        Ok(text)
    })();
    r.unwrap_or_default()
}

#[allow(dead_code)]
pub fn unused(_: jint) {}
