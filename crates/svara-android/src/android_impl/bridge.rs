//! JNI entry points called by `dev.svara.player.bridge.Native`.

use crate::android_impl::app;
use crate::android_impl::webview;
use jni::objects::{JClass, JIntArray, JObject, JObjectArray, JString};
use jni::sys::{jboolean, jint, jlong};
use jni::JNIEnv;

fn to_string(env: &mut JNIEnv, s: &JString) -> String {
    if s.as_raw().is_null() {
        return String::new();
    }
    match env.get_string(s) {
        Ok(v) => v.into(),
        Err(_) => {
            let _ = env.exception_clear();
            String::new()
        }
    }
}

/// Every widget tree is built inside a local reference frame so temporary JNI handles
/// are released at the end of the call instead of accumulating on the UI thread.
fn with_frame<R>(env: &mut JNIEnv, f: impl FnOnce(&mut JNIEnv) -> R) -> R {
    let pushed = env.push_local_frame(8192).is_ok();
    if !pushed {
        let _ = env.exception_clear();
    }
    let r = f(env);
    if env.exception_check().unwrap_or(false) {
        log::warn!("JNI exception raised during native callback; clearing");
        let _ = env.exception_clear();
    }
    if pushed {
        unsafe {
            let _ = env.pop_local_frame(&JObject::null());
        }
    }
    r
}

#[no_mangle]
pub extern "system" fn Java_dev_svara_player_bridge_Native_onCreate(
    mut env: JNIEnv,
    _class: JClass,
    activity: JObject,
    files_dir: JString,
    cache_dir: JString,
    external_music_dir: JString,
) {
    let files = to_string(&mut env, &files_dir);
    let cache = to_string(&mut env, &cache_dir);
    let ext = to_string(&mut env, &external_music_dir);
    with_frame(&mut env, |env| {
        if let Err(e) = app::init(env, &activity, files, cache, ext) {
            log::error!("Svara init failed: {e}");
        }
    });
}

#[no_mangle]
pub extern "system" fn Java_dev_svara_player_bridge_Native_onResume(
    mut env: JNIEnv,
    _class: JClass,
) {
    with_frame(&mut env, |env| app::on_resume(env));
}

#[no_mangle]
pub extern "system" fn Java_dev_svara_player_bridge_Native_onPause(
    mut env: JNIEnv,
    _class: JClass,
) {
    with_frame(&mut env, |env| app::on_pause(env));
}

#[no_mangle]
pub extern "system" fn Java_dev_svara_player_bridge_Native_onDestroy(
    mut env: JNIEnv,
    _class: JClass,
) {
    with_frame(&mut env, |env| app::on_destroy(env));
}

#[no_mangle]
pub extern "system" fn Java_dev_svara_player_bridge_Native_onUiTick(
    mut env: JNIEnv,
    _class: JClass,
) {
    with_frame(&mut env, |env| app::on_tick(env));
}

#[no_mangle]
pub extern "system" fn Java_dev_svara_player_bridge_Native_onBackPressedNative(
    mut env: JNIEnv,
    _class: JClass,
) -> jboolean {
    with_frame(&mut env, |env| if app::on_back(env) { 1 } else { 0 })
}

#[no_mangle]
pub extern "system" fn Java_dev_svara_player_bridge_Native_onUiClick(
    mut env: JNIEnv,
    _class: JClass,
    view_id: jlong,
) {
    with_frame(&mut env, |env| app::on_ui_click(env, view_id as u64));
}

#[no_mangle]
pub extern "system" fn Java_dev_svara_player_bridge_Native_onUiText(
    mut env: JNIEnv,
    _class: JClass,
    view_id: jlong,
    text: JString,
) {
    let t = to_string(&mut env, &text);
    with_frame(&mut env, |env| app::on_ui_text(env, view_id as u64, t));
}

#[no_mangle]
pub extern "system" fn Java_dev_svara_player_bridge_Native_onUiSeek(
    mut env: JNIEnv,
    _class: JClass,
    view_id: jlong,
    progress: jint,
    from_user: jboolean,
) {
    with_frame(&mut env, |env| app::on_ui_seek(env, view_id as u64, progress, from_user != 0));
}

