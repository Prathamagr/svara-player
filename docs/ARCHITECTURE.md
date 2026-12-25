# Svara architecture

Svara is a Rust-first Android application. A thin Java package (`dev.svara.player.bridge`) provides the Android Runtime subclasses ART requires, while `libsvara_android.so` implements the UI trees, state machine, playback engine, library database, importers, and WebView orchestration.

## Module map

### `crates/svara-core` (pure Rust, no Android or C dependencies)

| Module | Responsibility |
| --- | --- |
| `types` | `Track`, `PlayRecord`, `SourceCount`, `MergeMode`, `RankMode`, `RankingConfig`, `ImportedPlay`, `UnmatchedImport`, `ImportReport`, `ScanReport`, `MatchConfidence`, `source_keys`. |
| `store` | `Store` over `redb` with three tables: `tracks` (JSON by stable track ID), `unmatched` (JSON by deterministic UID), `settings` (string key → bytes). ACID writes, scan merge, import merge, unmatched auto-relink, ranking queries, backup export/import. |
| `scanner` | `scan_filesystem` (walkdir, depth 32, cancellation/progress callbacks, `.nomedia` / dot-dir / `Android/data` / `Android/obb` skipping), `candidate_to_track_with_reader` (supports `content://` through a caller-supplied reader). Strictly `duration_ms > 60_000`. |
| `tags` | `lofty` metadata, duration, artwork (≤ 10 MB), ID3v2 `PCNT`/`POPM` read and in-place write (ID3v2.4, `dev.svara.player` POPM email). |
| `importers` | `import_miui_official_db`, `import_xiaomi_provider_json`, `import_xiaomi_sqlite_bytes`, CSV/JSON, Last.fm `user.gettoptracks`, Subsonic (`getAlbumList2`/`getAlbum`), Jellyfin `/Items`, ISO-8601 parser. |
| `sqlite_reader` | Read-only SQLite 3 B-tree parser (interior `0x05`, leaf `0x0d`, overflow chains, serial types, UTF-8/UTF-16/UTF-16be); bounded by `MAX_VISITED_PAGES = 1_000_000` and `MAX_TOTAL_CELLS = 5_000_000`. |
| `backup_unpack` | Pure-Rust `flate2`/`miniz_oxide` extraction from raw SQLite, gzip, `.zip`, tar, `ANDROID BACKUP` `.ab`/MIUI `.bak` (zlib or raw deflate), carved SQLite; 256 MB expansion cap, recursion depth ≤ 3. |
| `matcher` | `normalize_text` (diacritic folding, feat. stripping, CJK-preserving), `canonical_path`, `compute_content_hash` (size + first/last 32 KiB FNV-1a), `stable_track_id`, `best_candidate_score`, tiered `match_track` (`FUZZY_THRESHOLD = 0.72`). |
| `ranking` | `compute_score`, `rank_tracks` (global 1..N ranks, deterministic tie-breaking), `config_for_preset` (`xiaomi`, `pure_plays`, `fresh`, `forgotten`). Half-life exponential freshness decay. |
| `adblock` | `AdBlocker` host/path rules, EasyList-style custom block/allow rules, `cosmetic_script()`, `download_injector_script()`. |
| `error` | `CoreError` / `CoreResult` wrapping redb, lofty, serde, CSV, I/O, SQLite, HTTP errors. |

### `crates/svara-audio`

| Module | Responsibility |
| --- | --- |
| `engine` | `PlayerHandle` (cloneable), `PlayerCore` state/commands, `run_manager` thread, `PlayTracker` play-count accounting, `AudioEvent`, `PlayerSnapshot`, `QueueItem`, `RepeatMode`. |
| `decoder` | `DecoderSession` over Symphonia (`MediaSourceStream`, probe hint, demux/decode pair, duration). |
| `resampler` | Sample-rate conversion to the engine's `OUT_SR = 44_100`, `OUT_CH = 2` interleaved `f32` stream. |
| `cpal_sink` | Android-only CPAL AAudio output stream pulling from `rtrb::Consumer<f32>`, volume/flush/played-frame atomics. |
| `transcode` | Shine MP3 encoder (`Mp3EncoderConfig` resolution), lossless MP3 container copy with ID3 normalization, artwork/tag writing. |
| `download` | `download_and_convert`, resumable HTTP(S) range downloads to `.svara-parts/<hash>.part`, cancellation, `DownloadEvent` progress, optional artwork fetch, MP3 conversion. |

