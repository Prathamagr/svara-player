//! Native widget trees for every screen, the mini player, now-playing view and modals.

use crate::android_impl::state::*;
use crate::android_impl::ui::{palette, Dim, Ui};
use crate::pure::{format_duration_ms, relative_days_ago};
use jni::objects::GlobalRef;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use svara_core::types::{MergeMode, Track};

const CENTER: i32 = 17;
const CENTER_H: i32 = 1;
const CENTER_V: i32 = 16;
const TOP: i32 = 0x30;

fn m(l: f32, t: f32, r: f32, b: f32) -> [f32; 4] {
    [l, t, r, b]
}

fn add(ui: &mut Ui, parent: &GlobalRef, child: &GlobalRef, w: Dim, h: Dim, margins: [f32; 4], weight: f32) {
    ui.add_linear(parent, child, w, h, margins, weight);
}

fn btn(ui: &mut Ui, parent: &GlobalRef, label: &str, primary: bool, id: u64, weight: f32) {
    let (bg, fg) = if primary {
        (palette::ACCENT, crate::android_impl::ui::c(0xFFFFFFFF))
    } else {
        (palette::ELEVATED, palette::TEXT)
    };
    if let Ok(p) = ui.pill(label, bg, fg, 14.0, id, primary) {
        add(ui, parent, &p, Dim::Dp(0.0), Dim::Wrap, m(4.0, 4.0, 4.0, 4.0), weight);
    }
}

fn section(ui: &mut Ui, parent: &GlobalRef, title: &str) {
    if let Ok(t) = ui.tv(title, 12.0, palette::MUTED, true) {
        add(ui, parent, &t, Dim::Match, Dim::Wrap, m(2.0, 16.0, 0.0, 6.0), 0.0);
    }
}

fn text(ui: &mut Ui, parent: &GlobalRef, s: &str, sp: f32, color: i32, bold: bool, margins: [f32; 4]) {
    if let Ok(t) = ui.tv(s, sp, color, bold) {
        add(ui, parent, &t, Dim::Match, Dim::Wrap, margins, 0.0);
    }
}

fn text_ellipsize(ui: &mut Ui, parent: &GlobalRef, s: &str, sp: f32, color: i32, bold: bool, max_lines: i32, margins: [f32; 4]) {
    if let Ok(t) = ui.tv_ellipsize(s, sp, color, bold, max_lines) {
        add(ui, parent, &t, Dim::Match, Dim::Wrap, margins, 0.0);
    }
}

fn fmt_bytes(n: u64) -> String {
    if n >= 1_048_576 {
        format!("{:.1} MB", n as f64 / 1_048_576.0)
    } else if n >= 1024 {
        format!("{:.0} KB", n as f64 / 1024.0)
    } else {
        format!("{n} B")
    }
}

fn is_screen_action(a: &UiAction) -> bool {
    matches!(
        a,
        UiAction::PlayQueue { .. }
            | UiAction::OpenTrackInfo(_)
            | UiAction::SetLibraryFilter(_)
            | UiAction::LoadMore
            | UiAction::SetRankPreset(_)
            | UiAction::SetMergeMode(_)
            | UiAction::ScanNow
            | UiAction::PickFolder
            | UiAction::RescanTags
            | UiAction::PickXiaomiFile
            | UiAction::PickHistoryFile
            | UiAction::BackupExport
            | UiAction::RestoreBackupPick
            | UiAction::OpenLastFmForm
            | UiAction::OpenSubsonicForm
            | UiAction::OpenJellyfinForm
            | UiAction::OpenXiaomiGuide
            | UiAction::ImportXiaomiProvider
            | UiAction::SetAdblock(_)
            | UiAction::SetCosmetic(_)
            | UiAction::SetAutoTagSync(_)
            | UiAction::SetBitrate(_)
            | UiAction::ClearDownloadHistory
            | UiAction::DownloadJobCancel(_)
            | UiAction::DismissJob(_)
            | UiAction::OpenAbout
    )
}

fn is_modal_action(a: &UiAction) -> bool {
    matches!(
        a,
        UiAction::CloseModal
            | UiAction::SubmitDirectDownload
            | UiAction::SearchArchive
            | UiAction::ArchiveDownload { .. }
            | UiAction::SubmitLastFm
            | UiAction::SubmitSubsonic
            | UiAction::SubmitJellyfin
            | UiAction::PlayTrackById(_)
            | UiAction::WriteTagForTrack(_)
            | UiAction::ConfirmYes(_)
            | UiAction::ConfirmNo
    )
}

pub fn prune_screen_actions(st: &mut AppState) {
    st.ui_actions.retain(|_, a| !is_screen_action(a));
}

pub fn prune_modal_actions(st: &mut AppState) {
    st.ui_actions.retain(|_, a| !is_modal_action(a));
}

// ---------------------------------------------------------------------------
// Chrome: top bar + bottom navigation
// ---------------------------------------------------------------------------

pub fn render_chrome(ui: &mut Ui, st: &mut AppState) {
    let Some(act) = st.activity.clone() else { return };

    if let Some(top) = ui.get_linear_container(&act, "getTopBar") {
        ui.clear(&top);
        let row = match ui.linear(false, Some(palette::BG)) {
            Ok(v) => v,
            Err(_) => return,
        };
        ui.set_pad(&row, 8.0, 6.0, 8.0, 6.0);
        ui.set_gravity(&row, CENTER_V);

        if st.tab == Tab::Home {
            for (icon, action) in [
                ("ic_back", UiAction::TopBarBack),
                ("ic_forward", UiAction::TopBarForward),
                ("ic_refresh", UiAction::TopBarReload),
            ] {
                let id = st.next_action_id(action);
                if let Ok(b) = ui.icon_btn(icon, palette::TEXT, 32.0, id) {
                    add(ui, &row, &b, Dim::Wrap, Dim::Wrap, m(2.0, 0.0, 2.0, 0.0), 0.0);
                }
            }
            let title_col = match ui.linear(true, None) {
                Ok(v) => v,
                Err(_) => return,
            };
            text(ui, &title_col, "YouTube Music", 16.0, palette::TEXT, true, m(6.0, 0.0, 0.0, 0.0));
            let sub_text = format!(
                "Embedded · Ad-block {} · {} blocked",
                if st.adblock_enabled { "on" } else { "off" },
                BLOCKED_COUNT.load(Ordering::Relaxed)
            );
            text(ui, &title_col, &sub_text, 10.5, palette::MUTED, false, m(6.0, 1.0, 0.0, 0.0));
            add(ui, &row, &title_col, Dim::Dp(0.0), Dim::Wrap, m(0.0, 0.0, 0.0, 0.0), 1.0);

            let shield_id = st.next_action_id(UiAction::TopBarAdblockInfo);
            let shield_tint = if st.adblock_enabled { palette::GREEN } else { palette::MUTED };
            if let Ok(b) = ui.icon_btn("ic_shield", shield_tint, 32.0, shield_id) {
                add(ui, &row, &b, Dim::Wrap, Dim::Wrap, m(0.0, 0.0, 0.0, 0.0), 0.0);
            }
            let ext_id = st.next_action_id(UiAction::TopBarOpenChrome);
            if let Ok(b) = ui.icon_btn("ic_external", palette::TEXT, 32.0, ext_id) {
                add(ui, &row, &b, Dim::Wrap, Dim::Wrap, m(0.0, 0.0, 0.0, 0.0), 0.0);
            }
        } else {
            let title = match st.tab {
                Tab::Library => "Library",
                Tab::Ranking => "Ranking",
                Tab::History => "History",
                Tab::Downloads => "Downloads",
                Tab::Settings => "Settings",
                Tab::Home => "Home",
            };
            text(ui, &row, title, 20.0, palette::TEXT, true, m(8.0, 0.0, 0.0, 0.0));
            if st.tab != Tab::Settings {
                let id = st.next_action_id(UiAction::SwitchTab(Tab::Settings));
                if let Ok(b) = ui.icon_btn("ic_settings", palette::TEXT, 32.0, id) {
                    add(ui, &row, &b, Dim::Wrap, Dim::Wrap, m(0.0, 0.0, 0.0, 0.0), 0.0);
                }
            }
        }
        add(ui, &top, &row, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 0.0), 0.0);
        if let Ok(div) = ui.plain_view(palette::STROKE) {
            add(ui, &top, &div, Dim::Match, Dim::Dp(1.0), m(0.0, 0.0, 0.0, 0.0), 0.0);
        }
    }

    if let Some(nav) = ui.get_linear_container(&act, "getBottomNav") {
        ui.clear(&nav);
        ui.set_pad(&nav, 4.0, 4.0, 4.0, 6.0);
        let items = [
            (Tab::Home, "ic_home", "Home"),
            (Tab::Library, "ic_library", "Library"),
            (Tab::Ranking, "ic_ranking", "Ranking"),
            (Tab::History, "ic_history", "History"),
            (Tab::Downloads, "ic_downloads", "Downloads"),
        ];
        for (tab, icon, label) in items {
            let col = match ui.linear(true, None) {
                Ok(v) => v,
                Err(_) => continue,
            };
            ui.set_gravity(&col, CENTER_H);
            ui.set_pad(&col, 4.0, 6.0, 4.0, 6.0);
            let selected = st.tab == tab || (st.tab == Tab::Settings && tab == Tab::Library);
            let tint = if selected { palette::ACCENT } else { palette::MUTED };
            if let Ok(ic) = ui.icon(icon, tint) {
                add(ui, &col, &ic, Dim::Dp(24.0), Dim::Dp(24.0), m(0.0, 0.0, 0.0, 0.0), 0.0);
            }
            if let Ok(lb) = ui.tv(label, 10.5, tint, selected) {
                add(ui, &col, &lb, Dim::Wrap, Dim::Wrap, m(0.0, 2.0, 0.0, 0.0), 0.0);
            }
            let id = st.next_action_id(UiAction::SwitchTab(tab));
            ui.set_click(&col, id);
            add(ui, &nav, &col, Dim::Dp(0.0), Dim::Wrap, m(0.0, 0.0, 0.0, 0.0), 1.0);
        }
    }
}

