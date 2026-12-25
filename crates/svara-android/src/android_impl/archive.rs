//! Internet Archive search for legally downloadable MP3s (public domain / Creative Commons).

use crate::pure::{parse_archive_files, parse_archive_search, ArchiveMp3File};
use std::time::Duration;

fn client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(25))
        .user_agent("Svara/0.1 (Android; music player)")
        .build()
        .map_err(|e| e.to_string())
}

fn get_text(url: &str) -> Result<String, String> {
    let resp = client()?
        .get(url)
        .header("Accept", "application/json")
        .send()
        .map_err(|e| format!("Network error: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("archive.org returned HTTP {}", resp.status().as_u16()));
    }
    resp.text().map_err(|e| format!("Read error: {e}"))
}

fn advanced_search_url(query: &str, rows: usize) -> Result<String, String> {
    let mut u = url::Url::parse("https://archive.org/advancedsearch.php")
        .map_err(|e| e.to_string())?;
    {
        let mut qp = u.query_pairs_mut();
        qp.append_pair("q", &format!("({query}) AND mediatype:(audio)"));
        qp.append_pair("fl[]", "identifier");
        qp.append_pair("fl[]", "title");
        qp.append_pair("fl[]", "creator");
        qp.append_pair("rows", &rows.to_string());
        qp.append_pair("page", "1");
        qp.append_pair("output", "json");
    }
    Ok(u.to_string())
}

/// Searches archive.org and expands the top audio collections into individual MP3 files.
pub fn search_mp3s(query: &str, limit: usize) -> Result<Vec<ArchiveMp3File>, String> {
    let q = query.trim();
    if q.is_empty() {
        return Err("Enter a song title or artist to search".into());
    }
    let search_url = advanced_search_url(q, 6)?;
    let body = get_text(&search_url)?;
    let candidates = parse_archive_search(&body, 6);
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let mut out: Vec<ArchiveMp3File> = Vec::new();
    for cand in candidates.iter().take(4) {
        if out.len() >= limit {
            break;
        }
        let meta_url = format!("https://archive.org/metadata/{}", cand.identifier);
        let Ok(meta) = get_text(&meta_url) else {
            continue;
        };
        let files = parse_archive_files(&cand.identifier, &meta, 4);
        for mut f in files {
            if f.artist.trim().is_empty() || f.artist == "Internet Archive" {
                f.artist = cand.creator.clone();
            }
            if out.iter().any(|x| x.url == f.url) {
                continue;
            }
            out.push(f);
            if out.len() >= limit {
                break;
            }
        }
    }
    Ok(out)
}
