use std::borrow::Cow;
use std::io::{Read, Seek};
use std::path::Path;

use lofty::config::WriteOptions;
use lofty::file::{AudioFile, FileType, TaggedFileExt};
use lofty::id3::v2::{BinaryFrame, Frame, FrameId, Id3v2Tag, PopularimeterFrame};
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey, TagExt, TagType};

use crate::{CoreError, CoreResult, SourceCount};

/// Maximum artwork payload retained in memory per track (10 MB).
const MAX_ARTWORK_BYTES: usize = 10 * 1024 * 1024;

/// Email used for the POPM frame written by Svara.
pub const SVARA_POPM_EMAIL: &str = "dev.svara.player";

/// Reader abstraction combining `Read` and `Seek` for trait objects.
pub trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

/// Metadata and embedded play-count information extracted from an MP3 file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TagInfo {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u64,
    pub tag_plays: u64,
    pub popm_plays: u64,
    pub pcnt_plays: u64,
    pub has_artwork: bool,
    pub artwork_mime: Option<String>,
    pub artwork_bytes: Vec<u8>,
}

/// Reads MP3 tags and embedded play counters from a filesystem path.
pub fn read_mp3_path(path: &Path) -> CoreResult<TagInfo> {
    let file = std::fs::File::open(path)?;
    read_mp3_reader(file)
}

/// Reads MP3 metadata, duration, artwork and ID3 play counters from a seekable reader.
///
/// Play-count extraction:
/// - `pcnt_plays`: maximum counter found in ID3v2 `PCNT` frames (stored by lofty 0.26 as
///   `Frame::Binary` with exact big-endian bytes of variable length).
/// - `popm_plays`: maximum counter across all `POPM` frames / popularimeter items (both raw
///   `Frame::Popularimeter` frames from the format-specific companion tag and generic
///   `ItemKey::Popularimeter` items such as `"email|rating|count"`). Any non-empty email (e.g.
///   Xiaomi/MIUI, Windows Media Player, MusicBee, foobar2000, or Svara's own) is accepted, and the
///   maximum counter is used so no app's play history is under-counted.
/// - `tag_plays = max(pcnt_plays, popm_plays)`: players disagree on whether they write `PCNT` or
///   `POPM` (or both); taking the max avoids losing counts when only one frame is updated or when
///   the two frames drift out of sync.
pub fn read_mp3_reader<R: ReadSeek + 'static>(reader: R) -> CoreResult<TagInfo> {
    let probe = Probe::new(reader)
        .guess_file_type()
        .map_err(|e| CoreError::Metadata(e.to_string()))?;
    let probe = if probe.file_type().is_some() {
        probe
    } else {
        probe.set_file_type(FileType::Mpeg)
    };
    let tagged_file = probe
        .read()
        .map_err(|e| CoreError::Metadata(e.to_string()))?;

    let duration_ms = tagged_file.properties().duration().as_millis() as u64;
    let primary = tagged_file
        .primary_tag()
        .or_else(|| tagged_file.first_tag());

    let title = primary
        .map(|t| t.title().unwrap_or_default().to_string())
        .unwrap_or_default();
    let artist = primary
        .map(|t| t.artist().unwrap_or_default().to_string())
        .unwrap_or_default();
    let album = primary
        .map(|t| t.album().unwrap_or_default().to_string())
        .unwrap_or_default();

    let picture = primary
        .and_then(|t| t.pictures().first())
        .or_else(|| tagged_file.tags().iter().find_map(|t| t.pictures().first()));
    let mut has_artwork = false;
    let mut artwork_mime = None;
    let mut artwork_bytes = Vec::new();
    if let Some(pic) = picture {
        let data = pic.data();
        if !data.is_empty() {
            has_artwork = true;
            if data.len() <= MAX_ARTWORK_BYTES {
                artwork_mime = pic.mime_type().map(|m| m.as_str().to_string()).or_else(|| {
                    if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
                        Some("image/jpeg".to_string())
                    } else if data.starts_with(b"\x89PNG\r\n\x1a\n") {
                        Some("image/png".to_string())
                    } else {
                        None
                    }
                });
                artwork_bytes = data.to_vec();
            }
        }
    }

    let mut pcnt_plays = 0u64;
    let mut popm_plays = 0u64;

    for tag in tagged_file.tags() {
        for text in tag.get_strings(ItemKey::Popularimeter) {
            if let Some(count) = parse_popm_text_count(text) {
                popm_plays = popm_plays.max(count);
            }
        }
        for rating in tag.ratings() {
            popm_plays = popm_plays.max(rating.play_counter);
        }

        if tag.tag_type() == TagType::Id3v2 {
            let id3: Id3v2Tag = tag.clone().into();
            for frame in id3.iter() {
                match frame {
                    Frame::Popularimeter(p) => {
                        popm_plays = popm_plays.max(p.counter);
                    }
                    Frame::Binary(b) if b.id().as_str() == "PCNT" => {
                        let count = b.data.iter().fold(0u64, |acc, &byte| {
                            acc.saturating_mul(256).saturating_add(u64::from(byte))
                        });
                        pcnt_plays = pcnt_plays.max(count);
                    }
                    _ => {}
                }
            }
        }
    }

    Ok(TagInfo {
        title,
        artist,
        album,
        duration_ms,
        tag_plays: pcnt_plays.max(popm_plays),
        popm_plays,
        pcnt_plays,
        has_artwork,
        artwork_mime,
        artwork_bytes,
    })
}