// ---------------------------------------------------------------------------
// Mini player
// ---------------------------------------------------------------------------

pub fn render_mini(ui: &mut Ui, st: &mut AppState) {
    let Some(act) = st.activity.clone() else { return };
    let Some(cont) = ui.get_container(&act, "getMiniPlayerContainer") else { return };
    ui.clear(&cont);
    let snap = st.player.snapshot();
    let Some(item) = snap.queue.get(snap.current_index).cloned() else {
        st.mini = None;
        return;
    };

    let outer = match ui.linear(true, Some(palette::SURFACE)) {
        Ok(v) => v,
        Err(_) => return,
    };
    ui.set_round_bg(&outer, palette::SURFACE, 16.0, Some((1, palette::STROKE)), false);
    ui.set_pad(&outer, 12.0, 8.0, 12.0, 2.0);

    let row = match ui.linear(false, None) {
        Ok(v) => v,
        Err(_) => return,
    };
    ui.set_gravity(&row, CENTER_V);

    let col = match ui.linear(true, None) {
        Ok(v) => v,
        Err(_) => return,
    };
    let title = match ui.tv_ellipsize(&item.title, 13.5, palette::TEXT, true, 1) {
        Ok(v) => v,
        Err(_) => return,
    };
    add(ui, &col, &title, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 0.0), 0.0);
    let subtitle = match ui.tv_ellipsize(&item.artist, 11.5, palette::SUB, false, 1) {
        Ok(v) => v,
        Err(_) => return,
    };
    add(ui, &col, &subtitle, Dim::Match, Dim::Wrap, m(0.0, 1.0, 0.0, 0.0), 0.0);
    let open_id = st.next_action_id(UiAction::OpenNowPlaying);
    ui.set_click(&col, open_id);
    add(ui, &row, &col, Dim::Dp(0.0), Dim::Wrap, m(0.0, 0.0, 0.0, 0.0), 1.0);

    let play_id = st.next_action_id(UiAction::TogglePlayPause);
    let play_icon = match ui.icon_btn(
        if snap.is_playing { "ic_pause" } else { "ic_play" },
        palette::TEXT,
        32.0,
        play_id,
    ) {
        Ok(v) => v,
        Err(_) => return,
    };
    add(ui, &row, &play_icon, Dim::Wrap, Dim::Wrap, m(0.0, 0.0, 0.0, 0.0), 0.0);

    add(ui, &outer, &row, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 0.0), 0.0);

    let initial = if snap.duration_ms > 0 {
        ((snap.position_ms as f64 / snap.duration_ms as f64) * 1000.0) as i32
    } else {
        0
    };
    if let Ok(progress) = ui.seek(1000, initial, 0) {
        add(ui, &outer, &progress, Dim::Match, Dim::Wrap, m(0.0, 4.0, 0.0, 0.0), 0.0);
        ui.add_frame(&cont, &outer, Dim::Match, Dim::Wrap, 80, m(8.0, 0.0, 8.0, 4.0));
        st.mini = Some(MiniRefs { title, subtitle, play_icon, progress });
    } else {
        ui.add_frame(&cont, &outer, Dim::Match, Dim::Wrap, 80, m(8.0, 0.0, 8.0, 4.0));
        st.mini = None;
    }
}

// ---------------------------------------------------------------------------
// Now playing
// ---------------------------------------------------------------------------

