//! Decodes the base64-encoded SQLite test fixtures into OUT_DIR at build time.
//! Keeping binary fixtures as text makes the repository self-contained and diffable.

use std::{env, fs, path::PathBuf};

const FIXTURES: &[&str] = &[
    "com_miui_player_official.db",
    "overflow_unicode.db",
    "utf16_songs.db",
    "xiaomi_player_sample.db",
    "xiaomi_variant.db",
];

fn decode_b64(input: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for b in input.bytes() {
        let v = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a' + 26) as u32,
            b'0'..=b'9' => (b - b'0' + 52) as u32,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' | b' ' | b'\t' => continue,
            _ => continue,
        };
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xFF) as u8);
        }
    }
    out
}

fn main() {
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    for name in FIXTURES {
        let b64_name = format!("{name}.b64");
        println!("cargo:rerun-if-changed=tests/fixtures/{b64_name}");
        let encoded = fs::read_to_string(format!("tests/fixtures/{b64_name}"))
            .unwrap_or_else(|e| panic!("failed to read {b64_name}: {e}"));
        fs::write(out.join(name), decode_b64(&encoded))
            .unwrap_or_else(|e| panic!("failed to write {name}: {e}"));
    }
}
