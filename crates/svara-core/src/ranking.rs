//! Play-count provenance aware ranking modes and presets.

use crate::types::{MergeMode, RankMode, RankedTrack, RankingConfig, Track};

const SECONDS_PER_DAY: f64 = 86_400.0;

/// Computes `(effective_plays, score)` for a track under the given ranking mode.
///
/// Freshness uses a true half-life exponential decay `0.5^(age_days / halflife_days)`
/// (equivalent to `exp(-ln(2) * age_days / halflife_days)`), so halving interval
/// reduces freshness by half rather than decaying linearly.
pub fn compute_score(track: &Track, mode: RankMode, config: &RankingConfig, now_unix: i64) -> (u64, f64) {
    let effective_plays = track.play.effective_total(config.merge_mode);

    let added = if track.date_added_unix > 0 {
        track.date_added_unix
    } else {
        track.date_modified_unix
    };
    let age_days = if added > 0 {
        (now_unix - added).max(0) as f64 / SECONDS_PER_DAY
    } else {
        0.0
    };

    let halflife = config.freshness_halflife_days.max(0.001);
    let ln2 = std::f64::consts::LN_2;
    let freshness = (-ln2 * age_days / halflife).exp();

    let last_played_recency_decay = match track.last_played_unix {
        Some(ts) if ts > 0 => {
            let days = (now_unix - ts).max(0) as f64 / SECONDS_PER_DAY;
            (-ln2 * days / halflife).exp()
        }
        _ => 0.0,
    };

    let plays = effective_plays as f64;
    let score = match mode {
        RankMode::SmartMix => {
            // Play count dominates via logarithmic compression; age and last-played add freshness.
            // Monotonically non-decreasing in effective_plays.
            config.play_weight * (1.0 + plays).ln()
                + config.recency_weight * freshness
                + 0.15 * last_played_recency_decay
        }
        RankMode::MostPlayed => plays,
        RankMode::RecentlyAdded => track.date_added_unix as f64,
        RankMode::ForgottenFavorites => {
            let days_since_last_play = match track.last_played_unix {
                Some(ts) if ts > 0 => (now_unix - ts).max(0) as f64 / SECONDS_PER_DAY,
                _ => {
                    if added > 0 {
                        age_days.max(30.0)
                    } else {
                        365.0
                    }
                }
            };
            let factor = (0.2 + days_since_last_play / 30.0).min(5.0).max(0.2);
            plays * factor
        }
    };

    (effective_plays, score)
}

/// Filters present tracks strictly longer than `config.min_duration_ms`, ranks them
/// globally (`rank = 1..N`) with deterministic tie-breaking.
pub fn rank_tracks(
    tracks: Vec<Track>,
    mode: RankMode,
    config: &RankingConfig,
    now_unix: i64,
) -> Vec<RankedTrack> {
    let mut ranked: Vec<RankedTrack> = tracks
        .into_iter()
        .filter(|t| t.present && t.duration_ms > config.min_duration_ms)
        .map(|track| {
            let (effective_plays, score) = compute_score(&track, mode, config, now_unix);
            RankedTrack {
                track,
                effective_plays,
                score,
                rank: 0,
            }
        })
        .collect();

    ranked.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.effective_plays.cmp(&a.effective_plays))
            .then_with(|| {
                let a_lp = a.track.last_played_unix.unwrap_or(a.track.date_added_unix);
                let b_lp = b.track.last_played_unix.unwrap_or(b.track.date_added_unix);
                b_lp.cmp(&a_lp)
            })
            .then_with(|| b.track.date_added_unix.cmp(&a.track.date_added_unix))
            .then_with(|| a.track.title.to_lowercase().cmp(&b.track.title.to_lowercase()))
            .then_with(|| a.track.id.cmp(&b.track.id))
    });

    for (i, rt) in ranked.iter_mut().enumerate() {
        rt.rank = i + 1;
    }
    ranked
}

