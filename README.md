# Svara

An Android music player (package `dev.svara.player`, version **0.1.0**, **GPL-3.0-or-later**) that combines an embedded YouTube Music WebView with a pure-Rust local MP3 library, play-count provenance store, and legal download-to-MP3 tools.

Almost all application logic — widget trees, playback, tag parsing, database, imports, ranking, ad blocking — is written in Rust and shipped as `libsvara_android.so`. The Java layer under `android/app/src/main/java/dev/svara/player/bridge/` supplies only the Android Runtime subclasses ART requires (`Activity`, `WebViewClient`, `Service`, `MediaSession.Callback`, `JavascriptInterface`).

Supported Android: **minSdk 26**, **targetSdk / compileSdk 34**.

## Features

- **Embedded YouTube Music home** (`https://music.youtube.com/`) with request-level ad/tracker blocking (`shouldInterceptRequest`), cosmetic ad-slot hiding, and optional EasyList-style custom block/allow rules loaded from the `adblock_custom` setting.
- **Local MP3 library**: MediaStore scan plus optional SAF folder / filesystem scan; only `.mp3` files **strictly longer than 1:00** are indexed. Hidden dot-directories, `.nomedia` directories, and `Android/data` / `Android/obb` are skipped. Titles, artists, albums, duration, and embedded artwork are read with `lofty`.
- **Play-count recovery and provenance**: import from Xiaomi Music (live provider, `.bak`/`.zip`/`.ab`/`.db` backup, or ID3 `PCNT`/`POPM` tags), Last.fm, Subsonic/OpenSubsonic, Jellyfin, CSV/JSON, and Svara play-backup JSON. Counts are kept per source, never blindly overwritten.
- **Ranking**: 4 presets — *Xiaomi mix* (`SmartMix`), *Pure plays* (`MostPlayed`), *Fresh* (`RecentlyAdded`), *Forgotten* (`ForgottenFavorites`).
- **Pure-Rust playback**: Symphonia decode (mp3, aac, alac, flac, pcm, vorbis/ogg, isomp4, wav, aiff), CPAL AAudio sink on Android, lock-free `rtrb` sample ring, shuffle/repeat/seek, MediaSession notification and audio-focus handling.
- **Legal download-to-MP3**: resumable HTTP(S) downloads with automatic MP3 transcoding (Shine encoder) or lossless MP3 copy, ID3 tagging, configurable bitrate (128/160/192/256/320 kbps), and Internet Archive public-domain / Creative Commons MP3 search.
- **Backup & restore**: `svara-play-backup-v1` JSON export/import via SAF; ID3 `PCNT`/`POPM` read/write.
- **Native UI built from Rust**: Home (WebView), Library (search/filter/list), Ranking, History, Downloads (active jobs + saved list), Settings, plus mini player, Now Playing screen, and modals.

## Architecture

```text
+------------------------------------------------------------------------------+
| Android app (dev.svara.player)                                               |
|  BridgeActivity  -->  Java containers (top bar, middle, mini, nav, modals)   |
|  BridgeWebViewClient / JsBridge / UiListener / Native (JNI declarations)     |
|  PlaybackService (foreground MediaSession, audio focus, wake lock)           |
|  AndroidTools (MediaStore, SAF, Xiaomi provider, artwork, content URIs)      |
+-----------------------------------+------------------------------------------+
                                    | JNI (22 native exports)
+-----------------------------------v------------------------------------------+
| libsvara_android.so  (crates/svara-android, cdylib)                          |
|  jni bridge.rs -> app.rs orchestration, state.rs (APP mutex + event queue)   |
|  ui.rs / screens.rs : widget trees built via JNI; action IDs -> UiAction     |
|  webview.rs : adblock orchestration, script injection, JS <-> Rust messages  |
|  mediastore.rs / archive.rs / pure.rs : Android I/O, archive.org, helpers    |
+----------+-------------------------+---------------------------+------------+
           |                         |                           |
           v                         v                           v
+-------------------+   +------------------------+   +------------------------+
| svara-core        |   | svara-audio            |   | svara-core::adblock    |
| redb store        |   | PlayerHandle           |   | host/path rules        |
| scanner + lofty   |   |  control + decoder     |   | cosmetic JS            |
| pure-Rust SQLite  |   |  thread, rtrb ring     |   | download-button JS     |
| reader            |   | CPAL AAudio sink       |   +------------------------+
| backup_unpack     |   | Symphonia / Shine      |
| importers, matcher|   | resumable Download     |
| ranking, tags     |   +------------------------+
+-------------------+
```

