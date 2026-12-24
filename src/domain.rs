use crate::eq::EqSettings;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

pub(crate) const DEFAULT_VOLUME: f64 = 0.35;
pub(crate) const MAX_PLAYLIST_TRACKS: usize = 30_000;
const MAX_M3U_BYTES: u64 = 5 * 1024 * 1024;

pub(crate) fn settings_file_path(config_dir: Option<PathBuf>) -> PathBuf {
    config_dir
        .unwrap_or_else(|| PathBuf::from("."))
        .join("nexoramusic")
        .join("settings.json")
}

/// Кэш медиатеки лежит рядом с настройками и позволяет показать
/// библиотеку сразу при запуске, не дожидаясь сканирования дисков.
pub(crate) fn library_cache_file_path(config_dir: Option<PathBuf>) -> PathBuf {
    config_dir
        .unwrap_or_else(|| PathBuf::from("."))
        .join("nexoramusic")
        .join("library-cache.json")
}

pub(crate) fn bounded_seek_seconds(requested: u64, duration: u64) -> u64 {
    if duration == 0 {
        requested
    } else {
        requested.min(duration)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlaybackState {
    Stopped,
    Playing,
    Paused,
    Error,
}
impl PlaybackState {
    pub(crate) fn apply_play_result<E>(&mut self, result: Result<(), E>) {
        *self = if result.is_ok() {
            Self::Playing
        } else {
            Self::Error
        };
    }

    pub(crate) fn apply_pause_result<E>(&mut self, result: Result<(), E>) {
        *self = if result.is_ok() {
            Self::Paused
        } else {
            Self::Error
        };
    }

    pub(crate) fn stop(&mut self) {
        *self = Self::Stopped;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum RepeatMode {
    Off,
    All,
    One,
}
impl Default for RepeatMode {
    fn default() -> Self {
        Self::Off
    }
}
impl RepeatMode {
    pub(crate) fn next(self) -> Self {
        match self {
            Self::Off => Self::All,
            Self::All => Self::One,
            Self::One => Self::Off,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Off => "Повтор: выкл.",
            Self::All => "Повтор: всё",
            Self::One => "Повтор: трек",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Playlist {
    pub(crate) name: String,
    pub(crate) tracks: Vec<PathBuf>,
}
impl Playlist {
    pub(crate) fn add_paths(&mut self, paths: impl IntoIterator<Item = PathBuf>) -> usize {
        let before = self.tracks.len();
        for path in paths {
            if !self.tracks.contains(&path) && self.tracks.len() < MAX_PLAYLIST_TRACKS {
                self.tracks.push(path);
            }
        }
        self.tracks.len() - before
    }

    pub(crate) fn remove_path(&mut self, path: &Path) -> bool {
        if let Some(index) = self.tracks.iter().position(|p| p.as_path() == path) {
            self.tracks.remove(index);
            true
        } else {
            false
        }
    }

    pub(crate) fn move_path(&mut self, from: &Path, to: &Path) -> bool {
        let Some(from) = self.tracks.iter().position(|p| p.as_path() == from) else {
            return false;
        };
        let Some(to) = self.tracks.iter().position(|p| p.as_path() == to) else {
            return false;
        };
        self.tracks.swap(from, to);
        true
    }
}

/// Imports standard UTF-8 M3U playlists as references to existing local paths.
/// Relative entries are resolved against the playlist file's parent directory.
pub(crate) fn read_m3u(path: &Path) -> io::Result<Vec<PathBuf>> {
    let metadata = fs::metadata(path)?;
    if metadata.len() > MAX_M3U_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Файл плейлиста превышает допустимый размер 5 МиБ",
        ));
    }
    let mut file = fs::File::open(path)?;
    let mut contents = String::with_capacity(metadata.len() as usize);
    file.read_to_string(&mut contents)?;
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(&contents);
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut tracks = Vec::new();
    let mut seen = HashSet::new();

    for line in contents.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if tracks.len() >= MAX_PLAYLIST_TRACKS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "В плейлисте больше 30 000 записей",
            ));
        }
        if line.contains("://") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Сетевые записи в плейлистах не поддерживаются",
            ));
        }
        let entry = PathBuf::from(line);
        let resolved = if entry.is_absolute() {
            entry
        } else {
            parent.join(entry)
        };
        if seen.insert(resolved.clone()) {
            tracks.push(resolved);
        }
    }
    Ok(tracks)
}

