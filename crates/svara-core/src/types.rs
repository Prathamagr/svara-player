use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Minimum length rule: strictly greater than 1:00 (60_000 ms).
pub const DEFAULT_MIN_DURATION_MS: u64 = 60_000;

pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Known provenance keys stored in `PlayRecord.sources`.
pub mod source_keys {
    pub const TAGS: &str = "tags";
    pub const XIAOMI: &str = "xiaomi";
    pub const LASTFM: &str = "lastfm";
    pub const SUBSONIC: &str = "subsonic";
    pub const JELLYFIN: &str = "jellyfin";
    pub const MANUAL: &str = "manual";
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MergeMode {
    /// `local_plays` + maximum among enabled imported historical sources.
    /// Prevents double-counting the same listen present in both PCNT tags and Xiaomi DB.
    SmartMerge,
    /// `local_plays` + sum of enabled imported sources (user-controlled per-source toggles).
    SumSources,
    /// `local_plays` only.
    LocalOnly,
}

impl Default for MergeMode {
    fn default() -> Self {
        Self::SmartMerge
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SourceCount {
    pub count: u64,
    pub last_played_unix: Option<i64>,
    pub imported_at_unix: i64,
    pub enabled: bool,
    pub note: String,
}

/// Per-track play statistics. `local_plays` only ever grows from listening in Svara.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct PlayRecord {
    pub local_plays: u64,
    pub sources: BTreeMap<String, SourceCount>,
}

impl PlayRecord {
    pub fn source(&self, key: &str) -> u64 {
        self.sources.get(key).map(|s| s.count).unwrap_or(0)
    }

    pub fn effective_total(&self, merge: MergeMode) -> u64 {
        match merge {
            MergeMode::LocalOnly => self.local_plays,
            MergeMode::SmartMerge => {
                let best_external = self.sources.values().filter(|s| s.enabled).map(|s| s.count).max().unwrap_or(0);
                self.local_plays.saturating_add(best_external)
            }
            MergeMode::SumSources => {
                let sum: u64 = self.sources.values().filter(|s| s.enabled).map(|s| s.count).sum();
                self.local_plays.saturating_add(sum)
            }
        }
    }

    pub fn is_zero(&self, merge: MergeMode) -> bool {
        self.effective_total(merge) == 0
    }
}

/// A music file discovered on device. Metadata fields are refreshed on rescan while
/// all play history is preserved by the store.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Track {
    pub id: String,
    /// `content://media/...` URI on Android, or a path/URL on other platforms.
    pub uri: String,
    /// Absolute filesystem path when known (may be empty for MediaStore-only items).
    pub path: String,
    pub file_name: String,
    pub size_bytes: u64,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u64,
    /// Seconds since Unix epoch (MediaStore DATE_ADDED, file ctime/mtime, or imported date).
    pub date_added_unix: i64,
    pub date_modified_unix: i64,
    pub play: PlayRecord,
    pub last_played_unix: Option<i64>,
    pub has_artwork: bool,
    /// Weak acoustic/content fingerprint (size + head/tail sample hash) for moved-file matching.
    pub content_hash: Option<u64>,
    pub present: bool,
}

impl Track {
    pub fn passes_duration(&self, min_duration_ms: u64) -> bool {
        self.duration_ms > min_duration_ms
    }

    pub fn display_title(&self) -> &str {
        if self.title.trim().is_empty() { &self.file_name } else { &self.title }
    }

    pub fn display_artist(&self) -> &str {
        if self.artist.trim().is_empty() { "Unknown artist" } else { &self.artist }
    }
}

/// Lightweight metadata candidate supplied by filesystem or MediaStore before lofty parsing.
#[derive(Debug, Clone)]
pub struct ScanCandidate {
    pub uri: String,
    pub path: String,
    pub size_bytes: u64,
    /// Hint from MediaStore; 0 means unknown and must be read from the file header.
    pub duration_hint_ms: u64,
    pub date_added_unix: i64,
    pub date_modified_unix: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RankMode {
    /// Xiaomi-inspired: play history + freshness/date-added decay.
    SmartMix,
    /// Pure play count, tie-broken by last played then date added.
    MostPlayed,
    /// Newest additions first (respecting play counts as tie-breaker).
    RecentlyAdded,
    /// Highly played in the past, not played in a long time (rediscover favorites).
    ForgottenFavorites,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct RankingConfig {
    pub merge_mode: MergeMode,
    pub play_weight: f64,
    pub recency_weight: f64,
    pub freshness_halflife_days: f64,
    pub min_duration_ms: u64,
}

impl Default for RankingConfig {
    fn default() -> Self {
        Self {
            merge_mode: MergeMode::SmartMerge,
            play_weight: 3.0,
            recency_weight: 2.0,
            freshness_halflife_days: 60.0,
            min_duration_ms: DEFAULT_MIN_DURATION_MS,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RankedTrack {
    pub track: Track,
    pub effective_plays: u64,
    pub score: f64,
    pub rank: usize,
}

/// One row imported from an external source (Xiaomi DB, Last.fm, Subsonic, tags, etc.).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportedPlay {
    pub source_key: String,
    pub source_track_id: Option<String>,
    pub path: Option<String>,
    pub uri: Option<String>,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u64,
    pub size_bytes: u64,
    pub play_count: u64,
    pub date_added_unix: Option<i64>,
    pub last_played_unix: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnmatchedImport {
    pub uid: String,
    pub item: ImportedPlay,
    pub imported_at_unix: i64,
    pub best_candidate_track_id: Option<String>,
    pub best_candidate_score: f32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImportReport {
    pub source_key: String,
    pub total_rows: usize,
    pub matched_exact: usize,
    pub matched_fuzzy: usize,
    pub unmatched_queued: usize,
    pub applied_plays_sum: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScanReport {
    pub candidates_seen: usize,
    pub non_mp3_skipped: usize,
    pub short_skipped: usize,
    pub metadata_errors: usize,
    pub tracks_indexed: usize,
    pub new_tracks: usize,
    pub existing_tracks: usize,
    pub rematched_imports: usize,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MatchConfidence {
    ExactPath,
    ExactUri,
    ContentHash,
    FilenameAndSize,
    MetadataFuzzy(f32),
}

#[derive(Debug, Clone, PartialEq)]
pub struct MatchResult {
    pub track_id: String,
    pub confidence: MatchConfidence,
}
