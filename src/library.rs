use lofty::{
    picture::PictureType,
    prelude::{Accessor, AudioFile, TaggedFileExt},
    probe::Probe,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

pub(crate) const AUDIO_EXTENSIONS: &[&str] = &[
    "mp3", "flac", "wav", "ogg", "oga", "opus", "m4a", "aac", "aif", "aiff",
];
pub(crate) const MAX_CACHED_COVERS: usize = 24;
const MAX_COVER_BYTES: usize = 512 * 1024;
const MAX_COVER_DIMENSION: u32 = 2048;
pub const MAX_SCAN_TRACKS: usize = 30_000;
const MAX_DIRECTORY_DEPTH: usize = 128;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(150);
pub(crate) const CACHE_VERSION: u32 = 1;

/// Служебные каталоги корня файловой системы. Пропускаются только
/// на верхнем уровне, чтобы не потерять, например, `~/Music/var`.
const ROOT_ONLY_SKIPPED: &[&str] = &[
    "proc",
    "sys",
    "dev",
    "run",
    "boot",
    "usr",
    "var",
    "lib",
    "lib32",
    "lib64",
    "libx32",
    "bin",
    "sbin",
    "etc",
    "opt",
    "srv",
    "tmp",
    "snap",
    "nix",
    "efi",
    "lost+found",
];
/// Мусорные каталоги, которые встречаются на любом уровне вложенности.
const ALWAYS_SKIPPED: &[&str] = &["lost+found", "System Volume Information", "$RECYCLE.BIN"];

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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScanOptions {
    /// Ограничить сканирование файлами `.mp3`.
    pub mp3_only: bool,
}

impl ScanOptions {
    fn accepts(&self, path: &Path) -> bool {
        if self.mp3_only {
            path.extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("mp3"))
        } else {
            is_audio_file(path)
        }
    }
}

#[derive(Debug, Default)]
pub struct ScanResult {
    pub tracks: Vec<Track>,
    pub missing_roots: Vec<PathBuf>,
    /// Корни, которые реально удалось обойти (для частичного пересканирования).
    pub scanned_roots: Vec<PathBuf>,
    pub unreadable_directories: usize,
    pub skipped_directories: usize,
    pub directories: usize,
    pub truncated: bool,
    pub cancelled: bool,
}

/// Прогресс сканирования для индикатора в интерфейсе.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanProgress {
    pub tracks_found: usize,
    pub directories: usize,
    pub current: PathBuf,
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
    scan_roots_with(
        roots,
        ScanOptions::default(),
        &AtomicBool::new(false),
        |_| {},
    )
}

/// Обходит корни в текущем потоке. `cancel` позволяет остановиться между
/// файлами, `progress` вызывается не чаще, чем раз в 150 мс.
pub fn scan_roots_with(
    roots: &[PathBuf],
    options: ScanOptions,
    cancel: &AtomicBool,
    mut progress: impl FnMut(ScanProgress),
) -> ScanResult {
    let mut state = ScanState {
        options,
        cancel,
        progress: &mut progress,
        last_emit: Instant::now(),
        visited: HashSet::new(),
        cover_budget: MAX_CACHED_COVERS,
        result: ScanResult::default(),
    };
    for root in roots {
        if state.result.cancelled {
            break;
        }
        if !root.is_dir() {
            state.result.missing_roots.push(root.clone());
            continue;
        }
        state.result.scanned_roots.push(root.clone());
        state.walk(root, 0);
    }
    state.result.tracks.sort_by(compare_tracks);
    state.emit(true, Path::new(""));
    state.result
}

fn compare_tracks(a: &Track, b: &Track) -> std::cmp::Ordering {
    a.title
        .to_lowercase()
        .cmp(&b.title.to_lowercase())
        .then_with(|| a.path.cmp(&b.path))
}

struct ScanState<'a> {
    options: ScanOptions,
    cancel: &'a AtomicBool,
    progress: &'a mut dyn FnMut(ScanProgress),
    last_emit: Instant,
    visited: HashSet<PathBuf>,
    cover_budget: usize,
    result: ScanResult,
}