/// Writes a UTF-8 extended M3U using original media paths; source files are never copied.
/// The temporary file and final rename keep an existing export intact on write failure.
pub(crate) fn write_m3u(path: &Path, tracks: &[PathBuf]) -> io::Result<()> {
    let extension = path.extension().and_then(|extension| extension.to_str());
    if !extension.is_some_and(|extension| {
        extension.eq_ignore_ascii_case("m3u") || extension.eq_ignore_ascii_case("m3u8")
    }) || tracks.iter().any(|track| track == path)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Экспорт разрешён только в отдельный файл M3U/M3U8, не поверх исходного трека",
        ));
    }
    if tracks.len() > MAX_PLAYLIST_TRACKS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Нельзя экспортировать больше 30 000 треков",
        ));
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("playlist.m3u");
    let temporary = path.with_file_name(format!(
        ".{file_name}.nexoramusic-{}.tmp",
        std::process::id()
    ));
    let result = (|| {
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        writeln!(output, "#EXTM3U")?;
        for track in tracks {
            writeln!(output, "{}", track.display())?;
        }
        output.sync_all()?;
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Settings {
    pub(crate) volume: f64,
    pub(crate) repeat: RepeatMode,
    pub(crate) shuffle: bool,
    pub(crate) playlists: Vec<Playlist>,
    pub(crate) recent: Vec<PathBuf>,
    pub(crate) music_folders: Vec<PathBuf>,
    /// Корни, которые временно исключены из индекса без удаления из списка.
    pub(crate) disabled_folders: Vec<PathBuf>,
    pub(crate) indexed_paths: Vec<PathBuf>,
    pub(crate) missing_paths: Vec<PathBuf>,
    /// Ограничить сканирование файлами .mp3.
    pub(crate) mp3_only: bool,
    pub(crate) eq: EqSettings,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            volume: DEFAULT_VOLUME,
            repeat: RepeatMode::Off,
            shuffle: false,
            playlists: vec![],
            recent: vec![],
            music_folders: vec![],
            disabled_folders: vec![],
            indexed_paths: vec![],
            missing_paths: vec![],
            mp3_only: false,
            eq: EqSettings::default(),
        }
    }
}
impl Settings {
    pub(crate) fn load(path: &Path) -> Self {
        let mut settings: Self = fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        settings.sanitize();
        settings
    }

    /// Отбрасывает дубликаты корней и приводит значения к безопасным
    /// диапазонам. Битый или самодельный JSON не должен ломать плеер.
    pub(crate) fn sanitize(&mut self) {
        self.volume = if self.volume.is_finite() {
            self.volume.clamp(0.0, 1.0)
        } else {
            DEFAULT_VOLUME
        };
        dedupe_paths(&mut self.music_folders);
        dedupe_paths(&mut self.disabled_folders);
        self.eq = self.eq.clone().sanitized();
    }

    /// Корни, участвующие в сканировании, в стабильном порядке.
    pub(crate) fn enabled_music_folders(&self) -> Vec<PathBuf> {
        self.music_folders
            .iter()
            .filter(|folder| !self.disabled_folders.contains(folder))
            .cloned()
            .collect()
    }

    pub(crate) fn is_folder_enabled(&self, folder: &Path) -> bool {
        self.music_folders.iter().any(|root| root == folder)
            && !self.disabled_folders.iter().any(|root| root == folder)
    }

    pub(crate) fn add_music_folders(
        &mut self,
        folders: impl IntoIterator<Item = PathBuf>,
    ) -> usize {
        let before = self.music_folders.len();
        for folder in folders {
            if !self.music_folders.contains(&folder) {
                self.music_folders.push(folder);
            }
        }
        self.music_folders.sort();
        self.music_folders.len() - before
    }

