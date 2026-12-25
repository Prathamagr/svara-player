//! Importers for Xiaomi/Mi Music SQLite databases, CSV, JSON backups,
//! Last.fm `user.gettoptracks`, Subsonic/OpenSubsonic and Jellyfin.

use crate::error::{CoreError, CoreResult};
use crate::sqlite_reader::{SqliteDatabase, SqliteValue};
use crate::types::{ImportedPlay, MergeMode, PlayRecord};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::time::Duration;

const XIAOMI_TABLE_HINTS: &[&str] = &[
    "audio",
    "audio_info",
    "music",
    "songs",
    "tracks",
    "media",
    "play_history",
    "history",
    "listen_history",
];

const PLAY_COUNT_COLS: &[&str] = &[
    "play_count",
    "playcount",
    "play_num",
    "playnum",
    "times_played",
    "played_count",
    "count",
    "total_play_count",
    "listen_count",
];

const IDENTITY_COLS: &[&str] = &[
    "path",
    "_data",
    "data",
    "file_path",
    "filepath",
    "file_name",
    "filename",
    "title",
    "name",
    "song_name",
    "track",
    "uri",
    "_id",
];

/// Finds a column in `actual` matching any of `aliases` (case-insensitive, trimmed).
fn find_col<'a>(actual: &'a [String], aliases: &[&str]) -> Option<&'a str> {
    for alias in aliases {
        if let Some(found) = actual.iter().find(|c| c.trim().eq_ignore_ascii_case(alias)) {
            return Some(found.as_str());
        }
    }
    None
}

fn row_str(row: &BTreeMap<String, SqliteValue>, aliases: &[&str]) -> String {
    for alias in aliases {
        if let Some(v) = row.get(*alias).or_else(|| row.iter().find(|(k, _)| k.eq_ignore_ascii_case(alias)).map(|(_, v)| v)) {
            if let Some(s) = v.to_text_lossy() {
                let s = s.trim();
                if !s.is_empty() {
                    return s.to_string();
                }
            }
        }
    }
    String::new()
}

fn row_i64(row: &BTreeMap<String, SqliteValue>, aliases: &[&str]) -> Option<i64> {
    for alias in aliases {
        if let Some(v) = row.get(*alias).or_else(|| row.iter().find(|(k, _)| k.eq_ignore_ascii_case(alias)).map(|(_, v)| v)) {
            if let Some(n) = v.as_i64() {
                return Some(n);
            }
        }
    }
    None
}

fn normalize_timestamp_unix(v: i64) -> Option<i64> {
    if v <= 0 {
        return None;
    }
    if v < 10_000_000_000 { Some(v) } else { Some(v / 1000) }
}

fn duration_to_ms(col_name: &str, raw: i64) -> u64 {
    if raw <= 0 {
        return 0;
    }
    if col_name.to_ascii_lowercase().ends_with("_ms") {
        raw as u64
    } else if raw < 10_000 {
        // Durations below 10,000 are seconds (e.g. 225 -> 225_000 ms; 45 -> 45_000 ms).
        // Values >= 10,000 are already milliseconds (MIUI stores `duration` in ms, so a
        // 61.5-second track is 61_500 and must NOT be multiplied again).
        (raw as u64).saturating_mul(1000)
    } else {
        raw as u64
    }
}

/// Verified Xiaomi Music 4.36 schema join (see docs/XIAOMI_IMPORT.md).
///
/// `play_history` stores `global_id` + `play_count` + `date_added` (last-played seconds).
/// Local library metadata lives in `scanned_audios` keyed by `"1$" + _id`; online/cloud
/// metadata lives in `audios` keyed by `global_id`. `$download$` playlist membership
/// (`playlists_audio_map.date_member_added`) gives the real download/add date.
/// Soft-deleted history rows (`mi_sync_track_state = 1`, used by Xiaomi beyond its
/// 200-row active cap) are included so more play history is recovered.
pub fn import_miui_official_db(db_bytes: &[u8]) -> CoreResult<Vec<ImportedPlay>> {
    let db = SqliteDatabase::open(db_bytes).map_err(|e| CoreError::Import(format!("MIUI SQLite open failed: {e}")))?;
    let tables = db.table_names()?;
    let has_table = |name: &str| tables.iter().any(|t| t.eq_ignore_ascii_case(name));
    if !has_table("play_history") || !(has_table("scanned_audios") || has_table("audios")) {
        return Ok(Vec::new());
    }

    #[derive(Clone, Default)]
    struct Meta {
        path: Option<String>,
        uri: Option<String>,
        title: String,
        artist: String,
        album: String,
        duration_ms: u64,
        size_bytes: u64,
        date_added_unix: Option<i64>,
    }

    let read_rows = |name: &str| -> Vec<BTreeMap<String, SqliteValue>> {
        if !has_table(name) { return Vec::new(); }
        db.read_table_rows(name).unwrap_or_default()
    };

    let mut scanned: HashMap<String, Meta> = HashMap::new();
    for row in read_rows("scanned_audios") {
        let Some(id) = row_i64(&row, &["_id"]) else { continue };
        let path = non_empty(row_str(&row, &["_data", "path"]));
        let uri = non_empty(row_str(&row, &["content_uri", "uri"]));
        let title = row_str(&row, &["title"]);
        let artist = row_str(&row, &["artist"]);
        let album = row_str(&row, &["album"]);
        let duration_ms = duration_to_ms("duration_ms", row_i64(&row, &["duration"]).unwrap_or(0));
        let size_bytes = row_i64(&row, &["_size", "size"]).unwrap_or(0).max(0) as u64;
        let date_added_unix = row_i64(&row, &["date_added"]).and_then(normalize_timestamp_unix);
        scanned.insert(format!("1${id}"), Meta { path, uri, title, artist, album, duration_ms, size_bytes, date_added_unix });
    }

    let mut audios: HashMap<String, Meta> = HashMap::new();
    for row in read_rows("audios") {
        let gid = row_str(&row, &["global_id"]);
        if gid.is_empty() { continue; }
        let path = non_empty(row_str(&row, &["_data", "path"]));
        let uri = non_empty(row_str(&row, &["content_uri", "uri"]));
        let title = row_str(&row, &["title"]);
        let artist = row_str(&row, &["artist"]);
        let album = row_str(&row, &["album"]);
        let duration_ms = duration_to_ms("duration_ms", row_i64(&row, &["duration"]).unwrap_or(0));
        let size_bytes = row_i64(&row, &["_size", "size"]).unwrap_or(0).max(0) as u64;
        let date_added_unix = row_i64(&row, &["date_added"]).and_then(normalize_timestamp_unix);
        audios.entry(gid).or_insert(Meta { path, uri, title, artist, album, duration_ms, size_bytes, date_added_unix });
    }

    // $download$ playlist membership dates (seconds) give the true download/add time.
    let mut download_dates: HashMap<String, i64> = HashMap::new();
    let download_playlist_ids: HashSet<i64> = {
        let mut ids: HashSet<i64> = [96i64].into_iter().collect();
        for row in read_rows("playlists") {
            if row_str(&row, &["name"]).eq_ignore_ascii_case("$download$") {
                if let Some(id) = row_i64(&row, &["_id"]) { ids.insert(id); }
            }
        }
        ids
    };
    for row in read_rows("playlists_audio_map") {
        let pid = row_i64(&row, &["playlist_id"]).unwrap_or(-1);
        if !download_playlist_ids.contains(&pid) { continue; }
        let gid = row_str(&row, &["audio_global_id", "global_id"]);
        if gid.is_empty() { continue; }
        if let Some(ts) = row_i64(&row, &["date_member_added"]).and_then(normalize_timestamp_unix) {
            download_dates.entry(gid).and_modify(|cur| *cur = (*cur).min(ts)).or_insert(ts);
        }
    }

    // Merge play_history by global_id: max play_count, latest last-played timestamp.
    let mut history: BTreeMap<String, (u64, Option<i64>, Option<String>)> = BTreeMap::new();
    for row in read_rows("play_history") {
        let gid = row_str(&row, &["global_id"]);
        if gid.is_empty() { continue; }
        let plays = row_i64(&row, &["play_count", "playcount"]).unwrap_or(0).max(0) as u64;
        let last_played = row_i64(&row, &["date_added", "last_play_time"]).and_then(normalize_timestamp_unix);
        let row_path = non_empty(row_str(&row, &["_data", "path"]));
        let e = history.entry(gid).or_insert((0, None, None));
        e.0 = e.0.max(plays);
        e.1 = match (e.1, last_played) { (Some(a), Some(b)) => Some(a.max(b)), (a, b) => a.or(b) };
        if e.2.is_none() { e.2 = row_path; }
    }

    let mut out = Vec::new();
    for (gid, (plays, last_played, fallback_path)) in history {
        if plays == 0 { continue; }
        let mut meta = scanned.get(&gid).or_else(|| audios.get(&gid)).cloned().unwrap_or_default();
        if meta.path.is_none() && fallback_path.is_some() { meta.path = fallback_path; }
        if meta.title.is_empty() && meta.path.is_none() { continue; } // unresolvable opaque id
        if meta.title.is_empty() {
            if let Some(p) = &meta.path {
                let base = p.rsplit('/').next().unwrap_or(p);
                meta.title = strip_mp3_ext(base);
            }
        }
        let date_added_unix = download_dates.get(&gid).copied().or(meta.date_added_unix);
        out.push(ImportedPlay {
            source_key: "xiaomi".to_string(),
            source_track_id: Some(gid),
            path: meta.path,
            uri: meta.uri,
            title: meta.title,
            artist: meta.artist,
            album: meta.album,
            duration_ms: meta.duration_ms,
            size_bytes: meta.size_bytes,
            play_count: plays,
            date_added_unix,
            last_played_unix: last_played,
        });
    }
    Ok(out)
}

