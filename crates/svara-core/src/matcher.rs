//! Track matching between imported play-history rows and local library tracks,
//! plus lightweight path/text normalization and weak content hashing.

use crate::types::{ImportedPlay, MatchConfidence, MatchResult, Track};
use std::collections::BTreeSet;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

pub const FUZZY_THRESHOLD: f32 = 0.72;

const AUDIO_EXTS: &[&str] = &[
    "mp3", "flac", "m4a", "m4b", "aac", "ogg", "oga", "opus", "wav", "wave", "wma", "ape", "aiff",
    "aif", "alac", "webm", "wv", "dsf", "dff",
];

/// Lowercases, strips audio file extensions, folds Latin diacritics to ASCII,
/// removes `feat.`/`ft.` suffixes and punctuation (collapsing whitespace), while
/// preserving CJK and other non-Latin letters.
pub fn normalize_text(s: &str) -> String {
    let mut t = s.trim().to_lowercase();

    // Strip known audio extension at the very end.
    for ext in AUDIO_EXTS {
        let suffix = format!(".{ext}");
        if t.ends_with(&suffix) {
            t.truncate(t.len() - suffix.len());
            break;
        }
    }

    // Remove bracketed/unbracketed feat./ft. annotations.
    let t = strip_feat_parts(&t);

    let mut out = String::with_capacity(t.len());
    for ch in t.chars() {
        match fold_diacritic(ch) {
            Some(rep) => {
                for fc in rep.chars() {
                    if fc.is_alphanumeric() {
                        out.push(fc);
                    } else {
                        out.push(' ');
                    }
                }
            }
            None => {
                if ch.is_alphanumeric() {
                    out.push(ch);
                } else {
                    out.push(' ');
                }
            }
        }
    }

    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_feat_word(word: &str) -> bool {
    word == "feat" || word == "feat." || word == "ft" || word == "ft." || word.starts_with("feat.") || word.starts_with("ft.")
}

fn strip_feat_parts(s: &str) -> String {
    // First drop bracket groups that denote featured artists, e.g. "(feat. X)" or "[ft. X]".
    let mut without_brackets = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '(' || chars[i] == '[' {
            let close = if chars[i] == '(' { ')' } else { ']' };
            let mut j = i + 1;
            while j < chars.len() && chars[j] != close {
                j += 1;
            }
            if j < chars.len() {
                let inner: String = chars[i + 1..j].iter().collect();
                let trimmed = inner.trim();
                let first = trimmed.split_whitespace().next().unwrap_or("");
                if is_feat_word(first) || trimmed.contains("feat.") || trimmed.contains(" ft. ") {
                    without_brackets.push(' ');
                    i = j + 1;
                    continue;
                }
            }
        }
        without_brackets.push(chars[i]);
        i += 1;
    }

    // Then cut any remaining trailing " feat. X" / " ft. X" / " - feat X" suffix.
    let mut cut = without_brackets.len();
    for pat in [" feat.", " ft.", " feat ", " ft ", "-feat.", "-ft."] {
        if let Some(pos) = without_brackets.find(pat) {
            cut = cut.min(pos);
        }
    }
    without_brackets[..cut].to_string()
}

/// Folds common Latin-1 and Latin Extended-A lowercase letters to ASCII.
/// Non-Latin letters (CJK, Cyrillic, Greek, etc.) are returned unchanged.
fn fold_diacritic(c: char) -> Option<&'static str> {
    Some(match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => "a",
        'æ' => "ae",
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => "c",
        'ď' | 'đ' | 'ð' => "d",
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => "e",
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => "g",
        'ĥ' | 'ħ' => "h",
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => "i",
        'ĳ' => "ij",
        'ĵ' => "j",
        'ķ' => "k",
        'ĺ' | 'ļ' | 'ľ' | 'ŀ' | 'ł' => "l",
        'ñ' | 'ń' | 'ņ' | 'ň' => "n",
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => "o",
        'œ' => "oe",
        'ŕ' | 'ŗ' | 'ř' => "r",
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => "s",
        'ß' => "ss",
        'ţ' | 'ť' | 'ŧ' | 'ț' => "t",
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => "u",
        'ŵ' => "w",
        'ý' | 'ÿ' | 'ŷ' => "y",
        'ź' | 'ż' | 'ž' => "z",
        'þ' => "th",
        _ => return None,
    })
}