    /// Удаляет корень из медиатеки. Файлы на диске не затрагиваются.
    pub(crate) fn remove_music_folder(&mut self, folder: &Path) -> bool {
        let before = self.music_folders.len();
        self.music_folders.retain(|root| root != folder);
        self.disabled_folders.retain(|root| root != folder);
        self.music_folders.len() != before
    }

    pub(crate) fn set_folder_enabled(&mut self, folder: &Path, enabled: bool) {
        if enabled {
            self.disabled_folders.retain(|root| root != folder);
        } else if !self.disabled_folders.iter().any(|root| root == folder) {
            self.disabled_folders.push(folder.to_path_buf());
        }
    }

    pub(crate) fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let temporary = path.with_extension("json.tmp");
        fs::write(
            &temporary,
            serde_json::to_vec_pretty(self).map_err(io::Error::other)?,
        )?;
        fs::rename(temporary, path)
    }
}

fn dedupe_paths(paths: &mut Vec<PathBuf>) {
    let mut seen = HashSet::new();
    paths.retain(|path| seen.insert(path.clone()));
}

#[derive(Debug, Clone)]
pub(crate) struct Queue {
    pub(crate) tracks: Vec<PathBuf>,
    pub(crate) current: Option<usize>,
    shuffle_seen: Vec<usize>,
    playback_history: Vec<PathBuf>,
    history_cursor: Option<usize>,
}
impl Queue {
    pub(crate) fn new() -> Self {
        Self {
            tracks: vec![],
            current: None,
            shuffle_seen: vec![],
            playback_history: vec![],
            history_cursor: None,
        }
    }

    pub(crate) fn append(&mut self, paths: impl IntoIterator<Item = PathBuf>) -> usize {
        let before = self.tracks.len();
        for path in paths {
            if !self.tracks.contains(&path) && self.tracks.len() < MAX_PLAYLIST_TRACKS {
                self.tracks.push(path);
            }
        }
        self.tracks.len() - before
    }

    pub(crate) fn select(&mut self, index: usize) -> Option<PathBuf> {
        let path = self.tracks.get(index)?.clone();
        self.current = Some(index);
        if self
            .history_cursor
            .and_then(|cursor| self.playback_history.get(cursor))
            != Some(&path)
        {
            if let Some(cursor) = self.history_cursor {
                self.playback_history.truncate(cursor + 1);
            }
            self.playback_history.push(path.clone());
            self.history_cursor = Some(self.playback_history.len() - 1);
        }
        Some(path)
    }

    pub(crate) fn previous_played(&mut self) -> Option<PathBuf> {
        let cursor = self.history_cursor?;
        if cursor == 0 {
            return None;
        }
        let previous_cursor = cursor - 1;
        let path = self.playback_history.get(previous_cursor)?.clone();
        let index = self.tracks.iter().position(|track| track == &path)?;
        self.history_cursor = Some(previous_cursor);
        self.current = Some(index);
        Some(path)
    }

    pub(crate) fn remove(&mut self, index: usize) -> Option<PathBuf> {
        let removed = self.tracks.get(index)?.clone();
        self.shuffle_seen.retain(|seen| *seen != index);
        for seen in &mut self.shuffle_seen {
            if *seen > index {
                *seen -= 1;
            }
        }
        if let Some(cursor) = self.history_cursor {
            let retained_through_cursor = self.playback_history[..=cursor]
                .iter()
                .filter(|path| *path != &removed)
                .count();
            self.playback_history.retain(|path| path != &removed);
            self.history_cursor = retained_through_cursor
                .checked_sub(1)
                .map(|cursor| cursor.min(self.playback_history.len().saturating_sub(1)));
        }
        if self.current == Some(index) {
            self.current = None;
        } else if self.current.is_some_and(|current| current > index) {
            self.current = self.current.map(|current| current - 1);
        }
        self.tracks.remove(index);
        Some(removed)
    }