impl ScanState<'_> {
    fn cancelled(&mut self) -> bool {
        if self.result.cancelled || self.cancel.load(Ordering::Relaxed) {
            self.result.cancelled = true;
            return true;
        }
        false
    }

    fn emit(&mut self, force: bool, current: &Path) {
        let now = Instant::now();
        if !force && now.duration_since(self.last_emit) < PROGRESS_INTERVAL {
            return;
        }
        self.last_emit = now;
        (self.progress)(ScanProgress {
            tracks_found: self.result.tracks.len(),
            directories: self.result.directories,
            current: current.to_path_buf(),
        });
    }

    fn walk(&mut self, dir: &Path, depth: usize) {
        if self.cancelled() || self.result.truncated {
            return;
        }
        if depth >= MAX_DIRECTORY_DEPTH || self.visited.len() >= MAX_SCAN_TRACKS * 2 {
            self.result.truncated = true;
            return;
        }
        if depth > 0 && is_skipped_directory(dir) {
            self.result.skipped_directories += 1;
            return;
        }
        let identity = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
        if !self.visited.insert(identity) {
            return;
        }
        self.result.directories += 1;
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(_) => {
                // Нет прав доступа, битая точка монтирования или отключённый диск:
                // каталог пропускается, сканирование продолжается.
                self.result.unreadable_directories += 1;
                return;
            }
        };
        for entry in entries {
            if self.cancelled() {
                return;
            }
            if self.result.tracks.len() >= MAX_SCAN_TRACKS
                || self.visited.len() >= MAX_SCAN_TRACKS * 2
            {
                self.result.truncated = true;
                return;
            }
            let Ok(entry) = entry else {
                self.result.unreadable_directories += 1;
                continue;
            };
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                self.walk(&path, depth + 1);
            } else if kind.is_file() && self.options.accepts(&path) {
                let identity = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                if self.visited.insert(identity) {
                    self.result
                        .tracks
                        .push(read_track(path, &mut self.cover_budget));
                    self.emit(false, dir);
                }
            }
        }
        self.emit(false, dir);
    }
}

/// Скрытые каталоги (`.git`, `.cache`, корзина) и системные каталоги корня
/// диска не сканируются: там нет музыки, зато много файлов и проблем с правами.
pub(crate) fn is_skipped_directory(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    if name.is_empty() {
        return false;
    }
    if name.starts_with('.') || ALWAYS_SKIPPED.contains(&name) {
        return true;
    }
    path.parent().is_some_and(|parent| parent == Path::new("/"))
        && ROOT_ONLY_SKIPPED.contains(&name)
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

/// Локальный том или диск, найденный в `/proc/self/mounts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Volume {
    pub mount_point: PathBuf,
    pub label: String,
    pub filesystem: String,
    pub removable: bool,
}

const LOCAL_FILESYSTEMS: &[&str] = &[
    "ext2", "ext3", "ext4", "btrfs", "xfs", "f2fs", "jfs", "reiserfs", "nilfs2", "bcachefs",
    "ntfs", "ntfs3", "fuseblk", "vfat", "exfat", "msdos", "umsdos", "iso9660", "udf", "zfs",
    "hfsplus", "hfs", "apfs",
];
const SKIPPED_MOUNT_PREFIXES: &[&str] = &[
    "/boot",
    "/snap",
    "/var/snap",
    "/var/lib/docker",
    "/var/lib/flatpak",
    "/var/lib/snapd",
    "/dev",
    "/proc",
    "/sys",
    "/run/user",
    "/tmp",
];

/// Читает смонтированные локальные тома. Сетевые, псевдо- и служебные
/// файловые системы отбрасываются, чтобы сканирование не зависало.
pub fn discover_volumes() -> Vec<Volume> {
    let raw = fs::read_to_string("/proc/self/mounts")
        .or_else(|_| fs::read_to_string("/proc/mounts"))
        .unwrap_or_default();
    parse_mounts(&raw)
}

pub(crate) fn parse_mounts(raw: &str) -> Vec<Volume> {
    let mut volumes: Vec<Volume> = Vec::new();
    for line in raw.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 3 {
            continue;
        }
        let filesystem = fields[2];
        if !LOCAL_FILESYSTEMS
            .iter()
            .any(|known| filesystem.eq_ignore_ascii_case(known))
        {
            continue;
        }
        let mount_point = PathBuf::from(unescape_mount_field(fields[1]));
        if !mount_point.is_absolute() {
            continue;
        }
        if SKIPPED_MOUNT_PREFIXES
            .iter()
            .any(|prefix| mount_point.starts_with(prefix) && mount_point.as_os_str() != "/")
        {
            continue;
        }
        if volumes
            .iter()
            .any(|volume| volume.mount_point == mount_point)
        {
            continue;
        }
        let label = mount_point
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_owned)
            .unwrap_or_else(|| "Системный диск".to_owned());
        let removable = ["/media", "/run/media", "/mnt"]
            .iter()
            .any(|prefix| mount_point.starts_with(prefix));
        volumes.push(Volume {
            mount_point,
            label,
            filesystem: filesystem.to_owned(),
            removable,
        });
    }
    // Корень файловой системы показывается первым, остальные — по пути.
    volumes.sort_by(|a, b| {
        let a_root = a.mount_point == Path::new("/");
        let b_root = b.mount_point == Path::new("/");
        b_root
            .cmp(&a_root)
            .then_with(|| a.mount_point.cmp(&b.mount_point))
    });
    volumes
}