pub fn render_now_playing(ui: &mut Ui, st: &mut AppState) {
    let Some(act) = st.activity.clone() else { return };
    let Some(cont) = ui.get_container(&act, "getNowPlayingContainer") else { return };
    ui.clear(&cont);
    let snap = st.player.snapshot();
    let Some(item) = snap.queue.get(snap.current_index).cloned() else {
        st.np = None;
        return;
    };

    let root = match ui.linear(true, Some(crate::android_impl::ui::c(0xFF0E0E17))) {
        Ok(v) => v,
        Err(_) => return,
    };
    ui.set_pad(&root, 18.0, 12.0, 18.0, 18.0);
    ui.set_gravity(&root, CENTER_H);

    // Header
    let header = match ui.linear(false, None) {
        Ok(v) => v,
        Err(_) => return,
    };
    ui.set_gravity(&header, CENTER_V);
    let down_id = st.next_action_id(UiAction::CloseNowPlaying);
    if let Ok(down) = ui.icon_btn("ic_chevron_down", palette::TEXT, 32.0, down_id) {
        add(ui, &header, &down, Dim::Wrap, Dim::Wrap, m(0.0, 0.0, 0.0, 0.0), 0.0);
    }
    if let Ok(lbl) = ui.tv("NOW PLAYING", 11.0, palette::MUTED, true) {
        ui.set_gravity(&lbl, CENTER);
        add(ui, &header, &lbl, Dim::Dp(0.0), Dim::Wrap, m(0.0, 0.0, 0.0, 0.0), 1.0);
    }
    if let Ok(sp) = ui.plain_view(palette::TRANSPARENT) {
        add(ui, &header, &sp, Dim::Dp(32.0), Dim::Dp(32.0), m(0.0, 0.0, 0.0, 0.0), 0.0);
    }
    add(ui, &root, &header, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 0.0), 0.0);

    // Artwork
    let track = st.store.get_track(&item.id).ok().flatten();
    let art = match ui.image_card(22.0, 0) {
        Ok(v) => v,
        Err(_) => return,
    };
    if let Some(t) = &track {
        let bytes = load_art(st, t);
        if !bytes.is_empty() {
            ui.set_bitmap(&art, &bytes);
        }
    }
    add(ui, &root, &art, Dim::Dp(260.0), Dim::Dp(260.0), m(0.0, 22.0, 0.0, 22.0), 0.0);

    // Title / artist
    let title = match ui.tv_ellipsize(&item.title, 20.0, palette::TEXT, true, 1) {
        Ok(v) => v,
        Err(_) => return,
    };
    add(ui, &root, &title, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 0.0), 0.0);
    let artist = match ui.tv_ellipsize(&item.artist, 14.0, palette::SUB, false, 1) {
        Ok(v) => v,
        Err(_) => return,
    };
    add(ui, &root, &artist, Dim::Match, Dim::Wrap, m(0.0, 6.0, 0.0, 0.0), 0.0);

    // Progress
    let seek_id = st.next_action_id(UiAction::SeekTo);
    let initial = if snap.duration_ms > 0 {
        ((snap.position_ms as f64 / snap.duration_ms as f64) * 1000.0) as i32
    } else {
        0
    };
    let progress = match ui.seek(1000, initial, seek_id) {
        Ok(v) => v,
        Err(_) => return,
    };
    add(ui, &root, &progress, Dim::Match, Dim::Wrap, m(0.0, 18.0, 0.0, 0.0), 0.0);

    let labels = match ui.linear(false, None) {
        Ok(v) => v,
        Err(_) => return,
    };
    let pos_label = match ui.tv(&format_duration_ms(snap.position_ms), 11.0, palette::MUTED, false) {
        Ok(v) => v,
        Err(_) => return,
    };
    add(ui, &labels, &pos_label, Dim::Dp(0.0), Dim::Wrap, m(0.0, 0.0, 0.0, 0.0), 1.0);
    let dur_label = match ui.tv(&format_duration_ms(snap.duration_ms), 11.0, palette::MUTED, false) {
        Ok(v) => v,
        Err(_) => return,
    };
    add(ui, &labels, &dur_label, Dim::Wrap, Dim::Wrap, m(0.0, 0.0, 0.0, 0.0), 0.0);
    add(ui, &root, &labels, Dim::Match, Dim::Wrap, m(0.0, 2.0, 0.0, 0.0), 0.0);

    // Controls
    let controls = match ui.linear(false, None) {
        Ok(v) => v,
        Err(_) => return,
    };
    ui.set_gravity(&controls, CENTER_V);

    let shuf_id = st.next_action_id(UiAction::ToggleShuffle);
    let shuffle_icon = match ui.icon_btn(
        "ic_shuffle",
        if snap.shuffle { palette::ACCENT } else { palette::SUB },
        40.0,
        shuf_id,
    ) {
        Ok(v) => v,
        Err(_) => return,
    };
    add(ui, &controls, &shuffle_icon, Dim::Dp(0.0), Dim::Wrap, m(0.0, 0.0, 0.0, 0.0), 1.0);

    let prev_id = st.next_action_id(UiAction::PrevTrack);
    if let Ok(prev) = ui.icon_btn("ic_skip_prev", palette::TEXT, 44.0, prev_id) {
        add(ui, &controls, &prev, Dim::Dp(0.0), Dim::Wrap, m(0.0, 0.0, 0.0, 0.0), 1.0);
    }

    let play_id = st.next_action_id(UiAction::TogglePlayPause);
    let play_icon = match ui.icon_btn(
        if snap.is_playing { "ic_pause" } else { "ic_play" },
        crate::android_impl::ui::c(0xFF0B0B10),
        44.0,
        play_id,
    ) {
        Ok(v) => v,
        Err(_) => return,
    };
    ui.set_pad(&play_icon, 15.0, 15.0, 15.0, 15.0);
    ui.set_round_bg(&play_icon, palette::ACCENT, 30.0, None, true);
    add(ui, &controls, &play_icon, Dim::Dp(0.0), Dim::Wrap, m(0.0, 0.0, 0.0, 0.0), 1.0);

    let next_id = st.next_action_id(UiAction::NextTrack);
    if let Ok(next) = ui.icon_btn("ic_skip_next", palette::TEXT, 44.0, next_id) {
        add(ui, &controls, &next, Dim::Dp(0.0), Dim::Wrap, m(0.0, 0.0, 0.0, 0.0), 1.0);
    }

    let repeat_id = st.next_action_id(UiAction::CycleRepeat);
    let repeat_icon = match ui.icon_btn(
        "ic_repeat",
        if snap.repeat == svara_audio::RepeatMode::Off { palette::SUB } else { palette::ACCENT },
        40.0,
        repeat_id,
    ) {
        Ok(v) => v,
        Err(_) => return,
    };
    add(ui, &controls, &repeat_icon, Dim::Dp(0.0), Dim::Wrap, m(0.0, 0.0, 0.0, 0.0), 1.0);

    add(ui, &root, &controls, Dim::Match, Dim::Wrap, m(0.0, 16.0, 0.0, 0.0), 0.0);

    ui.add_frame(&cont, &root, Dim::Match, Dim::Match, 0, m(0.0, 0.0, 0.0, 0.0));
    st.np = Some(NpRefs {
        title,
        artist,
        art,
        progress,
        pos_label,
        dur_label,
        play_icon,
        shuffle_icon,
        repeat_icon,
    });
}

fn load_art(st: &mut AppState, track: &Track) -> Vec<u8> {
    if let Some(b) = st.art_cache.get(&track.id) {
        return b.clone();
    }
    if !track.has_artwork {
        return Vec::new();
    }
    let Some(ctx) = st.app_ctx.clone() else { return Vec::new() };
    let bytes = crate::android_impl::mediastore::load_artwork(&ctx, &track.uri, 512);
    if st.art_cache.len() > 48 {
        st.art_cache.clear();
    }
    st.art_cache.insert(track.id.clone(), bytes.clone());
    bytes
}

// ---------------------------------------------------------------------------
// Screens
// ---------------------------------------------------------------------------

pub fn render_screen(ui: &mut Ui, st: &mut AppState) {
    let Some(act) = st.activity.clone() else { return };
    let Some(frame) = ui.get_container(&act, "getNativeScreensFrame") else { return };
    ui.clear(&frame);
    if st.tab == Tab::Home {
        st.list_container = None;
        return;
    }
    prune_screen_actions(st);

    let root = match ui.linear(true, Some(palette::BG)) {
        Ok(v) => v,
        Err(_) => return,
    };
    ui.set_pad(&root, 14.0, 12.0, 14.0, 12.0);

    match st.tab {
        Tab::Library => {
            let search_id = st.next_action_id(UiAction::SearchChanged);
            if let Ok(edit) = ui.edit("Search title, artist, or file name", &st.search_query, search_id) {
                add(ui, &root, &edit, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 8.0), 0.0);
            }
            let body = match ui.linear(true, None) {
                Ok(v) => v,
                Err(_) => return,
            };
            if let Ok(scroll) = ui.scroll(&body) {
                add(ui, &root, &scroll, Dim::Match, Dim::Dp(0.0), m(0.0, 0.0, 0.0, 0.0), 1.0);
            }
            fill_library_body(ui, st, &body);
            st.list_container = Some(body);
        }
        Tab::Ranking => {
            let body = match ui.linear(true, None) {
                Ok(v) => v,
                Err(_) => return,
            };
            if let Ok(scroll) = ui.scroll(&body) {
                add(ui, &root, &scroll, Dim::Match, Dim::Dp(0.0), m(0.0, 0.0, 0.0, 0.0), 1.0);
            }
            fill_ranking_body(ui, st, &body);
            st.list_container = None;
        }
        Tab::History => {
            let body = match ui.linear(true, None) {
                Ok(v) => v,
                Err(_) => return,
            };
            if let Ok(scroll) = ui.scroll(&body) {
                add(ui, &root, &scroll, Dim::Match, Dim::Dp(0.0), m(0.0, 0.0, 0.0, 0.0), 1.0);
            }
            fill_history_body(ui, st, &body);
            st.list_container = None;
        }
        Tab::Downloads => {
            let body = match ui.linear(true, None) {
                Ok(v) => v,
                Err(_) => return,
            };
            if let Ok(scroll) = ui.scroll(&body) {
                add(ui, &root, &scroll, Dim::Match, Dim::Dp(0.0), m(0.0, 0.0, 0.0, 0.0), 1.0);
            }
            fill_downloads_body(ui, st, &body);
            st.list_container = None;
        }
        Tab::Settings => {
            let body = match ui.linear(true, None) {
                Ok(v) => v,
                Err(_) => return,
            };
            if let Ok(scroll) = ui.scroll(&body) {
                add(ui, &root, &scroll, Dim::Match, Dim::Dp(0.0), m(0.0, 0.0, 0.0, 0.0), 1.0);
            }
            fill_settings_body(ui, st, &body);
            st.list_container = None;
        }
        Tab::Home => {}
    }

    ui.add_frame(&frame, &root, Dim::Match, Dim::Match, 0, m(0.0, 0.0, 0.0, 0.0));
}

