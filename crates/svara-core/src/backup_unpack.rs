//! Pure-Rust extraction of Xiaomi `player.db` from common backup containers.
//!
//! Supported inputs:
//! - raw SQLite database files (`.db`, `.sqlite`)
//! - MIUI local backup `.bak` / `.tar` archives (possibly prefixed or gzip-compressed)
//! - `.zip` archives (stored or raw-deflate entries)
//! - Android `adb backup` `.ab` files (text header followed by raw deflate tar stream)
//!
//! All decompression uses `flate2` with its pure-Rust `miniz_oxide` backend.

use crate::{CoreError, CoreResult};
use flate2::read::{DeflateDecoder, GzDecoder, ZlibDecoder};
use std::io::Read;

const SQLITE_MAGIC: &[u8] = b"SQLite format 3\0";
const MAX_UNCOMPRESSED: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ExtractedSqlite {
    pub name: String,
    pub bytes: Vec<u8>,
}

pub fn is_sqlite(bytes: &[u8]) -> bool {
    bytes.len() >= 100 && bytes.starts_with(SQLITE_MAGIC)
}

fn read_limited<R: Read>(reader: R) -> CoreResult<Vec<u8>> {
    let mut limited = reader.take(MAX_UNCOMPRESSED + 1);
    let mut out = Vec::new();
    limited.read_to_end(&mut out)?;
    if out.len() as u64 > MAX_UNCOMPRESSED {
        return Err(CoreError::Import("Backup archive expands past 256 MB safety cap".into()));
    }
    Ok(out)
}

fn octal_or_binary(field: &[u8]) -> Option<usize> {
    if field.is_empty() { return None; }
    if field[0] & 0x80 != 0 {
        let mut val: u128 = (field[0] & 0x7f) as u128;
        for &b in &field[1..] { val = (val << 8) | b as u128; }
        return usize::try_from(val).ok();
    }
    let s = std::str::from_utf8(field).ok()?.trim_matches(|c: char| c == '\0' || c.is_whitespace());
    if s.is_empty() { return Some(0); }
    usize::from_str_radix(s, 8).ok()
}

fn tar_string(field: &[u8]) -> String {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).trim().to_string()
}

fn is_plausible_sqlite(bytes: &[u8]) -> bool {
    if !is_sqlite(bytes) { return false; }
    let page_size = u16::from_be_bytes([bytes[16], bytes[17]]) as u64;
    let page_size = if page_size == 1 { 65536 } else { page_size };
    page_size >= 512 && page_size.is_power_of_two() && bytes.len() >= page_size as usize
}

fn parse_tar(data: &[u8]) -> Vec<ExtractedSqlite> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    let mut empty_blocks = 0;
    while pos + 512 <= data.len() {
        let header = &data[pos..pos + 512];
        if header.iter().all(|&b| b == 0) {
            empty_blocks += 1;
            pos += 512;
            if empty_blocks >= 2 { break; }
            continue;
        }
        empty_blocks = 0;
        let size = match octal_or_binary(&header[124..136]) {
            Some(s) => s,
            None => break, // not a tar header
        };
        let typeflag = header[156];
        let prefix = tar_string(&header[345..500]);
        let name_part = tar_string(&header[..100]);
        let full_name = if prefix.is_empty() { name_part } else { format!("{prefix}/{name_part}") };
        let data_start = pos + 512;
        if data_start + size > data.len() { break; }
        let body = &data[data_start..data_start + size];
        if typeflag == b'0' || typeflag == 0 || typeflag == b'7' {
            let looks_db = full_name.ends_with(".db")
                || full_name.ends_with(".sqlite")
                || full_name.ends_with(".sqlite3")
                || body.starts_with(SQLITE_MAGIC);
            if looks_db && is_plausible_sqlite(body) {
                out.push(ExtractedSqlite { name: full_name, bytes: body.to_vec() });
            }
        }
        pos = data_start + ((size + 511) / 512) * 512;
    }
    out
}