fn non_empty(s: String) -> Option<String> {
    if s.trim().is_empty() { None } else { Some(s) }
}

/// Parses the JSON emitted by `AndroidTools.queryXiaomiProviderJson()` (live read of
/// `content://com.miui.player.private/play_history` joined with scanned/online metadata).
pub fn import_xiaomi_provider_json(json: &str) -> CoreResult<Vec<ImportedPlay>> {
    let v: Value = serde_json::from_str(json).map_err(|e| CoreError::Import(format!("Invalid Xiaomi provider response: {e}")))?;
    let rows: &Vec<Value> = match &v {
        Value::Array(a) => a,
        Value::Object(o) => {
            if o.get("available").and_then(|x| x.as_bool()) == Some(false) {
                let reason = o.get("error").and_then(|x| x.as_str()).unwrap_or("provider unavailable");
                return Err(CoreError::Import(format!("Xiaomi Music provider unavailable: {reason}")));
            }
            o.get("rows").or_else(|| o.get("data")).and_then(|x| x.as_array())
                .ok_or_else(|| CoreError::Import("Unexpected Xiaomi provider JSON shape".into()))?
        }
        _ => return Err(CoreError::Import("Unexpected Xiaomi provider JSON".into())),
    };
    let mut merged: BTreeMap<String, ImportedPlay> = BTreeMap::new();
    for row in rows {
        let gid = row.get("global_id").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let plays = row.get("play_count").and_then(val_to_u64).unwrap_or(0);
        let path = row.get("path").and_then(|x| x.as_str()).filter(|s| !s.trim().is_empty()).map(|s| s.to_string());
        let uri = row.get("content_uri").or_else(|| row.get("uri")).and_then(|x| x.as_str()).filter(|s| !s.trim().is_empty()).map(|s| s.to_string());
        let title = row.get("title").and_then(|x| x.as_str()).unwrap_or("").to_string();
        if plays == 0 || (path.is_none() && title.trim().is_empty()) { continue; }
        let item = ImportedPlay {
            source_key: "xiaomi".to_string(),
            source_track_id: if gid.is_empty() { None } else { Some(gid.clone()) },
            path,
            uri,
            title,
            artist: row.get("artist").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            album: row.get("album").and_then(|x| x.as_str()).unwrap_or("").to_string(),
            duration_ms: row.get("duration_ms").and_then(val_to_u64).unwrap_or(0),
            size_bytes: row.get("size_bytes").and_then(val_to_u64).unwrap_or(0),
            play_count: plays,
            date_added_unix: row.get("date_added_unix").and_then(val_to_i64),
            last_played_unix: row.get("last_played_unix").and_then(val_to_i64),
        };
        let key = if gid.is_empty() {
            format!("{}|{}|{}", item.path.clone().unwrap_or_default().to_lowercase(), item.title.to_lowercase(), item.artist.to_lowercase())
        } else { gid };
        merged.entry(key).and_modify(|cur| {
            cur.play_count = cur.play_count.max(item.play_count);
            cur.last_played_unix = match (cur.last_played_unix, item.last_played_unix) { (Some(a), Some(b)) => Some(a.max(b)), (a, b) => a.or(b) };
        }).or_insert(item);
    }
    Ok(merged.into_values().collect())
}

fn val_to_i64(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_u64().map(|u| u as i64)).or_else(|| v.as_f64().map(|f| f as i64))
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
}

