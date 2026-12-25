//! Svara Android bridge crate.
//!
//! Application logic, widget trees, WebView ad-block orchestration and media integration
//! are written in Rust. A small Java package under `android/app/src/main/java` supplies
//! only the Android Runtime subclasses ART requires (`Activity`, `WebViewClient`,
//! `MediaSession.Callback`, `Service`) and delegates straight into these JNI exports.

pub mod pure;

#[cfg(target_os = "android")]
mod android_impl;
