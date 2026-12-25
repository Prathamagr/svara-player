//! Application orchestration: startup, event loop, action dispatch and background jobs.

use crate::android_impl::archive;
use crate::android_impl::mediastore;
use crate::android_impl::screens;
use crate::android_impl::state::*;
use crate::android_impl::ui::{palette, Jr, Ui};
use crate::android_impl::webview;
use crate::pure::{format_duration_ms, validate_direct_url};
use jni::objects::{JObject, JValue};
use jni::JNIEnv;
use std::fs::File;
use std::os::unix::io::FromRawFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use svara_audio::{
    download_and_convert, AudioError, AudioEvent, DownloadEvent, DownloadRequest, FileOpener,
    PlayerHandle, PlayerSnapshot, QueueItem, RepeatMode,
};
use svara_core::adblock::AdBlocker;
use svara_core::types::{ImportReport, ImportedPlay, MergeMode, ScanReport, Track};
use svara_core::{importers, scanner, Store};

static SERVICE_STARTED: AtomicBool = AtomicBool::new(false);

pub const RC_PICK_XIAOMI_DB: i32 = 4101;
pub const RC_PICK_HISTORY_FILE: i32 = 4102;
pub const RC_PICK_TREE: i32 = 4103;
pub const RC_EXPORT_BACKUP: i32 = 4104;
pub const RC_REQUEST_PERMISSIONS: i32 = 4200;

pub fn init(
    env: &mut JNIEnv,
    activity: &JObject,
    files_dir: String,
    cache_dir: String,
    external_music_dir: String,
) -> Result<(), String> {
    android_logger::init_once(
        android_logger::Config::default()
            .with_tag("Svara")
            .with_max_level(log::LevelFilter::Info),
    );
    let _ = external_music_dir;

    let vm = env.get_java_vm().map_err(|e| e.to_string())?;
    let vm_ptr = vm.get_java_vm_pointer();
    let _ = JAVA_VM.set(vm);

    let act_ref = env.new_global_ref(activity).map_err(|e| e.to_string())?;
    let _ = APP_CTX.set(act_ref.clone());

    // CPAL's Android AAudio sink resolves the JVM/Context through ndk-context.
    // This must happen before PlayerHandle::new() creates the audio sink.
    static NDK_INIT: AtomicBool = AtomicBool::new(false);
    if !NDK_INIT.swap(true, Ordering::SeqCst) {
        unsafe {
            ndk_context::initialize_android_context(
                vm_ptr as *mut std::ffi::c_void,
                act_ref.as_obj().as_raw() as *mut std::ffi::c_void,
            );
        }
    }

    // Activity recreation (e.g. "Don't keep activities" or a locale change) keeps the
    // process alive. Rebind the existing state to the new Activity instead of leaving
    // the UI pointing at a destroyed window.
    if let Some(existing) = APP.get() {
        if let Ok(mut guard) = existing.lock() {
            let st = &mut *guard;
            st.activity = Some(act_ref.clone());
            st.app_ctx = Some(act_ref);
            st.files_dir = files_dir;
            st.cache_dir = cache_dir;
            st.mini = None;
            st.np = None;
            st.list_container = None;
            st.modal_inputs.clear();
            st.modal = Modal::None;
            st.now_playing_open = false;
            st.ui_actions.clear();
            st.last_rendered_track = None;
            st.last_snapshot = None;
            st.art_cache.clear();
            st.seek_dragging = false;
            st.tab = Tab::Home;
            st.home_loaded = false;
            st.chrome_dirty = true;
            st.list_dirty = true;
            st.modal_dirty = true;
        }
        return Ok(());
    }

    let root = PathBuf::from(&files_dir);
    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let store = Arc::new(Store::open(&root.join("svara.db")).map_err(|e| e.to_string())?);

    let mut blocker = AdBlocker::new();
    if let Ok(Some(text)) = store.get_global_setting("adblock_custom") {
        let rules = AdBlocker::parse_custom_rules(&text);
        if !rules.is_empty() {
            blocker = blocker.with_custom_rules(&rules);
        }
    }
    let _ = ADBLOCKER.set(std::sync::RwLock::new(blocker));

    let (tx, rx) = crossbeam_channel::unbounded::<AudioEvent>();
    let opener: FileOpener = Arc::new(|item: &QueueItem| -> Result<File, AudioError> {
        if !item.path.is_empty() {
            if let Ok(f) = File::open(&item.path) {
                return Ok(f);
            }
        }
        if item.uri.starts_with("content://") {
            let ctx = APP_CTX.get().ok_or_else(|| {
                AudioError::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "no android context",
                ))
            })?;
            let fd = mediastore::open_content_fd(ctx, &item.uri).map_err(|e| {
                AudioError::Io(std::io::Error::new(std::io::ErrorKind::NotFound, e))
            })?;
            if fd < 0 {
                return Err(AudioError::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "content fd unavailable",
                )));
            }
            return Ok(unsafe { File::from_raw_fd(fd) });
        }
        if !item.uri.is_empty() {
            if let Ok(f) = File::open(&item.uri) {
                return Ok(f);
            }
        }
        Err(AudioError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no playable source",
        )))
    });
    let player = PlayerHandle::new(opener, tx);
    std::thread::spawn(move || {
        while let Ok(ev) = rx.recv() {
            push_event(UiEvent::Audio(ev));
        }
    });

    let mut st = AppState::new(store, player, files_dir, cache_dir);
    st.activity = Some(act_ref.clone());
    st.app_ctx = Some(act_ref);
    st.chrome_dirty = true;
    st.list_dirty = true;
    let _ = APP.set(Mutex::new(st));
    Ok(())
}

pub fn toast(ui: &mut Ui, st: &AppState, msg: &str) {
    if let Some(act) = &st.activity {
        ui.toast(act, msg);
    }
}

fn lock_state() -> Option<std::sync::MutexGuard<'static, AppState>> {
    APP.get()?.lock().ok()
}

fn open_external(ui: &mut Ui, st: &AppState, url: &str) {
    let Some(act) = st.activity.clone() else { return };
    if let Ok(jurl) = ui.jstr(url) {
        let _ = ui.env.call_method(
            act.as_obj(),
            "openUrlExternal",
            "(Ljava/lang/String;)V",
            &[JValue::Object(&jurl)],
        );
    }
}

fn launch_picker(ui: &mut Ui, st: &AppState, code: i32, mime: &str, title: &str) {
    let Some(act) = st.activity.clone() else { return };
    let (Ok(jm), Ok(jt)) = (ui.jstr(mime), ui.jstr(title)) else { return };
    let _ = ui.env.call_method(
        act.as_obj(),
        "launchPicker",
        "(ILjava/lang/String;Ljava/lang/String;)V",
        &[JValue::Int(code), JValue::Object(&jm), JValue::Object(&jt)],
    );
}

fn call_activity_void(ui: &mut Ui, st: &AppState, method: &str) {
    let Some(act) = st.activity.clone() else { return };
    let _ = ui.env.call_method(act.as_obj(), method, "()V", &[]);
}

