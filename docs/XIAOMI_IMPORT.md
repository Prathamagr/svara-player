# Recovering Xiaomi Music play counts

Svara can recover listening history from **Xiaomi Music** (`com.miui.player`) in three ways, then merge it with ID3 tag counts and Svara's own local plays. All three paths write into the same provenance-tagged `xiaomi` / `tags` source buckets rather than replacing your library counts.

The schema details below were verified against Xiaomi Music **4.36** (`com_miui_player_official.db` fixture and `AndroidTools.queryXiaomiProviderJson`).

## Path 1 — Live provider (no root on many ROMs)

In **Settings → Import play history → Import from Xiaomi Music**, Svara calls `AndroidTools.queryXiaomiProviderJson()` on a background thread, then `importers::import_xiaomi_provider_json()` and `Store::apply_import("xiaomi", …, true)`.

`AndroidTools` queries `ContentResolver` URIs under `content://com.miui.player.private/`:

1. `/scanned_audios` — local scanned library metadata, keyed by `"1$" + _id`; columns `_data`/`path`, `content_uri`/`uri`, `title`, `artist`, `album`, `duration`, `_size`, `date_added` (capped at 100,000 rows).
2. `/audios` — online / cloud metadata keyed by `global_id` (e.g. `"3$..."`, capped at 50,000 rows).
3. `/playlists` to discover `$download$` playlist IDs (seed ID `96`), then `/playlists_audio_map/<pid>/members` for `audio_global_id` and `date_member_added` → the true download/add date (minimum timestamp per global ID).
4. `/play_history?exclude_delete=false` (falling back to `/play_history`) for `global_id`, `play_count`, `date_added` (last-played seconds; millisecond values `> 1e11` are divided by 1000). Duplicate rows for the same `global_id` take `max(play_count)` and `max(last_played_unix)`. The `exclude_delete=false` parameter is what exposes soft-deleted history rows.

The Java side emits `{"available": true, "rows": [...]}` (up to 20,000 rows) or `{"available": false, "error": "..."}` when the ROM blocks the provider. Rust skips rows with `play_count == 0` or with neither path nor title, deduplicates by `global_id` (or `path|title|artist` when no global ID is present), and applies them to the store. If the provider is unavailable, Settings shows the error and you can use Path 2 or Path 3.

## Path 2 — Backup / `.db` file

In **Settings → Import play history → Pick Xiaomi .db / .bak**, choose a Xiaomi Music backup archive or an extracted `player.db` / `com_miui_player.db` via SAF (`RC_PICK_XIAOMI_DB`).

`backup_unpack::extract_sqlite_from_any` handles, entirely in pure Rust (`flate2` with `miniz_oxide`):

- raw SQLite `.db` / `.sqlite` files (magic `SQLite format 3\0`),
- MIUI / HyperOS local backup `.bak` (`ANDROID BACKUP` header + zlib-compressed tar; older `adb backup` `.ab` raw deflate tar also accepted),
- gzip-compressed tar and `.zip` archives (stored or deflate entries),
- prefixed `.bak` files with a `ustar` header within the first 64 KiB,
- raw SQLite images carved at 512-byte offsets.

Extraction is recursive (max depth 3) with a 256 MB expansion cap. For each extracted database, `importers::import_xiaomi_sqlite_bytes` tries the verified 4.36 join first (`import_miui_official_db`), falling back to a generic table/column heuristic for older or variant schemas. The candidate with the most recovered rows is imported via `apply_import("xiaomi", &best, true)`.

### Verified MIUI 4.36 schema join

`import_miui_official_db` requires `play_history` plus at least one of `scanned_audios` or `audios`:

| Table | Role |
| --- | --- |
| `scanned_audios` | Local library metadata; `_id` maps to the global ID `"1$" + _id` (`_data`/`path`, `content_uri`/`uri`, `title`, `artist`, `album`, `duration`, `_size`, `date_added`). |
| `audios` | Online / cloud metadata keyed directly by `global_id` (e.g. `"3$998877"` for cloud-only tracks, which have no local path). |
| `play_history` | `global_id` + `play_count` + `date_added` (last-played Unix seconds; `last_play_time` alias also accepted). Duplicates are merged with `max(play_count)` and `max(last_played_unix)`. |
| `playlists` | Identifies the `$download$` playlist by `name` (ID `96` is also assumed as a default). |
| `playlists_audio_map` | `date_member_added` for `$download$` membership gives the real download/add date; the earliest timestamp is used and takes priority over `date_added` from metadata. |

Important details confirmed by `crates/svara-core/src/importers.rs` tests:

