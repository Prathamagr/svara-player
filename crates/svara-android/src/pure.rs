use serde::{Deserialize, Serialize};

pub fn format_duration_ms(ms: u64) -> String {
    let total_secs = ms / 1000;
    let h = total_secs / 3600;
    let m = (total_secs % 3600) / 60;
    let s = total_secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

pub fn format_int_compact(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

pub fn relative_days_ago(unix_secs: i64, now_unix: i64) -> String {
    if unix_secs <= 0 { return "unknown date".into(); }
    let days = ((now_unix - unix_secs).max(0)) / 86_400;
    match days {
        0 => "today".into(),
        1 => "yesterday".into(),
        d if d < 30 => format!("{d}d ago"),
        d if d < 365 => format!("{}mo ago", d / 30),
        d => format!("{:.1}y ago", d as f64 / 365.0),
    }
}

pub fn parse_duration_text(text: &str) -> u64 {
    let clean = text.trim();
    if clean.is_empty() { return 0; }
    if clean.chars().all(|c| c.is_ascii_digit()) {
        return clean.parse::<u64>().unwrap_or(0) * 1000;
    }
    let parts: Vec<&str> = clean.split(':').collect();
    let mut secs = 0u64;
    for p in parts {
        let v = p.trim().parse::<u64>().unwrap_or(0);
        secs = secs.saturating_mul(60).saturating_add(v);
    }
    secs * 1000
}

/// Validates a user-supplied direct download URL. Never allows non-HTTP schemes.
pub fn validate_direct_url(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.len() > 4096 { return Err("URL is too long".into()); }
    let lower = t.to_ascii_lowercase();
    if !(lower.starts_with("https://") || lower.starts_with("http://")) {
        return Err("Enter a valid http:// or https:// media link".into());
    }
    if t.chars().any(|c| c.is_control() || c == ' ') {
        return Err("URL contains spaces or invalid characters".into());
    }
    Ok(t.to_string())
}

pub fn percent_encode_path_segment(input: &str) -> String {
    let mut out = String::new();
    for byte in input.as_bytes() {
        let b = *byte;
        let unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn is_valid_youtube_video_id(id: &str) -> bool {
    (8..=16).contains(&id.len()) && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveCandidate {
    pub identifier: String,
    pub title: String,
    pub creator: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveMp3File {
    pub url: String,
    pub title: String,
    pub artist: String,
    pub file_name: String,
    pub size_bytes: u64,
    pub length_secs: f64,
}

pub fn parse_archive_search(body: &str, limit: usize) -> Vec<ArchiveCandidate> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(body) else { return Vec::new() };
    let docs = v.get("response").and_then(|r| r.get("docs")).and_then(|d| d.as_array());
    let Some(docs) = docs else { return Vec::new() };
    let mut out = Vec::new();
    for d in docs.iter().take(limit) {
        let id = d.get("identifier").and_then(|x| x.as_str()).unwrap_or("").to_string();
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')) {
            continue;
        }
        let title = d.get("title").and_then(|x| x.as_str()).unwrap_or(&id).to_string();
        let creator = match d.get("creator") {
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(serde_json::Value::Array(a)) => a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(", "),
            _ => "Various / Unknown".into(),
        };
        out.push(ArchiveCandidate { identifier: id, title, creator });
    }
    out
}

pub fn parse_archive_files(identifier: &str, body: &str, limit: usize) -> Vec<ArchiveMp3File> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(body) else { return Vec::new() };
    let files = v.get("files").and_then(|f| f.as_array());
    let Some(files) = files else { return Vec::new() };
    let mut out = Vec::new();
    for f in files {
        let name = f.get("name").and_then(|x| x.as_str()).unwrap_or("");
        if !name.to_ascii_lowercase().ends_with(".mp3") || name.contains('/') { continue; }
        let size_bytes = f.get("size").and_then(|x| x.as_str()).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        if size_bytes > 0 && size_bytes < 128_000 { continue; } // skip sample snippets
        let length_secs = match f.get("length") {
            Some(serde_json::Value::String(s)) => s.parse::<f64>().unwrap_or(0.0),
            Some(serde_json::Value::Number(n)) => n.as_f64().unwrap_or(0.0),
            _ => 0.0,
        };
        if length_secs > 0.0 && length_secs <= 60.0 { continue; }
        let title = f.get("title").and_then(|x| x.as_str()).filter(|s| !s.is_empty()).unwrap_or(name).to_string();
        let artist = f.get("artist").and_then(|x| x.as_str()).unwrap_or("Internet Archive").to_string();
        let url = format!("https://archive.org/download/{identifier}/{}", percent_encode_path_segment(name));
        out.push(ArchiveMp3File { url, title, artist, file_name: name.to_string(), size_bytes, length_secs });
        if out.len() >= limit { break; }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_format_and_parse() {
        assert_eq!(format_duration_ms(65_000), "1:05");
        assert_eq!(format_duration_ms(3_725_000), "1:02:05");
        assert_eq!(parse_duration_text("3:45"), 225_000);
        assert_eq!(parse_duration_text("1:02:03"), 3_723_000);
    }

    #[test]
    fn url_validation_blocks_non_http() {
        assert!(validate_direct_url("javascript:alert(1)").is_err());
        assert!(validate_direct_url("file:///etc/passwd").is_err());
        assert!(validate_direct_url("  https://example.org/song.mp3  ").is_ok());
    }

    #[test]
    fn archive_search_and_files_parse() {
        let search = r#"{"response":{"numFound":2,"docs":[{"identifier":"cc_track_1","title":"Test Track","creator":["Jane Doe"]},{"identifier":"bad id","title":"Skip"}]}}"#;
        let c = parse_archive_search(search, 10);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].creator, "Jane Doe");

        let meta = r#"{"files":[{"name":"01 song.mp3","size":"4500000","length":"190.5","title":"Song","artist":"Jane"},{"name":"tiny.mp3","size":"4000"},{"name":"clip.mp3","size":"999999","length":"10"}]}"#;
        let files = parse_archive_files("cc_track_1", meta, 10);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].url, "https://archive.org/download/cc_track_1/01%20song.mp3");
    }
}