### Data flow (playback & play counting)

```text
UI tap (UiListener) -> Native.onUiClick -> app::handle_action -> PlayerHandle
  -> command channel -> player-manager thread -> Symphonia decoder -> rtrb ring
  -> CPAL AAudio callback (consumed_samples atomic)
  -> PlayTracker (audible ms -> PlayCommitted once per visit)
  -> crossbeam AudioEvent channel -> UI_EVENTS queue -> UI thread on_tick (500 ms)
  -> Store::record_local_play (redb) -> optional tag write thread (PCNT/POPM)
```

## Project layout

```text
Cargo.toml                      Workspace (resolver 2, edition 2021, release lto=thin, panic=abort)
crates/svara-core/              Pure Rust, no Android or C dependencies
  src/store.rs                  redb ACID store (tracks, unmatched, settings tables)
  src/types.rs                  Track, PlayRecord, SourceCount, MergeMode, RankMode
  src/scanner.rs                filesystem MP3 scanner (walkdir, cancellation)
  src/tags.rs                   lofty metadata + ID3 PCNT/POPM read/write
  src/importers.rs              Xiaomi, Last.fm, Subsonic, Jellyfin, CSV/JSON
  src/sqlite_reader.rs          read-only SQLite 3 B-tree parser (no C SQLite)
  src/backup_unpack.rs          .bak/.zip/.ab/.gz/tar/carved SQLite extraction
  src/matcher.rs                path/URI/hash/fuzzy matching, content hash, stable IDs
  src/ranking.rs                4 ranking presets + half-life freshness decay
  src/adblock.rs                AdBlocker rules, cosmetic JS, download-button JS
  tests/fixtures/               Xiaomi SQLite test databases
crates/svara-audio/             Playback, decoding,transcoding, downloads
  src/engine.rs                 PlayerHandle, PlayTracker, command + event channels
  src/cpal_sink.rs              Android AAudio sink (ndk-context)
  src/decoder.rs / resampler.rs Symphonia session, sample-rate conversion
  src/transcode.rs / download.rs Shine MP3 encoder, resumable HTTP download
  tests/                        Integration tests (engine, transcode, download)
crates/svara-android/           JNI bridge and native widget UI (cfg(target_os = "android") for android_impl)
  src/lib.rs / pure.rs          Crate root, host-testable helpers
  src/android_impl/             bridge, app, state, ui, screens, webview,
                                mediastore, archive
android/app/src/main/           Manifest, Java bridge, drawables, mipmaps, jniLibs/
scripts/build-android.sh        Multi-ABI Rust build + Gradle debug APK assembly
.github/workflows/android.yml   Host tests, Android cargo check, APK build
docs/XIAOMI_IMPORT.md           Xiaomi play-count recovery guide
docs/ARCHITECTURE.md            Detailed design notes
```

## Build

### Prerequisites

- Android SDK (API 34 platform, build-tools 34.0.0) and Android NDK `26.1.10909125`
- Rust toolchain with targets `aarch64-linux-android`, `armv7-linux-androideabi`, `x86_64-linux-android`
- `ffmpeg` on the host for `cargo test` (generates MP3 fixtures in `svara-core` tests)
- Java 17 and Gradle 8.9 (the Android Gradle Plugin is declared as `8.7.3` in `android/app/build.gradle`; no wrapper jar is checked in)
- `ANDROID_HOME` (default `/opt/android-sdk`) and `ANDROID_NDK_HOME` (default `$ANDROID_HOME/ndk/26.1.10909125`)

### Using the build script

```bash
./scripts/build-android.sh                 # all ABIs + debug APK
./scripts/build-android.sh --rust-only     # native libraries only
./scripts/build-android.sh --gradle-only   # APK only (uses android/gradlew or gradle in PATH)
```