pub fn import_xiaomi_sqlite_bytes(db_bytes: &[u8]) -> CoreResult<Vec<ImportedPlay>> {
    let db = SqliteDatabase::open(db_bytes).map_err(|e| CoreError::Import(format!("Xiaomi SQLite open failed: {e}")))?;
    let tables = db.table_names()?;
    // Verified Xiaomi Music 4.36 layout: use the proper global_id join first.
    let has_official = tables.iter().any(|t| t.eq_ignore_ascii_case("play_history"))
        && tables.iter().any(|t| t.eq_ignore_ascii_case("scanned_audios") || t.eq_ignore_ascii_case("audios"));
    if has_official {
        if let Ok(items) = import_miui_official_db(db_bytes) {
            if !items.is_empty() {
                return Ok(items);
            }
        }
    }
    let mut out: Vec<ImportedPlay> = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();

    for table in tables {
        let table_lc = table.to_ascii_lowercase();
        let cols = match db.table_columns(&table) {
            Ok(c) => c,
            Err(_) => continue,
        };
        let play_col = find_col(&cols, PLAY_COUNT_COLS);
        let has_identity = find_col(&cols, IDENTITY_COLS).is_some();
        let is_hint = XIAOMI_TABLE_HINTS.contains(&table_lc.as_str());
        let Some(play_col) = play_col else { continue };
        if !is_hint && !has_identity {
            continue;
        }
        let play_col_name = play_col.to_string();

        let rows = match db.read_table_rows(&table) {
            Ok(r) => r,
            Err(_) => continue,
        };
        for row in rows {
            let play_count = row_i64(&row, &[play_col_name.as_str()]).unwrap_or(0).max(0) as u64;
            let path_s = row_str(&row, &["path", "_data", "file_path", "filepath", "data"]);
            let file_name_s = row_str(&row, &["file_name", "filename"]);
            let title_s = {
                let t = row_str(&row, &["title", "song_name", "name", "track"]);
                if !t.is_empty() {
                    t
                } else if !file_name_s.is_empty() {
                    strip_mp3_ext(&file_name_s)
                } else {
                    String::new()
                }
            };
            let path_opt = if !path_s.is_empty() {
                Some(path_s.clone())
            } else if !file_name_s.is_empty() {
                Some(file_name_s.clone())
            } else {
                None
            };
            if path_opt.as_deref().unwrap_or("").trim().is_empty() && title_s.is_empty() {
                continue;
            }
            let artist = row_str(&row, &["artist", "artist_name"]);
            let album = row_str(&row, &["album", "album_name"]);
            let uri_s = row_str(&row, &["uri"]);
            let source_track_id = ["_id", "id", "song_id", "track_id"]
                .iter()
                .map(|c| row_str(&row, &[*c]))
                .find(|s| !s.is_empty());
            let source_track_id = source_track_id.filter(|s| !s.is_empty());

            let duration_ms = if let Some(dc) = find_col(&cols, &["duration_ms", "duration", "play_duration"]) {
                let v = row_i64(&row, &[dc]).unwrap_or(0);
                duration_to_ms(dc, v)
            } else {
                0
            };
            let size_bytes = row_i64(&row, &["_size", "size", "file_size"]).unwrap_or(0).max(0) as u64;
            let date_added_unix = row_i64(&row, &["date_added", "add_time", "create_time", "download_time"])
                .and_then(normalize_timestamp_unix);
            let last_played_unix = row_i64(&row, &["last_play_time", "play_time", "last_time"])
                .and_then(normalize_timestamp_unix);

            let item = ImportedPlay {
                source_key: "xiaomi".to_string(),
                source_track_id,
                path: path_opt,
                uri: if uri_s.is_empty() { None } else { Some(uri_s) },
                title: title_s,
                artist,
                album,
                duration_ms,
                size_bytes,
                play_count,
                date_added_unix,
                last_played_unix,
            };
            let key = format!(
                "{}|{}|{}",
                item.path.clone().unwrap_or_default().to_lowercase(),
                item.title.to_lowercase(),
                item.artist.to_lowercase()
            );
            if let Some(&idx) = seen.get(&key) {
                // Same track seen across two candidate tables: keep the larger count.
                if item.play_count > out[idx].play_count {
                    out[idx] = item;
                }
            } else {
                seen.insert(key, out.len());
                out.push(item);
            }
        }
    }
    Ok(out)
}

fn strip_mp3_ext(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    for ext in [".mp3", ".m4a", ".flac", ".ogg", ".wav", ".aac"] {
        if lower.ends_with(ext) {
            return name[..name.len() - ext.len()].to_string();
        }
    }
    name.to_string()
}

fn parse_u64_str(s: &str) -> Option<u64> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    if let Ok(v) = t.parse::<u64>() {
        return Some(v);
    }
    if let Ok(v) = t.parse::<i64>() {
        return Some(v.max(0) as u64);
    }
    t.parse::<f64>().ok().map(|f| f.max(0.0) as u64)
}

pub fn import_csv_reader<R: Read>(reader: R, source_key: &str) -> CoreResult<Vec<ImportedPlay>> {
    let mut rdr = csv::ReaderBuilder::new().flexible(true).trim(csv::Trim::All).from_reader(reader);
    let raw_headers = rdr.headers()?.clone();
    let headers: Vec<String> = raw_headers.iter().map(|h| h.trim().to_ascii_lowercase()).collect();

    let find_idx = |aliases: &[&str]| -> Option<usize> {
        aliases.iter().find_map(|a| headers.iter().position(|h| h == a)).or_else(|| {
            // Also allow alias list to match raw trimmed case-insensitively (already lowercase above).
            None
        })
    };
    let play_idx = find_idx(&["play_count", "playcount", "plays", "count", "times_played", "listen_count", "play_num"]);
    let title_idx = find_idx(&["title", "name", "track", "song", "track_name"]);
    let artist_idx = find_idx(&["artist", "artist_name", "performer"]);
    let album_idx = find_idx(&["album"]);
    let path_idx = find_idx(&["path", "_data", "file_path", "filepath", "filename"]);
    let dur_ms_idx = find_idx(&["duration_ms"]);
    let dur_idx = find_idx(&["duration"]);
    let size_idx = find_idx(&["size_bytes", "size"]);
    let added_idx = find_idx(&["date_added", "date_added_unix", "add_time"]);
    let id_idx = find_idx(&["_id", "id", "song_id", "track_id"]);

    let mut out = Vec::new();
    for rec in rdr.records() {
        let rec = rec?;
        let get = |idx: Option<usize>| -> &str {
            idx.and_then(|i| rec.get(i)).unwrap_or("").trim()
        };
        let title = get(title_idx).to_string();
        let path = get(path_idx).to_string();
        let artist = get(artist_idx).to_string();
        if title.is_empty() && path.is_empty() && artist.is_empty() {
            continue;
        }
        let play_count = parse_u64_str(get(play_idx)).unwrap_or(0);
        let duration_ms = if let Some(i) = dur_ms_idx {
            parse_u64_str(rec.get(i).unwrap_or("")).unwrap_or(0)
        } else {
            let v = parse_u64_str(get(dur_idx)).unwrap_or(0);
            duration_to_ms("duration", v as i64)
        };
        let size_bytes = parse_u64_str(get(size_idx)).unwrap_or(0);
        let date_added_unix = get(added_idx).parse::<i64>().ok().and_then(normalize_timestamp_unix);
        let id = get(id_idx).to_string();
        out.push(ImportedPlay {
            source_key: source_key.to_string(),
            source_track_id: if id.is_empty() { None } else { Some(id) },
            path: if path.is_empty() { None } else { Some(path) },
            uri: None,
            title,
            artist,
            album: get(album_idx).to_string(),
            duration_ms,
            size_bytes,
            play_count,
            date_added_unix,
            last_played_unix: None,
        });
    }
    Ok(out)
}

fn val_to_u64(v: &Value) -> Option<u64> {
    if let Some(n) = v.as_u64() {
        return Some(n);
    }
    if let Some(i) = v.as_i64() {
        return Some(i.max(0) as u64);
    }
    if let Some(f) = v.as_f64() {
        return Some(f.max(0.0) as u64);
    }
    if let Some(s) = v.as_str() {
        return parse_u64_str(s);
    }
    None
}

fn val_str(v: &Value, keys: &[&str]) -> String {
    for k in keys {
        if let Some(val) = v.get(*k) {
            if let Some(s) = val.as_str() {
                if !s.trim().is_empty() {
                    return s.trim().to_string();
                }
            } else if val.is_number() {
                return val.to_string();
            } else if let Some(arr) = val.as_array() {
                let parts: Vec<&str> = arr.iter().filter_map(|x| x.as_str()).collect();
                if !parts.is_empty() {
                    return parts.join(", ");
                }
            } else if let Some(obj_name) = val.get("name").and_then(|x| x.as_str()) {
                if !obj_name.trim().is_empty() {
                    return obj_name.trim().to_string();
                }
            }
        }
    }
    String::new()
}

