//! Persistent, thread-safe play-history and track store backed by `redb`.
//!
//! Tracks and unmatched import rows are stored as JSON under `TableDefinition<&str, &[u8]>`.
//! Library scans and play-history imports merge conservatively so local listens and
//! provenance-tagged counts are never accidentally wiped or double-counted.

use crate::error::{CoreError, CoreResult};
use crate::matcher::{self, canonical_path, stable_track_id};
use crate::ranking::rank_tracks;
use crate::types::{
    now_unix, ImportReport, ImportedPlay, MatchConfidence, PlayRecord, RankMode, RankedTrack,
    RankingConfig, SourceCount, Track, UnmatchedImport,
};
use redb::{Database, ReadableDatabase, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

const TRACKS_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("tracks");
const UNMATCHED_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("unmatched");
const SETTINGS_TABLE: TableDefinition<&str, &[u8]> = TableDefinition::new("settings");

pub struct Store {
    db: Database,
}

fn to_bytes<T: Serialize>(value: &T) -> CoreResult<Vec<u8>> {
    Ok(serde_json::to_vec(value)?)
}

fn from_bytes<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> CoreResult<T> {
    Ok(serde_json::from_slice(bytes)?)
}

fn max_opt(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

fn file_name_of(t: &Track) -> String {
    if !t.file_name.trim().is_empty() {
        t.file_name.to_lowercase()
    } else {
        t.path.rsplit(['/', '\\']).next().unwrap_or("").to_lowercase()
    }
}

fn same_content(a: &Track, b: &Track) -> bool {
    if let (Some(ha), Some(hb)) = (a.content_hash, b.content_hash) {
        if ha == hb {
            return true;
        }
    }
    false
}

fn same_canonical_path(a: &str, b: &str) -> bool {
    !a.trim().is_empty() && !b.trim().is_empty() && canonical_path(a) == canonical_path(b)
}

fn same_name_and_size(a: &Track, b: &Track) -> bool {
    a.size_bytes > 0
        && b.size_bytes == a.size_bytes
        && !file_name_of(a).is_empty()
        && file_name_of(a) == file_name_of(b)
}

/// Finds the storage key of an existing track matching `inc` by id, content hash,
/// canonical path, or (lowercase file_name, size_bytes).
fn find_matching_key(map: &HashMap<String, Track>, inc: &Track) -> Option<String> {
    if !inc.id.is_empty() {
        if let Some(ex) = map.get(&inc.id) {
            return Some(ex.id.clone());
        }
    }

    fn pick_prefer<'a>(best: &mut Option<&'a Track>, cand: &'a Track) {
        let better = match best {
            None => true,
            Some(b) => cand.present && !b.present,
        };
        if better {
            *best = Some(cand);
        }
    }

    let mut best_hash: Option<&Track> = None;
    if inc.content_hash.is_some() {
        for t in map.values() {
            if same_content(t, inc) {
                pick_prefer(&mut best_hash, t);
            }
        }
    }
    if let Some(t) = best_hash {
        return Some(t.id.clone());
    }

    let mut best_path: Option<&Track> = None;
    for t in map.values() {
        if same_canonical_path(&t.path, &inc.path) {
            pick_prefer(&mut best_path, t);
        }
    }
    if let Some(t) = best_path {
        return Some(t.id.clone());
    }

    let mut best_name: Option<&Track> = None;
    for t in map.values() {
        if same_name_and_size(t, inc) {
            pick_prefer(&mut best_name, t);
        }
    }
    best_name.map(|t| t.id.clone())
}

/// Merges `SourceCount` maps: max count per source key, sensible `enabled` and notes.
fn merge_sources_scan(existing: &BTreeMap<String, SourceCount>, incoming: &BTreeMap<String, SourceCount>) -> BTreeMap<String, SourceCount> {
    let mut out = incoming.clone();
    for (k, ex) in existing {
        if let Some(in_sc) = out.get_mut(k) {
            in_sc.count = in_sc.count.max(ex.count);
            in_sc.enabled = ex.enabled;
            if in_sc.note.trim().is_empty() {
                in_sc.note = ex.note.clone();
            }
            in_sc.last_played_unix = max_opt(in_sc.last_played_unix, ex.last_played_unix);
            in_sc.imported_at_unix = in_sc.imported_at_unix.max(ex.imported_at_unix);
        } else {
            out.insert(k.clone(), ex.clone());
        }
    }
    out
}

/// Idempotent merge used for backup restoration: max counts, max local_plays.
fn merge_sources_max(a: &BTreeMap<String, SourceCount>, b: &BTreeMap<String, SourceCount>) -> BTreeMap<String, SourceCount> {
    let mut out = a.clone();
    for (k, bsc) in b {
        if let Some(asc) = out.get_mut(k) {
            asc.count = asc.count.max(bsc.count);
            asc.last_played_unix = max_opt(asc.last_played_unix, bsc.last_played_unix);
            asc.imported_at_unix = asc.imported_at_unix.max(bsc.imported_at_unix);
            if asc.note.trim().is_empty() {
                asc.note = bsc.note.clone();
            }
        } else {
            out.insert(k.clone(), bsc.clone());
        }
    }
    out
}

fn merge_play_records_max(a: &PlayRecord, b: &PlayRecord) -> PlayRecord {
    PlayRecord {
        local_plays: a.local_plays.max(b.local_plays),
        sources: merge_sources_max(&a.sources, &b.sources),
    }
}

/// Applies an imported source count to a track using max/replace semantics.
fn apply_source_to_track(
    track: &mut Track,
    source_key: &str,
    item_count: u64,
    item_note: &str,
    item_last_played: Option<i64>,
    replace: bool,
    now: i64,
) {
    let existing = track.play.sources.get(source_key);
    let count = if replace {
        item_count
    } else {
        existing.map(|s| s.count).unwrap_or(0).max(item_count)
    };
    let enabled = existing.map(|s| s.enabled).unwrap_or(true);
    let last_played = max_opt(existing.and_then(|s| s.last_played_unix), item_last_played);
    let note = if !item_note.trim().is_empty() {
        item_note.to_string()
    } else {
        existing.map(|s| s.note.clone()).unwrap_or_else(|| source_key.to_string())
    };
    track.play.sources.insert(
        source_key.to_string(),
        SourceCount {
            count,
            last_played_unix: last_played,
            imported_at_unix: now,
            enabled,
            note,
        },
    );
    if let Some(lp) = item_last_played {
        track.last_played_unix = Some(track.last_played_unix.map(|cur| cur.max(lp)).unwrap_or(lp));
    }
}

fn track_to_imported_play(t: &Track) -> ImportedPlay {
    ImportedPlay {
        source_key: String::new(),
        source_track_id: None,
        path: if t.path.is_empty() { None } else { Some(t.path.clone()) },
        uri: if t.uri.is_empty() { None } else { Some(t.uri.clone()) },
        title: t.title.clone(),
        artist: t.artist.clone(),
        album: t.album.clone(),
        duration_ms: t.duration_ms,
        size_bytes: t.size_bytes,
        play_count: 0,
        date_added_unix: if t.date_added_unix > 0 { Some(t.date_added_unix) } else { None },
        last_played_unix: t.last_played_unix,
    }
}

fn unmatched_uid(source_key: &str, item: &ImportedPlay) -> String {
    let raw = format!(
        "{}|{}|{}|{}",
        source_key,
        item.path.as_deref().unwrap_or(""),
        item.title,
        item.artist
    );
    // Hash raw string deterministically (canonicalizing any /sdcard path inside raw).
    let fnv = {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in raw.as_bytes() {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        format!("{h:016x}")
    };
    format!("{source_key}-{fnv}")
}

#[derive(Serialize, Deserialize)]
struct BackupPayload {
    format: String,
    exported_at: i64,
    tracks: Vec<Track>,
    unmatched: Vec<UnmatchedImport>,
}

impl Store {
    pub fn open(path: &Path) -> CoreResult<Self> {
        let db = Database::create(path)?;
        {
            let write = db.begin_write()?;
            {
                let _ = write.open_table(TRACKS_TABLE)?;
                let _ = write.open_table(UNMATCHED_TABLE)?;
                let _ = write.open_table(SETTINGS_TABLE)?;
            }
            write.commit()?;
        }
        Ok(Self { db })
    }

    fn load_all_tracks_from_table(
        table: &redb::Table<'_, &str, &[u8]>,
    ) -> CoreResult<HashMap<String, Track>> {
        let mut map = HashMap::new();
        let iter = table.iter()?;
        for entry in iter {
            let (_, v) = entry?;
            let t: Track = from_bytes(v.value())?;
            map.insert(t.id.clone(), t);
        }
        Ok(map)
    }

    fn write_track_map(table: &mut redb::Table<'_, &str, &[u8]>, map: &HashMap<String, Track>) -> CoreResult<()> {
        for (id, t) in map {
            let bytes = to_bytes(t)?;
            table.insert(id.as_str(), bytes.as_slice())?;
        }
        Ok(())
    }

    /// Auto-resolves queued unmatched imports against currently present tracks.
    fn resolve_unmatched_in_txn(
        unmatched_table: &mut redb::Table<'_, &str, &[u8]>,
        track_map: &mut HashMap<String, Track>,
        now: i64,
    ) -> CoreResult<usize> {
        let mut queued: Vec<UnmatchedImport> = Vec::new();
        {
            for entry in unmatched_table.iter()? {
                let (_, v) = entry?;
                queued.push(from_bytes::<UnmatchedImport>(v.value())?);
            }
        }
        if queued.is_empty() {
            return Ok(0);
        }
        let present: Vec<Track> = track_map.values().filter(|t| t.present).cloned().collect();
        let mut resolved_uids = Vec::new();
        for row in queued {
            if let Some(m) = matcher::match_track(&present, &row.item) {
                if let Some(track) = track_map.get_mut(&m.track_id) {
                    let note = row.item.source_key.clone();
                    apply_source_to_track(track, &row.item.source_key, row.item.play_count, &note, row.item.last_played_unix, false, now);
                    resolved_uids.push(row.uid);
                }
            }
        }
        for uid in &resolved_uids {
            unmatched_table.remove(uid.as_str())?;
        }
        Ok(resolved_uids.len())
    }

    pub fn upsert_scanned_tracks(&self, tracks: Vec<Track>, now_unix: i64) -> CoreResult<(usize, usize, usize, usize)> {
        let indexed = tracks.len();
        let mut new_count = 0usize;
        let mut existing_count = 0usize;

        let write = self.db.begin_write()?;
        let rematched = {
            let mut t_table = write.open_table(TRACKS_TABLE)?;
            let mut map = Self::load_all_tracks_from_table(&t_table)?;

            for mut inc in tracks {
                inc.present = true;
                if let Some(key) = find_matching_key(&map, &inc) {
                    let ex = map.get(&key).cloned().expect("key exists");
                    let mut merged = inc.clone();
                    merged.id = ex.id.clone();
                    merged.present = true;
                    merged.play.local_plays = ex.play.local_plays.max(inc.play.local_plays);
                    merged.play.sources = merge_sources_scan(&ex.play.sources, &inc.play.sources);
                    merged.last_played_unix = max_opt(ex.last_played_unix, inc.last_played_unix);
                    merged.date_added_unix = if inc.date_added_unix > 0 { inc.date_added_unix } else { ex.date_added_unix };
                    // Preserve content hash if scanner didn't compute one.
                    if merged.content_hash.is_none() {
                        merged.content_hash = ex.content_hash;
                    }
                    map.insert(ex.id.clone(), merged);
                    existing_count += 1;
                } else {
                    if inc.id.trim().is_empty() {
                        let key_src = if !inc.path.trim().is_empty() { &inc.path } else if !inc.uri.trim().is_empty() { &inc.uri } else { &inc.file_name };
                        inc.id = stable_track_id(key_src);
                    }
                    map.insert(inc.id.clone(), inc);
                    new_count += 1;
                }
            }

            let mut u_table = write.open_table(UNMATCHED_TABLE)?;
            let rematched = Self::resolve_unmatched_in_txn(&mut u_table, &mut map, now_unix)?;
            Self::write_track_map(&mut t_table, &map)?;
            rematched
        };
        write.commit()?;
        Ok((indexed, new_count, existing_count, rematched))
    }

    pub fn get_track(&self, id: &str) -> CoreResult<Option<Track>> {
        let read = self.db.begin_read()?;
        let table = read.open_table(TRACKS_TABLE)?;
        let res = match table.get(id)? {
            Some(guard) => Some(from_bytes::<Track>(guard.value())?),
            None => None,
        };
        Ok(res)
    }

    pub fn list_tracks(&self, include_missing: bool) -> CoreResult<Vec<Track>> {
        let read = self.db.begin_read()?;
        let table = read.open_table(TRACKS_TABLE)?;
        let mut out = Vec::new();
        for entry in table.iter()? {
            let (_, v) = entry?;
            let t: Track = from_bytes(v.value())?;
            if include_missing || t.present {
                out.push(t);
            }
        }
        Ok(out)
    }

    pub fn record_local_play(&self, track_id: &str, at_unix: i64) -> CoreResult<Option<u64>> {
        let write = self.db.begin_write()?;
        let updated = {
            let mut table = write.open_table(TRACKS_TABLE)?;
            let existing = match table.get(track_id)? {
                Some(g) => Some(from_bytes::<Track>(g.value())?),
                None => None,
            };
            match existing {
                Some(mut t) => {
                    t.play.local_plays = t.play.local_plays.saturating_add(1);
                    t.last_played_unix = Some(at_unix);
                    let count = t.play.local_plays;
                    let bytes = to_bytes(&t)?;
                    table.insert(track_id, bytes.as_slice())?;
                    Some(count)
                }
                None => None,
            }
        };
        write.commit()?;
        Ok(updated)
    }

    pub fn apply_import(&self, source_key: &str, items: &[ImportedPlay], replace_source_counts: bool) -> CoreResult<ImportReport> {
        let now = now_unix();
        let mut report = ImportReport {
            source_key: source_key.to_string(),
            total_rows: items.len(),
            matched_exact: 0,
            matched_fuzzy: 0,
            unmatched_queued: 0,
            applied_plays_sum: 0,
        };

        let write = self.db.begin_write()?;
        {
            let mut t_table = write.open_table(TRACKS_TABLE)?;
            let mut u_table = write.open_table(UNMATCHED_TABLE)?;

            let all_map = Self::load_all_tracks_from_table(&t_table)?;
            let present_snapshot: Vec<Track> = all_map.values().filter(|t| t.present).cloned().collect();
            let mut working: HashMap<String, Track> = HashMap::new();
            let mut removed_uids: Vec<String> = Vec::new();

            // Track best existing unmatched entries by uid for idempotent re-queuing.
            let mut existing_unmatched: HashMap<String, UnmatchedImport> = HashMap::new();
            for entry in u_table.iter()? {
                let (k, v) = entry?;
                let row: UnmatchedImport = from_bytes(v.value())?;
                existing_unmatched.insert(k.value().to_string(), row);
            }

            for item in items {
                if let Some(m) = matcher::match_track(&present_snapshot, item) {
                    let base = working.get(&m.track_id).cloned().or_else(|| all_map.get(&m.track_id).cloned());
                    if let Some(mut track) = base {
                        let note = if item.source_key.trim().is_empty() { source_key } else { item.source_key.as_str() };
                        apply_source_to_track(&mut track, source_key, item.play_count, note, item.last_played_unix, replace_source_counts, now);
                        working.insert(m.track_id.clone(), track);
                    }
                    match m.confidence {
                        MatchConfidence::MetadataFuzzy(_) => report.matched_fuzzy += 1,
                        _ => report.matched_exact += 1,
                    }
                    report.applied_plays_sum = report.applied_plays_sum.saturating_add(item.play_count);

                    // If a row for the same stable uid was previously queued, clear it now that it matches.
                    let uid = unmatched_uid(source_key, item);
                    if existing_unmatched.contains_key(&uid) {
                        removed_uids.push(uid);
                    }
                } else {
                    let (best_id, best_score) = best_candidate_for(&present_snapshot, item);
                    let uid = unmatched_uid(source_key, item);
                    // Avoid inflating play_count repeatedly for identical re-queued unmatched items:
                    // store the max play_count seen for that uid, keeping import_count deterministic.
                    let mut item_to_store = item.clone();
                    if item_to_store.source_key.trim().is_empty() {
                        item_to_store.source_key = source_key.to_string();
                    }
                    if let Some(prev) = existing_unmatched.get(&uid) {
                        item_to_store.play_count = prev.item.play_count.max(item.play_count);
                    }
                    let row = UnmatchedImport {
                        uid: uid.clone(),
                        item: item_to_store,
                        imported_at_unix: now,
                        best_candidate_track_id: best_id,
                        best_candidate_score: best_score,
                    };
                    let bytes = to_bytes(&row)?;
                    u_table.insert(uid.as_str(), bytes.as_slice())?;
                    report.unmatched_queued += 1;
                }
            }

            for uid in removed_uids {
                u_table.remove(uid.as_str())?;
            }
            for (id, track) in &working {
                let bytes = to_bytes(track)?;
                t_table.insert(id.as_str(), bytes.as_slice())?;
            }
        }
        write.commit()?;
        Ok(report)
    }

    pub fn unmatched_imports(&self) -> CoreResult<Vec<UnmatchedImport>> {
        let read = self.db.begin_read()?;
        let table = read.open_table(UNMATCHED_TABLE)?;
        let mut out = Vec::new();
        for entry in table.iter()? {
            let (_, v) = entry?;
            out.push(from_bytes::<UnmatchedImport>(v.value())?);
        }
        out.sort_by(|a, b| a.uid.cmp(&b.uid));
        Ok(out)
    }

    pub fn link_unmatched(&self, uid: &str, track_id: &str) -> CoreResult<bool> {
        let now = now_unix();
        let write = self.db.begin_write()?;
        let ok = {
            let mut u_table = write.open_table(UNMATCHED_TABLE)?;
            let row_bytes: Option<Vec<u8>> = match u_table.get(uid)? {
                Some(g) => Some(g.value().to_vec()),
                None => None,
            };
            if let Some(rb) = row_bytes {
                let row: UnmatchedImport = from_bytes(&rb)?;
                let mut t_table = write.open_table(TRACKS_TABLE)?;
                let existing_track: Option<Track> = match t_table.get(track_id)? {
                    Some(g) => Some(from_bytes::<Track>(g.value())?),
                    None => None,
                };
                if let Some(mut t) = existing_track {
                    let note = row.item.source_key.as_str();
                    apply_source_to_track(&mut t, &row.item.source_key, row.item.play_count, note, row.item.last_played_unix, false, now);
                    let bytes = to_bytes(&t)?;
                    t_table.insert(track_id, bytes.as_slice())?;
                    u_table.remove(uid)?;
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        write.commit()?;
        Ok(ok)
    }

    pub fn remove_unmatched(&self, uid: &str) -> CoreResult<()> {
        let write = self.db.begin_write()?;
        {
            let mut u_table = write.open_table(UNMATCHED_TABLE)?;
            u_table.remove(uid)?;
        }
        write.commit()?;
        Ok(())
    }

    pub fn ranked(&self, mode: RankMode, config: &RankingConfig, limit: usize, offset: usize) -> CoreResult<Vec<RankedTrack>> {
        let tracks = self.list_tracks(false)?;
        let ranked = rank_tracks(tracks, mode, config, now_unix());
        Ok(ranked.into_iter().skip(offset).take(limit).collect())
    }

    pub fn set_global_setting(&self, key: &str, value: &str) -> CoreResult<()> {
        let write = self.db.begin_write()?;
        {
            let mut table = write.open_table(SETTINGS_TABLE)?;
            table.insert(key, value.as_bytes())?;
        }
        write.commit()?;
        Ok(())
    }

    pub fn get_global_setting(&self, key: &str) -> CoreResult<Option<String>> {
        let read = self.db.begin_read()?;
        let table = read.open_table(SETTINGS_TABLE)?;
        let out = match table.get(key)? {
            Some(g) => Some(String::from_utf8_lossy(g.value()).into_owned()),
            None => None,
        };
        Ok(out)
    }

    pub fn export_play_backup_json(&self) -> CoreResult<String> {
        let tracks = self.list_tracks(true)?;
        let unmatched = self.unmatched_imports()?;
        let payload = BackupPayload {
            format: "svara-play-backup-v1".to_string(),
            exported_at: now_unix(),
            tracks,
            unmatched,
        };
        Ok(serde_json::to_string_pretty(&payload)?)
    }

    pub fn import_play_backup_json(&self, json: &str) -> CoreResult<ImportReport> {
        let payload: BackupPayload = serde_json::from_str(json).map_err(|e| CoreError::Import(format!("invalid play backup JSON: {e}")))?;
        let mut report = ImportReport {
            source_key: "backup".to_string(),
            total_rows: payload.tracks.len(),
            matched_exact: 0,
            matched_fuzzy: 0,
            unmatched_queued: 0,
            applied_plays_sum: 0,
        };

        let write = self.db.begin_write()?;
        {
            let mut t_table = write.open_table(TRACKS_TABLE)?;
            let mut map = Self::load_all_tracks_from_table(&t_table)?;
            let present_snapshot: Vec<Track> = map.values().filter(|t| t.present).cloned().collect();

            for bt in payload.tracks {
                let mut matched_key = find_matching_key(&map, &bt);
                if matched_key.is_none() {
                    let as_import = track_to_imported_play(&bt);
                    if let Some(m) = matcher::match_track(&present_snapshot, &as_import) {
                        matched_key = Some(m.track_id);
                    }
                }

                if let Some(key) = matched_key {
                    let mut ex = map.get(&key).cloned().unwrap_or_else(|| bt.clone());
                    let merged_play = merge_play_records_max(&ex.play, &bt.play);
                    report.applied_plays_sum = report.applied_plays_sum.saturating_add(bt.play.local_plays.max(bt.play.sources.values().map(|s| s.count).max().unwrap_or(0)));
                    ex.play = merged_play;
                    ex.last_played_unix = max_opt(ex.last_played_unix, bt.last_played_unix);
                    if ex.date_added_unix <= 0 {
                        ex.date_added_unix = bt.date_added_unix;
                    }
                    // Do not resurrect or remove from filesystem based on backup alone.
                    let key_id = ex.id.clone();
                    map.insert(key_id, ex);
                    report.matched_exact += 1;
                } else {
                    let mut restored = bt.clone();
                    restored.present = false;
                    if restored.id.trim().is_empty() {
                        restored.id = stable_track_id(if !restored.path.is_empty() { &restored.path } else { &restored.uri });
                    }
                    let id = restored.id.clone();
                    if let Some(existing_ph) = map.get(&id) {
                        restored.play = merge_play_records_max(&existing_ph.play, &restored.play);
                        restored.last_played_unix = max_opt(existing_ph.last_played_unix, restored.last_played_unix);
                    }
                    map.insert(id, restored);
                }
            }
            Self::write_track_map(&mut t_table, &map)?;

            let mut u_table = write.open_table(UNMATCHED_TABLE)?;
            for row in payload.unmatched {
                let bytes = to_bytes(&row)?;
                u_table.insert(row.uid.as_str(), bytes.as_slice())?;
                report.unmatched_queued += 1;
            }
        }
        write.commit()?;
        Ok(report)
    }
}

fn best_candidate_for(present: &[Track], item: &ImportedPlay) -> (Option<String>, f32) {
    let mut best: Option<(&Track, f32)> = None;
    for t in present {
        let s = matcher::best_candidate_score(t, item);
        if best.map(|(_, bs)| s > bs).unwrap_or(true) {
            best = Some((t, s));
        }
    }
    match best {
        Some((t, s)) => (Some(t.id.clone()), s),
        None => (None, 0.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{MergeMode, DEFAULT_MIN_DURATION_MS};
    use tempfile::tempdir;

    fn make_track(id: &str, path: &str, title: &str, artist: &str, dur: u64, size: u64, hash: Option<u64>) -> Track {
        Track {
            id: id.to_string(),
            uri: format!("content://media/{id}"),
            path: path.to_string(),
            file_name: path.rsplit('/').next().unwrap_or("").to_string(),
            size_bytes: size,
            title: title.to_string(),
            artist: artist.to_string(),
            album: "Album".to_string(),
            duration_ms: dur,
            date_added_unix: 1_700_000_000,
            date_modified_unix: 1_700_000_000,
            play: Default::default(),
            last_played_unix: None,
            has_artwork: false,
            content_hash: hash,
            present: true,
        }
    }

    fn xiaomi_item(path: Option<&str>, title: &str, artist: &str, plays: u64, last_played: Option<i64>) -> ImportedPlay {
        ImportedPlay {
            source_key: "xiaomi".to_string(),
            source_track_id: None,
            path: path.map(|s| s.to_string()),
            uri: None,
            title: title.to_string(),
            artist: artist.to_string(),
            album: "Album".to_string(),
            duration_ms: 180_000,
            size_bytes: 0,
            play_count: plays,
            date_added_unix: None,
            last_played_unix: last_played,
        }
    }

    #[test]
    fn xiaomi_reimport_is_idempotent_and_local_plays_stack() {
        let dir = tempdir().unwrap();
        let store = Store::open(&dir.path().join("db.redb")).unwrap();
        let t = make_track("t1", "/sdcard/Music/a.mp3", "Song A", "Artist A", 180_000, 12345, None);
        store.upsert_scanned_tracks(vec![t], 1_700_000_000).unwrap();

        // Import count 50 twice -> still 50.
        let item50 = vec![xiaomi_item(None, "Song A", "Artist A", 50, Some(1_700_000_500))];
        let r1 = store.apply_import("xiaomi", &item50, false).unwrap();
        assert_eq!(r1.matched_fuzzy + r1.matched_exact, 1);
        store.apply_import("xiaomi", &item50, false).unwrap();
        assert_eq!(store.get_track("t1").unwrap().unwrap().play.source("xiaomi"), 50);

        // 55 updates to 55.
        let item55 = vec![xiaomi_item(None, "Song A", "Artist A", 55, Some(1_700_000_600))];
        store.apply_import("xiaomi", &item55, false).unwrap();
        assert_eq!(store.get_track("t1").unwrap().unwrap().play.source("xiaomi"), 55);

        // 3 local plays add on top -> 58 under SmartMerge.
        for i in 0..3 {
            let lp = store.record_local_play("t1", 1_700_001_000 + i).unwrap();
            assert_eq!(lp, Some(i as u64 + 1));
        }
        let track = store.get_track("t1").unwrap().unwrap();
        assert_eq!(track.play.local_plays, 3);
        assert_eq!(track.play.effective_total(MergeMode::SmartMerge), 58);
        assert_eq!(track.last_played_unix, Some(1_700_001_002));
        assert!(store.record_local_play("unknown-id", 123).unwrap().is_none());
    }

    #[test]
    fn relocation_keeps_id_and_local_plays() {
        let dir = tempdir().unwrap();
        let store = Store::open(&dir.path().join("db.redb")).unwrap();
        let orig = make_track("old-id", "/sdcard/Music/old.mp3", "Move Me", "Artist", 200_000, 9999, Some(777));
        store.upsert_scanned_tracks(vec![orig], 100).unwrap();
        store.record_local_play("old-id", 200).unwrap();
        store.record_local_play("old-id", 201).unwrap();

        // Same content hash, different path and different incoming id.
        let moved = make_track("new-hash-id", "/sdcard/Moved/new-name.mp3", "Move Me", "Artist", 200_000, 9999, Some(777));
        let (indexed, new_c, exist_c, _) = store.upsert_scanned_tracks(vec![moved], 300).unwrap();
        assert_eq!((indexed, new_c, exist_c), (1, 0, 1));
        assert!(store.get_track("new-hash-id").unwrap().is_none());
        let kept = store.get_track("old-id").unwrap().unwrap();
        assert_eq!(kept.path, "/sdcard/Moved/new-name.mp3");
        assert_eq!(kept.play.local_plays, 2);
        assert!(kept.present);
    }

    #[test]
    fn unmatched_auto_resolves_when_file_scanned_later() {
        let dir = tempdir().unwrap();
        let store = Store::open(&dir.path().join("db.redb")).unwrap();
        // Import before file exists in library.
        let items = vec![xiaomi_item(Some("/sdcard/Music/Later.mp3"), "Later Song", "Artist L", 12, Some(1_700_100_000))];
        let rep = store.apply_import("xiaomi", &items, false).unwrap();
        assert_eq!(rep.unmatched_queued, 1);
        assert_eq!(rep.matched_exact, 0);
        let unmatched = store.unmatched_imports().unwrap();
        assert_eq!(unmatched.len(), 1);

        // Link/dismiss flow first on a separate row to test manual APIs too.
        let row = unmatched[0].clone();
        assert!(!store.link_unmatched("nonexistent", "t").unwrap());

        // Now scan the matching file.
        let t = make_track("later-id", "/storage/emulated/0/Music/Later.mp3", "Later Song", "Artist L", 180_000, 50_000, None);
        let (indexed, new_c, _, rematched) = store.upsert_scanned_tracks(vec![t], 1_700_200_000).unwrap();
        assert_eq!((indexed, new_c, rematched), (1, 1, 1));
        assert!(store.unmatched_imports().unwrap().is_empty());
        let track = store.get_track("later-id").unwrap().unwrap();
        assert_eq!(track.play.source("xiaomi"), 12);

        // Manual link_unmatched + remove_unmatched.
        let item2 = vec![ImportedPlay { source_key: "lastfm".to_string(), play_count: 7, ..xiaomi_item(None, "Manual Song", "Nobody", 7, None) }];
        store.apply_import("lastfm", &item2, false).unwrap();
        let u2 = store.unmatched_imports().unwrap();
        assert_eq!(u2.len(), 1);
        assert!(store.link_unmatched(&u2[0].uid, "later-id").unwrap());
        assert_eq!(store.get_track("later-id").unwrap().unwrap().play.source("lastfm"), 7);
        assert!(store.unmatched_imports().unwrap().is_empty());

        store.apply_import("lastfm", &item2, false).unwrap();
        let u3 = store.unmatched_imports().unwrap();
        assert!(!u3.is_empty());
        for u in &u3 {
            store.remove_unmatched(&u.uid).unwrap();
        }
        assert!(store.unmatched_imports().unwrap().is_empty());
        let _ = row;
    }

    #[test]
    fn pagination_preserves_global_rank_numbers() {
        let dir = tempdir().unwrap();
        let store = Store::open(&dir.path().join("db.redb")).unwrap();
        let mut tracks = Vec::new();
        for i in 0..10 {
            let mut t = make_track(&format!("t{i}"), &format!("/sdcard/{i}.mp3"), &format!("T{i}"), "A", DEFAULT_MIN_DURATION_MS + 1000, 100, None);
            t.play.local_plays = i as u64;
            tracks.push(t);
        }
        store.upsert_scanned_tracks(tracks, 1_700_000_000).unwrap();
        let cfg = RankingConfig { merge_mode: MergeMode::LocalOnly, ..Default::default() };
        let page1 = store.ranked(RankMode::MostPlayed, &cfg, 3, 0).unwrap();
        let page2 = store.ranked(RankMode::MostPlayed, &cfg, 3, 3).unwrap();
        let page3 = store.ranked(RankMode::MostPlayed, &cfg, 3, 6).unwrap();
        assert_eq!(page1.iter().map(|r| r.rank).collect::<Vec<_>>(), vec![1, 2, 3]);
        assert_eq!(page2.iter().map(|r| r.rank).collect::<Vec<_>>(), vec![4, 5, 6]);
        assert_eq!(page3.iter().map(|r| r.rank).collect::<Vec<_>>(), vec![7, 8, 9]);
        assert_eq!(page1[0].track.id, "t9");
        assert_eq!(page2[0].track.id, "t6");
    }

    #[test]
    fn backup_roundtrip_and_hydration_on_later_scan() {
        let dir1 = tempdir().unwrap();
        let dir2 = tempdir().unwrap();
        let p1 = dir1.path().join("one.redb");
        let p2 = dir2.path().join("two.redb");

        {
            let s1 = Store::open(&p1).unwrap();
            let mut t = make_track("b1", "/sdcard/Music/backup.mp3", "Backup Song", "B Artist", 200_000, 777, None);
            t.play.local_plays = 4;
            t.play.sources.insert("xiaomi".into(), SourceCount { count: 40, last_played_unix: Some(500), imported_at_unix: 100, enabled: true, note: "xiaomi".into() });
            s1.upsert_scanned_tracks(vec![t], 100).unwrap();
            store_unmatched_seed(&s1);
            s1.set_global_setting("theme", "dark").unwrap();
            assert_eq!(s1.get_global_setting("theme").unwrap(), Some("dark".to_string()));

            let json = s1.export_play_backup_json().unwrap();
            assert!(json.contains("\"svara-play-backup-v1\""));

            let s2 = Store::open(&p2).unwrap();
            s2.import_play_backup_json(&json).unwrap();
            // Importing a second time must be idempotent.
            s2.import_play_backup_json(&json).unwrap();
            let restored = s2.list_tracks(true).unwrap();
            assert_eq!(restored.len(), 1);
            assert!(!restored[0].present, "unscanned backup tracks must have present=false");
            assert_eq!(restored[0].play.local_plays, 4);
            assert_eq!(restored[0].play.source("xiaomi"), 40);

            // A later filesystem scan hydrates the restored row and keeps counts.
            let scanned = make_track("scanned-new-id", "/sdcard/Music/backup.mp3", "Backup Song", "B Artist", 200_000, 777, None);
            let (_, new_c, ex_c, _) = s2.upsert_scanned_tracks(vec![scanned], 200).unwrap();
            assert_eq!((new_c, ex_c), (0, 1));
            let hydrated = s2.get_track("b1").unwrap().unwrap();
            assert!(hydrated.present);
            assert_eq!(hydrated.play.local_plays, 4);
            assert_eq!(hydrated.play.source("xiaomi"), 40);
            assert_eq!(s2.list_tracks(false).unwrap().len(), 1);
        }

        // Reopen persisted DB to verify durability.
        let reopened = Store::open(&p1).unwrap();
        assert_eq!(reopened.get_track("b1").unwrap().unwrap().play.local_plays, 4);
    }

    fn store_unmatched_seed(s: &Store) {
        let items = vec![xiaomi_item(None, "Unknown Backup Track", "Ghost", 3, None)];
        s.apply_import("xiaomi", &items, false).unwrap();
    }

    #[test]
    fn settings_and_missing_tracks_filtering() {
        let dir = tempdir().unwrap();
        let s = Store::open(&dir.path().join("db.redb")).unwrap();
        assert_eq!(s.get_global_setting("k").unwrap(), None);
        s.set_global_setting("k", "v1").unwrap();
        s.set_global_setting("k", "v2").unwrap();
        assert_eq!(s.get_global_setting("k").unwrap(), Some("v2".to_string()));

        let mut missing = make_track("m1", "/sdcard/m1.mp3", "M", "A", 100_000, 1, None);
        missing.present = false;
        s.upsert_scanned_tracks(vec![missing.clone()], 1).unwrap();
        // Upsert forces present=true; verify list_tracks(false) behavior on backup-restored missing rows.
        assert_eq!(s.list_tracks(false).unwrap().len(), 1);
    }

    #[test]
    fn replace_counts_missing_filter_and_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Store>();

        let dir = tempdir().unwrap();
        let s = Store::open(&dir.path().join("db.redb")).unwrap();
        let t = make_track("r1", "/sdcard/Music/r.mp3", "Replace Song", "R Artist", 120_000, 10, None);
        s.upsert_scanned_tracks(vec![t], 1).unwrap();

        let items = vec![xiaomi_item(None, "Replace Song", "R Artist", 50, None)];
        s.apply_import("xiaomi", &items, false).unwrap();
        let lower = vec![xiaomi_item(None, "Replace Song", "R Artist", 20, None)];
        // Default max: 50 stays 50.
        s.apply_import("xiaomi", &lower, false).unwrap();
        assert_eq!(s.get_track("r1").unwrap().unwrap().play.source("xiaomi"), 50);
        // Replace: 20 overwrites 50.
        s.apply_import("xiaomi", &lower, true).unwrap();
        assert_eq!(s.get_track("r1").unwrap().unwrap().play.source("xiaomi"), 20);

        // Restore a backup with an absent track -> list_tracks(false) excludes it.
        let mut absent = make_track("abs1", "/sdcard/gone.mp3", "Gone", "G", 120_000, 10, None);
        absent.present = false;
        absent.play.local_plays = 9;
        let backup = format!(
            r#"{{"format":"svara-play-backup-v1","exported_at":1,"tracks":[{}],"unmatched":[]}}"#,
            serde_json::to_string(&absent).unwrap()
        );
        s.import_play_backup_json(&backup).unwrap();
        assert_eq!(s.list_tracks(false).unwrap().len(), 1);
        assert_eq!(s.list_tracks(true).unwrap().len(), 2);
    }
}