### `crates/svara-android`

`src/lib.rs` exports `pure` unconditionally; `android_impl` is compiled only for `target_os = "android"`. `pure.rs` is host-testable and contains formatting helpers, `validate_direct_url`, and Internet Archive JSON parsers.

| Module | Responsibility |
| --- | --- |
| `android_impl::bridge` | `#[no_mangle] extern "system" fn Java_dev_svara_player_bridge_Native_*` JNI exports; `with_frame` local reference frame wrapper. |
| `android_impl::state` | `AppState`, `UiAction`, `Modal`, `UiEvent`, `Tab`, `DownloadRecord`, `DownloadJobUi`; statics `APP: OnceLock<Mutex<AppState>>`, `JAVA_VM`, `APP_CTX`, `UI_EVENTS`, `ADBLOCKER`, `ADBLOCK_ENABLED`, `COSMETIC_ENABLED`, `BLOCKED_COUNT`. |
| `android_impl::app` | `init`, `on_tick`, `handle_event`, `handle_action`, `rebuild_all`, SAF/permission result handlers, background job spawners (scan, imports, tag writes, downloads, archive search). |
| `android_impl::ui` | `Ui` JNI builder for `TextView`, `ImageView`, `LinearLayout`, `FrameLayout`, `Button`, `Switch`, `SeekBar`, `EditText`, resources/density, `UiListener` tagging. |
| `android_impl::screens` | `render_chrome`, `render_mini`, `render_now_playing`, `render_screen` (Library/Ranking/History/Downloads/Settings), `render_modal`. |
| `android_impl::webview` | `HOME_URL`, navigation, script injection, `handle_intercept`, `handle_override`, `handle_message`, `handle_page_finished`. |
| `android_impl::mediastore` | JNI wrappers for `AndroidTools`: MediaStore query, `openContentFd`, scan, SAF reads/writes, Xiaomi provider query, artwork thumbnails, permissions. |
| `android_impl::archive` | `archive.org/advancedsearch.php` + `archive.org/metadata/<id>` search for public-domain / Creative Commons MP3s. |

### Java host (`android/app/src/main/java/dev/svara/player/bridge/`)

- `BridgeActivity`: creates the container hierarchy (`topBar`, `middleFrame` with WebView + native screens frame, `miniPlayerContainer`, `bottomNav`, `nowPlayingContainer`, `modalContainer`), starts the 500 ms UI ticker, forwards lifecycle/back/picker/permission callbacks to `Native`.
- `Native`: the single JNI declaration surface; `System.loadLibrary("svara_android")`.
- `UiListener`: multiplexes click, seek, toggle, and text events with a `long viewId` tag.
- `BridgeWebViewClient`: `shouldInterceptRequest` (HTTP 204 empty response), `shouldOverrideUrlLoading`, `onPageStarted`/`onPageFinished`.
- `JsBridge`: `@JavascriptInterface postMessage(String)` → `Native.onWebMessage`.
- `AndroidTools`: MediaStore JSON query, content FD/URI cache copying, SAF tree/export/insert, artwork thumbnails, `queryXiaomiProviderJson`, all-files-access check, external URL opening.
- `PlaybackService`: foreground `mediaPlayback` service, `MediaSession` callback, `MediaStyle` notification, `AudioFocusRequest`, `ACTION_AUDIO_BECOMING_NOISY` receiver, partial wake lock.

## Thread model