fn val_first_str(v: &Value, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(val) = v.get(*k) {
            if let Some(s) = val.as_str() {
                if !s.is_empty() {
                    return Some(s.to_string());
                }
            } else if val.is_number() {
                return Some(val.to_string());
            }
        }
    }
    None
}

fn val_timestamp(v: &Value, keys: &[&str]) -> Option<i64> {
    for k in keys {
        if let Some(val) = v.get(*k) {
            if let Some(n) = val.as_i64() {
                if let Some(ts) = normalize_timestamp_unix(n) {
                    return Some(ts);
                }
            }
            if let Some(s) = val.as_str() {
                let s = s.trim();
                if let Ok(n) = s.parse::<i64>() {
                    if let Some(ts) = normalize_timestamp_unix(n) {
                        return Some(ts);
                    }
                }
                if let Some(ts) = parse_iso8601_unix(s) {
                    return Some(ts);
                }
            }
        }
    }
    None
}

fn imported_from_json_value(v: &Value, source_key: &str) -> Option<ImportedPlay> {
    let title = val_str(v, &["title", "name", "track", "song", "track_name", "song_name"]);
    let path = val_first_str(v, &["path", "_data", "file_path", "filepath"]);
    if title.is_empty() && path.as_deref().unwrap_or("").is_empty() {
        return None;
    }
    let play_count = PLAY_COUNT_COLS
        .iter()
        .find_map(|k| v.get(*k).and_then(val_to_u64))
        .unwrap_or(0);
    let duration_ms = if let Some(dms) = v.get("duration_ms").and_then(val_to_u64) {
        dms
    } else if let Some(d) = v.get("duration").and_then(val_to_u64) {
        duration_to_ms("duration", d as i64)
    } else {
        0
    };
    let size_bytes = v
        .get("size_bytes")
        .or_else(|| v.get("size"))
        .and_then(val_to_u64)
        .unwrap_or(0);
    let artist = val_str(v, &["artist", "artist_name", "performer"]);
    let album = val_str(v, &["album"]);
    let final_title = if title.is_empty() { path.clone().unwrap_or_default() } else { title };
    Some(ImportedPlay {
        source_key: source_key.to_string(),
        source_track_id: val_first_str(v, &["source_track_id", "_id", "id", "song_id", "track_id"]),
        path,
        uri: val_first_str(v, &["uri"]),
        title: final_title,
        artist,
        album,
        duration_ms,
        size_bytes,
        play_count,
        date_added_unix: val_timestamp(v, &["date_added_unix", "date_added", "add_time", "create_time", "created"]),
        last_played_unix: val_timestamp(v, &["last_played_unix", "last_played", "last_play_time", "played"]),
    })
}

fn import_backup_track(v: &Value, source_key: &str) -> Option<ImportedPlay> {
    let title = val_str(v, &["title", "name"]);
    let path = val_first_str(v, &["path"]);
    if title.is_empty() && path.is_none() {
        return None;
    }
    let play_count = v
        .get("play")
        .map(|play_val| {
            let mut pv = play_val.clone();
            if !pv.is_object() {
                return 0;
            }
            let obj = pv.as_object_mut().unwrap();
            obj.entry("local_plays").or_insert_with(|| Value::from(0u64));
            obj.entry("sources").or_insert_with(|| serde_json::json!({}));
            if let Some(sources) = obj.get_mut("sources").and_then(|s| s.as_object_mut()) {
                for (_, sc) in sources.iter_mut() {
                    if let Some(sco) = sc.as_object_mut() {
                        sco.entry("count").or_insert_with(|| Value::from(0u64));
                        sco.entry("imported_at_unix").or_insert_with(|| Value::from(0i64));
                        sco.entry("enabled").or_insert(Value::Bool(true));
                        sco.entry("note").or_insert_with(|| Value::String(String::new()));
                    }
                }
            }
            serde_json::from_value::<PlayRecord>(pv)
                .map(|r| r.effective_total(MergeMode::SmartMerge))
                .unwrap_or(0)
        })
        .unwrap_or(0);
    let duration_ms = v.get("duration_ms").and_then(val_to_u64).unwrap_or(0);
    let size_bytes = v.get("size_bytes").and_then(val_to_u64).unwrap_or(0);
    Some(ImportedPlay {
        source_key: source_key.to_string(),
        source_track_id: val_first_str(v, &["id", "source_track_id"]),
        path,
        uri: val_first_str(v, &["uri"]),
        title,
        artist: val_str(v, &["artist"]),
        album: val_str(v, &["album"]),
        duration_ms,
        size_bytes,
        play_count,
        date_added_unix: val_timestamp(v, &["date_added_unix", "date_added"]),
        last_played_unix: val_timestamp(v, &["last_played_unix"]),
    })
}

pub fn import_json_str(json: &str, source_key: &str) -> CoreResult<Vec<ImportedPlay>> {
    let root: Value = serde_json::from_str(json)?;
    let mut out = Vec::new();
    if let Some(arr) = root.as_array() {
        for v in arr {
            if v.get("play").is_some() {
                if let Some(item) = import_backup_track(v, source_key) {
                    out.push(item);
                }
            } else if let Some(item) = imported_from_json_value(v, source_key) {
                out.push(item);
            }
        }
        return Ok(out);
    }
    if let Some(obj) = root.as_object() {
        let is_backup = root.get("format").and_then(|f| f.as_str()) == Some("svara-play-backup-v1")
            || obj.get("tracks").and_then(|t| t.as_array()).map(|a| a.iter().any(|v| v.get("play").is_some())).unwrap_or(false);
        if is_backup {
            if let Some(arr) = obj.get("tracks").and_then(|t| t.as_array()) {
                for v in arr {
                    if let Some(item) = import_backup_track(v, source_key) {
                        out.push(item);
                    }
                }
            }
            return Ok(out);
        }
        for key in ["items", "tracks", "songs", "results"] {
            if let Some(arr) = obj.get(key).and_then(|a| a.as_array()) {
                for v in arr {
                    if let Some(item) = imported_from_json_value(v, source_key) {
                        out.push(item);
                    }
                }
                return Ok(out);
            }
        }
        // A single object representing one play row.
        if let Some(item) = imported_from_json_value(&root, source_key) {
            out.push(item);
        }
    }
    Ok(out)
}

pub fn import_json_or_csv_text(text: &str, source_key: &str) -> CoreResult<Vec<ImportedPlay>> {
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    if trimmed.starts_with('[') || trimmed.starts_with('{') {
        import_json_str(trimmed, source_key)
    } else {
        import_csv_reader(trimmed.as_bytes(), source_key)
    }
}

fn normalized_key(title: &str, artist: &str) -> String {
    format!("{}|{}", title.trim().to_ascii_lowercase(), artist.trim().to_ascii_lowercase())
}

fn merge_into_aggregate(map: &mut HashMap<String, ImportedPlay>, item: ImportedPlay) {
    let key = normalized_key(&item.title, &item.artist);
    if let Some(existing) = map.get_mut(&key) {
        existing.play_count = existing.play_count.saturating_add(item.play_count);
        if item.duration_ms > existing.duration_ms {
            existing.duration_ms = item.duration_ms;
        }
        if existing.path.is_none() {
            existing.path = item.path.clone();
        }
        if existing.source_track_id.is_none() {
            existing.source_track_id = item.source_track_id.clone();
        }
    } else {
        map.insert(key, item);
    }
}