    pub(crate) fn clear(&mut self) {
        self.tracks.clear();
        self.current = None;
        self.shuffle_seen.clear();
        self.playback_history.clear();
        self.history_cursor = None;
    }

    pub(crate) fn move_item(&mut self, from: usize, to: usize) -> bool {
        if from >= self.tracks.len() || to >= self.tracks.len() {
            return false;
        }
        self.tracks.swap(from, to);
        self.shuffle_seen.clear();
        if let Some(current) = self.current {
            self.shuffle_seen.push(if current == from {
                to
            } else if current == to {
                from
            } else {
                current
            });
        }
        if self.current == Some(from) {
            self.current = Some(to);
        } else if self.current == Some(to) {
            self.current = Some(from);
        }
        true
    }

    pub(crate) fn step(&mut self, direction: isize, repeat: RepeatMode) -> Option<PathBuf> {
        if self.tracks.is_empty() {
            return None;
        }
        if self.current.is_none() {
            return if direction > 0 { self.select(0) } else { None };
        }
        let old = self.current?;
        let next = old as isize + direction;
        let index = if (0..self.tracks.len() as isize).contains(&next) {
            next as usize
        } else if repeat == RepeatMode::All {
            if direction > 0 {
                0
            } else {
                self.tracks.len() - 1
            }
        } else {
            return None;
        };
        self.select(index)
    }