/// Canonicalizes Android storage prefixes and URI scheme for path comparison.
pub(crate) fn canonical_path(p: &str) -> String {
    let mut s = p.trim().replace('\\', "/");
    if let Some(rest) = s.strip_prefix("file://") {
        s = rest.to_string();
    }
    // Collapse duplicate slashes (except leading double slash if any).
    while s.contains("//") {
        s = s.replace("//", "/");
    }
    for prefix in ["/sdcard", "/storage/self/primary"] {
        if s == prefix {
            return "/storage/emulated/0".to_string();
        }
        if let Some(rest) = s.strip_prefix(&format!("{prefix}/")) {
            return format!("/storage/emulated/0/{rest}");
        }
    }
    while s.ends_with('/') && s.len() > 1 {
        s.pop();
    }
    s
}

/// Basename (lowercased) of a path or URI string.
pub(crate) fn basename_lower(p: &str) -> String {
    let s = p.replace('\\', "/");
    let name = s.rsplit('/').next().unwrap_or(&s);
    // Strip query parameters if it came from a content URI/path URL.
    let name = name.split('?').next().unwrap_or(name);
    name.to_lowercase()
}

fn strip_audio_ext_str(s: &str) -> String {
    let lower = s.to_lowercase();
    for ext in AUDIO_EXTS {
        let suffix = format!(".{ext}");
        if lower.ends_with(&suffix) {
            return s[..s.len() - suffix.len()].to_string();
        }
    }
    s.to_string()
}

/// FNV-1a 64-bit hash formatted as 16 lowercase hex characters.
pub(crate) fn fnv1a_hex(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Deterministic 16-char hex track id from a canonical path/URI.
pub fn stable_track_id(canonical_key: &str) -> String {
    let canon = canonical_path(canonical_key);
    fnv1a_hex(canon.as_bytes())
}

/// Fast weak hash of file size + first 32 KiB + last 32 KiB (FNV-1a 64).
pub fn compute_content_hash(path: &Path) -> Option<u64> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let sample: u64 = 32 * 1024;

    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    feed(&len.to_le_bytes());

    let head_len = sample.min(len) as usize;
    let mut head = vec![0u8; head_len];
    f.read_exact(&mut head).ok()?;
    feed(&head);

    if len > sample {
        let tail_len = sample.min(len) as usize;
        f.seek(SeekFrom::End(-(tail_len as i64))).ok()?;
        let mut tail = vec![0u8; tail_len];
        f.read_exact(&mut tail).ok()?;
        feed(&tail);
    }
    Some(hash)
}

fn token_set(s: &str) -> BTreeSet<&str> {
    s.split_whitespace().filter(|t| !t.is_empty()).collect()
}

fn similarity(a: &str, b: &str) -> f32 {
    if a.is_empty() || b.is_empty() {
        return -1.0; // sentinel: unknown
    }
    if a == b {
        return 1.0;
    }
    let ta = token_set(a);
    let tb = token_set(b);
    if ta.is_empty() || tb.is_empty() {
        return 0.0;
    }
    let inter = ta.intersection(&tb).count() as f32;
    let union = ta.union(&tb).count() as f32;
    let jaccard = inter / union;
    // Containment helps short titles embedded in longer strings.
    let containment = inter / (ta.len().min(tb.len()) as f32);
    jaccard.max(containment * 0.85)
}

fn file_stem_lower(p: &str) -> String {
    let base = basename_lower(p);
    let stem = strip_audio_ext_str(&base);
    normalize_text(&stem)
}