```text
Main/UI thread (BridgeActivity)
  |  500 ms Handler ticker -> Native.onUiTick
  |  touch events -> Native.onUiClick / onUiText / onUiToggle / onUiSeek / onSeekDrag
  |  onPageFinished / onWebMessage / onMediaButton / onActivityResult
  |  WebView network thread -> Native.onShouldIntercept / onShouldOverrideUrl
  v
JNI bridge -> APP: Mutex<AppState> (held for the duration of the UI call)
  |  reads UI_EVENTS (Mutex<VecDeque<UiEvent>>, cap 512)
  |  calls PlayerHandle (lock-free / short mutex), Store (redb transactions)
  |  rebuilds dirty widget trees via Ui
  |
  +--> [svara-player-manager] (svara-audio, ~5 ms loop)
  |      command channel (crossbeam) -> opens File via FileOpener
  |      Symphonia decode -> resample -> rtrb::RingBuffer<f32> (~2 s stereo)
  |      PlayTracker::add_audible_ms / on_natural_end -> AudioEvent channel
  |      AudioEvent relay thread -> push_event(UiEvent::Audio)
  +--> [AAudio callback] (CPAL real-time thread)
  |      pops interleaved f32 frames, applies volume, increments consumed_samples
  +--> [Android event relay thread] spawned in app::init
         forwards AudioEvent into UI_EVENTS
```

Background threads (never touch JNI `JNIEnv` directly; all communicate via `push_event`):

- **Library scan** (`spawn_scan`): MediaStore scan + configured filesystem roots, cooperative `AtomicBool` cancellation, progress into `scan_progress: Arc<Mutex<(usize, usize)>>`, single `Store::upsert_scanned_tracks` transaction at the end, then `UiEvent::ScanFinished`.
- **Imports** (`spawn_xiaomi_provider`, Last.fm / Subsonic / Jellyfin / Xiaomi backup / CSV-JSON / backup restore handlers): read bytes/text or call HTTP on a worker thread, parse with `svara-core`, call `Store::apply_import`, then `UiEvent::ImportFinished` / `UiEvent::BackupExported`.
- **Tag writes** (`spawn_tag_write`, `UiAction::WriteTagForTrack`): one-shot `write_play_count_path` on `track.path` when auto tag sync is enabled or requested manually.
- **Downloads and Archive search** (`start_download`, `spawn_archive_search`): `download_and_convert` with `Arc<AtomicBool>` cancel, forwarding `DownloadEvent` → `UiEvent::Download`; completed files are inserted into MediaStore via `AndroidTools.insertMp3ToMusicLibrary`, then `UiEvent::DownloadSaved`.

The redb `Store` is `Send + Sync` and used from both the UI thread and background workers; each operation opens its own short read or write transaction. `APP: Mutex<AppState>` serializes UI-side state access so the UI thread never contends with long background work.

### Playback commit threshold

`PlayTracker` (`crates/svara-audio/src/engine.rs`) counts only audible frames consumed by the sink — seeking, pausing, and ring flushes never add audible time. The manager samples `consumed_samples` every ~5 ms. A play is committed once per track visit (also reset on repeat-one) when `audible_ms >= min(30_000, duration_ms / 2)`, or on natural completion with `audible_ms >= 5_000`. `AudioEvent::PlayCommitted` is delivered over the event channel to the UI thread, which calls `Store::record_local_play` and optionally writes ID3 tags.

## JNI entry surface

`Native.java` declares 22 `public static native` methods, all implemented in `crates/svara-android/src/android_impl/bridge.rs`:

| Group | Methods |
| --- | --- |
| Lifecycle | `onCreate`, `onResume`, `onPause`, `onDestroy`, `onUiTick`, `onBackPressedNative` |
| UI input | `onUiClick`, `onUiText`, `onUiSeek`, `onSeekDrag`, `onUiToggle` |
| Android callbacks | `onActivityResult`, `onRequestPermissionsResult`, `onViewIntent` |
| WebView | `onShouldIntercept`, `onShouldOverrideUrl`, `onPageStarted`, `onPageFinished`, `onWebMessage` |
| Playback service | `onMediaButton`, `onMediaSeek`, `onAudioFocus` |