    /// `choice` is injectable so shuffle order and repeat behavior stay testable.
    pub(crate) fn step_shuffled(&mut self, choice: usize, repeat_all: bool) -> Option<PathBuf> {
        let len = self.tracks.len();
        if len == 0 {
            return None;
        }
        if let Some(next_cursor) = self
            .history_cursor
            .filter(|cursor| cursor + 1 < self.playback_history.len())
            .map(|cursor| cursor + 1)
        {
            let path = self.playback_history[next_cursor].clone();
            if let Some(index) = self.tracks.iter().position(|track| track == &path) {
                self.current = Some(index);
                self.history_cursor = Some(next_cursor);
                return Some(path);
            }
        }
        let Some(current) = self.current else {
            let path = self.select(choice % len)?;
            self.shuffle_seen = vec![self.current?];
            return Some(path);
        };
        if self.shuffle_seen.last() != Some(&current) {
            self.shuffle_seen.clear();
            self.shuffle_seen.push(current);
        }
        let mut candidates: Vec<usize> = (0..len)
            .filter(|index| !self.shuffle_seen.contains(index))
            .collect();
        if candidates.is_empty() {
            if !repeat_all {
                return None;
            }
            if len == 1 {
                return self.select(current);
            }
            self.shuffle_seen.clear();
            self.shuffle_seen.push(current);
            candidates = (0..len).filter(|index| *index != current).collect();
        }
        let index = candidates[choice % candidates.len()];
        let path = self.select(index)?;
        self.shuffle_seen.push(index);
        Some(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir() -> PathBuf {
        std::env::temp_dir().join(format!(
            "nexoramusic-domain-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    #[test]
    fn mocked_backend_transitions_play_pause_stop_and_errors() {
        struct MockBackend {
            next_result: Result<(), ()>,
        }
        impl MockBackend {
            fn play(&self, state: &mut PlaybackState) {
                state.apply_play_result(self.next_result);
            }
            fn pause(&self, state: &mut PlaybackState) {
                state.apply_pause_result(self.next_result);
            }
        }
        let mut state = PlaybackState::Stopped;
        MockBackend {
            next_result: Ok(()),
        }
        .play(&mut state);
        assert_eq!(state, PlaybackState::Playing);
        MockBackend {
            next_result: Ok(()),
        }
        .pause(&mut state);
        assert_eq!(state, PlaybackState::Paused);
        MockBackend {
            next_result: Err(()),
        }
        .pause(&mut state);
        assert_eq!(state, PlaybackState::Error);
        MockBackend {
            next_result: Err(()),
        }
        .play(&mut state);
        assert_eq!(state, PlaybackState::Error);
        MockBackend {
            next_result: Ok(()),
        }
        .play(&mut state);
        assert_eq!(state, PlaybackState::Playing);
        state.stop();
        assert_eq!(state, PlaybackState::Stopped);
    }

    #[test]
    fn repeat_cycles_through_all_modes() {
        assert_eq!(RepeatMode::Off.next(), RepeatMode::All);
        assert_eq!(RepeatMode::All.next(), RepeatMode::One);
        assert_eq!(RepeatMode::One.next(), RepeatMode::Off);
    }

    #[test]
    fn shuffle_does_not_repeat_current_track() {
        let paths = ["a.mp3", "b.mp3", "c.mp3"].map(PathBuf::from);
        let mut queue = Queue::new();
        queue.append(paths.clone());
        queue.select(1);
        assert_eq!(queue.step_shuffled(0, false), Some(paths[0].clone()));
        queue.select(1);
        assert_eq!(queue.step_shuffled(1, false), Some(paths[2].clone()));
        assert_eq!(queue.current, Some(2));
    }

    #[test]
    fn shuffle_visits_each_track_once_before_stopping_or_repeating_cycle() {
        let paths = ["a.mp3", "b.mp3", "c.mp3"].map(PathBuf::from);
        let mut queue = Queue::new();
        queue.append(paths.clone());
        queue.select(0);
        let second = queue.step_shuffled(0, false).unwrap();
        let third = queue.step_shuffled(0, false).unwrap();
        assert_ne!(second, paths[0]);
        assert_ne!(third, paths[0]);
        assert_ne!(second, third);
        assert_eq!(queue.step_shuffled(0, false), None);
        let wrapped = queue.step_shuffled(0, true).unwrap();
        assert_ne!(wrapped, third);
    }

    #[test]
    fn shuffle_previous_uses_real_play_history_and_forward_replays_it() {
        let paths = ["a.mp3", "b.mp3", "c.mp3"].map(PathBuf::from);
        let mut queue = Queue::new();
        queue.append(paths.clone());
        queue.select(0);
        let second = queue.step_shuffled(0, false).unwrap();
        let third = queue.step_shuffled(0, false).unwrap();
        assert_eq!(queue.previous_played(), Some(second.clone()));
        assert_eq!(queue.previous_played(), Some(paths[0].clone()));
        assert_eq!(queue.step_shuffled(0, false), Some(second));
        assert_eq!(queue.current, Some(1));
        assert_ne!(third, paths[0]);
    }

    #[test]
    fn clear_queue_never_touches_files_and_resets_current() {
        let mut queue = Queue::new();
        queue.append([PathBuf::from("/music/track.flac")]);
        queue.select(0);
        queue.clear();
        assert!(queue.tracks.is_empty());
        assert_eq!(queue.current, None);
    }

    #[test]
    fn seek_clamps_to_duration_but_keeps_requests_for_unknown_duration() {
        assert_eq!(bounded_seek_seconds(12, 10), 10);
        assert_eq!(bounded_seek_seconds(4, 10), 4);
        assert_eq!(bounded_seek_seconds(0, 10), 0);
        assert_eq!(bounded_seek_seconds(u64::MAX, 10), 10);
        assert_eq!(bounded_seek_seconds(12, 0), 12);
    }

    #[test]
    fn config_path_uses_xdg_config_directory_and_safe_fallback() {
        assert_eq!(
            settings_file_path(Some(PathBuf::from("/tmp/test-config"))),
            PathBuf::from("/tmp/test-config/nexoramusic/settings.json")
        );
        assert_eq!(
            settings_file_path(None),
            PathBuf::from("./nexoramusic/settings.json")
        );
    }

    #[test]
    fn m3u_import_resolves_relative_paths_and_deduplicates_without_network() {
        let dir = temp_dir();
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("list.m3u");
        fs::write(
            &file,
            "#EXTM3U\n#EXTINF:90,Title\nмузыка/трек.flac\nмузыка/трек.flac\n",
        )
        .unwrap();
        let tracks = read_m3u(&file).unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0], dir.join("музыка/трек.flac"));
        fs::write(&file, "https://example.invalid/track.mp3\n").unwrap();
        assert_eq!(
            read_m3u(&file).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cache_path_lives_next_to_settings() {
        assert_eq!(
            library_cache_file_path(Some(PathBuf::from("/tmp/test-config"))),
            PathBuf::from("/tmp/test-config/nexoramusic/library-cache.json")
        );
    }

    #[test]
    fn old_settings_files_load_with_equalizer_bypassed() {
        let dir = temp_dir();
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let legacy = r#"{"volume":0.5,"music_folders":["/music/Русский путь"]}"#;
        fs::write(&path, legacy.as_bytes()).unwrap();
        let settings = Settings::load(&path);
        assert_eq!(settings.volume, 0.5);
        assert!(
            !settings.eq.enabled,
            "эквалайзер должен остаться выключенным"
        );
        assert!(settings.eq.curve().is_flat());
        assert!(!settings.mp3_only);
        assert!(settings.disabled_folders.is_empty());
        assert_eq!(settings.music_folders.len(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn folder_management_dedupes_disables_and_removes_sources() {
        let home = PathBuf::from("/home/user/Музыка с пробелами");
        let usb = PathBuf::from("/run/media/user/Флешка");
        let mut settings = Settings::default();
        assert_eq!(
            settings.add_music_folders([home.clone(), usb.clone(), home.clone()]),
            2
        );
        assert_eq!(
            settings.enabled_music_folders(),
            vec![home.clone(), usb.clone()]
        );
        settings.set_folder_enabled(&usb, false);
        assert_eq!(settings.enabled_music_folders(), vec![home.clone()]);
        assert!(!settings.is_folder_enabled(&usb));
        settings.set_folder_enabled(&usb, true);
        assert_eq!(settings.enabled_music_folders().len(), 2);
        assert!(settings.remove_music_folder(&usb));
        assert!(!settings.remove_music_folder(&usb));
        assert!(settings.disabled_folders.is_empty());
    }

    #[test]
    fn broken_volume_and_duplicate_roots_are_sanitized_on_load() {
        let dir = temp_dir();
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        fs::write(
            &path,
            br#"{"volume":7.5,"music_folders":["/a","/a"],"disabled_folders":["/a"],"eq":{"enabled":true,"slots":[{"preamp_db":999},{"bands":[100,0,0,0,0,0,0,0,0,0]}]}}"#,
        )
        .unwrap();
        let settings = Settings::load(&path);
        assert_eq!(settings.volume, 1.0);
        assert_eq!(settings.music_folders, vec![PathBuf::from("/a")]);
        assert!(settings.eq.enabled);
        assert_eq!(settings.eq.slots[0].preamp_db, crate::eq::MAX_PREAMP_DB);
        assert_eq!(settings.eq.slots[1].bands[0], crate::eq::MAX_GAIN_DB);
        assert!(settings.enabled_music_folders().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn m3u_export_round_trip_preserves_unicode_paths_and_original_files() {
        let dir = temp_dir();
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("избранное.m3u");
        let tracks = vec![
            PathBuf::from("/music/песня 1.flac"),
            PathBuf::from("/music/песня 2.mp3"),
        ];
        let source_audio = dir.join("исходный трек.flac");
        fs::write(&source_audio, b"original audio bytes").unwrap();
        let mut tracks = tracks;
        tracks.push(source_audio.clone());
        write_m3u(&path, &tracks).unwrap();
        assert_eq!(fs::read(&source_audio).unwrap(), b"original audio bytes");
        assert_eq!(
            write_m3u(&source_audio, &tracks).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(read_m3u(&path).unwrap(), tracks);
        assert_eq!(
            fs::read_to_string(&path).unwrap().lines().next(),
            Some("#EXTM3U")
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