fn finalize_lastfm_agg(map: HashMap<String, ImportedPlay>, limit: Option<usize>) -> Vec<ImportedPlay> {
    let mut list: Vec<ImportedPlay> = map.into_values().collect();
    list.sort_by(|a, b| b.play_count.cmp(&a.play_count).then_with(|| a.title.cmp(&b.title)));
    if let Some(l) = limit {
        list.truncate(l);
    }
    list
}

pub fn parse_lastfm_response(body: &str) -> CoreResult<Vec<ImportedPlay>> {
    let root: Value = serde_json::from_str(body)?;
    if let Some(err_code) = root.get("error") {
        let msg = root.get("message").and_then(|m| m.as_str()).unwrap_or("unknown Last.fm error");
        return Err(CoreError::Import(format!("Last.fm API error {err_code}: {msg}")));
    }
    let mut agg: HashMap<String, ImportedPlay> = HashMap::new();
    if let Some(tracks) = root.get("toptracks").and_then(|t| t.get("track")).and_then(|t| t.as_array()) {
        for t in tracks {
            let title = val_str(t, &["name", "title"]);
            if title.is_empty() {
                continue;
            }
            let artist = t
                .get("artist")
                .and_then(|a| a.get("name").and_then(|n| n.as_str()).or_else(|| a.as_str()))
                .unwrap_or("")
                .trim()
                .to_string();
            let play_count = t.get("playcount").and_then(val_to_u64).unwrap_or(0);
            let duration_ms = t.get("duration").and_then(val_to_u64).unwrap_or(0).saturating_mul(1000);
            let mbid = t.get("mbid").and_then(|m| m.as_str()).unwrap_or("").trim();
            merge_into_aggregate(
                &mut agg,
                ImportedPlay {
                    source_key: "lastfm".to_string(),
                    source_track_id: if mbid.is_empty() { None } else { Some(mbid.to_string()) },
                    path: None,
                    uri: t.get("url").and_then(|u| u.as_str()).map(|s| s.to_string()),
                    title,
                    artist,
                    album: String::new(),
                    duration_ms,
                    size_bytes: 0,
                    play_count,
                    date_added_unix: None,
                    last_played_unix: None,
                },
            );
        }
    }
    Ok(finalize_lastfm_agg(agg, None))
}

pub fn lastfm_top_tracks(username: &str, api_key: &str, limit: usize) -> CoreResult<Vec<ImportedPlay>> {
    if username.trim().is_empty() || api_key.trim().is_empty() {
        return Err(CoreError::Import("Last.fm username and api_key are required".into()));
    }
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| CoreError::Http(e.to_string()))?;
    let mut agg: HashMap<String, ImportedPlay> = HashMap::new();
    let mut page = 1usize;
    while agg.len() < limit && page <= 200 {
        let per_page = (limit.saturating_sub(agg.len())).clamp(1, 1000);
        let resp = client
            .get("https://ws.audioscrobbler.com/2.0/")
            .query(&[
                ("method", "user.gettoptracks"),
                ("user", username),
                ("api_key", api_key),
                ("format", "json"),
                ("period", "overall"),
                ("limit", &per_page.to_string()),
                ("page", &page.to_string()),
            ])
            .send()
            .map_err(|e| CoreError::Http(format!("Last.fm request failed: {e}")))?;
        let status = resp.status();
        let text = resp.text().map_err(|e| CoreError::Http(format!("Last.fm read body failed: {e}")))?;
        if !status.is_success() {
            return Err(CoreError::Http(format!("Last.fm HTTP {status}: {}", &text[..text.len().min(200)])));
        }
        // Parse manually once so we can count raw tracks on this page for pagination.
        let raw: Value = serde_json::from_str(&text)?;
        let raw_count = raw
            .get("toptracks")
            .and_then(|t| t.get("track"))
            .and_then(|t| t.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        let items = parse_lastfm_response(&text)?;
        for item in items {
            if agg.len() >= limit {
                break;
            }
            merge_into_aggregate(&mut agg, item);
        }
        if raw_count == 0 || raw_count < per_page {
            break;
        }
        page += 1;
    }
    Ok(finalize_lastfm_agg(agg, Some(limit)))
}

pub fn parse_subsonic_song_value(song: &Value) -> Option<ImportedPlay> {
    let title = val_str(song, &["title", "name"]);
    let path_raw = song.get("path").and_then(|p| p.as_str()).unwrap_or("").trim().to_string();
    let path = if !path_raw.is_empty() { path_raw } else { title.clone() };
    if title.is_empty() && path.is_empty() {
        return None;
    }
    let play_count = song.get("playCount").and_then(val_to_u64).unwrap_or(0);
    let duration_ms = song.get("duration").and_then(val_to_u64).unwrap_or(0).saturating_mul(1000);
    let size_bytes = song.get("size").and_then(val_to_u64).unwrap_or(0);
    let created = song.get("created").and_then(|c| c.as_str()).and_then(parse_iso8601_unix);
    let played = song.get("played").and_then(|p| p.as_str()).and_then(parse_iso8601_unix);
    Some(ImportedPlay {
        source_key: "subsonic".to_string(),
        source_track_id: val_first_str(song, &["id"]),
        path: Some(path),
        uri: None,
        title,
        artist: val_str(song, &["artist"]),
        album: val_str(song, &["album"]),
        duration_ms,
        size_bytes,
        play_count,
        date_added_unix: created,
        last_played_unix: played,
    })
}

fn subsonic_auth_params(password: &str, salt: &str) -> Vec<(String, String)> {
    let hash = format!("{:x}", md5::compute(format!("{password}{salt}").as_bytes()));
    vec![
        ("u".to_string(), String::new()), // filled by caller with username
        ("t".to_string(), hash),
        ("s".to_string(), salt.to_string()),
        ("v".to_string(), "1.16.1".to_string()),
        ("c".to_string(), "svara".to_string()),
        ("f".to_string(), "json".to_string()),
    ]
}

fn subsonic_response_body(text: &str) -> CoreResult<Value> {
    let root: Value = serde_json::from_str(text)?;
    let sub = root
        .get("subsonic-response")
        .ok_or_else(|| CoreError::Import("missing subsonic-response wrapper in response".into()))?;
    let status = sub.get("status").and_then(|s| s.as_str()).unwrap_or("");
    if status != "ok" {
        let msg = sub
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
            .unwrap_or("unknown Subsonic error");
        return Err(CoreError::Import(format!("Subsonic API error: {msg}")));
    }
    Ok(sub.clone())
}