fn ensure_service(ui: &mut Ui, st: &AppState) {
    let Some(ctx) = &st.app_ctx else { return };
    let running = ui
        .env
        .call_static_method(
            "dev/svara/player/bridge/PlaybackService",
            "isRunning",
            "()Z",
            &[],
        )
        .and_then(|v| v.z())
        .unwrap_or(false);
    if running {
        SERVICE_STARTED.store(true, Ordering::Relaxed);
        return;
    }
    let r = ui.env.call_static_method(
        "dev/svara/player/bridge/PlaybackService",
        "startPlaybackService",
        "(Landroid/content/Context;)Z",
        &[JValue::Object(ctx.as_obj())],
    );
    match r {
        Ok(v) => {
            if v.z().unwrap_or(false) {
                SERVICE_STARTED.store(true, Ordering::Relaxed);
            }
        }
        Err(_) => {
            // Never leave a pending Java exception behind on the UI thread.
            let _ = ui.env.exception_clear();
        }
    }
}

fn service_update(ui: &mut Ui, item: &QueueItem, snap: &PlayerSnapshot, art: &[u8]) {
    let r: Jr<()> = (|| {
        let title = ui.jstr(&item.title)?;
        let artist = ui.jstr(&item.artist)?;
        let album = ui.jstr("")?;
        let art_obj = JObject::from(ui.env.byte_array_from_slice(art)?);
        ui.env.call_static_method(
            "dev/svara/player/bridge/PlaybackService",
            "update",
            "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;JJZ[B)V",
            &[
                JValue::Object(&title),
                JValue::Object(&artist),
                JValue::Object(&album),
                JValue::Long(snap.duration_ms as i64),
                JValue::Long(snap.position_ms as i64),
                JValue::Bool(if snap.is_playing { 1 } else { 0 }),
                JValue::Object(&art_obj),
            ],
        )?;
        Ok(())
    })();
    let _ = r;
}

fn service_update_position(ui: &mut Ui, position_ms: u64, playing: bool) {
    let r: Jr<()> = (|| {
        ui.env.call_static_method(
            "dev/svara/player/bridge/PlaybackService",
            "updatePosition",
            "(JZ)V",
            &[
                JValue::Long(position_ms as i64),
                JValue::Bool(if playing { 1 } else { 0 }),
            ],
        )?;
        Ok(())
    })();
    let _ = r;
}

fn load_art(st: &mut AppState, track: &Track) -> Vec<u8> {
    if let Some(b) = st.art_cache.get(&track.id) {
        return b.clone();
    }
    if !track.has_artwork {
        return Vec::new();
    }
    let Some(ctx) = st.app_ctx.clone() else { return Vec::new() };
    let bytes = mediastore::load_artwork(&ctx, &track.uri, 512);
    if st.art_cache.len() > 48 {
        st.art_cache.clear();
    }
    st.art_cache.insert(track.id.clone(), bytes.clone());
    bytes
}

// ---------------------------------------------------------------------------
// Tick / event loop
// ---------------------------------------------------------------------------

pub fn on_tick(env: &mut JNIEnv) {
    let Some(app) = APP.get() else { return };
    let Ok(mut guard) = app.lock() else { return };
    let st = &mut *guard;
    let Some(ctx) = st.app_ctx.clone() else { return };
    let Ok(mut ui) = Ui::new(env, ctx) else { return };

    if st.tab == Tab::Home && !st.home_loaded {
        if let Some(act) = st.activity.clone() {
            ui.set_activity_home_mode(&act, true);
        }
        webview::ensure_home(&mut ui, st);
    }

    for ev in drain_events() {
        handle_event(&mut ui, st, ev);
    }

    if st.scan_running && st.tab == Tab::Settings {
        if let Ok(p) = st.scan_progress.lock() {
            let note = format!("Scanning… {} seen, {} indexed", p.0, p.1);
            if note != st.last_scan_note {
                st.last_scan_note = note;
                st.list_dirty = true;
            }
        }
    }

    sync_player(&mut ui, st);
    render_dirty(&mut ui, st);
}

pub fn render_dirty(ui: &mut Ui, st: &mut AppState) {
    if st.chrome_dirty {
        st.chrome_dirty = false;
        screens::render_chrome(ui, st);
    }
    if st.list_dirty {
        st.list_dirty = false;
        screens::render_screen(ui, st);
    }
    if st.modal_dirty {
        st.modal_dirty = false;
        screens::render_modal(ui, st);
    }
}

fn sync_player(ui: &mut Ui, st: &mut AppState) {
    let snap = st.player.snapshot();
    let cur = snap.queue.get(snap.current_index).cloned();
    let cur_id = cur.as_ref().map(|c| c.id.clone());
    let prev_id = st.last_rendered_track.clone();

    if cur_id != prev_id {
        st.last_rendered_track = cur_id.clone();
        screens::render_mini(ui, st);
        if st.now_playing_open {
            screens::render_now_playing(ui, st);
        }
        if let Some(item) = &cur {
            let track = st.store.get_track(&item.id).ok().flatten();
            let art = match &track {
                Some(t) => load_art(st, t),
                None => Vec::new(),
            };
            ensure_service(ui, st);
            service_update(ui, item, &snap, &art);
        }
    }

    if let Some(_item) = &cur {
        let frac = if snap.duration_ms > 0 {
            (snap.position_ms as f64 / snap.duration_ms as f64).clamp(0.0, 1.0)
        } else {
            0.0
        };
        if !st.seek_dragging {
            let p = (frac * 1000.0) as i32;
            if let Some(m) = &st.mini {
                ui.set_progress(&m.progress, p);
            }
            if let Some(np) = &st.np {
                ui.set_progress(&np.progress, p);
                ui.set_text(&np.pos_label, &format_duration_ms(snap.position_ms));
            }
        }
        let prev = st.last_snapshot.as_ref();
        let playing_changed = prev.map(|p| p.is_playing != snap.is_playing).unwrap_or(true);
        let state_changed = prev
            .map(|p| p.shuffle != snap.shuffle || p.repeat != snap.repeat)
            .unwrap_or(true);
        if playing_changed {
            let icon = if snap.is_playing { "ic_pause" } else { "ic_play" };
            if let Some(m) = &st.mini {
                ui.set_image_res(&m.play_icon, icon);
            }
            if let Some(np) = &st.np {
                ui.set_image_res(&np.play_icon, icon);
            }
        }
        if state_changed {
            if let Some(np) = &st.np {
                ui.set_tint(
                    &np.shuffle_icon,
                    if snap.shuffle { palette::ACCENT } else { palette::SUB },
                );
                ui.set_tint(
                    &np.repeat_icon,
                    if snap.repeat == RepeatMode::Off {
                        palette::SUB
                    } else {
                        palette::ACCENT
                    },
                );
            }
        }
        let need_service_pos = match prev {
            None => true,
            Some(p) => {
                p.is_playing != snap.is_playing
                    || p.position_ms.abs_diff(snap.position_ms) >= 1000
            }
        };
        if need_service_pos {
            service_update_position(ui, snap.position_ms, snap.is_playing);
        }
    }
    st.last_snapshot = Some(snap);
}