/// Scores candidate compatibility in `0.0..=1.0` combining title, artist, album,
/// duration closeness (within ±3s) and filename similarity.
pub fn best_candidate_score(track: &Track, item: &ImportedPlay) -> f32 {
    let item_title_norm = if item.title.trim().is_empty() {
        item.path.as_deref().map(file_stem_lower).unwrap_or_default()
    } else {
        normalize_text(&item.title)
    };
    let track_title_norm = if track.title.trim().is_empty() {
        if !track.file_name.trim().is_empty() {
            normalize_text(&strip_audio_ext_str(&track.file_name))
        } else {
            file_stem_lower(&track.path)
        }
    } else {
        normalize_text(&track.title)
    };

    let raw_title_sim = similarity(&item_title_norm, &track_title_norm);
    let title_sim = if raw_title_sim < 0.0 { 0.5 } else { raw_title_sim };

    // Artist similarity (neutral 0.5 when either side is unknown).
    let ia = normalize_text(&item.artist);
    let ta = normalize_text(&track.artist);
    let artist_raw = similarity(&ia, &ta);
    let artist_sim = if artist_raw < 0.0 { 0.5 } else { artist_raw };

    // Album weak signal (neutral 0.4 when unknown).
    let ialb = normalize_text(&item.album);
    let talb = normalize_text(&track.album);
    let album_raw = similarity(&ialb, &talb);
    let album_sim = if album_raw < 0.0 { 0.4 } else { album_raw };

    // Duration closeness within ±3s.
    let duration_sim = if item.duration_ms > 0 && track.duration_ms > 0 {
        let diff = item.duration_ms.abs_diff(track.duration_ms) as f32;
        if diff <= 3000.0 {
            1.0 - 0.4 * (diff / 3000.0)
        } else if diff <= 15_000.0 {
            0.2 * (1.0 - (diff - 3000.0) / 12_000.0)
        } else {
            0.0
        }
    } else {
        0.4
    };

    // Filename match against track file_name (or path basename).
    let item_fname_stem = item.path.as_deref().map(file_stem_lower).unwrap_or_default();
    let track_fname_stem = if !track.file_name.trim().is_empty() {
        normalize_text(&strip_audio_ext_str(&track.file_name))
    } else {
        file_stem_lower(&track.path)
    };
    let fname_raw = similarity(&item_fname_stem, &track_fname_stem);
    let fname_sim = if fname_raw < 0.0 { 0.3 } else { fname_raw };

    let mut score = 0.50 * title_sim
        + 0.22 * artist_sim
        + 0.05 * album_sim
        + 0.13 * duration_sim
        + 0.10 * fname_sim;

    // Never allow completely different titles (or completely different artists)
    // to reach the fuzzy match threshold on metadata coincidence alone.
    if raw_title_sim >= 0.0 && raw_title_sim < 0.25 {
        score = score.min(0.50);
    }
    if artist_raw >= 0.0 && artist_raw < 0.15 {
        score = score.min(FUZZY_THRESHOLD - 0.02);
    }

    score.clamp(0.0, 1.0)
}