pub fn subsonic_fetch_play_counts(
    server_url: &str,
    username: &str,
    password: &str,
    max_songs: usize,
) -> CoreResult<Vec<ImportedPlay>> {
    if max_songs == 0 {
        return Ok(Vec::new());
    }
    let base = server_url.trim_end_matches('/');
    if base.is_empty() {
        return Err(CoreError::Import("Subsonic server URL is empty".into()));
    }
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| CoreError::Http(e.to_string()))?;
    let salt = format!(
        "{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let mut auth = subsonic_auth_params(password, &salt);
    auth[0].1 = username.to_string();

    let mut positive: Vec<ImportedPlay> = Vec::new();
    let mut zero_play: Vec<ImportedPlay> = Vec::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut offset = 0usize;
    const ALBUM_PAGE: usize = 500;

    'outer: loop {
        let mut q = auth.clone();
        q.push(("type".to_string(), "alphabeticalByName".to_string()));
        q.push(("size".to_string(), ALBUM_PAGE.to_string()));
        q.push(("offset".to_string(), offset.to_string()));
        let resp = client
            .get(format!("{base}/rest/getAlbumList2.view"))
            .query(&q)
            .send()
            .map_err(|e| CoreError::Http(format!("Subsonic getAlbumList2 failed: {e}")))?;
        let text = resp.text().map_err(|e| CoreError::Http(format!("Subsonic body read failed: {e}")))?;
        let sub = subsonic_response_body(&text)?;
        let albums = sub
            .get("albumList2")
            .and_then(|a| a.get("album"))
            .and_then(|a| a.as_array())
            .cloned()
            .unwrap_or_default();
        if albums.is_empty() {
            break;
        }
        let album_count = albums.len();
        for album in &albums {
            let Some(id) = album.get("id").and_then(|v| v.as_str()) else { continue };
            let mut aq = auth.clone();
            aq.push(("id".to_string(), id.to_string()));
            let resp = client
                .get(format!("{base}/rest/getAlbum.view"))
                .query(&aq)
                .send()
                .map_err(|e| CoreError::Http(format!("Subsonic getAlbum failed: {e}")))?;
            let text = resp.text().map_err(|e| CoreError::Http(format!("Subsonic body read failed: {e}")))?;
            let sub = subsonic_response_body(&text)?;
            if let Some(songs) = sub.get("album").and_then(|a| a.get("song")).and_then(|s| s.as_array()) {
                for song in songs {
                    let pc = song.get("playCount").and_then(val_to_u64).unwrap_or(0);
                    let id_key = val_first_str(song, &["id"]).unwrap_or_else(|| format!("title:{}", val_str(song, &["title"])));
                    if !seen_ids.insert(id_key) {
                        continue;
                    }
                    if let Some(item) = parse_subsonic_song_value(song) {
                        if pc > 0 {
                            positive.push(item);
                            if positive.len() >= max_songs {
                                break 'outer;
                            }
                        } else {
                            zero_play.push(item);
                        }
                    }
                }
            }
        }
        offset += album_count;
        if album_count < ALBUM_PAGE || offset >= 200_000 {
            break;
        }
    }
    let mut out = positive;
    let remaining = max_songs.saturating_sub(out.len());
    out.extend(zero_play.into_iter().take(remaining));
    Ok(out)
}

pub fn parse_jellyfin_items_response(body: &str) -> CoreResult<Vec<ImportedPlay>> {
    let root: Value = serde_json::from_str(body)?;
    let mut out = Vec::new();
    if let Some(items) = root.get("Items").and_then(|i| i.as_array()) {
        for it in items {
            let title = val_str(it, &["Name"]);
            let path = val_first_str(it, &["Path"]);
            if title.is_empty() && path.is_none() {
                continue;
            }
            let play_count = it
                .get("UserData")
                .and_then(|u| u.get("PlayCount"))
                .and_then(val_to_u64)
                .or_else(|| it.get("PlayCount").and_then(val_to_u64))
                .unwrap_or(0);
            let duration_ms = it.get("RunTimeTicks").and_then(val_to_u64).unwrap_or(0) / 10_000;
            let artist = it
                .get("Artists")
                .and_then(|a| a.as_array())
                .and_then(|arr| arr.iter().find_map(|v| v.as_str()).map(|s| s.to_string()))
                .or_else(|| val_first_str(it, &["AlbumArtist"]))
                .unwrap_or_default();
            let created = it.get("DateCreated").and_then(|d| d.as_str()).and_then(parse_iso8601_unix);
            let last_played = it
                .get("UserData")
                .and_then(|u| u.get("LastPlayedDate"))
                .and_then(|d| d.as_str())
                .and_then(parse_iso8601_unix);
            out.push(ImportedPlay {
                source_key: "jellyfin".to_string(),
                source_track_id: val_first_str(it, &["Id"]),
                path,
                uri: None,
                title: if title.is_empty() { val_str(it, &["Name"]) } else { title },
                artist,
                album: val_str(it, &["Album"]),
                duration_ms,
                size_bytes: it.get("Size").and_then(val_to_u64).unwrap_or(0),
                play_count,
                date_added_unix: created,
                last_played_unix: last_played,
            });
        }
    }
    Ok(out)
}

pub fn jellyfin_fetch_play_counts(
    server_url: &str,
    user_id: &str,
    token: &str,
    max_items: usize,
) -> CoreResult<Vec<ImportedPlay>> {
    let base = server_url.trim_end_matches('/');
    if base.is_empty() {
        return Err(CoreError::Import("Jellyfin server URL is empty".into()));
    }
    if max_items == 0 {
        return Ok(Vec::new());
    }
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| CoreError::Http(e.to_string()))?;
    let mut out: Vec<ImportedPlay> = Vec::new();
    let mut start = 0usize;
    const PAGE: usize = 200;
    while out.len() < max_items {
        let limit = (max_items - out.len()).min(PAGE);
        let resp = client
            .get(format!("{base}/Items"))
            .query(&[
                ("Recursive", "true"),
                ("IncludeItemTypes", "Audio"),
                ("Fields", "PlayCount,DateCreated,Path,RunTimeTicks,Album,Artists"),
                ("UserId", user_id),
                ("StartIndex", &start.to_string()),
                ("Limit", &limit.to_string()),
            ])
            .header("X-Emby-Token", token)
            .header("X-MediaBrowser-Token", token)
            .send()
            .map_err(|e| CoreError::Http(format!("Jellyfin Items request failed: {e}")))?;
        let status = resp.status();
        let text = resp.text().map_err(|e| CoreError::Http(format!("Jellyfin body read failed: {e}")))?;
        if !status.is_success() {
            return Err(CoreError::Http(format!("Jellyfin HTTP {status}: {}", &text[..text.len().min(200)])));
        }
        let batch = parse_jellyfin_items_response(&text)?;
        let fetched = batch.len();
        out.extend(batch);
        if fetched < limit {
            break;
        }
        start += fetched;
    }
    out.truncate(max_items);
    Ok(out)
}