fn track_row(
    ui: &mut Ui,
    st: &mut AppState,
    parent: &GlobalRef,
    track: &Track,
    label: Option<String>,
    plays: u64,
    start: usize,
    list: &Arc<Vec<Track>>,
) {
    let row = match ui.linear(false, Some(palette::CARD)) {
        Ok(v) => v,
        Err(_) => return,
    };
    ui.set_round_bg(&row, palette::CARD, 14.0, Some((1, palette::STROKE)), false);
    ui.set_pad(&row, 12.0, 10.0, 10.0, 10.0);
    ui.set_gravity(&row, CENTER_V);

    if let Some(lbl) = label {
        if let Ok(tv) = ui.tv(&lbl, 12.5, palette::MUTED, true) {
            ui.set_gravity(&tv, CENTER);
            add(ui, &row, &tv, Dim::Dp(34.0), Dim::Wrap, m(0.0, 0.0, 4.0, 0.0), 0.0);
        }
    }

    let col = match ui.linear(true, None) {
        Ok(v) => v,
        Err(_) => return,
    };
    if let Ok(title) = ui.tv_ellipsize(track.display_title(), 14.0, palette::TEXT, true, 1) {
        add(ui, &col, &title, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 0.0), 0.0);
    }
    if let Ok(artist) = ui.tv_ellipsize(track.display_artist(), 12.0, palette::SUB, false, 1) {
        add(ui, &col, &artist, Dim::Match, Dim::Wrap, m(0.0, 1.0, 0.0, 0.0), 0.0);
    }
    let meta_text = format!(
        "{} · {} plays",
        format_duration_ms(track.duration_ms),
        plays
    );
    if let Ok(meta) = ui.tv(&meta_text, 10.5, palette::MUTED, false) {
        add(ui, &col, &meta, Dim::Match, Dim::Wrap, m(0.0, 2.0, 0.0, 0.0), 0.0);
    }
    let play_id = st.next_action_id(UiAction::PlayQueue { tracks: list.clone(), start });
    ui.set_click(&col, play_id);
    add(ui, &row, &col, Dim::Dp(0.0), Dim::Wrap, m(0.0, 0.0, 0.0, 0.0), 1.0);

    let info_id = st.next_action_id(UiAction::OpenTrackInfo(track.id.clone()));
    if let Ok(info) = ui.icon_btn("ic_info", palette::MUTED, 28.0, info_id) {
        add(ui, &row, &info, Dim::Wrap, Dim::Wrap, m(4.0, 0.0, 0.0, 0.0), 0.0);
    }
    add(ui, parent, &row, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 8.0), 0.0);
}

pub fn fill_library_body(ui: &mut Ui, st: &mut AppState, body: &GlobalRef) {
    prune_screen_actions(st);
    ui.clear(body);
    let chips = match ui.linear(false, None) {
        Ok(v) => v,
        Err(_) => return,
    };
    for (i, label) in ["All", "Played", "Unplayed"].iter().enumerate() {
        let selected = st.library_filter == i as u8;
        let id = st.next_action_id(UiAction::SetLibraryFilter(i as u8));
        let (bg, fg) = if selected {
            (palette::ACCENT_SOFT, palette::ACCENT)
        } else {
            (palette::CARD, palette::SUB)
        };
        if let Ok(p) = ui.pill(label, bg, fg, 16.0, id, selected) {
            add(ui, &chips, &p, Dim::Wrap, Dim::Wrap, m(0.0, 0.0, 8.0, 0.0), 0.0);
        }
    }
    add(ui, body, &chips, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 8.0), 0.0);

    let mut tracks = st.store.list_tracks(false).unwrap_or_default();
    let q = st.search_query.trim().to_lowercase();
    if !q.is_empty() {
        tracks.retain(|t| {
            t.display_title().to_lowercase().contains(&q)
                || t.artist.to_lowercase().contains(&q)
                || t.file_name.to_lowercase().contains(&q)
                || t.album.to_lowercase().contains(&q)
        });
    }
    let mode = st.merge_mode;
    tracks.retain(|t| match st.library_filter {
        1 => t.play.effective_total(mode) > 0,
        2 => t.play.effective_total(mode) == 0,
        _ => true,
    });
    tracks.sort_by(|a, b| {
        b.date_added_unix
            .cmp(&a.date_added_unix)
            .then_with(|| a.display_title().to_lowercase().cmp(&b.display_title().to_lowercase()))
    });

    let count_text = if q.is_empty() {
        format!("{} tracks in library", tracks.len())
    } else {
        format!("{} tracks match “{}”", tracks.len(), q)
    };
    text(ui, body, &count_text, 11.5, palette::MUTED, false, m(0.0, 0.0, 0.0, 8.0));

    if tracks.is_empty() {
        let hint = if q.is_empty() {
            "No tracks indexed yet. Open Settings → Scan now, or import play history from Xiaomi Music / Last.fm / Subsonic / Jellyfin."
        } else {
            "Nothing matches your search."
        };
        text(ui, body, hint, 13.0, palette::SUB, false, m(0.0, 12.0, 0.0, 12.0));
        return;
    }

    let list = Arc::new(tracks.clone());
    let limit = st.visible_limit.min(tracks.len());
    for (i, t) in tracks.iter().take(limit).enumerate() {
        let plays = t.play.effective_total(mode);
        track_row(ui, st, body, t, None, plays, i, &list);
    }
    if tracks.len() > limit {
        let id = st.next_action_id(UiAction::LoadMore);
        let row = match ui.linear(false, None) {
            Ok(v) => v,
            Err(_) => return,
        };
        btn(ui, &row, &format!("Load more ({} left)", tracks.len() - limit), false, id, 1.0);
        add(ui, body, &row, Dim::Match, Dim::Wrap, m(0.0, 4.0, 0.0, 8.0), 0.0);
    }
}

fn fill_ranking_body(ui: &mut Ui, st: &mut AppState, body: &GlobalRef) {
    ui.clear(body);
    let chips = match ui.linear(false, None) {
        Ok(v) => v,
        Err(_) => return,
    };
    for (key, label) in [
        ("xiaomi", "Xiaomi mix"),
        ("pure_plays", "Pure plays"),
        ("fresh", "Fresh"),
        ("forgotten", "Forgotten"),
    ] {
        let selected = st.rank_preset == key;
        let id = st.next_action_id(UiAction::SetRankPreset(key.into()));
        let (bg, fg) = if selected {
            (palette::ACCENT_SOFT, palette::ACCENT)
        } else {
            (palette::CARD, palette::SUB)
        };
        if let Ok(p) = ui.pill(label, bg, fg, 16.0, id, selected) {
            add(ui, &chips, &p, Dim::Wrap, Dim::Wrap, m(0.0, 0.0, 8.0, 0.0), 0.0);
        }
    }
    add(ui, body, &chips, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 8.0), 0.0);

    let desc = match st.rank_preset.as_str() {
        "pure_plays" => "Ranked by effective play count (ties: last played, date added).",
        "fresh" => "Newest additions first, play count as tie-breaker.",
        "forgotten" => "Old favorites you have not played recently.",
        _ => "Xiaomi-style blend of play count and freshness decay.",
    };
    text(ui, body, desc, 11.5, palette::MUTED, false, m(0.0, 0.0, 0.0, 10.0));

    let ranked = st
        .store
        .ranked(st.rank_mode(), &st.ranking_config(), st.visible_limit, 0)
        .unwrap_or_default();
    if ranked.is_empty() {
        text(
            ui,
            body,
            "Nothing to rank yet. Scan your library and import play counts first.",
            13.0,
            palette::SUB,
            false,
            m(0.0, 12.0, 0.0, 12.0),
        );
        return;
    }
    let list = Arc::new(ranked.iter().map(|r| r.track.clone()).collect::<Vec<_>>());
    for (i, r) in ranked.iter().enumerate() {
        track_row(
            ui,
            st,
            body,
            &r.track,
            Some(format!("#{}", r.rank)),
            r.effective_plays,
            i,
            &list,
        );
    }
    if ranked.len() >= st.visible_limit {
        let id = st.next_action_id(UiAction::LoadMore);
        let row = match ui.linear(false, None) {
            Ok(v) => v,
            Err(_) => return,
        };
        btn(ui, &row, "Load more", false, id, 1.0);
        add(ui, body, &row, Dim::Match, Dim::Wrap, m(0.0, 4.0, 0.0, 8.0), 0.0);
    }
}