#[no_mangle]
pub extern "system" fn Java_dev_svara_player_bridge_Native_onSeekDrag(
    mut env: JNIEnv,
    _class: JClass,
    view_id: jlong,
    dragging: jboolean,
) {
    with_frame(&mut env, |env| app::on_seek_drag(env, view_id as u64, dragging != 0));
}

#[no_mangle]
pub extern "system" fn Java_dev_svara_player_bridge_Native_onUiToggle(
    mut env: JNIEnv,
    _class: JClass,
    view_id: jlong,
    checked: jboolean,
) {
    with_frame(&mut env, |env| app::on_ui_toggle(env, view_id as u64, checked != 0));
}

#[no_mangle]
pub extern "system" fn Java_dev_svara_player_bridge_Native_onActivityResult(
    mut env: JNIEnv,
    _class: JClass,
    request_code: jint,
    result_code: jint,
    data: JObject,
) {
    with_frame(&mut env, |env| app::on_activity_result(env, request_code, result_code, &data));
}

#[no_mangle]
pub extern "system" fn Java_dev_svara_player_bridge_Native_onRequestPermissionsResult(
    mut env: JNIEnv,
    _class: JClass,
    request_code: jint,
    _permissions: JObjectArray,
    grant_results: JIntArray,
) {
    let mut grants: Vec<i32> = Vec::new();
    if let Ok(len) = env.get_array_length(&grant_results) {
        grants = vec![0i32; len as usize];
        if env.get_int_array_region(&grant_results, 0, &mut grants).is_err() {
            grants.clear();
        }
    }
    with_frame(&mut env, |env| app::on_permissions_result(env, request_code, &grants));
}

#[no_mangle]
pub extern "system" fn Java_dev_svara_player_bridge_Native_onShouldIntercept(
    mut env: JNIEnv,
    _class: JClass,
    url: JString,
) -> jboolean {
    let u = to_string(&mut env, &url);
    if webview::handle_intercept(&u) {
        1
    } else {
        0
    }
}

#[no_mangle]
pub extern "system" fn Java_dev_svara_player_bridge_Native_onShouldOverrideUrl(
    mut env: JNIEnv,
    _class: JClass,
    url: JString,
) -> jboolean {
    let u = to_string(&mut env, &url);
    if webview::handle_override(&u) {
        1
    } else {
        0
    }
}

#[no_mangle]
pub extern "system" fn Java_dev_svara_player_bridge_Native_onPageStarted(
    mut env: JNIEnv,
    _class: JClass,
    url: JString,
) {
    let u = to_string(&mut env, &url);
    with_frame(&mut env, |env| app::on_page_started(env, u));
}

#[no_mangle]
pub extern "system" fn Java_dev_svara_player_bridge_Native_onPageFinished(
    mut env: JNIEnv,
    _class: JClass,
    url: JString,
) {
    let u = to_string(&mut env, &url);
    with_frame(&mut env, |env| app::on_page_finished(env, u));
}

#[no_mangle]
pub extern "system" fn Java_dev_svara_player_bridge_Native_onWebMessage(
    mut env: JNIEnv,
    _class: JClass,
    message: JString,
) {
    let m = to_string(&mut env, &message);
    app::on_web_message(m);
}

#[no_mangle]
pub extern "system" fn Java_dev_svara_player_bridge_Native_onMediaButton(
    mut env: JNIEnv,
    _class: JClass,
    action: JString,
) {
    let a = to_string(&mut env, &action);
    with_frame(&mut env, |env| app::on_media_button(env, a));
}

#[no_mangle]
pub extern "system" fn Java_dev_svara_player_bridge_Native_onMediaSeek(
    mut env: JNIEnv,
    _class: JClass,
    position_ms: jlong,
) {
    with_frame(&mut env, |env| app::on_media_seek(env, position_ms.max(0) as u64));
}

#[no_mangle]
pub extern "system" fn Java_dev_svara_player_bridge_Native_onAudioFocus(
    mut env: JNIEnv,
    _class: JClass,
    focus_change: jint,
) {
    with_frame(&mut env, |env| app::on_audio_focus(env, focus_change));
}

#[no_mangle]
pub extern "system" fn Java_dev_svara_player_bridge_Native_onViewIntent(
    mut env: JNIEnv,
    _class: JClass,
    uri: JString,
) {
    let u = to_string(&mut env, &uri);
    with_frame(&mut env, |env| app::on_view_intent(env, u));
}
