//! Embedded WebView host for `music.youtube.com`: navigation, script injection and
//! request-level ad blocking (called from `BridgeWebViewClient`).

use crate::android_impl::state::{
    push_event, AppState, Tab, UiEvent, ADBLOCKER, ADBLOCK_ENABLED, BLOCKED_COUNT, COSMETIC_ENABLED,
};
use crate::android_impl::ui::{Jr, Ui};
use jni::objects::{JObject, JValue};
use std::sync::atomic::Ordering;
use svara_core::adblock::AdBlocker;

pub const HOME_URL: &str = "https://music.youtube.com/";

fn webview(ui: &mut Ui, st: &mut AppState) -> Option<jni::objects::GlobalRef> {
    let act = st.activity.clone()?;
    ui.get_webview(&act)
}

pub fn ensure_home(ui: &mut Ui, st: &mut AppState) {
    if st.home_loaded {
        return;
    }
    st.home_loaded = true;
    load_url(ui, st, HOME_URL);
}

pub fn load_url(ui: &mut Ui, st: &mut AppState, url: &str) {
    if let Some(wv) = webview(ui, st) {
        let r: Jr<()> = (|| {
            let jurl = ui.jstr(url)?;
            ui.env.call_method(
                wv.as_obj(),
                "loadUrl",
                "(Ljava/lang/String;)V",
                &[JValue::Object(&jurl)],
            )?;
            Ok(())
        })();
        let _ = r;
    }
}

fn evaluate(ui: &mut Ui, wv: &jni::objects::GlobalRef, script: &str) {
    let r: Jr<()> = (|| {
        let js = ui.jstr(script)?;
        let null = JObject::null();
        ui.env.call_method(
            wv.as_obj(),
            "evaluateJavascript",
            "(Ljava/lang/String;Landroid/webkit/ValueCallback;)V",
            &[JValue::Object(&js), JValue::Object(&null)],
        )?;
        Ok(())
    })();
    let _ = r;
}

fn call_bool(ui: &mut Ui, wv: &jni::objects::GlobalRef, method: &str) -> bool {
    ui.env
        .call_method(wv.as_obj(), method, "()Z", &[])
        .and_then(|v| v.z())
        .unwrap_or(false)
}

fn call_void(ui: &mut Ui, wv: &jni::objects::GlobalRef, method: &str) {
    let _ = ui.env.call_method(wv.as_obj(), method, "()V", &[]);
}

pub fn go_back(ui: &mut Ui, st: &mut AppState) {
    if let Some(wv) = webview(ui, st) {
        if call_bool(ui, &wv, "canGoBack") {
            call_void(ui, &wv, "goBack");
        }
    }
}

pub fn go_forward(ui: &mut Ui, st: &mut AppState) {
    if let Some(wv) = webview(ui, st) {
        if call_bool(ui, &wv, "canGoForward") {
            call_void(ui, &wv, "goForward");
        }
    }
}

pub fn reload(ui: &mut Ui, st: &mut AppState) {
    if let Some(wv) = webview(ui, st) {
        call_void(ui, &wv, "reload");
    }
}

pub fn current_url(ui: &mut Ui, st: &mut AppState) -> String {
    let Some(wv) = webview(ui, st) else {
        return String::new();
    };
    let r: Jr<String> = (|| {
        let s = ui
            .env
            .call_method(wv.as_obj(), "getUrl", "()Ljava/lang/String;", &[])?
            .l()?;
        if s.as_raw().is_null() {
            return Ok(String::new());
        }
        let js: jni::objects::JString = s.into();
        let text: String = ui.env.get_string(&js)?.into();
        Ok(text)
    })();
    r.unwrap_or_default()
}

fn is_youtube_host(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    host == "youtube.com"
        || host.ends_with(".youtube.com")
        || host == "youtu.be"
}

pub fn inject_scripts(ui: &mut Ui, st: &mut AppState, url: &str) {
    let Some(wv) = webview(ui, st) else {
        return;
    };
    if !is_youtube_host(url) {
        return;
    }
    if COSMETIC_ENABLED.load(Ordering::Relaxed) {
        evaluate(ui, &wv, AdBlocker::cosmetic_script());
    }
    evaluate(ui, &wv, AdBlocker::download_injector_script());
}

pub fn handle_page_finished(ui: &mut Ui, st: &mut AppState, url: &str) {
    st.home_loaded = true;
    st.last_yt_reinject_unix = svara_core::now_unix();
    inject_scripts(ui, st, url);
}

/// Called on the WebView's network thread; must stay cheap and lock-free.
pub fn handle_intercept(url: &str) -> bool {
    if !ADBLOCK_ENABLED.load(Ordering::Relaxed) {
        return false;
    }
    let blocked = ADBLOCKER
        .get()
        .and_then(|r| r.read().ok().map(|b| b.should_block(url)))
        .unwrap_or(false);
    if blocked {
        BLOCKED_COUNT.fetch_add(1, Ordering::Relaxed);
    }
    blocked
}

fn allowed_main_frame_host(host: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    let allowed = [
        "youtube.com",
        "youtu.be",
        "google.com",
        "google.co",
        "googleusercontent.com",
        "gstatic.com",
        "ggpht.com",
        "googlevideo.com",
        "youtube-nocookie.com",
        "ytimg.com",
    ];
    allowed
        .iter()
        .any(|a| h == *a || h.ends_with(&format!(".{a}")))
}

/// Returns `true` when the WebView should not load the URL itself (external link).
pub fn handle_override(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("about:") || lower.starts_with("data:") || lower.starts_with("blob:") || lower.starts_with("javascript:") {
        return false;
    }
    if lower.starts_with("intent:") || lower.starts_with("market:") || lower.starts_with("vnd.youtube:") {
        if let Some(idx) = lower.find("v=") {
            let rest = &url[idx + 2..];
            let id: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect();
            if !id.is_empty() {
                push_event(UiEvent::OpenExternal(format!("https://music.youtube.com/watch?v={id}")));
            }
        }
        return true;
    }
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    let scheme = parsed.scheme();
    if scheme != "http" && scheme != "https" {
        return true;
    }
    let host = parsed.host_str().unwrap_or("");
    if allowed_main_frame_host(host) {
        return false;
    }
    push_event(UiEvent::OpenExternal(url.to_string()));
    true
}

pub fn handle_message(msg: &str) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(msg) else {
        return;
    };
    let kind = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
    if kind == "yt_download_request" {
        let video_id = v.get("videoId").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let title = v.get("title").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let artist = v.get("artist").and_then(|x| x.as_str()).unwrap_or("").to_string();
        let thumbnail = v.get("thumbnail").and_then(|x| x.as_str()).unwrap_or("").to_string();
        if video_id.is_empty() {
            return;
        }
        push_event(UiEvent::YtDownloadRequest { video_id, title, artist, thumbnail });
    } else if kind == "open_url" {
        if let Some(url) = v.get("url").and_then(|x| x.as_str()) {
            if url.starts_with("https://") || url.starts_with("http://") {
                push_event(UiEvent::OpenExternal(url.to_string()));
            }
        }
    }
}

pub fn switch_home(ui: &mut Ui, st: &mut AppState) {
    let Some(act) = st.activity.clone() else { return };
    st.tab = Tab::Home;
    ui.set_activity_home_mode(&act, true);
    ensure_home(ui, st);
}