fn parse_popm_text_count(text: &str) -> Option<u64> {
    if let Some((_, tail)) = text.rsplit_once('|') {
        tail.trim().parse::<u64>().ok()
    } else {
        text.trim().parse::<u64>().ok()
    }
}

fn pcnt_payload(plays: u64) -> Vec<u8> {
    let bytes = plays.to_be_bytes();
    let start = bytes
        .iter()
        .position(|&b| b != 0)
        .unwrap_or(bytes.len() - 1);
    bytes[start..].to_vec()
}

/// Updates ID3v2.4 `PCNT` and `POPM` play-count frames in place while preserving
/// title/artist/album, artwork, other ID3v2 frames, and non-ID3v2 tags (such as ID3v1).
///
/// Both `PCNT` (minimal-length unsigned big-endian payload, `0x00` for zero) and a POPM frame
/// under `dev.svara.player` (counter = `plays`, rating = 0) are written. Existing `PCNT` frames
/// and prior Svara `POPM` frames are replaced so repeated writes never duplicate or stale-count.
pub fn write_play_count_path(path: &Path, plays: u64) -> CoreResult<()> {
    let tagged_file = {
        let file = std::fs::File::open(path)?;
        let probe = Probe::new(file)
            .guess_file_type()
            .map_err(|e| CoreError::Metadata(e.to_string()))?;
        let probe = if probe.file_type().is_some() {
            probe
        } else {
            probe.set_file_type(FileType::Mpeg)
        };
        probe
            .read()
            .map_err(|e| CoreError::Metadata(e.to_string()))?
    };

    let mut id3: Id3v2Tag = tagged_file
        .tags()
        .iter()
        .find(|t| t.tag_type() == TagType::Id3v2)
        .cloned()
        .map(Id3v2Tag::from)
        .unwrap_or_default();

    // Detach from the borrowed tag list before reopening the file for writing.
    drop(tagged_file);

    let pcnt_id = FrameId::Valid(Cow::Borrowed("PCNT"));
    let _ = id3.remove(&pcnt_id).count();
    id3.insert(Frame::Binary(BinaryFrame::new(
        pcnt_id,
        pcnt_payload(plays),
    )));

    id3.retain(
        |frame| !matches!(frame, Frame::Popularimeter(p) if p.email.as_ref() == SVARA_POPM_EMAIL),
    );
    id3.insert(Frame::Popularimeter(PopularimeterFrame::new(
        SVARA_POPM_EMAIL,
        0,
        plays,
    )));

    // Write ID3v2.4 (default in lofty 0.26; explicit for clarity) with synchsafe frame sizes.
    let mut options = WriteOptions::new();
    options.use_id3v23(false);
    id3.save_to_path(path, options)
        .map_err(|e| CoreError::Metadata(e.to_string()))?;
    Ok(())
}