fn handle_event(ui: &mut Ui, st: &mut AppState, ev: UiEvent) {
    match ev {
        UiEvent::Toast(msg) => toast(ui, st, &msg),
        UiEvent::Audio(ev) => match ev {
            AudioEvent::PlayCommitted { track_id, .. } => {
                if let Ok(Some(_)) = st.store.record_local_play(&track_id, svara_core::now_unix()) {
                    st.list_dirty = true;
                    if st.auto_tag_sync {
                        spawn_tag_write(st, &track_id);
                    }
                }
            }
            AudioEvent::Error(e) => toast(ui, st, &format!("Playback error: {e}")),
            AudioEvent::TrackChanged { .. }
            | AudioEvent::PlaybackStateChanged { .. }
            | AudioEvent::PositionTick { .. }
            | AudioEvent::TrackEnded { .. }
            | AudioEvent::QueueFinished => {}
        },
        UiEvent::ScanFinished(result) => {
            st.scan_running = false;
            match result {
                Ok((report, note)) => {
                    st.last_scan_note = note;
                    toast(
                        ui,
                        st,
                        &format!(
                            "Scan complete: {} new, {} updated",
                            report.new_tracks, report.existing_tracks
                        ),
                    );
                }
                Err(e) => {
                    st.last_scan_note = format!("Scan failed: {e}");
                    toast(ui, st, "Scan failed");
                }
            }
            st.list_dirty = true;
        }
        UiEvent::ImportFinished { title, result } => {
            match result {
                Ok(report) => {
                    st.last_import_note = format!(
                        "{}: {} rows, {} matched, {} queued",
                        title,
                        report.total_rows,
                        report.matched_exact + report.matched_fuzzy,
                        report.unmatched_queued
                    );
                    st.set_modal(Modal::ImportReport {
                        title,
                        report: Some(report),
                        error: String::new(),
                    });
                }
                Err(e) => {
                    st.set_modal(Modal::ImportReport {
                        title,
                        report: None,
                        error: e,
                    });
                }
            }
            st.list_dirty = true;
        }
        UiEvent::Download { job_id, kind } => {
            let mut toast_msg: Option<String> = None;
            if let Some(job) = st.download_jobs.iter_mut().find(|j| j.id == job_id) {
                match kind {
                    DownloadEvent::Started { resumed_from, .. } => {
                        job.phase = if resumed_from > 0 {
                            "Resuming download…".into()
                        } else {
                            "Downloading…".into()
                        };
                    }
                    DownloadEvent::Progress { percent, .. } => {
                        job.phase = "Downloading…".into();
                        job.progress = (percent / 100.0).clamp(0.0, 1.0);
                    }
                    DownloadEvent::Converting { percent } => {
                        job.phase = "Converting to MP3…".into();
                        job.progress = (percent / 100.0).clamp(0.0, 1.0);
                    }
                    DownloadEvent::Completed { .. } => {
                        job.phase = "Finalizing…".into();
                        job.progress = 1.0;
                    }
                    DownloadEvent::Cancelled => {
                        job.status = "cancelled".into();
                        job.phase = "Cancelled".into();
                    }
                    DownloadEvent::Failed(msg) => {
                        job.status = "failed".into();
                        job.phase = msg.clone();
                        toast_msg = Some(format!("Download failed: {msg}"));
                    }
                }
            }
            if let Some(msg) = toast_msg {
                toast(ui, st, &msg);
            }
            if st.tab == Tab::Downloads {
                st.list_dirty = true;
            }
        }
        UiEvent::DownloadSaved { job_id, title, artist, uri, path } => {
            if let Some(job) = st.download_jobs.iter_mut().find(|j| j.id == job_id) {
                job.status = "done".into();
                job.phase = "Saved".into();
                job.progress = 1.0;
            }
            st.downloads.insert(
                0,
                DownloadRecord {
                    id: job_id,
                    title: title.clone(),
                    artist: artist.clone(),
                    uri,
                    path,
                    date_unix: svara_core::now_unix(),
                },
            );
            if st.downloads.len() > 500 {
                st.downloads.truncate(500);
            }
            st.persist_downloads();
            st.list_dirty = true;
            toast(ui, st, &format!("Saved to Music/Svara: {title}"));
        }
        UiEvent::ArchiveSearchDone { results, error, .. } => {
            let mut changed = false;
            if let Modal::DirectDownload {
                archive_results,
                archive_loading,
                archive_error,
                archive_searched,
                ..
            } = &mut st.modal
            {
                *archive_results = results;
                *archive_loading = false;
                *archive_error = error;
                *archive_searched = true;
                changed = true;
            }
            if changed {
                st.modal_dirty = true;
            }
        }
        UiEvent::YtDownloadRequest { video_id, title, artist, thumbnail: _ } => {
            let q = format!("{} {}", title.trim(), artist.trim()).trim().to_string();
            st.set_modal(Modal::DirectDownload {
                prefill_title: title.clone(),
                prefill_artist: artist.clone(),
                prefill_url: String::new(),
                context_video: Some(video_id),
                archive_query: q.clone(),
                archive_results: Vec::new(),
                archive_loading: !q.is_empty(),
                archive_error: String::new(),
                archive_searched: false,
            });
            if !q.is_empty() {
                spawn_archive_search(q);
            }
        }
        UiEvent::OpenExternal(url) => open_external(ui, st, &url),
        UiEvent::BackupExported(result) => match result {
            Ok(_) => toast(ui, st, "Backup exported"),
            Err(e) => toast(ui, st, &format!("Backup failed: {e}")),
        },
        UiEvent::LibraryChanged => {
            st.list_dirty = true;
        }
        UiEvent::RefreshChrome => {
            st.chrome_dirty = true;
        }
    }
}

// ---------------------------------------------------------------------------
// UI callbacks
// ---------------------------------------------------------------------------

pub fn on_ui_click(env: &mut JNIEnv, id: u64) {
    let Some(app) = APP.get() else { return };
    let Ok(mut guard) = app.lock() else { return };
    let st = &mut *guard;
    let Some(ctx) = st.app_ctx.clone() else { return };
    let Ok(mut ui) = Ui::new(env, ctx) else { return };
    let Some(action) = st.ui_actions.remove(&id) else { return };
    handle_action(&mut ui, st, action);
    rebuild_all(&mut ui, st);
}

/// After a click the whole tree is rebuilt so action IDs always match visible widgets
/// and stale actions (which may hold track-list snapshots) are released.
fn rebuild_all(ui: &mut Ui, st: &mut AppState) {
    st.ui_actions.clear();
    st.chrome_dirty = true;
    st.list_dirty = true;
    st.modal_dirty = true;
    st.last_rendered_track = None;
    sync_player(ui, st);
    render_dirty(ui, st);
}

pub fn on_ui_text(env: &mut JNIEnv, id: u64, text: String) {
    let Some(app) = APP.get() else { return };
    let Ok(mut guard) = app.lock() else { return };
    let st = &mut *guard;
    let Some(ctx) = st.app_ctx.clone() else { return };
    let Ok(mut ui) = Ui::new(env, ctx) else { return };
    let Some(action) = st.ui_actions.get(&id).cloned() else { return };
    if let UiAction::SearchChanged = action {
        st.search_query = text;
        st.visible_limit = 60;
        if st.tab == Tab::Library {
            if let Some(body) = st.list_container.clone() {
                screens::fill_library_body(&mut ui, st, &body);
            }
        }
    }
}

pub fn on_ui_toggle(env: &mut JNIEnv, id: u64, checked: bool) {
    let Some(app) = APP.get() else { return };
    let Ok(mut guard) = app.lock() else { return };
    let st = &mut *guard;
    let Some(ctx) = st.app_ctx.clone() else { return };
    let Ok(mut ui) = Ui::new(env, ctx) else { return };
    let Some(action) = st.ui_actions.get(&id).cloned() else { return };
    let action = match action {
        UiAction::SetAdblock(_) => UiAction::SetAdblock(checked),
        UiAction::SetCosmetic(_) => UiAction::SetCosmetic(checked),
        UiAction::SetAutoTagSync(_) => UiAction::SetAutoTagSync(checked),
        other => other,
    };
    handle_action(&mut ui, st, action);
    rebuild_all(&mut ui, st);
}