`onCreate` stores `JavaVM` and a `GlobalRef` to the activity, calls `ndk_context::initialize_android_context` **before** `PlayerHandle::new()`, opens `<files_dir>/svara.db`, loads custom adblock rules, and initializes `APP`. `Ui` caches `GlobalRef` handles for views (`mini`, `np`, `modal_inputs`, `list_container`) and resource IDs (`res_cache: HashMap<String, i32>`); each widget click carries a `u64` action ID mapping into `AppState::ui_actions: HashMap<u64, UiAction>`. After every click, `rebuild_all` clears stale action IDs and re-renders chrome, screen, and modal so visible widgets always match their actions.

## WebView adblock & injector flow

```text
music.youtube.com page request
  |
  +--> BridgeWebViewClient.shouldInterceptRequest (non-main-frame)
  |      -> Native.onShouldIntercept(url) -> webview::handle_intercept
  |      -> ADBLOCK_ENABLED atomic + ADBLOCKER.read().should_block(url)
  |      -> true: BLOCKED_COUNT++, return HTTP 204 empty response
  |
  +--> onPageFinished -> Native.onPageFinished(url)
         -> webview::handle_page_finished -> inject_scripts (YouTube hosts only)
              -> evaluateJavascript(AdBlocker::cosmetic_script())    [if COSMETIC_ENABLED]
              -> evaluateJavascript(AdBlocker::download_injector_script())
                   -> MutationObserver adds "Save to Svara MP3" buttons to song rows
                   -> click posts {"type":"yt_download_request", ...} via SvaraBridge
                        -> JsBridge.postMessage -> Native.onWebMessage
                        -> webview::handle_message -> UiEvent::YtDownloadRequest
                        -> Settings/legal download dialog (Internet Archive search pre-filled)
  |
  +--> shouldOverrideUrlLoading -> Native.onShouldOverrideUrl -> webview::handle_override
         -> allowed main-frame host (youtube.com, google.com, gstatic.com, ...): load in WebView
         -> intent:/vnd.youtube:: map v=<id> to music.youtube.com/watch?v=<id>
         -> other external URL: UiEvent::OpenExternal -> BridgeActivity.openUrlExternal
```

`AdBlocker::should_block` parses the URL, checks non-overridable pure-ad hosts (`doubleclick.net`, `googlesyndication.com`, `googleadservices.com`), then custom `@@` allow rules, then hard exempts playback/search/login/media hosts (`accounts.google.com`, `play.google.com`, `*.googlevideo.com`, `ssl.gstatic.com`, `fonts.gstatic.com`, `/youtubei/`), then applies built-in host suffixes, URL/path substrings, and custom block rules. `handle_intercept` is intentionally cheap and lock-free apart from a short `RwLock` read because it runs on the WebView network thread.

`BridgeActivity.configureWebView` enables JavaScript and DOM storage, disables file/content access and zoom, sets `MIXED_CONTENT_NEVER_ALLOW`, strips the `; wv` / `Version/4.0` WebView markers from the user agent, enables cookies/third-party cookies, and registers `SvaraBridge` only to `JsBridge.postMessage`. Web contents debugging is enabled only for debuggable builds. Custom EasyList-style block/allow rules are parsed by `AdBlocker::parse_custom_rules` / `with_custom_rules`; `app::init` loads them from the `adblock_custom` setting when present.

## Data model

`Store` (`files_dir/svara.db`, `redb`):

- **`tracks`**: key = stable 16-hex FNV-1a track ID; value = JSON `Track` (`id`, `uri`, `path`, `file_name`, `size_bytes`, `title`, `artist`, `album`, `duration_ms`, `date_added_unix`, `date_modified_unix`, `play: PlayRecord`, `last_played_unix`, `has_artwork`, `content_hash`, `present`).
- **`unmatched`**: key = `source_key-<FNV-1a hex>`; value = JSON `UnmatchedImport` (`uid`, `item: ImportedPlay`, `imported_at_unix`, `best_candidate_track_id`, `best_candidate_score`).
- **`settings`**: string keys including `merge_mode` (`smart`/`sum`/`local`), `rank_preset`, `adblock_enabled`, `cosmetic_enabled`, `adblock_custom`, `auto_tag_sync`, `bitrate_kbps`, `scan_roots` (JSON `Vec<String>`), `downloads_json` (JSON `Vec<DownloadRecord>`).