fn parse_zip(data: &[u8]) -> CoreResult<Vec<ExtractedSqlite>> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 30 <= data.len() {
        if &data[pos..pos + 4] != b"PK\x03\x04" { break; }
        let flags = u16::from_le_bytes([data[pos + 6], data[pos + 7]]);
        let method = u16::from_le_bytes([data[pos + 8], data[pos + 9]]);
        let comp_size = u32::from_le_bytes([data[pos + 18], data[pos + 19], data[pos + 20], data[pos + 21]]) as usize;
        let name_len = u16::from_le_bytes([data[pos + 26], data[pos + 27]]) as usize;
        let extra_len = u16::from_le_bytes([data[pos + 28], data[pos + 29]]) as usize;
        let name_start = pos + 30;
        let data_start = name_start + name_len + extra_len;
        if data_start > data.len() { break; }
        let name = String::from_utf8_lossy(&data[name_start..name_start + name_len]).to_string();
        if flags & 0x08 != 0 || comp_size == 0 {
            // Streaming entry with data descriptor; locate next PK boundary conservatively.
            break;
        }
        if data_start + comp_size > data.len() { break; }
        let comp = &data[data_start..data_start + comp_size];
        if (method == 0 || method == 8) && !name.ends_with('/') && comp_size <= 64 * 1024 * 1024 {
            let raw = if method == 0 {
                comp.to_vec()
            } else {
                read_limited(DeflateDecoder::new(comp))?
            };
            let mut inner = extract_sqlite_recursive(&raw, 0)?;
            for item in &mut inner {
                item.name = format!("{name}!{}", item.name);
            }
            out.extend(inner);
        }
        pos = data_start + comp_size;
    }
    Ok(out)
}

fn carve_sqlite(data: &[u8]) -> Vec<ExtractedSqlite> {
    let mut out = Vec::new();
    if data.len() < 4096 { return out; }
    for off in (0..data.len().saturating_sub(100)).step_by(512) {
        if !data[off..].starts_with(SQLITE_MAGIC) { continue; }
        let page_size = u16::from_be_bytes([data[off + 16], data[off + 17]]) as usize;
        let page_size = if page_size == 1 { 65536 } else { page_size };
        let pages = u32::from_be_bytes([data[off + 28], data[off + 29], data[off + 30], data[off + 31]]) as usize;
        if page_size < 512 || !page_size.is_power_of_two() || pages == 0 { continue; }
        let total = page_size.saturating_mul(pages);
        if total <= MAX_UNCOMPRESSED as usize && off + total <= data.len() {
            let slice = &data[off..off + total];
            if is_plausible_sqlite(slice) {
                out.push(ExtractedSqlite { name: format!("carved_at_{off}.db"), bytes: slice.to_vec() });
            }
        }
    }
    out
}

fn extract_sqlite_recursive(data: &[u8], depth: u8) -> CoreResult<Vec<ExtractedSqlite>> {
    if depth > 3 { return Ok(Vec::new()); }
    if is_sqlite(data) {
        return Ok(vec![ExtractedSqlite { name: "database.db".into(), bytes: data.to_vec() }]);
    }
    if data.len() >= 2 && data[0] == 0x1f && data[1] == 0x8b {
        let inner = read_limited(GzDecoder::new(data))?;
        return extract_sqlite_recursive(&inner, depth + 1);
    }
    if data.starts_with(b"ANDROID BACKUP\n") {
        // Header is 4 lines terminated by \n, followed by a raw deflate tar stream.
        let mut nl = 0usize;
        let mut offset = 0usize;
        for (i, &b) in data.iter().enumerate() {
            if b == b'\n' {
                nl += 1;
                if nl == 4 { offset = i + 1; break; }
            }
        }
        if offset > 0 {
            // MIUI/HyperOS local-backup `.bak` uses a zlib stream (per verified extractor);
            // older Android backup variants use raw deflate. Accept either.
            let payload = &data[offset..];
            let mut raw_opt = read_limited(ZlibDecoder::new(payload)).ok();
            if raw_opt.is_none() {
                raw_opt = read_limited(DeflateDecoder::new(payload)).ok();
            }
            if let Some(raw) = raw_opt {
                let mut out = parse_tar(&raw);
                if out.is_empty() { out = carve_sqlite(&raw); }
                if !out.is_empty() { return Ok(out); }
            }
        }
    }
    if data.starts_with(b"PK\x03\x04") {
        let out = parse_zip(data)?;
        if !out.is_empty() { return Ok(out); }
    }
    // Look for tar header signature "ustar" at offset 257 of the first 64 KiB (handles MIUI header prefixes).
    let search_limit = data.len().min(65536);
    let mut found_tar = Vec::new();
    for off in (0..search_limit.saturating_sub(512)).step_by(512) {
        let start = off + 257;
        if start + 5 <= data.len() && &data[start..start + 5] == b"ustar" {
            found_tar = parse_tar(&data[off..]);
            if !found_tar.is_empty() { break; }
        }
    }
    if !found_tar.is_empty() { return Ok(found_tar); }

    // Also try Android backup deflate stream even without canonical magic offset
    if data.starts_with(b"ANDROID BACKUP") {
        for skip in 0..64 {
            if skip < data.len() {
                let payload = &data[skip..];
                let raw = read_limited(ZlibDecoder::new(payload)).or_else(|_| read_limited(DeflateDecoder::new(payload)));
                if let Ok(raw) = raw {
                    let out = parse_tar(&raw);
                    if !out.is_empty() { return Ok(out); }
                }
            }
        }
    }

    Ok(carve_sqlite(data))
}