- **Soft-deleted history rows are included.** Xiaomi caps *active* history around 200 rows and marks older rows soft-deleted (`mi_sync_track_state = 1`). Reading all `play_history` rows recovers those evicted rows too — the fixture test verifies 210 recovered items (5 resolved tracks + 205 evicted history rows).
- **Duration units**: MIUI's `duration` column is already in **milliseconds** (e.g. `61_500` for 61.5 s) and must not be multiplied again. The generic fallback importer only converts values `< 10_000` to milliseconds.
- **Opaque IDs are skipped**: a history row with an unresolved `global_id` and no metadata title or path (e.g. `"9$orphan"`) is discarded.
- **Fallback path**: if `scanned_audios` / `audios` have no path, `play_history._data` is used; when the title is missing but a path exists, the title is derived from the filename without `.mp3`.

## Path 3 — MP3 `PCNT` / `POPM` tags

Xiaomi Music and many other players store play counts in ID3 tags. Every library scan reads them with `lofty` (`crates/svara-core/src/tags.rs`):

- `PCNT`: maximum counter across ID3v2 `PCNT` binary frames (variable-length unsigned big-endian).
- `POPM`: maximum counter across `POPM` frames, `ItemKey::Popularimeter` items, and generic ratings — any email is accepted (Xiaomi/MIUI, Windows Media Player, MusicBee, foobar2000, Svara).
- `tag_plays = max(pcnt_plays, popm_plays)` becomes `sources["tags"]` (`SourceCount` with note `"Embedded ID3 PCNT/POPM counter"`).

Writing back: **Track Info → Write play count to MP3 tag**, or automatically after each committed play when **Settings → Write play count to MP3 tags after playback** is enabled (`auto_tag_sync`, on by default). `write_play_count_path` writes a minimal big-endian `PCNT` frame and a `POPM` frame with email `dev.svara.player` (rating 0, counter = `effective_total(merge_mode)`), removing any previous Svara `POPM` frame while preserving title/artist/album, artwork, other ID3v2 frames, and ID3v1.

## Merge semantics

Every `Track` stores a `PlayRecord` (`crates/svara-core/src/types.rs`):

```text
local_plays: u64                    // only incremented by Svara playback
sources: BTreeMap<String, SourceCount> // "xiaomi", "tags", "lastfm", "subsonic", "jellyfin", "manual"
```

`SourceCount` holds `count`, `last_played_unix`, `imported_at_unix`, `enabled` (default `true`), and `note`. The Settings *Play counts & ranking* selector picks `effective_total`:

| Mode | Formula |
| --- | --- |
| **Smart merge** (default) | `local_plays + max(enabled imported source counts)` — avoids counting the same listen twice when it appears in both PCNT tags and the Xiaomi database. |
| **Sum sources** | `local_plays + sum(enabled imported source counts)`. |
| **Local only** | `local_plays`. |

`Store::apply_import("xiaomi", items, replace)` uses max semantics per source key by default (`replace = true` for live-provider and backup imports, so stale counts are overwritten by a fresh full snapshot). `local_plays` is never modified by imports, `last_played_unix` takes the maximum, and re-importing the same data is idempotent. Library rescans preserve existing counts, `enabled` flags, and notes.

## Matching and the unmatched queue

Imported rows are matched to library tracks by `matcher::match_track` in tiers:

1. exact canonical path (`/sdcard`, `/storage/self/primary` normalized to `/storage/emulated/0`),
2. exact `content://` URI,
3. lowercase filename + exact `size_bytes`,
4. guarded fuzzy metadata score `>= 0.72` combining title (0.50), artist (0.22), duration ±3 s (0.13), filename (0.10), and album (0.05), rejecting near-tie ambiguity and mismatched titles/artists.

Any row that cannot be linked is queued in the `unmatched` redb table under a deterministic FNV-1a UID (`xiaomi-<hash>` of source + path + title + artist), keeping the maximum `play_count` seen across repeated imports so re-imports do not inflate counts. `Store::upsert_scanned_tracks` calls `resolve_unmatched_in_txn` after every scan: queued rows whose files have since appeared are applied automatically (max semantics) and removed from the queue. You can also link a queued row to any track manually or dismiss it from Settings. Import reports show `total_rows`, `matched_exact`, `matched_fuzzy`, `unmatched_queued`, and `applied_plays_sum`.

## Privacy

Nothing is uploaded. Reading Xiaomi's private provider, unpacking backup archives, parsing SQLite, reading/writing ID3 tags, matching, and storing all happen locally on the device in `files_dir/svara.db` (a pure-Rust `redb` database). The app never sends play counts, file paths, or Xiaomi database bytes to Svara or any third party. The only network traffic is user-initiated: the embedded YouTube Music WebView, optional Last.fm / Subsonic / Jellyfin imports, Internet Archive MP3 search, and direct HTTP(S) audio downloads. **Export play backup** writes a `svara-play-backup-v1` JSON file to a user-chosen SAF destination on the device.

Provider access uses normal Android `ContentResolver` queries (no root); when a ROM denies access, Svara surfaces the error and falls back to the local backup and tag paths.