/// Pure-Rust ISO-8601 (`YYYY-MM-DD[THH:MM:SS[.sss]][Z|±HH:MM]`) to Unix seconds.
pub(crate) fn parse_iso8601_unix(s: &str) -> Option<i64> {
    let s = s.trim();
    if s.len() < 10 {
        return None;
    }
    let b = s.as_bytes();
    let year: i64 = s.get(0..4)?.parse().ok()?;
    if b.get(4) != Some(&b'-') {
        return None;
    }
    let month: i64 = s.get(5..7)?.parse().ok()?;
    if b.get(7) != Some(&b'-') {
        return None;
    }
    let day: i64 = s.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut hour = 0i64;
    let mut minute = 0i64;
    let mut second = 0i64;
    let mut tz_offset_secs = 0i64;
    if s.len() > 10 {
        let sep = b[10];
        if sep != b'T' && sep != b't' && sep != b' ' {
            return None;
        }
        if s.len() < 19 {
            return None;
        }
        hour = s.get(11..13)?.parse().ok()?;
        minute = s.get(14..16)?.parse().ok()?;
        second = s.get(17..19)?.parse().ok()?;
        if b.get(13) != Some(&b':') || b.get(16) != Some(&b':') {
            return None;
        }
        if hour > 23 || minute > 59 || second > 60 {
            return None;
        }
        let rest = &s[19..];
        let tz_part = if rest.starts_with('.') {
            let end = rest.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(rest.len());
            &rest[end..]
        } else {
            rest
        };
        if !tz_part.is_empty() && !tz_part.starts_with('Z') && !tz_part.starts_with('z') {
            let sign = match tz_part.as_bytes()[0] {
                b'+' => 1i64,
                b'-' => -1i64,
                _ => return None,
            };
            if tz_part.len() < 6 {
                return None;
            }
            let oh: i64 = tz_part.get(1..3)?.parse().ok()?;
            let om: i64 = tz_part.get(4..6)?.parse().ok()?;
            tz_offset_secs = sign * (oh * 3600 + om * 60);
        }
    }
    // Howard Hinnant's civil-from-days inverse (days_from_civil).
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second - tz_offset_secs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::source_keys;

    #[test]
    fn iso_timestamp_known_dates() {
        assert_eq!(parse_iso8601_unix("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso8601_unix("2024-01-01T00:00:00Z"), Some(1_704_067_200));
        assert_eq!(parse_iso8601_unix("2024-01-01T01:00:00+01:00"), Some(1_704_067_200));
        assert_eq!(parse_iso8601_unix("1969-12-31T23:59:59Z"), Some(-1));
        assert_eq!(parse_iso8601_unix("2024-05-17T08:30:15.123456Z"), parse_iso8601_unix("2024-05-17T08:30:15Z"));
        assert_eq!(parse_iso8601_unix("not a date"), None);
        assert_eq!(parse_iso8601_unix("2024-13-01T00:00:00Z"), None);
    }

    #[test]
    fn xiaomi_sample_import_converts_durations_and_timestamps() {
        let db = include_bytes!(concat!(env!("OUT_DIR"), "/xiaomi_player_sample.db"));
        let items = import_xiaomi_sqlite_bytes(db).unwrap();
        assert_eq!(items.len(), 2, "row with empty title & path skipped; folders table skipped: {items:?}");
        let first = &items[0];
        assert_eq!(first.source_key, source_keys::XIAOMI);
        assert_eq!(first.title, "夜曲");
        assert_eq!(first.artist, "周杰伦");
        assert_eq!(first.path.as_deref(), Some("/storage/emulated/0/Music/song1.mp3"));
        assert_eq!(first.play_count, 42);
        assert_eq!(first.duration_ms, 225_000, "duration in seconds converted to ms");
        assert_eq!(first.date_added_unix, Some(1_600_000_000));
        assert_eq!(first.last_played_unix, Some(1_710_000_000), "epoch ms converted to seconds");
        assert_eq!(first.size_bytes, 5_500_000);
        assert_eq!(first.source_track_id.as_deref(), Some("1"));

        let hist_db = include_bytes!(concat!(env!("OUT_DIR"), "/utf16_songs.db"));
        let hist = import_xiaomi_sqlite_bytes(hist_db).unwrap();
        assert_eq!(hist.len(), 2);
        assert_eq!(hist[0].title, "春の歌🌸");
        assert_eq!(hist[0].play_count, 5);
        assert_eq!(hist[0].duration_ms, 180_000);
        assert_eq!(hist[0].date_added_unix, Some(1_712_345_678));
        assert_eq!(hist[1].play_count, 99);

        let var_db = include_bytes!(concat!(env!("OUT_DIR"), "/xiaomi_variant.db"));
        let var_items = import_xiaomi_sqlite_bytes(var_db).unwrap();
        assert_eq!(var_items.len(), 1);
        assert_eq!(var_items[0].title, "Song A");
        assert_eq!(var_items[0].play_count, 11);
        assert_eq!(var_items[0].duration_ms, 210_000);
        assert_eq!(var_items[0].source_track_id.as_deref(), Some("77"));
    }

    #[test]
    fn csv_aliases_and_sniffing() {
        let csv = "Title,Artist_Name,plays,path,duration_ms,size_bytes,date_added\n\
                   Song One,Artist One,12,/a/song.mp3,200000,5000,1700000000\n\
                   ,,,,,,\n\
                   Song Two,Artist Two,3,/b.mp3,195000,0,1700000000000\n";
        let items = import_csv_reader(csv.as_bytes(), "manual").unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "Song One");
        assert_eq!(items[0].play_count, 12);
        assert_eq!(items[0].duration_ms, 200_000);
        assert_eq!(items[0].date_added_unix, Some(1_700_000_000));
        assert_eq!(items[1].duration_ms, 195_000);
        assert_eq!(items[1].date_added_unix, Some(1_700_000_000));

        let sniffed = import_json_or_csv_text(csv, "xiaomi").unwrap();
        assert_eq!(sniffed.len(), 2);
        assert_eq!(sniffed[0].source_key, "xiaomi");
    }

    #[test]
    fn json_array_wrapped_and_backup_forms() {
        let arr = r#"[{"title":"T1","artist":"A1","play_count":"7","duration":180},{"title":"T2","path":"/t2.mp3","playcount":2}]"#;
        let items = import_json_str(arr, "custom").unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].play_count, 7);
        assert_eq!(items[0].duration_ms, 180_000);
        assert_eq!(items[1].path.as_deref(), Some("/t2.mp3"));

        let wrapped = r#"{"items":[{"title":"T3","artist_name":"A3","times_played":4,"duration_ms":210000}]}"#;
        let items = import_json_str(wrapped, "custom").unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].duration_ms, 210_000);

        let sniffed = import_json_or_csv_text(wrapped, "x").unwrap();
        assert_eq!(sniffed[0].title, "T3");

        let backup = r#"{
            "format": "svara-play-backup-v1",
            "tracks": [{
                "title": "Backup Song",
                "artist": "Backup Artist",
                "album": "Backup Album",
                "path": "/music/b.mp3",
                "duration_ms": 240000,
                "play": {
                    "local_plays": 5,
                    "sources": {
                        "xiaomi": {"count": 20, "last_played_unix": null, "imported_at_unix": 1700000000, "enabled": true, "note": ""},
                        "tags": {"count": 12, "last_played_unix": null, "imported_at_unix": 1700000000, "enabled": true, "note": ""}
                    }
                }
            }]
        }"#;
        let b = import_json_str(backup, "backup").unwrap();
        assert_eq!(b.len(), 1);
        // SmartMerge = local_plays (5) + max external enabled (20) = 25.
        assert_eq!(b[0].play_count, 25);
        assert_eq!(b[0].title, "Backup Song");
        assert_eq!(b[0].path.as_deref(), Some("/music/b.mp3"));
    }

    #[test]
    fn lastfm_parsing_aggregates_and_errors() {
        let body = r##"{"toptracks":{"track":[
            {"name":"Track A","artist":{"name":"Artist X"},"playcount":"100","duration":"200","mbid":"m1"},
            {"name":"track a","artist":{"#text":"ignore","name":"artist x"},"playcount":50,"duration":210},
            {"name":"Track B","artist":"Solo Artist","playcount":"3","duration":"180"}
        ]}}"##;
        let items = parse_lastfm_response(body).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "Track A");
        assert_eq!(items[0].play_count, 150);
        assert_eq!(items[0].duration_ms, 210_000);
        assert_eq!(items[0].source_key, "lastfm");
        assert_eq!(items[1].artist, "Solo Artist");

        let err = r#"{"error":17,"message":"Invalid API key"}"#;
        assert!(parse_lastfm_response(err).is_err());
    }

    #[test]
    fn subsonic_song_mapping_and_error_wrapper() {
        let song = serde_json::json!({
            "id": "song-42",
            "title": "Sub Song",
            "artist": "Sub Artist",
            "album": "Sub Album",
            "duration": 245,
            "size": 8123456,
            "playCount": 33,
            "created": "2024-01-01T00:00:00Z",
            "path": "Music/sub.mp3"
        });
        let p = parse_subsonic_song_value(&song).unwrap();
        assert_eq!(p.source_key, "subsonic");
        assert_eq!(p.source_track_id.as_deref(), Some("song-42"));
        assert_eq!(p.play_count, 33);
        assert_eq!(p.duration_ms, 245_000);
        assert_eq!(p.size_bytes, 8_123_456);
        assert_eq!(p.date_added_unix, Some(1_704_067_200));

        assert!(subsonic_response_body(r#"{"subsonic-response":{"status":"failed","error":{"code":40,"message":"Wrong username or password."}}}"#).is_err());
        assert!(subsonic_response_body(r#"{"subsonic-response":{"status":"ok"}}"#).is_ok());
    }

    #[test]
    fn jellyfin_items_mapping() {
        let body = r#"{"Items":[
            {"Id":"jf1","Name":"Jelly Song","Artists":["A1","A2"],"Album":"Alb","Path":"/j/1.flac","RunTimeTicks":18050000000i64,
             "UserData":{"PlayCount":7,"LastPlayedDate":"2024-02-01T12:00:00Z"},"DateCreated":"2023-12-31T23:00:00Z"},
            {"Id":"jf2","Name":"Zero Play","PlayCount":2,"RunTimeTicks":1200000000}
        ]}"#;
        // Note: RunTimeTicks above for item 0 written with `i64` suffix would be invalid JSON; fix literal.
        let body = body.replace("18050000000i64", "18050000000");
        let items = parse_jellyfin_items_response(&body).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].play_count, 7);
        assert_eq!(items[0].duration_ms, 1_805_000);
        assert_eq!(items[0].artist, "A1");
        assert_eq!(items[0].source_key, "jellyfin");
        assert_eq!(items[0].source_track_id.as_deref(), Some("jf1"));
        assert_eq!(items[1].play_count, 2);
        assert_eq!(items[1].duration_ms, 120_000);
    }

    #[test]
    fn miui_official_db_join_recovers_soft_deleted_history_and_download_dates() {
        let db = include_bytes!(concat!(env!("OUT_DIR"), "/com_miui_player_official.db"));
        let items = import_xiaomi_sqlite_bytes(db).unwrap();
        // 5 resolved non-evicted tracks (1$1 duplicated rows merged; 9$orphan skipped) + 205 evicted rows.
        assert_eq!(items.len(), 210, "all soft-deleted history rows past the 200 active cap must be recovered");

        let song_a = items.iter().find(|i| i.source_track_id.as_deref() == Some("1$1")).unwrap();
        assert_eq!(song_a.play_count, 42, "duplicate history rows take max play_count");
        assert_eq!(song_a.last_played_unix, Some(1_705_000_000), "play_history.date_added is last-played");
        assert_eq!(song_a.date_added_unix, Some(1_699_500_000), "$download$ playlist date_member_added wins as download/add date");
        assert_eq!(song_a.duration_ms, 245_000);
        assert_eq!(song_a.size_bytes, 4_000_000);
        assert_eq!(song_a.path.as_deref(), Some("/storage/emulated/0/Music/song_a.mp3"));
        assert_eq!(song_a.uri.as_deref(), Some("content://media/external/audio/media/101"));
        assert_eq!(song_a.title, "Song A");
        assert_eq!(song_a.artist, "Artist A");
        assert_eq!(song_a.source_key, "xiaomi");

        let song_b = items.iter().find(|i| i.source_track_id.as_deref() == Some("1$2")).unwrap();
        assert_eq!(song_b.play_count, 7);
        assert_eq!(song_b.duration_ms, 61_500, "MIUI duration is milliseconds and must not be multiplied");
        assert_eq!(song_b.date_added_unix, Some(1_700_100_000));
        assert_eq!(song_b.last_played_unix, Some(1_704_000_000));

        let cloud_online = items.iter().find(|i| i.source_track_id.as_deref() == Some("3$998877")).unwrap();
        assert_eq!(cloud_online.play_count, 123);
        assert_eq!(cloud_online.title, "Cloud Online Song");
        assert_eq!(cloud_online.artist, "Online Artist");
        assert_eq!(cloud_online.duration_ms, 198_000);
        assert!(cloud_online.path.is_none());

        let cloud_dl = items.iter().find(|i| i.source_track_id.as_deref() == Some("1$4")).unwrap();
        assert_eq!(cloud_dl.play_count, 19);
        assert_eq!(cloud_dl.date_added_unix, Some(1_699_600_000));

        let evicted_last = items.iter().find(|i| i.title == "Evicted Hit 204").expect("soft-deleted history row recovered");
        assert_eq!(evicted_last.play_count, 214);
        assert_eq!(evicted_last.source_track_id.as_deref(), Some("1$1204"));
        assert!(items.iter().all(|i| i.source_track_id.as_deref() != Some("9$orphan")));
    }

    #[test]
    fn xiaomi_provider_json_merges_rows_and_reports_unavailable() {
        let ok = r#"{"available":true,"rows":[
            {"global_id":"1$1","play_count":42,"last_played_unix":1705000000,"path":"/storage/emulated/0/Music/song_a.mp3","content_uri":"content://media/external/audio/media/101","title":"Song A","artist":"Artist A","album":"Album A","duration_ms":245000,"size_bytes":4000000,"date_added_unix":1699500000},
            {"global_id":"1$1","play_count":38,"last_played_unix":1704900000,"path":"/storage/emulated/0/Music/song_a.mp3","title":"Song A","duration_ms":245000},
            {"global_id":"3$55","play_count":9,"title":"Cloud Track","artist":"Cloud","duration_ms":180000},
            {"global_id":"1$2","play_count":0,"path":"/x.mp3","title":"Zero plays skipped"}
        ]}"#;
        let items = import_xiaomi_provider_json(ok).unwrap();
        assert_eq!(items.len(), 2);
        let a = items.iter().find(|i| i.source_track_id.as_deref() == Some("1$1")).unwrap();
        assert_eq!(a.play_count, 42);
        assert_eq!(a.last_played_unix, Some(1_705_000_000));
        assert_eq!(a.date_added_unix, Some(1_699_500_000));
        assert_eq!(a.duration_ms, 245_000);
        assert!(items.iter().any(|i| i.title == "Cloud Track" && i.play_count == 9));

        let unavailable = r#"{"available":false,"error":"SecurityException: permission denied"}"#;
        let err = import_xiaomi_provider_json(unavailable).unwrap_err().to_string();
        assert!(err.contains("permission denied"), "unexpected error: {err}");
    }
}