pub fn on_ui_seek(env: &mut JNIEnv, id: u64, progress: i32, from_user: bool) {
    if !from_user {
        return;
    }
    let Some(app) = APP.get() else { return };
    let Ok(mut guard) = app.lock() else { return };
    let st = &mut *guard;
    let Some(UiAction::SeekTo) = st.ui_actions.get(&id).cloned() else { return };
    let snap = st.player.snapshot();
    if snap.duration_ms > 0 && progress >= 0 {
        let ms = snap.duration_ms.saturating_mul(progress as u64) / 1000;
        st.player.seek_ms(ms);
    }
    let _ = env;
}

pub fn on_seek_drag(env: &mut JNIEnv, _id: u64, dragging: bool) {
    let _ = env;
    if let Some(mut st) = lock_state() {
        st.seek_dragging = dragging;
    }
}

pub fn on_back(env: &mut JNIEnv) -> bool {
    let Some(app) = APP.get() else { return false };
    let Ok(mut guard) = app.lock() else { return false };
    let st = &mut *guard;
    let ctx = st.app_ctx.clone();
    let mut ui = ctx.and_then(|c| Ui::new(env, c).ok());

    if !matches!(st.modal, Modal::None) {
        st.close_modal();
        if let Some(ui) = &mut ui {
            render_dirty(ui, st);
        }
        return true;
    }
    if st.now_playing_open {
        st.now_playing_open = false;
        st.np = None;
        if let (Some(ui), Some(act)) = (&mut ui, st.activity.clone()) {
            ui.set_now_playing_visible(&act, false);
        }
        return true;
    }
    if st.tab != Tab::Home {
        st.tab = Tab::Home;
        st.chrome_dirty = true;
        st.list_dirty = true;
        if let (Some(ui), Some(act)) = (&mut ui, st.activity.clone()) {
            ui.set_activity_home_mode(&act, true);
            webview::ensure_home(ui, st);
            render_dirty(ui, st);
        }
        return true;
    }
    if let Some(ui) = &mut ui {
        if let Some(act) = st.activity.clone() {
            if let Some(wv) = ui.get_webview(&act) {
                let can = ui
                    .env
                    .call_method(wv.as_obj(), "canGoBack", "()Z", &[])
                    .and_then(|v| v.z())
                    .unwrap_or(false);
                if can {
                    let _ = ui.env.call_method(wv.as_obj(), "goBack", "()V", &[]);
                    return true;
                }
            }
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Activity results
// ---------------------------------------------------------------------------

pub fn on_activity_result(env: &mut JNIEnv, request_code: i32, result_code: i32, data: &JObject) {
    if result_code == 0 {
        return;
    }
    let uri = mediastore::data_uri_from_intent(env, data);
    if uri.is_empty() {
        return;
    }
    let Some(app) = APP.get() else { return };
    let Ok(mut guard) = app.lock() else { return };
    let st = &mut *guard;
    let Some(ctx) = st.app_ctx.clone() else { return };

    match request_code {
        RC_PICK_XIAOMI_DB => {
            let store = st.store.clone();
            let ctx2 = ctx.clone();
            let uri2 = uri.clone();
            push_event(UiEvent::Toast("Reading Xiaomi Music backup…".into()));
            std::thread::spawn(move || {
                let result = (|| -> Result<ImportReport, String> {
                    let bytes = mediastore::read_uri_bytes(&ctx2, &uri2)?;
                    let extracted = svara_core::backup_unpack::extract_sqlite_from_any(&bytes)
                        .map_err(|e| e.to_string())?;
                    let mut best: Vec<ImportedPlay> = Vec::new();
                    for ex in extracted {
                        if let Ok(items) = importers::import_xiaomi_sqlite_bytes(&ex.bytes) {
                            if items.len() > best.len() {
                                best = items;
                            }
                        }
                    }
                    if best.is_empty() {
                        return Err("No Xiaomi Music play history found in this file".into());
                    }
                    store
                        .apply_import("xiaomi", &best, true)
                        .map_err(|e| e.to_string())
                })();
                push_event(UiEvent::ImportFinished {
                    title: "Xiaomi Music backup".into(),
                    result,
                });
            });
        }
        RC_PICK_HISTORY_FILE => {
            let store = st.store.clone();
            let ctx2 = ctx.clone();
            let uri2 = uri.clone();
            push_event(UiEvent::Toast("Reading history file…".into()));
            std::thread::spawn(move || {
                let result = (|| -> Result<ImportReport, String> {
                    let text = mediastore::read_uri_text(&ctx2, &uri2)?;
                    if text.contains("svara-play-backup-v1") {
                        return store
                            .import_play_backup_json(&text)
                            .map_err(|e| e.to_string());
                    }
                    let items = importers::import_json_or_csv_text(&text, "manual")
                        .map_err(|e| e.to_string())?;
                    store
                        .apply_import("manual", &items, true)
                        .map_err(|e| e.to_string())
                })();
                push_event(UiEvent::ImportFinished {
                    title: "History file".into(),
                    result,
                });
            });
        }
        RC_PICK_TREE => {
            match mediastore::tree_uri_to_path(&ctx, &uri) {
                Ok(path) if !path.is_empty() => {
                    let mut roots: Vec<String> = st
                        .store
                        .get_global_setting("scan_roots")
                        .ok()
                        .flatten()
                        .and_then(|v| serde_json::from_str(&v).ok())
                        .unwrap_or_default();
                    if !roots.iter().any(|r| r == &path) {
                        roots.push(path.clone());
                    }
                    if let Ok(json) = serde_json::to_string(&roots) {
                        let _ = st.store.set_global_setting("scan_roots", &json);
                    }
                    push_event(UiEvent::Toast(format!("Added folder: {path}")));
                    spawn_scan(st);
                }
                _ => push_event(UiEvent::Toast(
                    "This folder cannot be resolved to a filesystem path; use MediaStore scan instead".into(),
                )),
            }
        }
        RC_EXPORT_BACKUP => {
            let store = st.store.clone();
            let ctx2 = ctx.clone();
            let cache_dir = st.cache_dir.clone();
            let uri2 = uri.clone();
            std::thread::spawn(move || {
                let result = (|| -> Result<String, String> {
                    let json = store.export_play_backup_json().map_err(|e| e.to_string())?;
                    let path = PathBuf::from(&cache_dir).join("svara-play-history-backup.json");
                    std::fs::write(&path, json.as_bytes()).map_err(|e| e.to_string())?;
                    let res = mediastore::export_backup_to_uri(
                        &ctx2,
                        &path.to_string_lossy(),
                        &uri2,
                    )?;
                    let _ = std::fs::remove_file(&path);
                    if res == "ok" {
                        Ok(res)
                    } else {
                        Err(res)
                    }
                })();
                push_event(UiEvent::BackupExported(result));
            });
        }
        _ => {}
    }
}

pub fn on_permissions_result(env: &mut JNIEnv, request_code: i32, grant_results: &[i32]) {
    if request_code != RC_REQUEST_PERMISSIONS {
        return;
    }
    let granted = grant_results.iter().any(|g| *g != 0);
    let Some(app) = APP.get() else { return };
    let Ok(mut guard) = app.lock() else { return };
    let st = &mut *guard;
    let Some(ctx) = st.app_ctx.clone() else { return };
    let Ok(mut ui) = Ui::new(env, ctx.clone()) else { return };
    if granted && mediastore::has_audio_permission(&ctx) {
        toast(&mut ui, st, "Audio permission granted — scanning");
        spawn_scan(st);
        st.list_dirty = true;
        render_dirty(&mut ui, st);
    } else {
        toast(&mut ui, st, "Audio permission is required to index your library");
    }
}

// ---------------------------------------------------------------------------
// Background jobs
// ---------------------------------------------------------------------------

fn spawn_tag_write(st: &mut AppState, track_id: &str) {
    let Ok(Some(t)) = st.store.get_track(track_id) else { return };
    if t.path.is_empty() || !std::path::Path::new(&t.path).is_file() {
        return;
    }
    let plays = t.play.effective_total(st.merge_mode);
    if plays == 0 {
        return;
    }
    let path = t.path.clone();
    std::thread::spawn(move || {
        let _ = svara_core::tags::write_play_count_path(std::path::Path::new(&path), plays);
    });
}

fn merge_scan_report(dst: &mut ScanReport, src: &ScanReport) {
    dst.candidates_seen += src.candidates_seen;
    dst.non_mp3_skipped += src.non_mp3_skipped;
    dst.short_skipped += src.short_skipped;
    dst.metadata_errors += src.metadata_errors;
    dst.tracks_indexed += src.tracks_indexed;
}

fn load_scan_roots(store: &Store) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(Some(v)) = store.get_global_setting("scan_roots") {
        if let Ok(list) = serde_json::from_str::<Vec<String>>(&v) {
            for p in list {
                let pb = PathBuf::from(p);
                if pb.is_dir() {
                    out.push(pb);
                }
            }
        }
    }
    out
}

pub fn spawn_scan(st: &mut AppState) {
    if st.scan_running {
        return;
    }
    st.scan_running = true;
    st.last_scan_note = "Scanning…".into();
    st.list_dirty = true;
    st.scan_cancel = Arc::new(AtomicBool::new(false));
    let cancel = st.scan_cancel.clone();
    let progress = st.scan_progress.clone();
    let store = st.store.clone();
    let ctx = st.app_ctx.clone();

    std::thread::spawn(move || {
        let started = std::time::Instant::now();
        let mut tracks: Vec<Track> = Vec::new();
        let mut report = ScanReport::default();

        let mut scan_error: Option<String> = None;
        if let Some(ctx) = &ctx {
            match mediastore::scan_media_store(ctx, &cancel, &|seen, indexed| {
                if let Ok(mut p) = progress.lock() {
                    *p = (seen, indexed);
                }
            }) {
                Ok((mut t, r)) => {
                    tracks.append(&mut t);
                    merge_scan_report(&mut report, &r);
                }
                Err(e) => {
                    report.metadata_errors += 1;
                    log::warn!("MediaStore scan failed: {e}");
                    scan_error = Some(e);
                }
            }
        }

        let roots = load_scan_roots(&store);
        if !roots.is_empty() {
            let out = scanner::scan_filesystem(&roots, &cancel, |seen, indexed| {
                if let Ok(mut p) = progress.lock() {
                    *p = (seen, indexed);
                }
            });
            let mut extra = out.tracks;
            tracks.append(&mut extra);
            merge_scan_report(&mut report, &out.report);
        }

        if tracks.is_empty() {
            if let Some(e) = scan_error {
                push_event(UiEvent::ScanFinished(Err(format!(
                    "Could not read MediaStore: {e}"
                ))));
                return;
            }
        }

        let mut seen = std::collections::HashSet::new();
        tracks.retain(|t| seen.insert(t.uri.clone()));

        match store.upsert_scanned_tracks(tracks, svara_core::now_unix()) {
            Ok((indexed, new, existing, rematched)) => {
                report.tracks_indexed = indexed;
                report.new_tracks = new;
                report.existing_tracks = existing;
                report.rematched_imports = rematched;
                report.elapsed_ms = started.elapsed().as_millis() as u64;
                let note = format!(
                    "Indexed {} MP3s ({} new, {} updated, {} re-linked) in {} ms. Only tracks longer than 1:00 are kept.",
                    indexed, new, existing, rematched, report.elapsed_ms
                );
                push_event(UiEvent::ScanFinished(Ok((report, note))));
            }
            Err(e) => push_event(UiEvent::ScanFinished(Err(e.to_string()))),
        }
    });
}

fn spawn_archive_search(query: String) {
    std::thread::spawn(move || match archive::search_mp3s(&query, 12) {
        Ok(results) => push_event(UiEvent::ArchiveSearchDone {
            query,
            results,
            error: String::new(),
        }),
        Err(e) => push_event(UiEvent::ArchiveSearchDone {
            query,
            results: Vec::new(),
            error: e,
        }),
    });
}

fn start_download(st: &mut AppState, url: String, title: String, artist: String, file_name: String) {
    let id = st.next_job_id;
    st.next_job_id += 1;
    let cancel = Arc::new(AtomicBool::new(false));
    let output_dir = download_dir(st);
    let bitrate = st.bitrate_kbps;
    let display = if file_name.to_ascii_lowercase().ends_with(".mp3") {
        file_name.clone()
    } else {
        format!("{file_name}.mp3")
    };

    st.download_jobs.insert(
        0,
        DownloadJobUi {
            id,
            title: title.clone(),
            url: url.clone(),
            progress: 0.0,
            phase: "Queued".into(),
            status: "active".into(),
            cancel: cancel.clone(),
        },
    );
    st.list_dirty = true;

    let req = DownloadRequest {
        url,
        output_dir,
        suggested_file_name: display.clone(),
        title: title.clone(),
        artist: artist.clone(),
        album: String::new(),
        artwork_url: None,
        artwork: Vec::new(),
        bitrate_kbps: bitrate,
        headers: vec![(
            "User-Agent".to_string(),
            "Svara/0.1 (Android music player)".to_string(),
        )],
    };

    std::thread::spawn(move || {
        let job_id = id;
        let cancel_for_cb = cancel.clone();
        let res = download_and_convert(&req, &cancel, &move |ev| {
            push_event(UiEvent::Download { job_id, kind: ev });
        });
        let _ = cancel_for_cb;
        match res {
            Ok(path) => {
                let path_str = path.to_string_lossy().into_owned();
                let mut final_uri = format!("file://{path_str}");
                if let Some(ctx) = APP_CTX.get() {
                    if let Ok(uri) = mediastore::insert_mp3_to_library(ctx, &path_str, &display) {
                        if uri.starts_with("content://") || uri.starts_with("file://") {
                            final_uri = uri;
                        }
                    }
                }
                push_event(UiEvent::DownloadSaved {
                    job_id,
                    title,
                    artist,
                    uri: final_uri,
                    path: path_str,
                });
            }
            Err(_) => {
                // DownloadEvent::Failed/Cancelled was already forwarded by download_and_convert.
            }
        }
    });
}

fn spawn_xiaomi_provider(store: Arc<Store>, ctx: jni::objects::GlobalRef) {
    std::thread::spawn(move || {
        let result = (|| -> Result<ImportReport, String> {
            let json = mediastore::query_xiaomi_provider(&ctx)?;
            let items = importers::import_xiaomi_provider_json(&json).map_err(|e| e.to_string())?;
            store
                .apply_import("xiaomi", &items, true)
                .map_err(|e| e.to_string())
        })();
        push_event(UiEvent::ImportFinished {
            title: "Xiaomi Music (live provider)".into(),
            result,
        });
    });
}

// ---------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------

fn handle_action(ui: &mut Ui, st: &mut AppState, action: UiAction) {
    match action {
        UiAction::SwitchTab(tab) => {
            st.tab = tab;
            st.visible_limit = 60;
            st.chrome_dirty = true;
            st.list_dirty = true;
            if let Some(act) = st.activity.clone() {
                if tab == Tab::Home {
                    ui.set_activity_home_mode(&act, true);
                    webview::ensure_home(ui, st);
                } else {
                    ui.set_activity_home_mode(&act, false);
                }
            }
        }
        UiAction::CloseModal => st.close_modal(),
        UiAction::OpenNowPlaying => {
            st.now_playing_open = true;
            st.last_rendered_track = None;
            if let Some(act) = st.activity.clone() {
                ui.set_now_playing_visible(&act, true);
            }
        }
        UiAction::CloseNowPlaying => {
            st.now_playing_open = false;
            st.np = None;
            if let Some(act) = st.activity.clone() {
                ui.set_now_playing_visible(&act, false);
            }
        }
        UiAction::PlayQueue { tracks, start } => {
            if tracks.is_empty() {
                return;
            }
            st.close_modal();
            let items = queue_items_from_tracks(&tracks);
            if st.player.set_queue(items, start.min(tracks.len() - 1)).is_ok() {
                ensure_service(ui, st);
                st.now_playing_open = true;
                st.last_rendered_track = None;
                if let Some(act) = st.activity.clone() {
                    ui.set_now_playing_visible(&act, true);
                }
            }
        }
        UiAction::PlayTrackById(id) => {
            if let Ok(Some(t)) = st.store.get_track(&id) {
                st.close_modal();
                let items = queue_items_from_tracks(std::slice::from_ref(&t));
                if st.player.set_queue(items, 0).is_ok() {
                    ensure_service(ui, st);
                    st.now_playing_open = true;
                    st.last_rendered_track = None;
                    if let Some(act) = st.activity.clone() {
                        ui.set_now_playing_visible(&act, true);
                    }
                }
            } else {
                toast(ui, st, "Track not found");
            }
        }
        UiAction::PlayNextTrackById(id) => {
            if let Ok(Some(t)) = st.store.get_track(&id) {
                let items = queue_items_from_tracks(std::slice::from_ref(&t));
                if let Some(item) = items.into_iter().next() {
                    st.player.play_next_in_queue(item);
                    toast(ui, st, "Added to play next");
                }
            }
        }
        UiAction::TogglePlayPause => {
            if !st.player.snapshot().queue.is_empty() {
                ensure_service(ui, st);
                st.player.toggle_pause();
            }
        }
        UiAction::NextTrack => st.player.next(),
        UiAction::PrevTrack => st.player.previous(),
        UiAction::ToggleShuffle => {
            let on = st.player.snapshot().shuffle;
            st.player.set_shuffle(!on);
        }
        UiAction::CycleRepeat => {
            let next = match st.player.snapshot().repeat {
                RepeatMode::Off => RepeatMode::All,
                RepeatMode::All => RepeatMode::One,
                RepeatMode::One => RepeatMode::Off,
            };
            st.player.set_repeat(next);
            toast(
                ui,
                st,
                match next {
                    RepeatMode::Off => "Repeat off",
                    RepeatMode::All => "Repeat queue",
                    RepeatMode::One => "Repeat one",
                },
            );
        }
        UiAction::SeekTo | UiAction::SearchChanged => {}
        UiAction::OpenTrackInfo(id) => st.set_modal(Modal::TrackInfo(id)),
        UiAction::OpenDirectDownload {
            prefill_title,
            prefill_artist,
            prefill_url,
            video_id,
        } => {
            let q = format!("{} {}", prefill_title.trim(), prefill_artist.trim())
                .trim()
                .to_string();
            st.set_modal(Modal::DirectDownload {
                prefill_title,
                prefill_artist,
                prefill_url,
                context_video: video_id,
                archive_query: q,
                archive_results: Vec::new(),
                archive_loading: false,
                archive_error: String::new(),
                archive_searched: false,
            });
        }
        UiAction::SubmitDirectDownload => {
            let title = st.modal_input(ui, "dl_title");
            let artist = st.modal_input(ui, "dl_artist");
            let url_raw = st.modal_input(ui, "dl_url");
            let url = match validate_direct_url(&url_raw) {
                Ok(u) => u,
                Err(e) => {
                    toast(ui, st, &e);
                    return;
                }
            };
            let title = if title.trim().is_empty() {
                "Untitled".into()
            } else {
                title.trim().to_string()
            };
            let artist = if artist.trim().is_empty() {
                "Unknown artist".into()
            } else {
                artist.trim().to_string()
            };
            let file_name = format!("{artist} - {title}.mp3");
            start_download(st, url, title, artist, file_name);
            st.close_modal();
            toast(ui, st, "Download started — see Downloads");
        }
        UiAction::SearchArchive => {
            let title = st.modal_input(ui, "dl_title");
            let artist = st.modal_input(ui, "dl_artist");
            let url = st.modal_input(ui, "dl_url");
            let q = st.modal_input(ui, "archive").trim().to_string();
            if q.is_empty() {
                toast(ui, st, "Enter a title or artist to search");
                return;
            }
            if let Modal::DirectDownload {
                prefill_title,
                prefill_artist,
                prefill_url,
                archive_query,
                archive_results,
                archive_loading,
                archive_error,
                archive_searched,
                ..
            } = &mut st.modal
            {
                *prefill_title = title;
                *prefill_artist = artist;
                *prefill_url = url;
                *archive_query = q.clone();
                *archive_results = Vec::new();
                *archive_loading = true;
                *archive_error = String::new();
                *archive_searched = false;
            }
            st.modal_dirty = true;
            spawn_archive_search(q);
        }
        UiAction::ArchiveDownload {
            url,
            title,
            artist,
            file_name,
        } => {
            let name = if file_name.trim().is_empty() {
                format!("{artist} - {title}.mp3")
            } else {
                file_name
            };
            start_download(st, url, title, artist, name);
            st.close_modal();
            toast(ui, st, "Download started — see Downloads");
        }
        UiAction::OpenYtApp { video_id, title: _ } => {
            st.tab = Tab::Home;
            st.chrome_dirty = true;
            st.list_dirty = true;
            st.home_loaded = true;
            if let Some(act) = st.activity.clone() {
                ui.set_activity_home_mode(&act, true);
            }
            webview::load_url(
                ui,
                st,
                &format!("https://music.youtube.com/watch?v={video_id}"),
            );
        }
        UiAction::TopBarBack => webview::go_back(ui, st),
        UiAction::TopBarForward => webview::go_forward(ui, st),
        UiAction::TopBarReload => webview::reload(ui, st),
        UiAction::TopBarOpenChrome => {
            let url = webview::current_url(ui, st);
            if url.starts_with("http") {
                open_external(ui, st, &url);
            } else {
                toast(ui, st, "Nothing to open yet");
            }
        }
        UiAction::TopBarAdblockInfo => {
            let msg = format!(
                "Ad-block {} · {} requests blocked this session · cosmetic filters {}",
                if st.adblock_enabled { "on" } else { "off" },
                BLOCKED_COUNT.load(Ordering::Relaxed),
                if st.cosmetic_enabled { "on" } else { "off" }
            );
            toast(ui, st, &msg);
        }
        UiAction::OpenSettings => {
            st.tab = Tab::Settings;
            st.chrome_dirty = true;
            st.list_dirty = true;
            if let Some(act) = st.activity.clone() {
                ui.set_activity_home_mode(&act, false);
            }
        }
        UiAction::RequestPermissions => call_activity_void(ui, st, "requestAudioPermissions"),
        UiAction::OpenAllFilesAccess => call_activity_void(ui, st, "openAllFilesAccessSettings"),
        UiAction::ScanNow | UiAction::RescanTags => {
            if st.scan_running {
                toast(ui, st, "Scan already running");
                return;
            }
            if let Some(ctx) = &st.app_ctx {
                if !mediastore::has_audio_permission(ctx) {
                    call_activity_void(ui, st, "requestAudioPermissions");
                    toast(ui, st, "Grant audio permission to scan your library");
                    return;
                }
            }
            spawn_scan(st);
            toast(ui, st, "Scanning MP3s…");
        }
        UiAction::PickFolder => call_activity_void(ui, st, "launchTreePicker"),
        UiAction::PickXiaomiFile => {
            launch_picker(ui, st, RC_PICK_XIAOMI_DB, "*/*", "Select Xiaomi backup or .db");
        }
        UiAction::PickHistoryFile => {
            launch_picker(ui, st, RC_PICK_HISTORY_FILE, "*/*", "Select CSV or JSON history file");
        }
        UiAction::BackupExport => call_activity_void(ui, st, "launchBackupExport"),
        UiAction::RestoreBackupPick => {
            launch_picker(ui, st, RC_PICK_HISTORY_FILE, "application/json", "Select Svara backup JSON");
        }
        UiAction::OpenLastFmForm => st.set_modal(Modal::LastFmForm),
        UiAction::OpenSubsonicForm => st.set_modal(Modal::SubsonicForm),
        UiAction::OpenJellyfinForm => st.set_modal(Modal::JellyfinForm),
        UiAction::SubmitLastFm => {
            let user = st.modal_input(ui, "lastfm_user");
            let key = st.modal_input(ui, "lastfm_key");
            if user.trim().is_empty() || key.trim().is_empty() {
                toast(ui, st, "Username and API key are required");
                return;
            }
            st.close_modal();
            toast(ui, st, "Importing from Last.fm…");
            let store = st.store.clone();
            std::thread::spawn(move || {
                let result = importers::lastfm_top_tracks(&user, &key, 1000)
                    .and_then(|items| store.apply_import("lastfm", &items, true))
                    .map_err(|e| e.to_string());
                push_event(UiEvent::ImportFinished {
                    title: "Last.fm".into(),
                    result,
                });
            });
        }
        UiAction::SubmitSubsonic => {
            let url = st.modal_input(ui, "sub_url");
            let user = st.modal_input(ui, "sub_user");
            let pass = st.modal_input(ui, "sub_pass");
            if url.trim().is_empty() || user.trim().is_empty() || pass.is_empty() {
                toast(ui, st, "Server, username and password are required");
                return;
            }
            st.close_modal();
            toast(ui, st, "Importing from Subsonic…");
            let store = st.store.clone();
            std::thread::spawn(move || {
                let result = importers::subsonic_fetch_play_counts(&url, &user, &pass, 5000)
                    .and_then(|items| store.apply_import("subsonic", &items, true))
                    .map_err(|e| e.to_string());
                push_event(UiEvent::ImportFinished {
                    title: "Subsonic".into(),
                    result,
                });
            });
        }
        UiAction::SubmitJellyfin => {
            let url = st.modal_input(ui, "jf_url");
            let user = st.modal_input(ui, "jf_user");
            let token = st.modal_input(ui, "jf_token");
            if url.trim().is_empty() || user.trim().is_empty() || token.trim().is_empty() {
                toast(ui, st, "Server, user ID and API key are required");
                return;
            }
            st.close_modal();
            toast(ui, st, "Importing from Jellyfin…");
            let store = st.store.clone();
            std::thread::spawn(move || {
                let result = importers::jellyfin_fetch_play_counts(&url, &user, &token, 5000)
                    .and_then(|items| store.apply_import("jellyfin", &items, true))
                    .map_err(|e| e.to_string());
                push_event(UiEvent::ImportFinished {
                    title: "Jellyfin".into(),
                    result,
                });
            });
        }
        UiAction::ImportXiaomiProvider => {
            st.close_modal();
            if let Some(ctx) = st.app_ctx.clone() {
                toast(ui, st, "Reading Xiaomi Music play history…");
                spawn_xiaomi_provider(st.store.clone(), ctx);
            }
        }
        UiAction::OpenXiaomiGuide => {
            st.set_modal(Modal::XiaomiGuide {
                headline: "Bring your Xiaomi Music history into Svara".into(),
                detail: XIAOMI_GUIDE.into(),
            });
        }
        UiAction::SetRankPreset(name) => {
            if matches!(name.as_str(), "xiaomi" | "pure_plays" | "fresh" | "forgotten") {
                st.rank_preset = name.clone();
                let _ = st.store.set_global_setting("rank_preset", &name);
                st.visible_limit = 60;
                st.list_dirty = true;
            }
        }
        UiAction::SetMergeMode(mode) => {
            st.merge_mode = match mode {
                1 => MergeMode::SumSources,
                2 => MergeMode::LocalOnly,
                _ => MergeMode::SmartMerge,
            };
            let key = match st.merge_mode {
                MergeMode::SmartMerge => "smart",
                MergeMode::SumSources => "sum",
                MergeMode::LocalOnly => "local",
            };
            let _ = st.store.set_global_setting("merge_mode", key);
            st.list_dirty = true;
            toast(ui, st, "Play-count merge mode updated");
        }
        UiAction::SetLibraryFilter(f) => {
            st.library_filter = f;
            st.visible_limit = 60;
            st.list_dirty = true;
        }
        UiAction::LoadMore => {
            st.visible_limit = st.visible_limit.saturating_add(60);
            st.list_dirty = true;
        }
        UiAction::LinkUnmatched { uid, track_id } => {
            match st.store.link_unmatched(&uid, &track_id) {
                Ok(true) => toast(ui, st, "Play history linked"),
                Ok(false) => toast(ui, st, "Could not link that import"),
                Err(e) => toast(ui, st, &format!("Link failed: {e}")),
            }
            st.list_dirty = true;
        }
        UiAction::DismissUnmatched(uid) => {
            let _ = st.store.remove_unmatched(&uid);
            toast(ui, st, "Dismissed");
        }
        UiAction::WriteTagForTrack(id) => {
            let Ok(Some(t)) = st.store.get_track(&id) else {
                toast(ui, st, "Track not found");
                return;
            };
            if t.path.is_empty() || !std::path::Path::new(&t.path).is_file() {
                toast(ui, st, "File path is not accessible on this device");
                return;
            }
            let plays = t.play.effective_total(st.merge_mode);
            let path = t.path.clone();
            std::thread::spawn(move || {
                let _ = svara_core::tags::write_play_count_path(std::path::Path::new(&path), plays);
            });
            toast(ui, st, &format!("Writing {plays} plays to MP3 tags…"));
        }
        UiAction::DownloadJobCancel(id) => {
            if let Some(job) = st.download_jobs.iter_mut().find(|j| j.id == id) {
                job.cancel.store(true, Ordering::Relaxed);
                job.phase = "Cancelling…".into();
            }
            st.list_dirty = true;
        }
        UiAction::DismissJob(id) => {
            st.download_jobs.retain(|j| j.id != id);
            st.list_dirty = true;
        }
        UiAction::ConfirmYes(action) => {
            st.close_modal();
            match action {
                ConfirmAction::ClearDownloadHistory => {
                    st.downloads.clear();
                    st.persist_downloads();
                    st.list_dirty = true;
                    toast(ui, st, "Download history cleared");
                }
                ConfirmAction::RescanLibrary => {
                    spawn_scan(st);
                }
                ConfirmAction::ImportXiaomiProvider => {
                    if let Some(ctx) = st.app_ctx.clone() {
                        spawn_xiaomi_provider(st.store.clone(), ctx);
                    }
                }
            }
        }
        UiAction::ConfirmNo => st.close_modal(),
        UiAction::OpenAbout => st.set_modal(Modal::About),
        UiAction::SetAdblock(on) => {
            st.adblock_enabled = on;
            ADBLOCK_ENABLED.store(on, Ordering::Relaxed);
            let _ = st.store.set_global_setting("adblock_enabled", if on { "1" } else { "0" });
            st.chrome_dirty = true;
            st.list_dirty = true;
            toast(
                ui,
                st,
                if on {
                    "Ad-block enabled — reload the page to apply"
                } else {
                    "Ad-block disabled — reload the page to apply"
                },
            );
        }
        UiAction::SetCosmetic(on) => {
            st.cosmetic_enabled = on;
            COSMETIC_ENABLED.store(on, Ordering::Relaxed);
            let _ = st.store.set_global_setting("cosmetic_enabled", if on { "1" } else { "0" });
            st.list_dirty = true;
            toast(
                ui,
                st,
                if on {
                    "Cosmetic filters enabled — reload the page to apply"
                } else {
                    "Cosmetic filters disabled — reload the page to apply"
                },
            );
        }
        UiAction::SetAutoTagSync(on) => {
            st.auto_tag_sync = on;
            let _ = st.store.set_global_setting("auto_tag_sync", if on { "1" } else { "0" });
            st.list_dirty = true;
        }
        UiAction::SetBitrate(b) => {
            if matches!(b, 128 | 160 | 192 | 256 | 320) {
                st.bitrate_kbps = b;
                let _ = st.store.set_global_setting("bitrate_kbps", &b.to_string());
                st.list_dirty = true;
                toast(ui, st, &format!("MP3 bitrate set to {b} kbps"));
            }
        }
        UiAction::ClearDownloadHistory => {
            st.set_modal(Modal::Confirm {
                title: "Clear download history?".into(),
                message: "This removes the list of saved downloads. The MP3 files in Music/Svara are not deleted.".into(),
                action: ConfirmAction::ClearDownloadHistory,
            });
        }
    }
}

pub const XIAOMI_GUIDE: &str = "Svara can recover play counts from Xiaomi Music (com.miui.player) in three ways, and merges them with MP3 tag counts (PCNT/POPM) and Svara's own listening history instead of replacing them.\n\n1. Live provider (no root on many ROMs): tap “Import from Xiaomi Music”. Svara reads content://com.miui.player.private/play_history and joins it with scanned_audios and online audios. If your ROM blocks the provider, Svara reports it and you can use the other methods.\n\n2. Backup file: in Xiaomi Music open Settings → Backup / Export play history and save the .bak (or the extracted com_miui_player.db). Tap “Pick Xiaomi DB / .bak” and choose it. MIUI .bak tar/zlib archives, .zip and .ab backups are unpacked in-app; no C SQLite is required.\n\n3. MP3 tags: Xiaomi Music and other players write PCNT/POPM frames into MP3 files. A library scan reads them automatically. Svara's “Write play count to MP3 tag” stores the merged total as a POPM frame.\n\nRows that cannot be matched to a local file are kept in an unmatched queue and re-linked automatically after a rescan, or manually from Settings. Deleted history rows (beyond Xiaomi's 200-row active cap) are included.";

// ---------------------------------------------------------------------------
// View intents / web messages
// ---------------------------------------------------------------------------

pub fn on_view_intent(env: &mut JNIEnv, uri: String) {
    if uri.is_empty() {
        return;
    }
    let Some(app) = APP.get() else { return };
    let Ok(mut guard) = app.lock() else { return };
    let st = &mut *guard;
    let Some(ctx) = st.app_ctx.clone() else { return };
    let Ok(mut ui) = Ui::new(env, ctx) else { return };

    let lower = uri.to_ascii_lowercase();
    let is_yt = url::Url::parse(&uri)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
        .map(|h| h == "youtube.com" || h.ends_with(".youtube.com") || h == "youtu.be")
        .unwrap_or(false);
    if is_yt {
        st.tab = Tab::Home;
        st.chrome_dirty = true;
        st.list_dirty = true;
        st.home_loaded = true;
        if let Some(act) = st.activity.clone() {
            ui.set_activity_home_mode(&act, true);
        }
        webview::load_url(&mut ui, st, &uri);
    } else if lower.starts_with("http://") || lower.starts_with("https://") {
        st.set_modal(Modal::DirectDownload {
            prefill_title: String::new(),
            prefill_artist: String::new(),
            prefill_url: uri,
            context_video: None,
            archive_query: String::new(),
            archive_results: Vec::new(),
            archive_loading: false,
            archive_error: String::new(),
            archive_searched: false,
        });
        render_dirty(&mut ui, st);
    } else {
        toast(&mut ui, st, "Unsupported link");
    }
}

pub fn on_page_started(env: &mut JNIEnv, _url: String) {
    let _ = env;
}

pub fn on_page_finished(env: &mut JNIEnv, url: String) {
    let Some(app) = APP.get() else { return };
    let Ok(mut guard) = app.lock() else { return };
    let st = &mut *guard;
    let Some(ctx) = st.app_ctx.clone() else { return };
    let Ok(mut ui) = Ui::new(env, ctx) else { return };
    webview::handle_page_finished(&mut ui, st, &url);
}

pub fn on_web_message(msg: String) {
    webview::handle_message(&msg);
}

pub fn on_media_button(env: &mut JNIEnv, action: String) {
    let _ = env;
    let Some(mut st) = lock_state() else { return };
    match action.as_str() {
        "play" => st.player.play(),
        "pause" => st.player.pause(),
        "toggle" | "play_pause" => st.player.toggle_pause(),
        "next" => st.player.next(),
        "prev" | "previous" => st.player.previous(),
        _ => {}
    }
}

pub fn on_media_seek(env: &mut JNIEnv, position_ms: u64) {
    let _ = env;
    if let Some(mut st) = lock_state() {
        st.player.seek_ms(position_ms);
    }
}

pub fn on_audio_focus(env: &mut JNIEnv, focus_change: i32) {
    let _ = env;
    let Some(mut st) = lock_state() else { return };
    match focus_change {
        -1 | -2 => {
            st.player.set_volume(1.0);
            st.player.pause();
        }
        -3 => st.player.set_volume(0.2),
        1 => st.player.set_volume(1.0),
        _ => {}
    }
}

pub fn on_destroy(env: &mut JNIEnv) {
    if let Some(mut st) = lock_state() {
        st.player.stop();
        if let Some(ctx) = &st.app_ctx {
            let _ = env.call_static_method(
                "dev/svara/player/bridge/PlaybackService",
                "shutdown",
                "(Landroid/content/Context;)V",
                &[JValue::Object(ctx.as_obj())],
            );
            if env.exception_check().unwrap_or(false) {
                let _ = env.exception_clear();
            }
        }
    }
    SERVICE_STARTED.store(false, Ordering::Relaxed);
}

pub fn on_resume(env: &mut JNIEnv) {
    let _ = env;
}

pub fn on_pause(env: &mut JNIEnv) {
    let _ = env;
}