fn fill_history_body(ui: &mut Ui, st: &mut AppState, body: &GlobalRef) {
    ui.clear(body);
    let now = svara_core::now_unix();
    let mode = st.merge_mode;
    let mut tracks: Vec<Track> = st
        .store
        .list_tracks(false)
        .unwrap_or_default()
        .into_iter()
        .filter(|t| t.last_played_unix.is_some())
        .collect();
    tracks.sort_by(|a, b| b.last_played_unix.cmp(&a.last_played_unix));

    if tracks.is_empty() {
        text(
            ui,
            body,
            "No listening history yet. Play a track, or import your Xiaomi Music / Last.fm / Subsonic / Jellyfin history from Settings.",
            13.0,
            palette::SUB,
            false,
            m(0.0, 12.0, 0.0, 12.0),
        );
        return;
    }
    text(
        ui,
        body,
        &format!("{} tracks with recorded plays · merged from local, Xiaomi, tags and servers", tracks.len()),
        11.5,
        palette::MUTED,
        false,
        m(0.0, 0.0, 0.0, 10.0),
    );
    let list = Arc::new(tracks.clone());
    let limit = st.visible_limit.min(tracks.len());
    for (i, t) in tracks.iter().take(limit).enumerate() {
        let label = t.last_played_unix.map(|x| relative_days_ago(x, now));
        let plays = t.play.effective_total(mode);
        track_row(ui, st, body, t, label, plays, i, &list);
    }
    if tracks.len() > limit {
        let id = st.next_action_id(UiAction::LoadMore);
        let row = match ui.linear(false, None) {
            Ok(v) => v,
            Err(_) => return,
        };
        btn(ui, &row, &format!("Load more ({} left)", tracks.len() - limit), false, id, 1.0);
        add(ui, body, &row, Dim::Match, Dim::Wrap, m(0.0, 4.0, 0.0, 8.0), 0.0);
    }
}

fn fill_downloads_body(ui: &mut Ui, st: &mut AppState, body: &GlobalRef) {
    ui.clear(body);
    let now = svara_core::now_unix();

    section(ui, body, "JOBS");
    if st.download_jobs.is_empty() {
        text(ui, body, "No active downloads. Use the save button on YouTube Music rows or paste a direct audio URL.", 12.0, palette::MUTED, false, m(0.0, 0.0, 0.0, 8.0));
    }
    let jobs: Vec<(u64, String, String, String, f32, String, bool)> = st
        .download_jobs
        .iter()
        .map(|j| {
            (
                j.id,
                j.title.clone(),
                j.phase.clone(),
                j.status.clone(),
                j.progress,
                j.url.clone(),
                j.status == "active",
            )
        })
        .collect();
    for (id, title, phase, status, progress, url, active) in jobs {
        let card = match ui.card(12.0, palette::CARD, 14.0) {
            Ok(v) => v,
            Err(_) => continue,
        };
        text_ellipsize(ui, &card, &title, 14.0, palette::TEXT, true, 1, m(0.0, 0.0, 0.0, 2.0));
        text_ellipsize(ui, &card, &url, 10.5, palette::MUTED, false, 1, m(0.0, 0.0, 0.0, 4.0));
        let status_text = if active {
            format!("{phase} · {:.0}%", progress * 100.0)
        } else if status == "done" {
            "Saved to Music/Svara".to_string()
        } else if status == "cancelled" {
            "Cancelled".to_string()
        } else {
            format!("Failed: {phase}")
        };
        text(ui, &card, &status_text, 12.0, if active { palette::AMBER } else if status == "done" { palette::GREEN } else { palette::SUB }, false, m(0.0, 0.0, 0.0, 4.0));
        let row = match ui.linear(false, None) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if active {
            let cancel_id = st.next_action_id(UiAction::DownloadJobCancel(id));
            btn(ui, &row, "Cancel", false, cancel_id, 1.0);
        } else {
            let dismiss_id = st.next_action_id(UiAction::DismissJob(id));
            btn(ui, &row, "Dismiss", false, dismiss_id, 1.0);
        }
        add(ui, &card, &row, Dim::Match, Dim::Wrap, m(0.0, 4.0, 0.0, 0.0), 0.0);
        add(ui, body, &card, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 8.0), 0.0);
    }

    section(ui, body, "SAVED DOWNLOADS");
    if st.downloads.is_empty() {
        text(ui, body, "Nothing saved yet. Downloads are converted to MP3 and placed in Music/Svara.", 12.0, palette::MUTED, false, m(0.0, 0.0, 0.0, 8.0));
        return;
    }
    let records: Vec<(String, String, i64, String)> = st
        .downloads
        .iter()
        .take(100)
        .map(|d| (d.title.clone(), d.artist.clone(), d.date_unix, d.uri.clone()))
        .collect();
    for (title, artist, date, uri) in records {
        let card = match ui.card(12.0, palette::CARD, 14.0) {
            Ok(v) => v,
            Err(_) => continue,
        };
        text_ellipsize(ui, &card, &title, 14.0, palette::TEXT, true, 1, m(0.0, 0.0, 0.0, 2.0));
        text_ellipsize(ui, &card, &format!("{} · {}", artist, relative_days_ago(date, now)), 11.5, palette::SUB, false, 1, m(0.0, 0.0, 0.0, 2.0));
        text_ellipsize(ui, &card, &uri, 10.0, palette::MUTED, false, 1, m(0.0, 0.0, 0.0, 0.0));
        add(ui, body, &card, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 8.0), 0.0);
    }
    let row = match ui.linear(false, None) {
        Ok(v) => v,
        Err(_) => return,
    };
    let clear_id = st.next_action_id(UiAction::ClearDownloadHistory);
    btn(ui, &row, "Clear download history", false, clear_id, 1.0);
    add(ui, body, &row, Dim::Match, Dim::Wrap, m(0.0, 4.0, 0.0, 8.0), 0.0);
}

fn chip_row(
    ui: &mut Ui,
    st: &mut AppState,
    parent: &GlobalRef,
    options: &[(&str, u32)],
    selected_value: u32,
    make_action: impl Fn(u32) -> UiAction,
) {
    let row = match ui.linear(false, None) {
        Ok(v) => v,
        Err(_) => return,
    };
    for (label, value) in options {
        let selected = *value == selected_value;
        let id = st.next_action_id(make_action(*value));
        let (bg, fg) = if selected {
            (palette::ACCENT_SOFT, palette::ACCENT)
        } else {
            (palette::CARD, palette::SUB)
        };
        if let Ok(p) = ui.pill(label, bg, fg, 16.0, id, selected) {
            add(ui, &row, &p, Dim::Wrap, Dim::Wrap, m(0.0, 0.0, 8.0, 0.0), 0.0);
        }
    }
    add(ui, parent, &row, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 6.0), 0.0);
}