The script sets `CC_<target>`, `AR_<target>`, and `CARGO_TARGET_<TARGET>_LINKER` to the NDK LLVM clang wrappers, runs `cargo build --release -p svara-android --target <target>`, and copies `libsvara_android.so` into `android/app/src/main/jniLibs/<abi>/` for `arm64-v8a`, `armeabi-v7a`, and `x86_64` (override with `ABIS`, `API_LEVEL`, `ANDROID_HOME`, `ANDROID_NDK_HOME`). The APK is produced at `android/app/build/outputs/apk/debug/app-debug.apk`.

### Manual build (single ABI, arm64-v8a)

```bash
export ANDROID_NDK_HOME=/opt/android-sdk/ndk/26.1.10909125
TOOLCHAIN="$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64"
export CC_aarch64_linux_android="$TOOLCHAIN/bin/aarch64-linux-android26-clang"
export AR_aarch64_linux_android="$TOOLCHAIN/bin/llvm-ar"
export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$CC_aarch64_linux_android"

cargo build --release -p svara-android --target aarch64-linux-android
mkdir -p android/app/src/main/jniLibs/arm64-v8a
cp target/aarch64-linux-android/release/libsvara_android.so \
   android/app/src/main/jniLibs/arm64-v8a/

gradle -p android assembleDebug
```

`android/local.properties` points `sdk.dir` at `/opt/android-sdk` (gitignored; adjust for your machine). CI in `.github/workflows/android.yml` runs host tests, `cargo check` for all three Android targets, then `scripts/build-android.sh` and uploads the debug APK.

## Permissions rationale

| Permission | Why it is requested |
| --- | --- |
| `INTERNET`, `ACCESS_NETWORK_STATE` | Embedded YouTube Music WebView, Last.fm / Subsonic / Jellyfin play-count imports, Internet Archive search, and direct HTTP(S) audio downloads. |
| `READ_MEDIA_AUDIO` (API 33+), `READ_EXTERNAL_STORAGE` (maxSdk 32) | Index local MP3s via MediaStore and read ID3 tags. Requested at runtime when scanning. |
| `MANAGE_EXTERNAL_STORAGE` | Optional all-files access for scanning storage locations MediaStore does not expose; enabled through the Settings "All files access" button, not required for normal use. |
| `WRITE_EXTERNAL_STORAGE` (maxSdk 28) | Legacy support for writing MP3 tags and downloaded files on older Android versions. |
| `FOREGROUND_SERVICE`, `FOREGROUND_SERVICE_MEDIA_PLAYBACK`, `POST_NOTIFICATIONS` | Foreground `PlaybackService` with `MediaSession` notification and transport controls. |
| `WAKE_LOCK` | Keep audio playing when the screen is off. |
| `RECEIVE_BOOT_COMPLETED` | Declared in the manifest; no boot-completed receiver is currently registered. |

The manifest sets `android:usesCleartextTraffic="true"` so user-supplied `http://` media URLs can be downloaded. Direct URLs are restricted to `http`/`https` schemes by `validate_direct_url`.

## Play-count model

Each `Track` carries a `PlayRecord` with two parts (`crates/svara-core/src/types.rs`):

- `local_plays`: incremented only by Svara playback, via `Store::record_local_play`.
- `sources: BTreeMap<String, SourceCount>`: provenance-tagged counts with `count`, `last_played_unix`, `imported_at_unix`, `enabled`, and `note`. Known keys are `tags`, `xiaomi`, `lastfm`, `subsonic`, `jellyfin`, and `manual`.

`effective_total(merge_mode)` is chosen in Settings:

| Mode | Formula | Use |
| --- | --- | --- |
| `SmartMerge` (default) | `local_plays + max(enabled source counts)` | Avoids double-counting the same listen present in both ID3 tags and Xiaomi history. |
| `SumSources` | `local_plays + sum(enabled source counts)` | Combine independent sources additively. |
| `LocalOnly` | `local_plays` | Ignore imported history. |

Other accounting details:

- **Playback commit**: `PlayTracker` accumulates audible milliseconds only (never seek jumps). It emits `AudioEvent::PlayCommitted` once per track visit at `min(30_000 ms, duration_ms / 2)`, or on natural completion if at least 5_000 ms was audible. Only committed plays increment `local_plays` and trigger the optional ID3 tag write.
- **ID3 tags**: `read_mp3_reader` takes `max(PCNT, POPM across all emails)`; `write_play_count_path` writes minimal big-endian `PCNT` and a `POPM` frame with email `dev.svara.player` while preserving other frames and artwork.
- **Import semantics**: `Store::apply_import` uses max (or replace for live/full-source imports) per source key and never clears `local_plays`. Re-importing the same source is idempotent.
- **Matching**: exact canonical path → exact URI → lowercase filename + byte size → guarded fuzzy metadata score `>= 0.72` (title/artist/album/duration/filename, rejecting ambiguous ties). `compute_content_hash` (size + first/last 32 KiB, FNV-1a) keeps identity when a file is moved/renamed.
- **Unmatched queue**: imported rows with no matching present track are stored in the `unmatched` table; `upsert_scanned_tracks` automatically re-links them after a rescan. Rows can also be linked or dismissed manually in Settings.
- **Backup**: `svara-play-backup-v1` JSON holds tracks (including `present = false` placeholders) and unmatched rows; restoring merges with max counts and hydrates on the next scan.

See [docs/XIAOMI_IMPORT.md](docs/XIAOMI_IMPORT.md) for the Xiaomi-specific recovery paths and schema.

## Legal / YouTube Music note

YouTube Music is embedded in an Android `WebView` for **browsing and playback only**. Svara does **not** rip, intercept, or download YouTube audio streams; `googlevideo.com` and YouTube Music API hosts are explicitly exempted from ad blocking so playback keeps working. Ad blocking only suppresses ad/tracker hosts, paths, and cosmetic ad slots.

The "Save to Svara MP3" button injected into YouTube Music rows opens the legal download dialog with a pre-filled Internet Archive search (public-domain / Creative Commons MP3s). Direct downloads also accept HTTP(S) audio URLs the user owns or has rights to. Downloaded files are written to the app's `files_dir/downloads`, encoded/copied as MP3, and inserted into MediaStore under `Music/Svara`.

## Testing

```bash
cargo test                 # all workspace unit + integration tests (74 tests)
cargo test -p svara-core   # store, scanner, tags, matcher, importers, SQLite reader, adblock
cargo test -p svara-audio  # engine/PlayTracker, transcode, download
cargo test -p svara-android # pure helpers (host build; android_impl is Android-only)
```

Host tests run on non-Android targets: `svara-audio` uses a paced in-memory sink when `cpal` is unavailable, and media test fixtures are generated locally (including MP3s created via `ffmpeg` when present). Android-specific JNI code is validated by `cargo check` for all three Android targets in CI.

## Troubleshooting

- **"SecurityException: permission denied" when importing Xiaomi history**: your ROM restricts `content://com.miui.player.private`. Use the backup file (`.bak` / `.db`) or ID3 tag recovery path instead.
- **No tracks after scan**: grant `READ_MEDIA_AUDIO` (or `READ_EXTERNAL_STORAGE` on Android ≤ 12); only `.mp3` files **strictly longer than 60 seconds** are indexed; hidden folders, `.nomedia`, and `Android/data` are skipped. For files outside MediaStore, grant all-files access and/or pick a folder with SAF.
- **`android context was not initialized` / audio output error**: CPAL's AAudio backend requires `ndk_context::initialize_android_context` before `PlayerHandle::new`. This is done in `app::init`; it must remain ahead of player construction.
- **Missing `libsvara_android.so` at runtime**: verify the `.so` was copied to `android/app/src/main/jniLibs/<abi>/` for the device ABI and that `useLegacyPackaging false` is acceptable for your minSdk (26+).
- **Degraded YouTube Music playback**: disable ad blocking or cosmetic filters in Settings and reload the page; check the shield icon / Settings for the session blocked-request count.
- **Counts look lower than expected**: try *Sum sources* or enable the relevant imported sources; check the unmatched queue in Settings after a rescan, or link rows manually.
- **Gradle not found**: install Gradle 8.9 (the version required by AGP 8.7.3); `--rust-only` bypasses Gradle entirely. `scripts/build-android.sh` invokes `gradle -p android assembleDebug`.
- **Gradle fails while compiling `~/.gradle/init.gradle`**: a malformed global init script breaks every build in that environment. Run with an isolated Gradle home, e.g. `GRADLE_USER_HOME=/tmp/svara-gradle ./scripts/build-android.sh`.
