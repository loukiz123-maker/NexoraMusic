use lofty::{
    picture::PictureType,
    prelude::{Accessor, AudioFile, TaggedFileExt},
    probe::Probe,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

pub(crate) const AUDIO_EXTENSIONS: &[&str] = &[
    "mp3", "flac", "wav", "ogg", "oga", "opus", "m4a", "aac", "aif", "aiff",
];
pub(crate) const MAX_CACHED_COVERS: usize = 24;
const MAX_COVER_BYTES: usize = 512 * 1024;
const MAX_COVER_DIMENSION: u32 = 2048;
pub const MAX_SCAN_TRACKS: usize = 30_000;
const MAX_DIRECTORY_DEPTH: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Track {
    pub path: PathBuf,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub disc_number: Option<u32>,
    pub track_number: Option<u32>,
    pub duration_seconds: u64,
    pub cover: Option<Arc<[u8]>>,
}

#[derive(Debug, Default)]
pub struct ScanResult {
    pub tracks: Vec<Track>,
    pub missing_roots: Vec<PathBuf>,
    pub unreadable_directories: usize,
    pub truncated: bool,
}

pub(crate) fn compare_album_order(a: &Track, b: &Track) -> std::cmp::Ordering {
    a.disc_number
        .unwrap_or(1)
        .cmp(&b.disc_number.unwrap_or(1))
        .then_with(|| {
            a.track_number
                .unwrap_or(u32::MAX)
                .cmp(&b.track_number.unwrap_or(u32::MAX))
        })
        .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
}

pub fn is_audio_file(path: &Path) -> bool {
    path.extension()
        .and_then(|x| x.to_str())
        .is_some_and(|ext| {
            AUDIO_EXTENSIONS
                .iter()
                .any(|known| ext.eq_ignore_ascii_case(known))
        })
}

fn safe_cover_dimensions(data: &[u8]) -> bool {
    let dimensions = if data.starts_with(b"\x89PNG\r\n\x1a\n") && data.len() >= 24 {
        Some((
            u32::from_be_bytes(data[16..20].try_into().unwrap()),
            u32::from_be_bytes(data[20..24].try_into().unwrap()),
        ))
    } else if (data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a")) && data.len() >= 10 {
        Some((
            u16::from_le_bytes([data[6], data[7]]) as u32,
            u16::from_le_bytes([data[8], data[9]]) as u32,
        ))
    } else if data.starts_with(b"BM") && data.len() >= 26 {
        let width = i32::from_le_bytes(data[18..22].try_into().unwrap()).unsigned_abs();
        let height = i32::from_le_bytes(data[22..26].try_into().unwrap()).unsigned_abs();
        Some((width, height))
    } else if data.starts_with(&[0xff, 0xd8]) {
        jpeg_dimensions(data)
    } else {
        None
    };
    dimensions.is_some_and(|(w, h)| {
        w > 0 && h > 0 && w <= MAX_COVER_DIMENSION && h <= MAX_COVER_DIMENSION
    })
}

fn jpeg_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2;
    while i + 4 <= data.len() {
        while i < data.len() && data[i] == 0xff {
            i += 1;
        }
        if i >= data.len() {
            break;
        }
        let marker = data[i];
        i += 1;
        if marker == 0xd9 || marker == 0xda {
            break;
        }
        if marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
            continue;
        }
        if i + 2 > data.len() {
            break;
        }
        let length = u16::from_be_bytes([data[i], data[i + 1]]) as usize;
        if length < 2 || i + length > data.len() {
            break;
        }
        if matches!(
            marker,
            0xc0 | 0xc1
                | 0xc2
                | 0xc3
                | 0xc5
                | 0xc6
                | 0xc7
                | 0xc9
                | 0xca
                | 0xcb
                | 0xcd
                | 0xce
                | 0xcf
        ) && length >= 7
        {
            let height = u16::from_be_bytes([data[i + 3], data[i + 4]]) as u32;
            let width = u16::from_be_bytes([data[i + 5], data[i + 6]]) as u32;
            return Some((width, height));
        }
        i += length;
    }
    None
}

pub fn scan_roots(roots: &[PathBuf]) -> ScanResult {
    let mut result = ScanResult::default();
    let mut visited = HashSet::new();
    let mut cover_budget = MAX_CACHED_COVERS;
    for root in roots {
        if !root.is_dir() {
            result.missing_roots.push(root.clone());
            continue;
        }
        walk_directory(root, &mut visited, &mut result, &mut cover_budget, 0);
    }
    result.tracks.sort_by(|a, b| {
        a.title
            .to_lowercase()
            .cmp(&b.title.to_lowercase())
            .then_with(|| a.path.cmp(&b.path))
    });
    result
}