/// Named ranking presets: `"xiaomi"`, `"pure_plays"`, `"fresh"`, else default.
pub fn config_for_preset(name: &str) -> RankingConfig {
    match name.trim().to_ascii_lowercase().as_str() {
        "xiaomi" => RankingConfig {
            merge_mode: MergeMode::SmartMerge,
            play_weight: 3.0,
            recency_weight: 2.0,
            freshness_halflife_days: 60.0,
            ..RankingConfig::default()
        },
        "pure_plays" => RankingConfig {
            merge_mode: MergeMode::SumSources,
            play_weight: 5.0,
            recency_weight: 0.0,
            freshness_halflife_days: 3650.0,
            ..RankingConfig::default()
        },
        "fresh" => RankingConfig {
            merge_mode: MergeMode::SmartMerge,
            play_weight: 1.0,
            recency_weight: 8.0,
            freshness_halflife_days: 21.0,
            ..RankingConfig::default()
        },
        _ => RankingConfig::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::SourceCount;

    fn track(id: &str, dur_ms: u64, added: i64, last: Option<i64>) -> Track {
        Track {
            id: id.to_string(),
            uri: format!("content://{id}"),
            path: format!("/sdcard/{id}.mp3"),
            file_name: format!("{id}.mp3"),
            size_bytes: 1000,
            title: id.to_string(),
            artist: "A".to_string(),
            album: "B".to_string(),
            duration_ms: dur_ms,
            date_added_unix: added,
            date_modified_unix: 0,
            play: Default::default(),
            last_played_unix: last,
            has_artwork: false,
            content_hash: None,
            present: true,
        }
    }

    #[test]
    fn duration_boundary_strictly_over_60s() {
        let now = 1_800_000_000;
        let cfg = RankingConfig::default();
        let mut t_exact = track("exact60", 60_000, now, None);
        t_exact.play.local_plays = 100;
        let mut t_over = track("over60", 60_001, now, None);
        t_over.play.local_plays = 1;
        let mut t_short = track("short", 59_999, now, None);
        t_short.play.local_plays = 500;
        let mut t_missing = track("missing", 200_000, now, None);
        t_missing.present = false;
        t_missing.play.local_plays = 999;

        let ranked = rank_tracks(vec![t_exact, t_over, t_short, t_missing], RankMode::MostPlayed, &cfg, now);
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].track.id, "over60");
        assert_eq!(ranked[0].rank, 1);
    }

    #[test]
    fn merge_modes_produce_expected_effective_plays() {
        let now = 1_800_000_000;
        let mut t = track("t", 120_000, now, None);
        t.play.local_plays = 3;
        for (k, c) in [("xiaomi", 50u64), ("tags", 20u64)] {
            t.play.sources.insert(
                k.to_string(),
                SourceCount {
                    count: c,
                    last_played_unix: None,
                    imported_at_unix: now,
                    enabled: true,
                    note: String::new(),
                },
            );
        }
        let cfg_smart = RankingConfig { merge_mode: MergeMode::SmartMerge, ..Default::default() };
        assert_eq!(compute_score(&t, RankMode::MostPlayed, &cfg_smart, now).0, 53);

        let cfg_sum = RankingConfig { merge_mode: MergeMode::SumSources, ..Default::default() };
        assert_eq!(compute_score(&t, RankMode::MostPlayed, &cfg_sum, now).0, 73);

        let cfg_local = RankingConfig { merge_mode: MergeMode::LocalOnly, ..Default::default() };
        assert_eq!(compute_score(&t, RankMode::MostPlayed, &cfg_local, now).0, 3);
    }

    #[test]
    fn smart_mix_monotonic_in_plays_and_presets() {
        let now = 1_800_000_000;
        let cfg = config_for_preset("xiaomi");
        let mut prev = 0.0;
        for plays in [0u64, 1, 2, 5, 10, 50, 100, 1000, 10_000] {
            let mut t = track("t", 120_000, now - 86400 * 20, None);
            t.play.local_plays = plays;
            let (_, s) = compute_score(&t, RankMode::SmartMix, &cfg, now);
            assert!(s >= prev, "score not monotonic at plays={plays}: {s} < {prev}");
            prev = s;
        }
        assert_eq!(config_for_preset("fresh").freshness_halflife_days, 21.0);
        assert!(config_for_preset("fresh").recency_weight > config_for_preset("xiaomi").recency_weight);
        let def = RankingConfig::default();
        let unknown = config_for_preset("unknown");
        assert_eq!(unknown.play_weight, def.play_weight);
        assert_eq!(unknown.recency_weight, def.recency_weight);
        assert_eq!(unknown.merge_mode, def.merge_mode);
    }

    #[test]
    fn forgotten_favorites_prefers_unplayed_old_hits() {
        let now = 1_800_000_000;
        let cfg = RankingConfig::default();
        let mut recent_play = track("recent", 120_000, now - 400 * 86400, Some(now - 86400));
        recent_play.play.local_plays = 50;
        let mut forgotten = track("forgotten", 120_000, now - 400 * 86400, Some(now - 300 * 86400));
        forgotten.play.local_plays = 50;
        assert!(
            compute_score(&forgotten, RankMode::ForgottenFavorites, &cfg, now).1
                > compute_score(&recent_play, RankMode::ForgottenFavorites, &cfg, now).1
        );
    }
}