/// Extract all plausible SQLite databases found in a user-picked file's raw bytes.
pub fn extract_sqlite_from_any(data: &[u8]) -> CoreResult<Vec<ExtractedSqlite>> {
    let mut out = extract_sqlite_recursive(data, 0)?;
    // Deduplicate identical database images.
    out.sort_by(|a, b| a.bytes.cmp(&b.bytes));
    out.dedup_by(|a, b| a.bytes == b.bytes);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::DeflateEncoder;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::io::Write;

    fn fake_db() -> Vec<u8> {
        let mut v = vec![0u8; 4096];
        v[..16].copy_from_slice(SQLITE_MAGIC);
        v[16..18].copy_from_slice(&1024u16.to_be_bytes());
        v[28..32].copy_from_slice(&4u32.to_be_bytes());
        // u16 1024 means 1024; set page_count = 4 so total = 4096
        v[16..18].copy_from_slice(&1024u16.to_be_bytes());
        v[18] = 64; // write version etc irrelevant for magic check; page_size 1024 power of two
        v
    }

    fn tar_single(name: &str, content: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; 1024 + content.len() + 1024];
        let h = &mut out[..512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        h[124..136].copy_from_slice(format!("{:011o}\0", content.len()).as_bytes());
        h[156] = b'0';
        h[257..262].copy_from_slice(b"ustar");
        out[512..512 + content.len()].copy_from_slice(content);
        out
    }

    #[test]
    fn extracts_raw_gzip_tar_ab_and_carved_prefix() {
        let db = fake_db();
        let raw = tar_single("databases/player.db", &db);

        let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
        gz.write_all(&raw).unwrap();
        let gz_bytes = gz.finish().unwrap();

        let mut def = DeflateEncoder::new(Vec::new(), Compression::fast());
        def.write_all(&raw).unwrap();
        let deflated = def.finish().unwrap();
        let mut ab = b"ANDROID BACKUP\n4\n1\nnone\n".to_vec();
        ab.extend_from_slice(&deflated);

        // MIUI / HyperOS local backup `.bak`: header + zlib-compressed tar.
        let mut zl = flate2::write::ZlibEncoder::new(Vec::new(), Compression::fast());
        zl.write_all(&raw).unwrap();
        let zlib_stream = zl.finish().unwrap();
        let mut miui_bak = b"ANDROID BACKUP\n1\n1\nnone\n".to_vec();
        miui_bak.extend_from_slice(&zlib_stream);

        let mut bak_prefixed = vec![0xAAu8; 4096];
        bak_prefixed.extend_from_slice(&raw);

        for input in [db.clone(), raw, gz_bytes, ab, miui_bak, bak_prefixed] {
            let got = extract_sqlite_from_any(&input).unwrap();
            assert!(got.iter().any(|e| e.bytes == db), "expected DB in container");
        }
    }
}