`PlayRecord` separates `local_plays` from `sources: BTreeMap<String, SourceCount>`. `effective_total(merge_mode)` is `LocalOnly` = local; `SmartMerge` = local + max enabled source; `SumSources` = local + sum enabled sources. `RankingConfig` carries the merge mode, `play_weight`, `recency_weight`, `freshness_halflife_days`, and `min_duration_ms` (default `60_000`), with presets `xiaomi`, `pure_plays`, `fresh`, `forgotten`.

`AppState` (in memory, guarded by `APP: Mutex<AppState>`) adds UI state: current `Tab`, search query, visible limit, `UiAction` map, `Modal`, download jobs/records, scan flags, artwork cache (≤ 48 entries), AdBlocker switches, and `UI_EVENTS` queue (≤ 512 events).

## Security and robustness choices

- **No C SQLite**: `svara-core` reads exported SQLite databases through its own bounded, read-only B-tree parser; there is no `libsqlite3` dependency and no arbitrary SQL execution on imported files. Backup unpacking caps expansion at 256 MB and recursion at depth 3, and validates the SQLite header and page size before accepting extracted bytes.
- **Pure-Rust TLS**: `reqwest` is built with `default-features = false, features = ["rustls-tls"]`, using `rustls` + `ring` + `webpki-roots` (verified in `Cargo.lock`) instead of OpenSSL. Subsonic uses the protocol's MD5 salted-token auth (`md5(password + salt)`); credentials are kept in memory only for the import request and never persisted.
- **Local JNI reference management**: every JNI export from `bridge.rs` wraps its body in `with_frame`, pushing a local frame of 2048 and popping it before returning, so temporary `jobject` handles created while building widget trees are released on the UI thread rather than accumulating. Long-lived Android objects are stored as `GlobalRef` in `AppState`/statics.
- **Bounded, non-blocking UI thread**: `UI_EVENTS` is capped at 512 events, download archive search caps results, and all disk/network work (scan, imports, tag writes, downloads, archive search) runs on background threads. `webview::handle_intercept` avoids `JNIEnv` and heavy locks.
- **Audio output contract**: `ndk_context::initialize_android_context` is called in `app::init` before `PlayerHandle::new()`; `CpalSink::new` additionally wraps CPAL construction in `catch_unwind` and reports failures as `AudioEvent::Error` (release profile uses `panic = "abort"`, so the initialization order is mandatory). `flush_seq`/`flushed_seq` atomics synchronize ring-buffer drains on seek/stop, and NaN samples are skipped.
- **URL and filename hardening**: `validate_direct_url` accepts only `http://`/`https://` (≤ 4096 chars, no control characters or spaces), `download::validate_http_url` re-checks the scheme, HTTP redirects are limited (5), and `sanitize_filename` strips path separators, `..`, and control characters with a 100-char cap. `handle_override` opens non-Google/YouTube links in the external browser instead of the embedded WebView.
- **WebView isolation**: `setAllowFileAccess(false)`, `setAllowContentAccess(false)`, `MIXED_CONTENT_NEVER_ALLOW`, no arbitrary JS bridge methods (only `postMessage`), and main-frame requests are never blocked by the ad blocker.
- **Conservative data merges**: imports never wipe `local_plays`, rescans preserve play counts and content hashes across file moves, backup restore merges with max counts and does not resurrect deleted files as `present`, and unmatched rows auto-relink after rescan rather than being dropped.
- **Privacy**: all Xiaomi/tag/SQLite parsing happens on-device; there is no telemetry or upload of play history.