fn walk_directory(
    dir: &Path,
    visited: &mut HashSet<PathBuf>,
    result: &mut ScanResult,
    cover_budget: &mut usize,
    depth: usize,
) {
    if result.truncated {
        return;
    }
    if depth >= MAX_DIRECTORY_DEPTH || visited.len() >= MAX_SCAN_TRACKS * 2 {
        result.truncated = true;
        return;
    }
    let identity = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if !visited.insert(identity) {
        return;
    }
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => {
            result.unreadable_directories += 1;
            return;
        }
    };
    for entry in entries {
        if result.tracks.len() >= MAX_SCAN_TRACKS || visited.len() >= MAX_SCAN_TRACKS * 2 {
            result.truncated = true;
            return;
        }
        let Ok(entry) = entry else {
            result.unreadable_directories += 1;
            continue;
        };
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            walk_directory(&path, visited, result, cover_budget, depth + 1);
        } else if kind.is_file() && is_audio_file(&path) {
            let identity = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
            if visited.insert(identity) {
                result.tracks.push(read_track(path, cover_budget));
            }
        }
    }
}

pub(crate) fn read_track_with_cover_budget(path: &Path, cover_budget: &mut usize) -> Track {
    read_track(path.to_path_buf(), cover_budget)
}

fn read_track(path: PathBuf, cover_budget: &mut usize) -> Track {
    let fallback = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Неизвестное название")
        .to_owned();
    let mut track = Track {
        path,
        title: fallback,
        artist: "Исполнитель не указан".into(),
        album: "Альбом не указан".into(),
        disc_number: None,
        track_number: None,
        duration_seconds: 0,
        cover: None,
    };
    let Ok(tagged) = Probe::open(&track.path).and_then(|probe| probe.read()) else {
        return track;
    };
    let tag = tagged.primary_tag().or_else(|| tagged.first_tag());
    if let Some(tag) = tag {
        if let Some(value) = tag.title().filter(|s| !s.trim().is_empty()) {
            track.title = value.into_owned();
        }
        if let Some(value) = tag.artist().filter(|s| !s.trim().is_empty()) {
            track.artist = value.into_owned();
        }
        if let Some(value) = tag.album().filter(|s| !s.trim().is_empty()) {
            track.album = value.into_owned();
        }
        track.disc_number = tag.disk();
        track.track_number = tag.track();
        if *cover_budget > 0 {
            let picture = tag
                .pictures()
                .iter()
                .find(|p| p.pic_type() == PictureType::CoverFront)
                .or_else(|| tag.pictures().first());
            if let Some(picture) = picture.filter(|p| {
                !p.data().is_empty()
                    && p.data().len() <= MAX_COVER_BYTES
                    && safe_cover_dimensions(p.data())
            }) {
                track.cover = Some(Arc::from(picture.data()));
                *cover_budget -= 1;
            }
        }
    }
    track.duration_seconds = tagged.properties().duration().as_secs();
    track
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir() -> PathBuf {
        std::env::temp_dir().join(format!(
            "nexoramusic-library-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    fn tagged_track(title: &str, disc_number: Option<u32>, track_number: Option<u32>) -> Track {
        Track {
            path: PathBuf::from(format!("/{title}.flac")),
            title: title.to_owned(),
            artist: "Artist".into(),
            album: "Album".into(),
            disc_number,
            track_number,
            duration_seconds: 0,
            cover: None,
        }
    }

    #[test]
    fn album_order_prefers_disc_then_track_then_title() {
        let later_disc = tagged_track("a", Some(2), Some(1));
        let later_track = tagged_track("b", Some(1), Some(2));
        let first_track = tagged_track("z", Some(1), Some(1));
        assert_eq!(
            compare_album_order(&first_track, &later_track),
            std::cmp::Ordering::Less
        );
        assert_eq!(
            compare_album_order(&later_track, &later_disc),
            std::cmp::Ordering::Less
        );
    }

    #[test]
    fn audio_extension_check_is_case_insensitive_and_rejects_other_files() {
        assert!(is_audio_file(Path::new("/music/Трек.MP3")));
        assert!(is_audio_file(Path::new("/music/song.flac")));
        assert!(!is_audio_file(Path::new("/music/cover.jpg")));
    }

    #[test]
    fn cover_header_rejects_oversized_and_unknown_images_without_decoding() {
        let mut png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        png.extend_from_slice(&512u32.to_be_bytes());
        png.extend_from_slice(&512u32.to_be_bytes());
        assert!(safe_cover_dimensions(&png));
        let mut huge = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
        huge.extend_from_slice(&100_000u32.to_be_bytes());
        huge.extend_from_slice(&100_000u32.to_be_bytes());
        assert!(!safe_cover_dimensions(&huge));
        assert!(!safe_cover_dimensions(b"not an image"));
    }

    #[test]
    fn scans_nested_directories_without_duplicate_files_and_reports_missing_roots() {
        let dir = temp_dir();
        fs::create_dir_all(dir.join("nested")).unwrap();
        fs::write(dir.join("nested/song.mp3"), b"not really mp3").unwrap();
        fs::write(dir.join("notes.txt"), b"ignore").unwrap();
        let result = scan_roots(&[dir.clone(), dir.join("nested"), dir.join("gone")]);
        assert_eq!(result.tracks.len(), 1);
        assert_eq!(result.tracks[0].title, "song");
        assert_eq!(result.missing_roots, vec![dir.join("gone")]);
        let _ = fs::remove_dir_all(dir);
    }
}