/// Converts embedded tag play counts into a provenance `SourceCount` entry (`source_keys::TAGS`).
pub fn tag_info_to_source_count(info: &TagInfo, now_unix: i64) -> SourceCount {
    SourceCount {
        count: info.tag_plays,
        last_played_unix: None,
        imported_at_unix: now_unix,
        enabled: true,
        note: "Embedded ID3 PCNT/POPM counter".to_string(),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use lofty::picture::{MimeType, Picture, PictureType};
    use std::path::PathBuf;
    use std::process::Command;
    use tempfile::TempDir;

    // Minimal valid 1x1 black PNG.
    const ONE_PIXEL_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    fn ffmpeg_bin() -> &'static str {
        if Path::new("/usr/local/bin/ffmpeg").exists() {
            "/usr/local/bin/ffmpeg"
        } else {
            "ffmpeg"
        }
    }

    pub(crate) fn make_test_mp3(dir: &Path, name: &str, seconds: u32, title: &str) -> PathBuf {
        let out = dir.join(name);
        let status = Command::new(ffmpeg_bin())
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                &format!("sine=frequency=440:duration={seconds}"),
                "-b:a",
                "32k",
                "-id3v2_version",
                "4",
                "-metadata",
                &format!("title={title}"),
                "-metadata",
                "artist=Svara Artist",
                "-metadata",
                "album=Svara Album",
            ])
            .arg(&out)
            .status()
            .expect("spawn ffmpeg");
        assert!(status.success(), "ffmpeg failed to generate {name}");
        out
    }

    fn attach_test_artwork(path: &Path) -> Vec<u8> {
        let mut file = std::fs::File::open(path).unwrap();
        let tagged = Probe::new(&mut file)
            .guess_file_type()
            .unwrap()
            .read()
            .unwrap();
        let mut tag = tagged.primary_tag().unwrap().clone();
        let pic = Picture::unchecked(ONE_PIXEL_PNG.to_vec())
            .pic_type(PictureType::CoverFront)
            .mime_type(MimeType::Png)
            .build();
        tag.push_picture(pic);
        let mut opts = WriteOptions::new();
        opts.use_id3v23(false);
        tag.save_to_path(path, opts).unwrap();
        ONE_PIXEL_PNG.to_vec()
    }

    #[test]
    fn play_count_roundtrip_preserves_metadata_and_artwork() {
        let dir = TempDir::new().unwrap();
        let path = make_test_mp3(dir.path(), "roundtrip.mp3", 2, "Original Title");
        let expected_art = attach_test_artwork(&path);

        for &plays in &[0u64, 1234, 150000, 9_876_543_210, 0, 42] {
            write_play_count_path(&path, plays).unwrap();
            let info = read_mp3_path(&path).unwrap();
            assert_eq!(info.pcnt_plays, plays, "pcnt mismatch for {plays}");
            assert_eq!(info.tag_plays, plays, "tag_plays mismatch for {plays}");
            assert!(
                info.popm_plays >= plays,
                "popm should include our written counter"
            );
            assert_eq!(info.title, "Original Title");
            assert_eq!(info.artist, "Svara Artist");
            assert_eq!(info.album, "Svara Album");
            assert!(info.has_artwork, "artwork must be preserved");
            assert_eq!(info.artwork_bytes, expected_art, "artwork bytes preserved");
            assert_eq!(info.artwork_mime.as_deref(), Some("image/png"));
        }

        // Verify multiple repeated writes keep only a single PCNT frame on disk.
        let file = std::fs::File::open(&path).unwrap();
        let tagged = Probe::new(file).guess_file_type().unwrap().read().unwrap();
        let id3: Id3v2Tag = tagged.primary_tag().unwrap().clone().into();
        let pcnt_frames = id3.iter().filter(|f| f.id_str() == "PCNT").count();
        assert_eq!(pcnt_frames, 1, "exactly one PCNT frame expected");
        let popm_svara = id3
            .iter()
            .filter(
                |f| matches!(f, Frame::Popularimeter(p) if p.email.as_ref() == SVARA_POPM_EMAIL),
            )
            .count();
        assert_eq!(popm_svara, 1, "exactly one Svara POPM frame expected");
    }

    #[test]
    fn tag_plays_is_max_of_pcnt_and_popm() {
        let dir = TempDir::new().unwrap();
        let path = make_test_mp3(dir.path(), "max.mp3", 2, "Max Test");

        write_play_count_path(&path, 50).unwrap();
        // Insert an independent larger POPM counter (e.g. from another player).
        let tagged = Probe::new(std::fs::File::open(&path).unwrap())
            .guess_file_type()
            .unwrap()
            .read()
            .unwrap();
        let mut tag = tagged.primary_tag().unwrap().clone();
        tag.insert_text(ItemKey::Popularimeter, "com.miui.player|3|777".to_string());
        let mut opts = WriteOptions::new();
        opts.use_id3v23(false);
        tag.save_to_path(&path, opts).unwrap();

        let info = read_mp3_path(&path).unwrap();
        assert_eq!(info.pcnt_plays, 50);
        assert!(
            info.popm_plays >= 777,
            "popm={} expected >= 777",
            info.popm_plays
        );
        assert_eq!(info.tag_plays, info.pcnt_plays.max(info.popm_plays));
        assert_eq!(info.tag_plays, 777);

        // Now PCNT exceeds POPM -> tag_plays follows PCNT.
        write_play_count_path(&path, 900).unwrap();
        let info = read_mp3_path(&path).unwrap();
        assert_eq!(info.pcnt_plays, 900);
        assert_eq!(info.tag_plays, 900);

        let source = tag_info_to_source_count(&info, 1_700_000_000);
        assert_eq!(source.count, 900);
        assert_eq!(source.imported_at_unix, 1_700_000_000);
        assert_eq!(source.last_played_unix, None);
        assert!(source.enabled);
    }

    #[test]
    fn write_on_id3v23_and_tagless_mp3() {
        let dir = TempDir::new().unwrap();
        let v23 = dir.path().join("v23.mp3");
        // ffmpeg defaults to ID3v2.3 when -id3v2_version is not specified.
        let status = Command::new(ffmpeg_bin())
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=330:duration=2",
                "-b:a",
                "32k",
                "-metadata",
                "title=V23 Title",
                "-metadata",
                "artist=V23 Artist",
            ])
            .arg(&v23)
            .status()
            .unwrap();
        assert!(status.success());
        write_play_count_path(&v23, 4321).unwrap();
        let info = read_mp3_path(&v23).unwrap();
        assert_eq!(info.pcnt_plays, 4321);
        assert_eq!(info.tag_plays, 4321);
        assert_eq!(info.title, "V23 Title");
        assert_eq!(info.artist, "V23 Artist");

        // Strip all tags from the file with ffmpeg to create a tagless MP3 stream.
        let bare = dir.path().join("bare.mp3");
        let status = Command::new(ffmpeg_bin())
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-i",
                v23.to_str().unwrap(),
                "-map_metadata",
                "-1",
                "-c",
                "copy",
                "-write_id3v1",
                "0",
            ])
            .arg(&bare)
            .status()
            .unwrap();
        assert!(status.success());
        write_play_count_path(&bare, 88).unwrap();
        let info = read_mp3_path(&bare).unwrap();
        assert_eq!(info.pcnt_plays, 88);
        assert_eq!(info.tag_plays, 88);
    }
}
