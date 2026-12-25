use crate::android_impl::ui::Ui;
use crate::pure::ArchiveMp3File;
use jni::objects::GlobalRef;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use svara_audio::{
    AudioEvent, DownloadEvent, PlayerHandle, PlayerSnapshot, QueueItem, RepeatMode,
};
use svara_core::adblock::AdBlocker;
use svara_core::{
    ImportReport, MergeMode, RankMode, RankingConfig, ScanReport, Store, Track,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Home,
    Library,
    Ranking,
    History,
    Downloads,
    Settings,
}

impl Tab {
    pub fn nav_index(self) -> usize {
        match self {
            Tab::Home => 0,
            Tab::Library => 1,
            Tab::Ranking => 2,
            Tab::History => 3,
            Tab::Downloads => 4,
            Tab::Settings => 1,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct DownloadRecord {
    pub id: u64,
    pub title: String,
    pub artist: String,
    pub uri: String,
    pub path: String,
    pub date_unix: i64,
}

pub struct DownloadJobUi {
    pub id: u64,
    pub title: String,
    pub url: String,
    pub progress: f32,
    pub phase: String,
    pub status: String, // "active" | "done" | "failed" | "cancelled"
    pub cancel: Arc<AtomicBool>,
}

#[derive(Clone)]
pub enum ConfirmAction {
    ClearDownloadHistory,
    RescanLibrary,
    ImportXiaomiProvider,
}

#[derive(Clone)]
pub enum Modal {
    None,
    TrackInfo(String),
    DirectDownload {
        prefill_title: String,
        prefill_artist: String,
        prefill_url: String,
        context_video: Option<String>,
        archive_query: String,
        archive_results: Vec<ArchiveMp3File>,
        archive_loading: bool,
        archive_error: String,
        archive_searched: bool,
    },
    LastFmForm,
    SubsonicForm,
    JellyfinForm,
    XiaomiGuide {
        headline: String,
        detail: String,
    },
    ImportReport {
        title: String,
        report: Option<ImportReport>,
        error: String,
    },
    Confirm {
        title: String,
        message: String,
        action: ConfirmAction,
    },
    About,
}

#[derive(Clone)]
pub enum UiAction {
    SwitchTab(Tab),
    CloseModal,
    OpenNowPlaying,
    CloseNowPlaying,
    PlayQueue { tracks: Arc<Vec<Track>>, start: usize },
    TogglePlayPause,
    NextTrack,
    PrevTrack,
    ToggleShuffle,
    CycleRepeat,
    OpenTrackInfo(String),
    PlayTrackById(String),
    PlayNextTrackById(String),
    SeekTo,
    SearchChanged,
    OpenDirectDownload { prefill_title: String, prefill_artist: String, prefill_url: String, video_id: Option<String> },
    SubmitDirectDownload,
    SearchArchive,
    ArchiveDownload { url: String, title: String, artist: String, file_name: String },
    OpenYtApp { video_id: String, title: String },
    TopBarBack,
    TopBarForward,
    TopBarReload,
    TopBarOpenChrome,
    TopBarAdblockInfo,
    OpenSettings,
    RequestPermissions,
    OpenAllFilesAccess,
    ScanNow,
    PickFolder,
    PickXiaomiFile,
    PickHistoryFile,
    BackupExport,
    RestoreBackupPick,
    RescanTags,
    OpenLastFmForm,
    OpenSubsonicForm,
    OpenJellyfinForm,
    SubmitLastFm,
    SubmitSubsonic,
    SubmitJellyfin,
    ImportXiaomiProvider,
    OpenXiaomiGuide,
    SetRankPreset(String),
    SetMergeMode(u8),
    SetLibraryFilter(u8),
    LoadMore,
    LinkUnmatched { uid: String, track_id: String },
    DismissUnmatched(String),
    WriteTagForTrack(String),
    DownloadJobCancel(u64),
    ConfirmYes(ConfirmAction),
    ConfirmNo,
    OpenAbout,
    SetAdblock(bool),
    SetCosmetic(bool),
    SetAutoTagSync(bool),
    SetBitrate(u32),
    ClearDownloadHistory,
    DismissJob(u64),
}

pub struct MiniRefs {
    pub title: GlobalRef,
    pub subtitle: GlobalRef,
    pub play_icon: GlobalRef,
    pub progress: GlobalRef,
}

pub struct NpRefs {
    pub title: GlobalRef,
    pub artist: GlobalRef,
    pub art: GlobalRef,
    pub progress: GlobalRef,
    pub pos_label: GlobalRef,
    pub dur_label: GlobalRef,
    pub play_icon: GlobalRef,
    pub shuffle_icon: GlobalRef,
    pub repeat_icon: GlobalRef,
}

pub struct AppState {
    pub store: Arc<Store>,
    pub player: PlayerHandle,
    pub activity: Option<GlobalRef>,
    pub app_ctx: Option<GlobalRef>,
    pub files_dir: String,
    pub cache_dir: String,
    pub tab: Tab,
    pub rank_preset: String,
    pub merge_mode: MergeMode,
    pub library_filter: u8,
    pub search_query: String,
    pub visible_limit: usize,
    pub ui_actions: HashMap<u64, UiAction>,
    pub next_ui_id: u64,
    pub modal: Modal,
    pub modal_inputs: HashMap<String, GlobalRef>,
    pub now_playing_open: bool,
    pub scan_running: bool,
    pub scan_cancel: Arc<AtomicBool>,
    pub scan_progress: Arc<Mutex<(usize, usize)>>,
    pub last_scan_note: String,
    pub last_import_note: String,
    pub list_dirty: bool,
    pub modal_dirty: bool,
    pub chrome_dirty: bool,
    pub download_jobs: Vec<DownloadJobUi>,
    pub downloads: Vec<DownloadRecord>,
    pub next_job_id: u64,
    pub adblock_enabled: bool,
    pub cosmetic_enabled: bool,
    pub auto_tag_sync: bool,
    pub bitrate_kbps: u32,
    pub seek_dragging: bool,
    pub mini: Option<MiniRefs>,
    pub np: Option<NpRefs>,
    pub last_rendered_track: Option<String>,
    pub art_cache: HashMap<String, Vec<u8>>,
    pub home_loaded: bool,
    pub last_yt_reinject_unix: i64,
    pub last_snapshot: Option<PlayerSnapshot>,
    pub pending_unmatched_link: Option<(String, String)>, // (uid, track_id)
    pub list_container: Option<GlobalRef>,
}

impl AppState {
    pub fn new(store: Arc<Store>, player: PlayerHandle, files_dir: String, cache_dir: String) -> Self {
        let mut s = Self {
            store,
            player,
            activity: None,
            app_ctx: None,
            files_dir,
            cache_dir,
            tab: Tab::Home,
            rank_preset: "xiaomi".into(),
            merge_mode: MergeMode::SmartMerge,
            library_filter: 0,
            search_query: String::new(),
            visible_limit: 60,
            ui_actions: HashMap::new(),
            next_ui_id: 1,
            modal: Modal::None,
            modal_inputs: HashMap::new(),
            now_playing_open: false,
            scan_running: false,
            scan_cancel: Arc::new(AtomicBool::new(false)),
            scan_progress: Arc::new(Mutex::new((0, 0))),
            last_scan_note: "No scan yet — tap Scan to index MP3s longer than 1:00.".into(),
            last_import_note: String::new(),
            list_dirty: false,
            modal_dirty: false,
            chrome_dirty: true,
            download_jobs: Vec::new(),
            downloads: Vec::new(),
            next_job_id: 1,
            adblock_enabled: true,
            cosmetic_enabled: true,
            auto_tag_sync: true,
            bitrate_kbps: 192,
            seek_dragging: false,
            mini: None,
            np: None,
            last_rendered_track: None,
            art_cache: HashMap::new(),
            home_loaded: false,
            last_yt_reinject_unix: 0,
            last_snapshot: None,
            pending_unmatched_link: None,
            list_container: None,
        };
        s.load_settings();
        s
    }

    pub fn load_settings(&mut self) {
        if let Ok(Some(v)) = self.store.get_global_setting("merge_mode") {
            self.merge_mode = match v.as_str() {
                "sum" => MergeMode::SumSources,
                "local" => MergeMode::LocalOnly,
                _ => MergeMode::SmartMerge,
            };
        }
        if let Ok(Some(v)) = self.store.get_global_setting("rank_preset") {
            if matches!(v.as_str(), "xiaomi" | "pure_plays" | "fresh" | "forgotten") {
                self.rank_preset = v;
            }
        }
        if let Ok(Some(v)) = self.store.get_global_setting("adblock_enabled") {
            self.adblock_enabled = v != "0";
        }
        if let Ok(Some(v)) = self.store.get_global_setting("cosmetic_enabled") {
            self.cosmetic_enabled = v != "0";
        }
        if let Ok(Some(v)) = self.store.get_global_setting("auto_tag_sync") {
            self.auto_tag_sync = v != "0";
        }
        if let Ok(Some(v)) = self.store.get_global_setting("bitrate_kbps") {
            if let Ok(b) = v.parse::<u32>() {
                if matches!(b, 128 | 160 | 192 | 256 | 320) {
                    self.bitrate_kbps = b;
                }
            }
        }
        if let Ok(Some(v)) = self.store.get_global_setting("downloads_json") {
            if let Ok(list) = serde_json::from_str::<Vec<DownloadRecord>>(&v) {
                self.downloads = list;
            }
        }
        ADBLOCK_ENABLED.store(self.adblock_enabled, Ordering::Relaxed);
        COSMETIC_ENABLED.store(self.cosmetic_enabled, Ordering::Relaxed);
    }

    pub fn persist_downloads(&self) {
        if let Ok(json) = serde_json::to_string(&self.downloads) {
            let _ = self.store.set_global_setting("downloads_json", &json);
        }
    }

    pub fn ranking_config(&self) -> RankingConfig {
        let mut cfg = svara_core::ranking::config_for_preset(&self.rank_preset);
        cfg.merge_mode = self.merge_mode;
        cfg
    }

    pub fn rank_mode(&self) -> RankMode {
        match self.rank_preset.as_str() {
            "pure_plays" => RankMode::MostPlayed,
            "fresh" => RankMode::RecentlyAdded,
            "forgotten" => RankMode::ForgottenFavorites,
            _ => RankMode::SmartMix,
        }
    }

    pub fn next_action_id(&mut self, action: UiAction) -> u64 {
        let id = self.next_ui_id;
        self.next_ui_id = self.next_ui_id.wrapping_add(1).max(1);
        self.ui_actions.insert(id, action);
        id
    }

    pub fn set_modal(&mut self, modal: Modal) {
        self.modal = modal;
        self.modal_inputs.clear();
        self.modal_dirty = true;
    }

    pub fn close_modal(&mut self) {
        self.modal = Modal::None;
        self.modal_inputs.clear();
        self.modal_dirty = true;
    }

    pub fn modal_input(&mut self, ui: &mut Ui, key: &str) -> String {
        match self.modal_inputs.get(key) {
            Some(v) => ui.get_edit_text(v),
            None => String::new(),
        }
    }
}

pub enum UiEvent {
    Toast(String),
    ScanFinished(Result<(ScanReport, String), String>),
    ImportFinished { title: String, result: Result<ImportReport, String> },
    Download { job_id: u64, kind: DownloadEvent },
    DownloadSaved { job_id: u64, title: String, artist: String, uri: String, path: String },
    ArchiveSearchDone { query: String, results: Vec<ArchiveMp3File>, error: String },
    YtDownloadRequest { video_id: String, title: String, artist: String, thumbnail: String },
    Audio(AudioEvent),
    OpenExternal(String),
    BackupExported(Result<String, String>),
    LibraryChanged,
    RefreshChrome,
}

pub static APP: OnceLock<Mutex<AppState>> = OnceLock::new();
pub static JAVA_VM: OnceLock<jni::JavaVM> = OnceLock::new();
pub static APP_CTX: OnceLock<GlobalRef> = OnceLock::new();
pub static UI_EVENTS: OnceLock<Mutex<VecDeque<UiEvent>>> = OnceLock::new();
pub static BLOCKED_COUNT: AtomicU64 = AtomicU64::new(0);
pub static ADBLOCK_ENABLED: AtomicBool = AtomicBool::new(true);
pub static COSMETIC_ENABLED: AtomicBool = AtomicBool::new(true);
pub static ADBLOCKER: OnceLock<RwLock<AdBlocker>> = OnceLock::new();

pub fn push_event(ev: UiEvent) {
    if let Ok(mut q) = UI_EVENTS.get_or_init(|| Mutex::new(VecDeque::new())).lock() {
        if q.len() < 512 {
            q.push_back(ev);
        }
    }
}

pub fn drain_events() -> Vec<UiEvent> {
    match UI_EVENTS.get_or_init(|| Mutex::new(VecDeque::new())).lock() {
        Ok(mut q) => q.drain(..).collect(),
        Err(_) => Vec::new(),
    }
}

pub fn queue_items_from_tracks(tracks: &[Track]) -> Vec<QueueItem> {
    tracks
        .iter()
        .map(|t| QueueItem {
            id: t.id.clone(),
            uri: t.uri.clone(),
            path: t.path.clone(),
            title: t.display_title().to_string(),
            artist: t.display_artist().to_string(),
            duration_ms: t.duration_ms,
        })
        .collect()
}

pub fn download_dir(state: &AppState) -> std::path::PathBuf {
    let p = std::path::PathBuf::from(&state.files_dir).join("downloads");
    let _ = std::fs::create_dir_all(&p);
    p
}