fn switch_row(ui: &mut Ui, st: &mut AppState, parent: &GlobalRef, label: &str, checked: bool, action: UiAction) {
    let row = match ui.linear(false, Some(palette::CARD)) {
        Ok(v) => v,
        Err(_) => return,
    };
    ui.set_round_bg(&row, palette::CARD, 14.0, Some((1, palette::STROKE)), false);
    ui.set_pad(&row, 14.0, 8.0, 10.0, 8.0);
    ui.set_gravity(&row, CENTER_V);
    if let Ok(tv) = ui.tv(label, 13.5, palette::TEXT, false) {
        add(ui, &row, &tv, Dim::Dp(0.0), Dim::Wrap, m(0.0, 0.0, 0.0, 0.0), 1.0);
    }
    let id = st.next_action_id(action);
    if let Ok(sw) = ui.switch(checked, id) {
        add(ui, &row, &sw, Dim::Wrap, Dim::Wrap, m(0.0, 0.0, 0.0, 0.0), 0.0);
    }
    add(ui, parent, &row, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 6.0), 0.0);
}

fn action_button_row(ui: &mut Ui, st: &mut AppState, parent: &GlobalRef, buttons: &[(&str, UiAction, bool)]) {
    let mut row = match ui.linear(false, None) {
        Ok(v) => Some(v),
        Err(_) => None,
    };
    let mut count = 0usize;
    for (label, action, primary) in buttons {
        let Some(r) = row.as_ref() else { return };
        let id = st.next_action_id(action.clone());
        let (bg, fg) = if *primary {
            (palette::ACCENT, crate::android_impl::ui::c(0xFFFFFFFF))
        } else {
            (palette::ELEVATED, palette::TEXT)
        };
        if let Ok(p) = ui.pill(label, bg, fg, 14.0, id, *primary) {
            add(ui, r, &p, Dim::Dp(0.0), Dim::Wrap, m(4.0, 4.0, 4.0, 4.0), 1.0);
            count += 1;
        }
    }
    if count > 0 {
        if let Some(r) = row {
            add(ui, parent, &r, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 6.0), 0.0);
        }
    }
}

fn fill_settings_body(ui: &mut Ui, st: &mut AppState, body: &GlobalRef) {
    ui.clear(body);

    section(ui, body, "PLAY COUNTS & RANKING");
    text(ui, body, "How imported sources merge with Svara's own local plays:", 12.0, palette::SUB, false, m(0.0, 0.0, 0.0, 6.0));
    let merge_val = match st.merge_mode {
        MergeMode::SmartMerge => 0,
        MergeMode::SumSources => 1,
        MergeMode::LocalOnly => 2,
    };
    chip_row(
        ui,
        st,
        body,
        &[("Smart merge", 0), ("Sum sources", 1), ("Local only", 2)],
        merge_val,
        |v| UiAction::SetMergeMode(v as u8),
    );
    text(
        ui,
        body,
        "Smart merge adds local plays to the largest imported source so the same listen in PCNT tags and Xiaomi history is never counted twice.",
        11.0,
        palette::MUTED,
        false,
        m(0.0, 0.0, 0.0, 6.0),
    );

    section(ui, body, "LIBRARY");
    action_button_row(
        ui,
        st,
        body,
        &[
            ("Scan now", UiAction::ScanNow, true),
            ("Pick folder", UiAction::PickFolder, false),
        ],
    );
    action_button_row(ui, st, body, &[("Rescan tags & durations", UiAction::RescanTags, false)]);
    text(ui, body, &st.last_scan_note, 11.5, palette::SUB, false, m(0.0, 0.0, 0.0, 6.0));
    text(
        ui,
        body,
        "Only MP3 files strictly longer than 1:00 are indexed. Hidden folders, .nomedia directories and Android/data are skipped. Picking a folder uses SAF and also scans it on the filesystem.",
        11.0,
        palette::MUTED,
        false,
        m(0.0, 0.0, 0.0, 6.0),
    );

    section(ui, body, "IMPORT PLAY HISTORY");
    action_button_row(
        ui,
        st,
        body,
        &[("Import from Xiaomi Music", UiAction::ImportXiaomiProvider, true)],
    );
    action_button_row(
        ui,
        st,
        body,
        &[
            ("Pick Xiaomi .db / .bak", UiAction::PickXiaomiFile, false),
            ("Xiaomi guide", UiAction::OpenXiaomiGuide, false),
        ],
    );
    action_button_row(
        ui,
        st,
        body,
        &[
            ("Last.fm", UiAction::OpenLastFmForm, false),
            ("Subsonic", UiAction::OpenSubsonicForm, false),
            ("Jellyfin", UiAction::OpenJellyfinForm, false),
        ],
    );
    action_button_row(
        ui,
        st,
        body,
        &[("Pick CSV / JSON history file", UiAction::PickHistoryFile, false)],
    );
    if !st.last_import_note.is_empty() {
        text(ui, body, &st.last_import_note, 11.5, palette::GREEN, false, m(0.0, 0.0, 0.0, 6.0));
    }

    section(ui, body, "BACKUP");
    action_button_row(
        ui,
        st,
        body,
        &[
            ("Export play backup", UiAction::BackupExport, false),
            ("Restore backup", UiAction::RestoreBackupPick, false),
        ],
    );

    section(ui, body, "YOUTUBE MUSIC & AD BLOCKING");
    switch_row(ui, st, body, "Block ad & tracker requests", st.adblock_enabled, UiAction::SetAdblock(!st.adblock_enabled));
    switch_row(ui, st, body, "Hide ad slots (cosmetic filters)", st.cosmetic_enabled, UiAction::SetCosmetic(!st.cosmetic_enabled));
    text(
        ui,
        body,
        &format!(
            "{} requests blocked this session. Playback, search, sign-in and media streams are never blocked; only ad/tracker hosts and paths are filtered.",
            BLOCKED_COUNT.load(Ordering::Relaxed)
        ),
        11.0,
        palette::MUTED,
        false,
        m(0.0, 0.0, 0.0, 6.0),
    );

    section(ui, body, "DOWNLOADS");
    text(ui, body, "MP3 bitrate for converted downloads:", 12.0, palette::SUB, false, m(0.0, 0.0, 0.0, 6.0));
    chip_row(
        ui,
        st,
        body,
        &[("128", 128), ("160", 160), ("192", 192), ("256", 256), ("320", 320)],
        st.bitrate_kbps,
        UiAction::SetBitrate,
    );
    switch_row(ui, st, body, "Write play count to MP3 tags after playback", st.auto_tag_sync, UiAction::SetAutoTagSync(!st.auto_tag_sync));
    text(
        ui,
        body,
        "Svara downloads only legal sources: Internet Archive public-domain / Creative Commons MP3s and direct audio URLs you own. It does not rip YouTube streams.",
        11.0,
        palette::MUTED,
        false,
        m(0.0, 0.0, 0.0, 6.0),
    );

    section(ui, body, "ABOUT");
    action_button_row(ui, st, body, &[("About Svara", UiAction::OpenAbout, false)]);
}

// ---------------------------------------------------------------------------
// Modals
// ---------------------------------------------------------------------------