/// Tiered matching: exact path/URI -> filename+size -> guarded fuzzy metadata.
pub fn match_track(tracks: &[Track], item: &ImportedPlay) -> Option<MatchResult> {
    let present: Vec<&Track> = tracks.iter().filter(|t| t.present).collect();

    // 1a. Exact normalized path.
    if let Some(ipath) = item.path.as_deref().filter(|p| !p.trim().is_empty()) {
        let ic = canonical_path(ipath);
        if let Some(t) = present.iter().find(|t| !t.path.trim().is_empty() && canonical_path(&t.path) == ic) {
            return Some(MatchResult {
                track_id: t.id.clone(),
                confidence: MatchConfidence::ExactPath,
            });
        }
    }

    // 1b. Exact URI.
    if let Some(iuri) = item.uri.as_deref().filter(|u| !u.trim().is_empty()) {
        if let Some(t) = present.iter().find(|t| t.uri == *iuri) {
            return Some(MatchResult {
                track_id: t.id.clone(),
                confidence: MatchConfidence::ExactUri,
            });
        }
    }

    // 2. Filename + size (size_bytes > 0).
    if item.size_bytes > 0 {
        if let Some(ipath) = item.path.as_deref() {
            let ibase = basename_lower(ipath);
            let mut best_fn: Option<(&Track, f32)> = None;
            for t in &present {
                let tbase = if !t.file_name.trim().is_empty() {
                    t.file_name.to_lowercase()
                } else {
                    basename_lower(&t.path)
                };
                if tbase == ibase && t.size_bytes == item.size_bytes {
                    let sc = best_candidate_score(t, item);
                    if best_fn.map(|(_, bs)| sc > bs).unwrap_or(true) {
                        best_fn = Some((t, sc));
                    }
                }
            }
            if let Some((t, _)) = best_fn {
                return Some(MatchResult {
                    track_id: t.id.clone(),
                    confidence: MatchConfidence::FilenameAndSize,
                });
            }
        }
    }

    // 3. Fuzzy metadata score >= threshold, rejecting ambiguous ties.
    let mut scored: Vec<(&Track, f32)> = present
        .iter()
        .map(|t| (*t, best_candidate_score(t, item)))
        .filter(|(_, s)| *s >= FUZZY_THRESHOLD)
        .collect();
    if scored.is_empty() {
        return None;
    }
    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    let (best, best_score) = scored[0];

    let near_ties: Vec<&Track> = scored
        .iter()
        .filter(|(_, s)| best_score - *s <= 0.01)
        .map(|(t, _)| *t)
        .collect();
    if near_ties.len() > 1 {
        let best_artist = normalize_text(&best.artist);
        for other in &near_ties {
            if other.id != best.id {
                let other_artist = normalize_text(&other.artist);
                // Different artists (both known and distinct, or one unknown) are ambiguous.
                if other_artist != best_artist || other_artist.is_empty() {
                    return None;
                }
            }
        }
    }

    Some(MatchResult {
        track_id: best.id.clone(),
        confidence: MatchConfidence::MetadataFuzzy(best_score),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_track(id: &str, path: &str, title: &str, artist: &str, dur_ms: u64, size: u64) -> Track {
        Track {
            id: id.to_string(),
            uri: format!("content://media/external/audio/media/{id}"),
            path: path.to_string(),
            file_name: path.rsplit('/').next().unwrap_or("").to_string(),
            size_bytes: size,
            title: title.to_string(),
            artist: artist.to_string(),
            album: "Album".to_string(),
            duration_ms: dur_ms,
            date_added_unix: 1_700_000_000,
            date_modified_unix: 1_700_000_000,
            play: Default::default(),
            last_played_unix: None,
            has_artwork: false,
            content_hash: None,
            present: true,
        }
    }

    fn make_item(path: Option<&str>, title: &str, artist: &str, dur_ms: u64, size: u64) -> ImportedPlay {
        ImportedPlay {
            source_key: "xiaomi".to_string(),
            source_track_id: None,
            path: path.map(|s| s.to_string()),
            uri: None,
            title: title.to_string(),
            artist: artist.to_string(),
            album: "Album".to_string(),
            duration_ms: dur_ms,
            size_bytes: size,
            play_count: 5,
            date_added_unix: None,
            last_played_unix: None,
        }
    }

    #[test]
    fn normalization_preserves_cjk_and_strips_noise() {
        assert_eq!(normalize_text("夜曲 (feat. 某人).mp3"), "夜曲");
        assert_eq!(normalize_text("Beyoncé — Déjà Vu [ft. Jay-Z].MP3"), "beyonce deja vu");
        assert_eq!(normalize_text("  Héllo,   Wörld! "), "hello world");
        assert_eq!(normalize_text("初音ミク - 千本桜"), "初音ミク 千本桜");
        assert_eq!(normalize_text("Сергей Лазарев.mp3"), "сергей лазарев");
    }

    #[test]
    fn stable_id_canonicalizes_sdcard_prefixes() {
        let a = stable_track_id("/sdcard/Music/a.mp3");
        let b = stable_track_id("/storage/emulated/0/Music/a.mp3");
        let c = stable_track_id("file:///sdcard/Music/a.mp3");
        assert_eq!(a, b);
        assert_eq!(a, c);
        assert_eq!(a.len(), 16);
        assert!(a.chars().all(|ch| ch.is_ascii_hexdigit()));
    }

    #[test]
    fn content_hash_ignores_nothing_important_and_reads_samples() {
        let dir = std::env::temp_dir().join(format!("svara-hash-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p1 = dir.join("a.bin");
        let p2 = dir.join("b.bin");
        let mut data = vec![7u8; 100_000];
        std::fs::write(&p1, &data).unwrap();
        std::fs::write(&p2, &data).unwrap();
        assert_eq!(compute_content_hash(&p1), compute_content_hash(&p2));
        data[90_000] = 99; // change tail sample
        std::fs::write(&p2, &data).unwrap();
        assert_ne!(compute_content_hash(&p1), compute_content_hash(&p2));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn tiered_matching_paths_size_and_fuzzy() {
        let tracks = vec![make_track("t1", "/sdcard/Music/song.mp3", "Song Title", "Artist X", 200_000, 5000)];
        let item = make_item(Some("/storage/emulated/0/Music/song.mp3"), "Other", "Y", 1000, 1);
        let m = match_track(&tracks, &item).unwrap();
        assert_eq!(m.track_id, "t1");
        assert_eq!(m.confidence, MatchConfidence::ExactPath);

        // Filename + size match on a different path.
        let item2 = make_item(Some("/storage/emulated/0/Other/song.mp3"), "Wrong", "Wrong", 1000, 5000);
        let m2 = match_track(&tracks, &item2).unwrap();
        assert_eq!(m2.confidence, MatchConfidence::FilenameAndSize);

        // Fuzzy metadata match without size or filename.
        let item3 = make_item(None, "Song Title", "Artist X", 201_000, 0);
        let m3 = match_track(&tracks, &item3).unwrap();
        assert_eq!(m3.track_id, "t1");
        assert!(matches!(m3.confidence, MatchConfidence::MetadataFuzzy(s) if s >= FUZZY_THRESHOLD));
    }

    #[test]
    fn completely_different_titles_and_ambiguous_ties_rejected() {
        let tracks = vec![make_track("t1", "/sdcard/a.mp3", "Alpha Beta Gamma", "Artist A", 200_000, 5000)];
        let item = make_item(None, "Completely Unrelated Title XYZ", "Different Person", 200_000, 0);
        assert!(best_candidate_score(&tracks[0], &item) < FUZZY_THRESHOLD);
        assert!(match_track(&tracks, &item).is_none());

        // Two tracks with identical title/duration, different artists.
        let amb_tracks = vec![
            make_track("a1", "/sdcard/a1.mp3", "Same Song", "Artist One", 180_000, 1000),
            make_track("a2", "/sdcard/a2.mp3", "Same Song", "Artist Two", 180_000, 1000),
        ];
        let amb_item = make_item(None, "Same Song", "", 180_000, 0);
        assert!(match_track(&amb_tracks, &amb_item).is_none());
    }

    #[test]
    fn exact_uri_tier_matches_by_uri() {
        let tracks = vec![make_track("t1", "/sdcard/Music/song.mp3", "Song Title", "Artist X", 200_000, 5000)];
        let mut item = make_item(None, "Different Title", "Different Artist", 1000, 0);
        item.uri = Some("content://media/external/audio/media/t1".to_string());
        let m = match_track(&tracks, &item).unwrap();
        assert_eq!(m.track_id, "t1");
        assert_eq!(m.confidence, MatchConfidence::ExactUri);
    }
}