/// `/proc/mounts` экранирует пробелы и спецсимволы восьмеричными кодами
/// (`\040`), поэтому пути с пробелами нужно раскодировать.
fn unescape_mount_field(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' && index + 4 <= bytes.len() {
            let digits = [bytes[index + 1], bytes[index + 2], bytes[index + 3]];
            if digits.iter().all(|digit| (b'0'..=b'7').contains(digit)) {
                let value = (u16::from(digits[0] - b'0') * 64
                    + u16::from(digits[1] - b'0') * 8
                    + u16::from(digits[2] - b'0')) as u8;
                decoded.push(value);
                index += 4;
                continue;
            }
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// Путь для интерфейса: домашний каталог сокращается до `~`.
pub(crate) fn display_path(path: &Path, home: Option<&Path>) -> String {
    if let Some(home) = home {
        if let Ok(rest) = path.strip_prefix(home) {
            if rest.as_os_str().is_empty() {
                return "~".to_owned();
            }
            return format!("~/{}", rest.display());
        }
    }
    path.display().to_string()
}

/// Папки, в которых реально найдена музыка, с числом треков.
pub(crate) fn folder_groups(tracks: &[Track], limit: usize) -> Vec<(PathBuf, usize)> {
    let mut groups: BTreeMap<PathBuf, usize> = BTreeMap::new();
    for track in tracks {
        if let Some(parent) = track.path.parent() {
            *groups.entry(parent.to_path_buf()).or_insert(0) += 1;
        }
    }
    groups.into_iter().take(limit).collect()
}

/// Частичное пересканирование: записи выбранных корней заменяются свежими,
/// треки остальных корней остаются в медиатеке без повторного чтения тегов.
pub(crate) fn merge_partial_scan(
    existing: Vec<Track>,
    scanned: Vec<Track>,
    roots: &[PathBuf],
) -> Vec<Track> {
    let mut merged: Vec<Track> = existing
        .into_iter()
        .filter(|track| !roots.iter().any(|root| track.path.starts_with(root)))
        .collect();
    let mut seen: HashSet<PathBuf> = merged.iter().map(|track| track.path.clone()).collect();
    for track in scanned {
        if merged.len() >= MAX_SCAN_TRACKS {
            break;
        }
        if seen.insert(track.path.clone()) {
            merged.push(track);
        }
    }
    merged.sort_by(compare_tracks);
    merged
}

#[derive(Debug, Serialize, Deserialize)]
struct CachedLibrary {
    version: u32,
    tracks: Vec<CachedTrack>,
}

#[derive(Debug, Serialize, Deserialize)]
struct CachedTrack {
    path: PathBuf,
    title: String,
    artist: String,
    album: String,
    disc_number: Option<u32>,
    track_number: Option<u32>,
    duration_seconds: u64,
}

impl CachedTrack {
    fn from_track(track: &Track) -> Self {
        Self {
            path: track.path.clone(),
            title: track.title.clone(),
            artist: track.artist.clone(),
            album: track.album.clone(),
            disc_number: track.disc_number,
            track_number: track.track_number,
            duration_seconds: track.duration_seconds,
        }
    }

    fn into_track(self) -> Track {
        Track {
            path: self.path,
            title: self.title,
            artist: self.artist,
            album: self.album,
            disc_number: self.disc_number,
            track_number: self.track_number,
            duration_seconds: self.duration_seconds,
            cover: None,
        }
    }
}

/// Кэш метаданных без обложек: библиотека открывается мгновенно,
/// а обложки подгружаются только для воспроизводимого трека.
pub(crate) fn load_track_cache(path: &Path) -> Vec<Track> {
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    let Ok(cache) = serde_json::from_slice::<CachedLibrary>(&bytes) else {
        return Vec::new();
    };
    if cache.version != CACHE_VERSION {
        return Vec::new();
    }
    cache
        .tracks
        .into_iter()
        .take(MAX_SCAN_TRACKS)
        .map(CachedTrack::into_track)
        .collect()
}

pub(crate) fn write_track_cache(path: &Path, tracks: &[Track]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let cache = CachedLibrary {
        version: CACHE_VERSION,
        tracks: tracks
            .iter()
            .take(MAX_SCAN_TRACKS)
            .map(CachedTrack::from_track)
            .collect(),
    };
    let temporary = path.with_extension("json.tmp");
    fs::write(
        &temporary,
        serde_json::to_vec(&cache).map_err(io::Error::other)?,
    )?;
    fs::rename(temporary, path)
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

    fn track_at(path: &Path, title: &str) -> Track {
        Track {
            path: path.to_path_buf(),
            title: title.to_owned(),
            artist: "Artist".into(),
            album: "Album".into(),
            disc_number: None,
            track_number: None,
            duration_seconds: 0,
            cover: None,
        }
    }

    #[test]
    fn mp3_only_scan_ignores_other_formats() {
        let dir = temp_dir();
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("song.mp3"), b"x").unwrap();
        fs::write(dir.join("Song.MP3"), b"x").unwrap();
        fs::write(dir.join("lossless.flac"), b"x").unwrap();
        let all = scan_roots(&[dir.clone()]);
        assert_eq!(all.tracks.len(), 3);
        let mp3 = scan_roots_with(
            &[dir.clone()],
            ScanOptions { mp3_only: true },
            &AtomicBool::new(false),
            |_| {},
        );
        assert_eq!(mp3.tracks.len(), 2);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn scan_reports_progress_and_skips_hidden_and_system_directories() {
        let dir = temp_dir();
        fs::create_dir_all(dir.join("Альбом с пробелом")).unwrap();
        fs::create_dir_all(dir.join(".hidden")).unwrap();
        fs::create_dir_all(dir.join("lost+found")).unwrap();
        fs::write(dir.join("Альбом с пробелом/Песня.mp3"), b"x").unwrap();
        fs::write(dir.join(".hidden/скрытая.mp3"), b"x").unwrap();
        fs::write(dir.join("lost+found/мусор.mp3"), b"x").unwrap();
        let mut progress = Vec::new();
        let result = scan_roots_with(
            &[dir.clone()],
            ScanOptions::default(),
            &AtomicBool::new(false),
            |update| progress.push(update),
        );
        assert_eq!(result.tracks.len(), 1);
        assert_eq!(result.tracks[0].title, "Песня");
        assert_eq!(result.skipped_directories, 2);
        assert!(!result.cancelled);
        assert!(result.directories >= 2);
        assert!(
            !progress.is_empty(),
            "прогресс должен сообщаться хотя бы раз"
        );
        assert_eq!(progress.last().unwrap().tracks_found, 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cancellation_stops_scan_and_keeps_partial_result_flagged() {
        let dir = temp_dir();
        fs::create_dir_all(&dir).unwrap();
        for index in 0..20 {
            fs::write(dir.join(format!("трек {index}.mp3")), b"x").unwrap();
        }
        let cancel = AtomicBool::new(true);
        let result = scan_roots_with(&[dir.clone()], ScanOptions::default(), &cancel, |_| {});
        assert!(result.cancelled);
        assert!(result.tracks.is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn empty_and_missing_roots_are_reported_without_failing() {
        let dir = temp_dir();
        fs::create_dir_all(dir.join("пусто")).unwrap();
        let result = scan_roots(&[dir.join("пусто"), dir.join("нет-такого-диска")]);
        assert!(result.tracks.is_empty());
        assert_eq!(result.missing_roots, vec![dir.join("нет-такого-диска")]);
        assert_eq!(result.scanned_roots, vec![dir.join("пусто")]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn mount_table_keeps_local_volumes_and_decodes_escaped_paths() {
        let table = "\
/dev/nvme0n1p2 / ext4 rw,relatime 0 0
proc /proc proc rw 0 0
sysfs /sys sysfs rw 0 0
tmpfs /tmp tmpfs rw 0 0
/dev/sda1 /media/user/USB\\040FLASH vfat rw,nosuid 0 0
/dev/sdb1 /run/media/user/Флешка exfat rw 0 0
server:/export /mnt/nfs nfs rw 0 0
//server/share /mnt/share cifs rw 0 0
/dev/mmcblk0p1 /boot/efi vfat rw 0 0
/dev/sr0 /media/user/CD iso9660 ro 0 0
/dev/sda1 /media/user/USB\\040FLASH vfat rw 0 0
";
        let volumes = parse_mounts(table);
        let mounts: Vec<String> = volumes
            .iter()
            .map(|volume| volume.mount_point.display().to_string())
            .collect();
        assert_eq!(
            mounts,
            vec![
                "/".to_owned(),
                "/media/user/CD".to_owned(),
                "/media/user/USB FLASH".to_owned(),
                "/run/media/user/Флешка".to_owned(),
            ]
        );
        assert_eq!(volumes[0].label, "Системный диск");
        assert!(!volumes[0].removable);
        assert!(volumes[2].removable);
        assert_eq!(volumes[2].filesystem, "vfat");
        assert_eq!(volumes[3].label, "Флешка");
    }

    #[test]
    fn track_cache_round_trips_metadata_without_covers() {
        let dir = temp_dir();
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("library-cache.json");
        let tracks = vec![
            Track {
                path: PathBuf::from("/media/user/Флешка/Песня 1.mp3"),
                title: "Песня 1".into(),
                artist: "Исполнитель".into(),
                album: "Альбом".into(),
                disc_number: Some(1),
                track_number: Some(4),
                duration_seconds: 214,
                cover: Some(Arc::from(vec![1_u8, 2, 3].as_slice())),
            },
            Track {
                path: PathBuf::from("/music/plain.mp3"),
                title: "plain".into(),
                artist: "Исполнитель не указан".into(),
                album: "Альбом не указан".into(),
                disc_number: None,
                track_number: None,
                duration_seconds: 0,
                cover: None,
            },
        ];
        write_track_cache(&path, &tracks).unwrap();
        let loaded = load_track_cache(&path);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].path, tracks[0].path);
        assert_eq!(loaded[0].title, "Песня 1");
        assert_eq!(loaded[0].duration_seconds, 214);
        assert!(loaded[0].cover.is_none(), "обложки в кэш не пишутся");
        assert!(!path.with_extension("json.tmp").exists());

        fs::write(&path, b"not json").unwrap();
        assert!(load_track_cache(&path).is_empty());
        fs::write(
            &path,
            format!(r#"{{"version":{},"tracks":[]}}"#, CACHE_VERSION + 1),
        )
        .unwrap();
        assert!(
            load_track_cache(&path).is_empty(),
            "чужая версия кэша игнорируется"
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn partial_rescan_replaces_only_selected_roots() {
        let usb = PathBuf::from("/run/media/user/USB");
        let home = PathBuf::from("/home/user/Music");
        let existing = vec![
            track_at(&usb.join("старое.mp3"), "старое"),
            track_at(&home.join("домашнее.mp3"), "домашнее"),
        ];
        let scanned = vec![track_at(&usb.join("новое.mp3"), "новое")];
        let merged = merge_partial_scan(existing, scanned, std::slice::from_ref(&usb));
        let paths: Vec<PathBuf> = merged.into_iter().map(|track| track.path).collect();
        assert!(paths.contains(&home.join("домашнее.mp3")));
        assert!(paths.contains(&usb.join("новое.mp3")));
        assert!(!paths.contains(&usb.join("старое.mp3")));
    }

    #[test]
    fn folder_groups_and_display_path_help_the_folder_view() {
        let tracks = vec![
            track_at(Path::new("/home/user/Music/Rock/a.mp3"), "a"),
            track_at(Path::new("/home/user/Music/Rock/b.mp3"), "b"),
            track_at(Path::new("/home/user/Music/Jazz/c.mp3"), "c"),
        ];
        let groups = folder_groups(&tracks, 10);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0], (PathBuf::from("/home/user/Music/Jazz"), 1));
        assert_eq!(groups[1], (PathBuf::from("/home/user/Music/Rock"), 2));
        assert_eq!(
            display_path(
                Path::new("/home/user/Music/Rock"),
                Some(Path::new("/home/user"))
            ),
            "~/Music/Rock"
        );
        assert_eq!(
            display_path(
                Path::new("/run/media/user/USB"),
                Some(Path::new("/home/user"))
            ),
            "/run/media/user/USB"
        );
        assert_eq!(
            display_path(Path::new("/home/user"), Some(Path::new("/home/user"))),
            "~"
        );
    }
}