pub fn render_modal(ui: &mut Ui, st: &mut AppState) {
    let Some(act) = st.activity.clone() else { return };
    let Some(cont) = ui.get_container(&act, "getModalContainer") else { return };
    ui.clear(&cont);
    if matches!(st.modal, Modal::None) {
        ui.set_modal_visible(&act, false);
        return;
    }
    ui.set_modal_visible(&act, true);

    let card = match ui.card(18.0, palette::SURFACE, 22.0) {
        Ok(v) => v,
        Err(_) => return,
    };
    ui.set_gravity(&card, 0);

    prune_modal_actions(st);
    let modal = st.modal.clone();
    match modal {
        Modal::None => {}
        Modal::TrackInfo(id) => {
            text(ui, &card, "TRACK DETAILS", 11.0, palette::MUTED, true, m(0.0, 0.0, 0.0, 8.0));
            let track = st.store.get_track(&id).ok().flatten();
            if let Some(t) = &track {
                text_ellipsize(ui, &card, t.display_title(), 18.0, palette::TEXT, true, 2, m(0.0, 0.0, 0.0, 2.0));
                text_ellipsize(ui, &card, t.display_artist(), 13.5, palette::SUB, false, 1, m(0.0, 0.0, 0.0, 10.0));
                let now = svara_core::now_unix();
                let lines = vec![
                    format!("Album: {}", if t.album.is_empty() { "—" } else { t.album.as_str() }),
                    format!("Duration: {}", format_duration_ms(t.duration_ms)),
                    format!("File: {}", t.file_name),
                    format!("Size: {}", fmt_bytes(t.size_bytes)),
                    format!("Added: {}", relative_days_ago(t.date_added_unix, now)),
                    format!(
                        "Last played: {}",
                        t.last_played_unix
                            .map(|x| relative_days_ago(x, now))
                            .unwrap_or_else(|| "never".into())
                    ),
                    format!("Local plays in Svara: {}", t.play.local_plays),
                    format!("Effective plays: {}", t.play.effective_total(st.merge_mode)),
                    format!("Path: {}", if t.path.is_empty() { "(MediaStore only)" } else { t.path.as_str() }),
                    format!("URI: {}", t.uri),
                ];
                for line in lines {
                    text(ui, &card, &line, 12.0, palette::SUB, false, m(0.0, 0.0, 0.0, 3.0));
                }
                if t.play.sources.is_empty() {
                    text(ui, &card, "Imported sources: none", 12.0, palette::MUTED, false, m(0.0, 6.0, 0.0, 3.0));
                } else {
                    text(ui, &card, "Imported sources:", 12.0, palette::MUTED, true, m(0.0, 6.0, 0.0, 3.0));
                    for (key, src) in &t.play.sources {
                        let last = src
                            .last_played_unix
                            .map(|x| relative_days_ago(x, now))
                            .unwrap_or_else(|| "unknown".into());
                        text(
                            ui,
                            &card,
                            &format!(
                                "• {}: {} plays · last {} · {}",
                                key,
                                src.count,
                                last,
                                if src.enabled { "enabled" } else { "disabled" }
                            ),
                            11.5,
                            palette::SUB,
                            false,
                            m(0.0, 0.0, 0.0, 2.0),
                        );
                    }
                }
                action_button_row(
                    ui,
                    st,
                    &card,
                    &[
                        ("Play", UiAction::PlayTrackById(id.clone()), true),
                        ("Write play count to MP3 tag", UiAction::WriteTagForTrack(id.clone()), false),
                    ],
                );
            } else {
                text(ui, &card, "Track not found.", 13.0, palette::SUB, false, m(0.0, 0.0, 0.0, 8.0));
            }
            action_button_row(ui, st, &card, &[("Close", UiAction::CloseModal, false)]);
        }
        Modal::DirectDownload {
            prefill_title,
            prefill_artist,
            prefill_url,
            context_video,
            archive_query,
            archive_results,
            archive_loading,
            archive_error,
            archive_searched,
        } => {
            text(ui, &card, "SAVE AUDIO AS MP3", 11.0, palette::MUTED, true, m(0.0, 0.0, 0.0, 6.0));
            text(ui, &card, "Save legal audio as MP3", 18.0, palette::TEXT, true, m(0.0, 0.0, 0.0, 6.0));
            let intro = if context_video.is_some() {
                "Svara does not rip YouTube streams. You can save a direct audio URL you own, or find the same song as a free MP3 (public domain / Creative Commons) on the Internet Archive."
            } else {
                "Paste a direct MP3 / audio URL, or search the Internet Archive for public-domain and Creative Commons MP3s."
            };
            text(ui, &card, intro, 12.0, palette::SUB, false, m(0.0, 0.0, 0.0, 8.0));
            if let Some(vid) = &context_video {
                text(ui, &card, &format!("YouTube Music video: {vid}"), 11.0, palette::MUTED, false, m(0.0, 0.0, 0.0, 8.0));
            }

            text(ui, &card, "Title", 11.0, palette::MUTED, false, m(0.0, 0.0, 0.0, 3.0));
            if let Ok(e) = ui.edit("Song title", &prefill_title, 0) {
                st.modal_inputs.insert("dl_title".into(), e.clone());
                add(ui, &card, &e, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 8.0), 0.0);
            }
            text(ui, &card, "Artist", 11.0, palette::MUTED, false, m(0.0, 0.0, 0.0, 3.0));
            if let Ok(e) = ui.edit("Artist", &prefill_artist, 0) {
                st.modal_inputs.insert("dl_artist".into(), e.clone());
                add(ui, &card, &e, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 8.0), 0.0);
            }
            text(ui, &card, "Direct audio URL (http/https)", 11.0, palette::MUTED, false, m(0.0, 0.0, 0.0, 3.0));
            if let Ok(e) = ui.edit("https://example.org/track.mp3", &prefill_url, 0) {
                st.modal_inputs.insert("dl_url".into(), e.clone());
                add(ui, &card, &e, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 8.0), 0.0);
            }
            action_button_row(
                ui,
                st,
                &card,
                &[
                    ("Download MP3", UiAction::SubmitDirectDownload, true),
                    ("Cancel", UiAction::CloseModal, false),
                ],
            );

            section(ui, &card, "FREE MP3s ON INTERNET ARCHIVE");
            let search_row = match ui.linear(false, None) {
                Ok(v) => v,
                Err(_) => return,
            };
            ui.set_gravity(&search_row, CENTER_V);
            if let Ok(e) = ui.edit("Search Internet Archive", &archive_query, 0) {
                st.modal_inputs.insert("archive".into(), e.clone());
                add(ui, &search_row, &e, Dim::Dp(0.0), Dim::Wrap, m(0.0, 0.0, 6.0, 0.0), 1.0);
            }
            let search_id = st.next_action_id(UiAction::SearchArchive);
            if let Ok(p) = ui.pill("Search", palette::VIOLET_SOFT, palette::VIOLET, 14.0, search_id, true) {
                add(ui, &search_row, &p, Dim::Wrap, Dim::Wrap, m(0.0, 0.0, 0.0, 0.0), 0.0);
            }
            add(ui, &card, &search_row, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 6.0), 0.0);

            if archive_loading {
                text(ui, &card, "Searching archive.org…", 12.0, palette::AMBER, false, m(0.0, 4.0, 0.0, 4.0));
            } else if !archive_error.is_empty() {
                text(ui, &card, &archive_error, 12.0, palette::AMBER, false, m(0.0, 4.0, 0.0, 4.0));
            } else if archive_searched && archive_results.is_empty() {
                text(ui, &card, "No downloadable MP3s found for that search.", 12.0, palette::MUTED, false, m(0.0, 4.0, 0.0, 4.0));
            }
            for f in archive_results.iter().take(12) {
                let row = match ui.card(10.0, palette::CARD, 12.0) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                text_ellipsize(ui, &row, &f.title, 13.0, palette::TEXT, true, 1, m(0.0, 0.0, 0.0, 2.0));
                let meta = format!(
                    "{} · {} · {}",
                    if f.artist.trim().is_empty() { "Internet Archive" } else { f.artist.as_str() },
                    if f.length_secs > 0.0 { format_duration_ms((f.length_secs * 1000.0) as u64) } else { "?".into() },
                    if f.size_bytes > 0 { fmt_bytes(f.size_bytes) } else { "size unknown".into() }
                );
                text_ellipsize(ui, &row, &meta, 11.0, palette::SUB, false, 1, m(0.0, 0.0, 0.0, 4.0));
                let dl_id = st.next_action_id(UiAction::ArchiveDownload {
                    url: f.url.clone(),
                    title: f.title.clone(),
                    artist: f.artist.clone(),
                    file_name: f.file_name.clone(),
                });
                if let Ok(p) = ui.pill("Download", palette::ACCENT, crate::android_impl::ui::c(0xFFFFFFFF), 12.0, dl_id, true) {
                    add(ui, &row, &p, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 0.0), 0.0);
                }
                add(ui, &card, &row, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 6.0), 0.0);
            }
        }
        Modal::LastFmForm => {
            text(ui, &card, "IMPORT FROM LAST.FM", 11.0, palette::MUTED, true, m(0.0, 0.0, 0.0, 6.0));
            text(ui, &card, "Your public profile's top tracks are fetched with your own API key. Play counts merge with local and tag counts.", 12.0, palette::SUB, false, m(0.0, 0.0, 0.0, 8.0));
            if let Ok(e) = ui.edit("Last.fm username", "", 0) {
                st.modal_inputs.insert("lastfm_user".into(), e.clone());
                add(ui, &card, &e, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 8.0), 0.0);
            }
            if let Ok(e) = ui.edit("API key", "", 0) {
                st.modal_inputs.insert("lastfm_key".into(), e.clone());
                add(ui, &card, &e, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 8.0), 0.0);
            }
            action_button_row(ui, st, &card, &[("Import", UiAction::SubmitLastFm, true), ("Cancel", UiAction::CloseModal, false)]);
        }
        Modal::SubsonicForm => {
            text(ui, &card, "IMPORT FROM SUBSONIC", 11.0, palette::MUTED, true, m(0.0, 0.0, 0.0, 6.0));
            text(ui, &card, "Reads play counts from a Subsonic-compatible server (Navidrome, Airsonic, Gonic…). Credentials are used only for this request and are not stored.", 12.0, palette::SUB, false, m(0.0, 0.0, 0.0, 8.0));
            if let Ok(e) = ui.edit("Server URL (https://music.example.com)", "", 0) {
                st.modal_inputs.insert("sub_url".into(), e.clone());
                add(ui, &card, &e, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 8.0), 0.0);
            }
            if let Ok(e) = ui.edit("Username", "", 0) {
                st.modal_inputs.insert("sub_user".into(), e.clone());
                add(ui, &card, &e, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 8.0), 0.0);
            }
            if let Ok(e) = ui.edit("Password", "", 0) {
                st.modal_inputs.insert("sub_pass".into(), e.clone());
                add(ui, &card, &e, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 8.0), 0.0);
            }
            action_button_row(ui, st, &card, &[("Import", UiAction::SubmitSubsonic, true), ("Cancel", UiAction::CloseModal, false)]);
        }
        Modal::JellyfinForm => {
            text(ui, &card, "IMPORT FROM JELLYFIN", 11.0, palette::MUTED, true, m(0.0, 0.0, 0.0, 6.0));
            text(ui, &card, "Reads played items and play counts from your Jellyfin server. The API key is used only for this request and is not stored.", 12.0, palette::SUB, false, m(0.0, 0.0, 0.0, 8.0));
            if let Ok(e) = ui.edit("Server URL (https://jellyfin.example.com)", "", 0) {
                st.modal_inputs.insert("jf_url".into(), e.clone());
                add(ui, &card, &e, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 8.0), 0.0);
            }
            if let Ok(e) = ui.edit("User ID", "", 0) {
                st.modal_inputs.insert("jf_user".into(), e.clone());
                add(ui, &card, &e, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 8.0), 0.0);
            }
            if let Ok(e) = ui.edit("API key", "", 0) {
                st.modal_inputs.insert("jf_token".into(), e.clone());
                add(ui, &card, &e, Dim::Match, Dim::Wrap, m(0.0, 0.0, 0.0, 8.0), 0.0);
            }
            action_button_row(ui, st, &card, &[("Import", UiAction::SubmitJellyfin, true), ("Cancel", UiAction::CloseModal, false)]);
        }
        Modal::XiaomiGuide { headline, detail } => {
            text(ui, &card, "XIAOMI MUSIC IMPORT", 11.0, palette::MUTED, true, m(0.0, 0.0, 0.0, 6.0));
            text(ui, &card, &headline, 18.0, palette::TEXT, true, m(0.0, 0.0, 0.0, 8.0));
            for para in detail.split("\n\n") {
                text(ui, &card, para, 12.0, palette::SUB, false, m(0.0, 0.0, 0.0, 8.0));
            }
            action_button_row(ui, st, &card, &[("Got it", UiAction::CloseModal, true)]);
        }
        Modal::ImportReport { title, report, error } => {
            text(ui, &card, "IMPORT REPORT", 11.0, palette::MUTED, true, m(0.0, 0.0, 0.0, 6.0));
            text(ui, &card, &title, 18.0, palette::TEXT, true, m(0.0, 0.0, 0.0, 8.0));
            if !error.is_empty() {
                text(ui, &card, &error, 13.0, palette::AMBER, false, m(0.0, 0.0, 0.0, 8.0));
            }
            if let Some(r) = report {
                let lines = vec![
                    format!("Rows read: {}", r.total_rows),
                    format!("Matched exactly: {}", r.matched_exact),
                    format!("Matched fuzzily: {}", r.matched_fuzzy),
                    format!("Queued for manual link: {}", r.unmatched_queued),
                    format!("Play counts applied: {}", r.applied_plays_sum),
                    format!("Source: {}", r.source_key),
                ];
                for line in lines {
                    text(ui, &card, &line, 13.0, palette::SUB, false, m(0.0, 0.0, 0.0, 3.0));
                }
                text(ui, &card, "Unmatched rows are re-linked automatically after the next library scan, or from Settings.", 11.0, palette::MUTED, false, m(0.0, 6.0, 0.0, 4.0));
            }
            action_button_row(ui, st, &card, &[("Close", UiAction::CloseModal, true)]);
        }
        Modal::Confirm { title, message, action } => {
            text(ui, &card, &title, 18.0, palette::TEXT, true, m(0.0, 0.0, 0.0, 8.0));
            text(ui, &card, &message, 13.0, palette::SUB, false, m(0.0, 0.0, 0.0, 10.0));
            action_button_row(
                ui,
                st,
                &card,
                &[
                    ("Confirm", UiAction::ConfirmYes(action), true),
                    ("Cancel", UiAction::ConfirmNo, false),
                ],
            );
        }
        Modal::About => {
            text(ui, &card, "ABOUT", 11.0, palette::MUTED, true, m(0.0, 0.0, 0.0, 6.0));
            text(ui, &card, "Svara", 20.0, palette::TEXT, true, m(0.0, 0.0, 0.0, 4.0));
            text(ui, &card, "Version 0.1.0 · GPL-3.0-or-later", 12.0, palette::MUTED, false, m(0.0, 0.0, 0.0, 8.0));
            let paras = [
                "A local-first music player with an embedded YouTube Music web app, request-level ad blocking, Xiaomi Music play-history recovery, and legal download-to-MP3 for public-domain / Creative Commons audio and direct links.",
                "Play counts live in a pure-Rust redb database. Imported counts from Xiaomi Music, Last.fm, Subsonic, Jellyfin and MP3 tags (PCNT/POPM) are stored per source with provenance, and merged according to your merge mode — Svara never resets or overwrites them.",
                "YouTube Music streams are not downloaded or decrypted. Download support covers Internet Archive public-domain/CC MP3s and direct HTTP(S) audio URLs.",
                "Audio playback, MP3 encoding and download run in native Rust; the UI is built natively from Rust over JNI.",
            ];
            for p in paras {
                text(ui, &card, p, 12.0, palette::SUB, false, m(0.0, 0.0, 0.0, 8.0));
            }
            action_button_row(ui, st, &card, &[("Close", UiAction::CloseModal, true)]);
        }
    }

    if let Ok(scroll) = ui.scroll(&card) {
        ui.add_frame(&cont, &scroll, Dim::Match, Dim::Match, CENTER, m(12.0, 34.0, 12.0, 34.0));
    } else {
        ui.add_frame(&cont, &card, Dim::Match, Dim::Wrap, CENTER, m(12.0, 34.0, 12.0, 34.0));
    }
}
