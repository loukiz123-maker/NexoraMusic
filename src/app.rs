use crate::audio::{self, AudioEngine, EqSupport};
use crate::domain::{self, PlaybackState, Playlist, Queue, RepeatMode, Settings, DEFAULT_VOLUME};
use crate::eq;
use crate::library::{self, scan_roots_with, ScanOptions, ScanProgress, ScanResult, Track};
use crate::ui::{self, EqWidgets, ScanWidgets};
use gio::prelude::*;
use gst::prelude::*;
use gtk::prelude::*;
#[cfg(test)]
use std::fs;
use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
    time::{Duration, Instant},
};

const APP_ID: &str = "org.nexora.Music";
const MAX_VISIBLE_ROWS: usize = 1000;
/// Шаг перемотки стрелками в секундах.
const SEEK_STEP_SECONDS: i64 = 5;
/// Задержка записи настроек после последнего движения ползунка.
const SETTINGS_FLUSH_DELAY: Duration = Duration::from_millis(600);
/// Сколько держать индикатор CLIP после перегрузки.
const CLIP_HOLD: Duration = Duration::from_millis(1200);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LibraryPage {
    Queue,
    Tracks,
    Artists,
    Albums,
    Folders,
    Playlists,
    PlaylistTracks,
    NowPlaying,
    Missing,
    Equalizer,
}
#[derive(Debug, Clone, Copy)]
enum SortMode {
    Title,
    Artist,
    Album,
}
#[derive(Debug, Clone, PartialEq, Eq)]
enum GroupAction {
    Artist(String),
    Album {
        album: String,
        artist: String,
    },
    Folder(PathBuf),
    /// Корень сканирования (источник) из настроек.
    Source(PathBuf),
    Playlist(String),
}

/// События фонового сканирования: прогресс для индикатора и итог.
#[derive(Debug)]
enum ScanEvent {
    Progress(ScanProgress),
    Done(Box<ScanResult>),
}

struct Player {
    audio: AudioEngine,
    queue: Queue,
    playback_state: PlaybackState,
    library: Vec<Track>,
    page: LibraryPage,
    sort: SortMode,
    filter: Option<GroupAction>,
    selected_playlist: Option<String>,
    selected_row: Rc<Cell<Option<usize>>>,
    selected_group: Rc<Cell<Option<usize>>>,
    visible_paths: Vec<PathBuf>,
    group_actions: Vec<GroupAction>,
    row_count: usize,
    metadata_tx: mpsc::Sender<Track>,
    metadata_rx: Receiver<Track>,
    metadata_pending: HashSet<PathBuf>,
    scan_rx: Option<Receiver<ScanEvent>>,
    scan_job: Option<Arc<AtomicBool>>,
    scan_roots: Option<Vec<PathBuf>>,
    scan_full: bool,
    scan_pending: Option<(Vec<PathBuf>, bool)>,
    scan_request: Option<(Vec<PathBuf>, bool)>,
    scan_progress: ScanProgress,
    cache_path: PathBuf,
    home: Option<PathBuf>,
    settings_dirty_at: Option<Instant>,
    eq_controls_updating: Rc<Cell<bool>>,
    updating_toggles: Rc<Cell<bool>>,
    eq_support: EqSupport,
    peak_db: Option<f64>,
    clip_until: Option<Instant>,
    settings: Settings,
    settings_path: PathBuf,
    stack: gtk::Stack,
    play_button: gtk::Button,
    track_title: gtk::Label,
    track_artist: gtk::Label,
    status: gtk::Label,
    time_label: gtk::Label,
    seek: gtk::Scale,
    list: gtk::ListBox,
    scroll: gtk::ScrolledWindow,
    actions_container: gtk::Box,
    nav_buttons: Vec<(LibraryPage, gtk::Button)>,
    create_playlist_control: gtk::Button,
    rename_playlist_control: gtk::Button,
    delete_playlist_control: gtk::Button,
    add_playlist_tracks_control: gtk::Button,
    move_up_control: gtk::Button,
    move_down_control: gtk::Button,
    remove_track_control: gtk::Button,
    search: gtk::SearchEntry,
    sort_control: gtk::DropDown,
    volume_control: gtk::Scale,
    shuffle_control: gtk::ToggleButton,
    repeat_control: gtk::Button,
    mute_control: gtk::ToggleButton,
    cover_image: gtk::Picture,
    cover_fallback: gtk::Label,
    now_picture: gtk::Picture,
    heading: gtk::Label,
    updating_seek: Rc<Cell<bool>>,
    updating_shuffle: Rc<Cell<bool>>,
    eq: EqWidgets,
    scan_ui: ScanWidgets,
    track_menu: gtk::PopoverMenu,
    group_menu: gtk::PopoverMenu,
    muted: bool,
    closed: bool,
}
impl Player {
    fn save(&self) {
        if let Err(e) = self.settings.save(&self.settings_path) {
            self.set_status(&format!("Не удалось сохранить настройки: {e}"));
        }
    }
    fn set_status(&self, text: &str) {
        self.status.set_text(text);
    }

    fn mark_settings_dirty(&mut self) {
        self.settings_dirty_at = Some(Instant::now());
    }

    /// Ползунки не пишут файл на каждое движение: запись происходит,
    /// когда пользователь на секунду отпустил настройку.
    fn flush_dirty_settings(&mut self) {
        let Some(changed_at) = self.settings_dirty_at else {
            return;
        };
        if changed_at.elapsed() < SETTINGS_FLUSH_DELAY {
            return;
        }
        self.settings_dirty_at = None;
        self.save();
    }

    /// Кэш медиатеки пишется в фоне и не блокирует интерфейс.
    fn save_library_cache(&self) {
        let tracks = self.library.clone();
        let path = self.cache_path.clone();
        std::thread::spawn(move || {
            if let Err(error) = library::write_track_cache(&path, &tracks) {
                eprintln!("NexoraMusic: не удалось сохранить кэш медиатеки: {error}");
            }
        });
    }

    fn display_folder(&self, path: &Path) -> String {
        library::display_path(path, self.home.as_deref())
    }

    fn apply_eq(&mut self) {
        let curve = self.settings.eq.curve().clone();
        if !self.settings.eq.enabled {
            self.audio.clear_eq();
            self.peak_db = None;
            self.update_eq_status();
            return;
        }
        if let Err(error) = self.audio.set_eq(&curve) {
            self.settings.eq.enabled = false;
            self.audio.clear_eq();
            self.eq_controls_updating.set(true);
            self.eq.toggle.set_active(false);
            self.eq_controls_updating.set(false);
            self.eq.engine_label.set_text(&error);
            self.update_eq_status();
            self.set_status(&format!("Эквалайзер остался выключенным: {error}"));
            self.mark_settings_dirty();
            return;
        }
        self.update_eq_status();
    }

    fn update_eq_status(&self) {
        let enabled = self.settings.eq.enabled && self.audio.eq_active();
        self.eq.state_label.set_text(if enabled {
            "DSP включён"
        } else {
            "DSP выключен · bypass"
        });
        if enabled {
            self.eq.state_label.add_css_class("eq-state-on");
            let curve = self.settings.eq.curve();
            let limiter = if curve.limiter {
                "лимитер включён"
            } else {
                "лимитер выключен"
            };
            self.eq.headroom.set_text(&format!(
                "Запас до 0 dBFS: {:.1} дБ · {limiter}",
                curve.headroom_db()
            ));
            self.eq.headroom.remove_css_class("eq-warn");
            if curve.clipping_risk() && !curve.limiter {
                self.eq.headroom.add_css_class("eq-warn");
            }
        } else {
            self.eq.state_label.remove_css_class("eq-state-on");
            self.eq
                .headroom
                .set_text("Bypass: звук идёт напрямую, DSP не подключён");
            self.eq.headroom.remove_css_class("eq-warn");
            self.eq.meter.set_value(0.0);
            self.eq.peak.set_text("Пик: —");
            self.eq.clip.set_visible(false);
        }
    }

    /// Переносит настройки в виджеты, не вызывая обработчики изменения.
    fn sync_eq_controls(&mut self) {
        let settings = self.settings.eq.clone();
        let curve = settings.curve().clone();
        self.eq_controls_updating.set(true);
        self.eq.toggle.set_active(settings.enabled);
        self.eq.slot_a.set_active(settings.active_slot == 0);
        self.eq.slot_b.set_active(settings.active_slot == 1);
        for (index, scale) in self.eq.band_scales.iter().enumerate() {
            scale.set_value(curve.bands[index]);
        }
        for (index, label) in self.eq.band_values.iter().enumerate() {
            label.set_text(&eq::format_db(curve.bands[index]));
        }
        self.eq.preamp.set_value(curve.preamp_db);
        self.eq
            .preamp_value
            .set_text(&format!("{} дБ", eq::format_db(curve.preamp_db)));
        self.eq.q_scale.set_value(curve.q);
        self.eq.q_value.set_text(&format!("{:.2}", curve.q));
        self.eq.limiter.set_active(curve.limiter);
        self.eq
            .limiter_threshold
            .set_value(curve.limiter_threshold_db);
        self.eq
            .limiter_value
            .set_text(&format!("{} дБ", eq::format_db(curve.limiter_threshold_db)));
        self.eq
            .limiter_threshold
            .set_sensitive(self.eq_support.limiter && curve.limiter);
        self.eq_controls_updating.set(false);
        self.update_eq_status();
    }

    /// Читает виджеты в активный слот A/B и сразу применяет кривую к движку.
    fn read_eq_controls(&mut self) {
        let mut bands = [0.0; eq::BAND_COUNT];
        for (index, scale) in self.eq.band_scales.iter().enumerate() {
            bands[index] = round_half(scale.value());
        }
        let preamp_db = round_half(self.eq.preamp.value());
        let q = (self.eq.q_scale.value() * 10.0).round() / 10.0;
        let limiter = self.eq.limiter.is_active();
        let limiter_threshold_db = round_half(self.eq.limiter_threshold.value());
        {
            let curve = self.settings.eq.curve_mut();
            curve.bands = bands;
            curve.preamp_db = preamp_db;
            curve.q = q;
            curve.limiter = limiter;
            curve.limiter_threshold_db = limiter_threshold_db;
        }
        for (index, label) in self.eq.band_values.iter().enumerate() {
            label.set_text(&eq::format_db(bands[index]));
        }
        self.eq
            .preamp_value
            .set_text(&format!("{} дБ", eq::format_db(preamp_db)));
        self.eq.q_value.set_text(&format!("{q:.2}"));
        self.eq
            .limiter_value
            .set_text(&format!("{} дБ", eq::format_db(limiter_threshold_db)));
        self.eq
            .limiter_threshold
            .set_sensitive(self.eq_support.limiter && limiter);
        self.apply_eq();
        self.mark_settings_dirty();
    }

    fn set_eq_enabled(&mut self, enabled: bool) {
        if enabled && !self.eq_support.engine_available() {
            self.settings.eq.enabled = false;
            self.eq_controls_updating.set(true);
            self.eq.toggle.set_active(false);
            self.eq_controls_updating.set(false);
            self.update_eq_status();
            self.set_status(
                "DSP-эквалайзер недоступен: установите пакет gst-plugins-good (плагин audiofx)",
            );
            return;
        }
        self.settings.eq.enabled = enabled;
        self.apply_eq();
        self.save();
        self.set_status(if enabled {
            "Эквалайзер включён: DSP подключён к выводу"
        } else {
            "Эквалайзер выключен: bypass без потери настроек"
        });
    }

    fn switch_eq_slot(&mut self, slot: u8) {
        if self.settings.eq.active_slot == slot {
            return;
        }
        self.settings.eq.active_slot = slot;
        self.sync_eq_controls();
        self.apply_eq();
        self.save();
        self.set_status(if slot == 0 {
            "Эквалайзер: слот A"
        } else {
            "Эквалайзер: слот B"
        });
    }

    fn apply_eq_preset(&mut self, index: u32) {
        let Some(preset) = eq::PRESETS.get(index as usize) else {
            return;
        };
        let mut curve = self.settings.eq.curve().clone();
        eq::apply_preset(&mut curve, preset);
        *self.settings.eq.curve_mut() = curve;
        self.sync_eq_controls();
        self.apply_eq();
        self.mark_settings_dirty();
        self.set_status(&format!(
            "Пресет «{}» применён",
            eq::PRESETS[index as usize].name
        ));
    }

    fn flatten_eq(&mut self) {
        {
            let curve = self.settings.eq.curve_mut();
            curve.bands = [0.0; eq::BAND_COUNT];
            curve.preamp_db = 0.0;
        }
        self.eq_controls_updating.set(true);
        self.eq.preset.set_selected(0);
        self.eq_controls_updating.set(false);
        self.sync_eq_controls();
        self.apply_eq();
        self.mark_settings_dirty();
        self.set_status("Эквалайзер сброшен в Flat (0 дБ на всех полосах)");
    }

    fn update_eq_meter(&mut self, peak: Option<f64>) {
        if let Some(peak) = peak {
            self.peak_db = Some(peak);
            if peak > -0.05 {
                self.clip_until = Some(Instant::now() + CLIP_HOLD);
            }
        }
        let enabled = self.settings.eq.enabled;
        let peak = self.peak_db;
        let normalized = peak
            .map(|db| ((db + 48.0) / 48.0).clamp(0.0, 1.0))
            .unwrap_or(0.0);
        self.eq
            .meter
            .set_value(if enabled { normalized } else { 0.0 });
        self.eq.peak.set_text(&match peak {
            Some(db) if enabled => format!("Пик: {db:.1} дБ"),
            _ => "Пик: —".to_owned(),
        });
        let clipping = enabled && self.clip_until.is_some_and(|until| until > Instant::now());
        self.eq.clip.set_visible(clipping);
    }

    fn toggle_mute(&mut self) {
        let muted = !self.muted;
        self.set_muted(muted);
    }

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        self.updating_toggles.set(true);
        self.mute_control.set_active(muted);
        self.updating_toggles.set(false);
        self.mute_control.set_label(if muted { "×" } else { "◖" });
        self.audio
            .set_volume(if muted { 0.0 } else { self.settings.volume });
        self.set_status(if muted {
            "Звук выключен · M"
        } else {
            "Звук включён · M"
        });
    }

    fn seek_relative(&mut self, delta_seconds: i64) {
        if self.queue.current.is_none() {
            self.set_status("Нет трека для перемотки");
            return;
        }
        let position = i64::try_from(self.audio.position_seconds()).unwrap_or(i64::MAX);
        let target = position.saturating_add(delta_seconds).max(0) as u64;
        if self.audio.seek_seconds(target) {
            self.set_status(&format!("Перемотка: {}", format_time(target)));
        } else {
            self.set_status("Не удалось переместиться по текущему аудиофайлу");
        }
    }

    fn selected_track_path(&self) -> Option<PathBuf> {
        self.selected_row
            .get()
            .and_then(|index| self.visible_paths.get(index).cloned())
    }

    fn selected_group_action(&self) -> Option<GroupAction> {
        self.selected_group
            .get()
            .and_then(|index| self.group_actions.get(index).cloned())
    }

    fn selected_folder(&self) -> Option<PathBuf> {
        match self.selected_group_action() {
            Some(GroupAction::Folder(folder)) | Some(GroupAction::Source(folder)) => Some(folder),
            _ => None,
        }
    }

    fn play_selected(&mut self) {
        if let Some(path) = self.selected_track_path() {
            if let Some(index) = self.queue.tracks.iter().position(|item| item == &path) {
                self.play_path(index);
            } else if self.queue.append([path.clone()]) == 0 {
                self.set_status("Очередь достигла предела в 30 000 треков");
            } else if let Some(index) = self.queue.tracks.iter().position(|item| item == &path) {
                self.play_path(index);
            }
            return;
        }
        match self.selected_group_action() {
            Some(GroupAction::Playlist(name)) => {
                self.selected_playlist = Some(name);
                self.page = LibraryPage::PlaylistTracks;
                self.sort_control.set_sensitive(false);
                self.sync_nav_selection();
                self.refresh_list();
            }
            Some(_) => self.open_selected_group(),
            None => self.set_status("Выберите строку списка"),
        }
    }

    fn open_selected_group(&mut self) {
        let Some(action) = self.selected_group_action() else {
            self.set_status("Выберите папку или источник в списке");
            return;
        };
        self.filter = Some(match action {
            GroupAction::Source(folder) => GroupAction::Folder(folder),
            other => other,
        });
        self.page = LibraryPage::Tracks;
        self.sort_control.set_sensitive(true);
        self.sync_nav_selection();
        self.refresh_list();
    }

    fn reveal_selected(&mut self) {
        let path = self
            .selected_track_path()
            .or_else(|| self.selected_folder())
            .or_else(|| {
                self.queue
                    .current
                    .and_then(|index| self.queue.tracks.get(index).cloned())
            });
        let Some(path) = path else {
            self.set_status("Нечего показывать: выберите трек или папку");
            return;
        };
        let directory = if path.is_dir() {
            path.clone()
        } else {
            path.parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| path.clone())
        };
        let uri = gio::File::for_path(&directory).uri();
        if let Err(error) =
            gio::AppInfo::launch_default_for_uri(&uri, None::<&gio::AppLaunchContext>)
        {
            self.set_status(&format!(
                "Не удалось открыть «{}» в файловом менеджере: {error}",
                directory.display()
            ));
        }
    }

    fn toggle_selected_source(&mut self) {
        let Some(GroupAction::Source(folder)) = self.selected_group_action() else {
            self.set_status("Выберите источник на странице «Папки»");
            return;
        };
        let enabled = !self.settings.is_folder_enabled(&folder);
        self.settings.set_folder_enabled(&folder, enabled);
        self.save();
        self.refresh_list();
        self.set_status(if enabled {
            "Источник включён в индекс; при необходимости запустите сканирование"
        } else {
            "Источник отключён; файлы на диске не изменены"
        });
    }

    fn remove_selected_source(&mut self) {
        let Some(GroupAction::Source(folder)) = self.selected_group_action() else {
            self.set_status("Выберите источник на странице «Папки»");
            return;
        };
        self.settings.remove_music_folder(&folder);
        self.library
            .retain(|track| !track.path.starts_with(&folder));
        self.save();
        self.save_library_cache();
        self.refresh_list();
        self.set_status("Источник убран из медиатеки; файлы на диске не удалены");
    }

    fn rescan_selected_folder(&mut self) {
        let Some(folder) = self.selected_folder() else {
            self.set_status("Выберите папку или источник, который нужно пересканировать");
            return;
        };
        self.scan_request = Some((vec![folder], false));
    }

    fn cancel_scan(&mut self) {
        match &self.scan_job {
            Some(job) => {
                job.store(true, Ordering::Relaxed);
                self.set_status("Останавливаю сканирование…");
            }
            None => self.set_status("Сканирование не выполняется"),
        }
    }

    fn apply_scan_progress(&mut self, progress: ScanProgress) {
        self.scan_progress = progress;
        self.scan_ui.row.set_visible(true);
        let current = if self.scan_progress.current.as_os_str().is_empty() {
            String::new()
        } else {
            format!(" · {}", self.display_folder(&self.scan_progress.current))
        };
        let text = format!(
            "Сканирование: {} треков, {} папок{}",
            self.scan_progress.tracks_found, self.scan_progress.directories, current
        );
        self.scan_ui.label.set_text(&text);
    }

    /// Итог фонового сканирования: слияние, отчёт о проблемах и запись кэша.
    fn finish_scan(&mut self, result: ScanResult) {
        self.scan_rx = None;
        self.scan_job = None;
        self.scan_ui.row.set_visible(false);
        let full = self.scan_full;
        self.scan_full = false;
        let scanned_root_count = self.scan_roots.take().map(|roots| roots.len()).unwrap_or(0);
        if let Some((roots, pending_full)) = self.scan_pending.take() {
            self.scan_request = Some((roots, pending_full));
        }
        if result.cancelled {
            self.set_status("Сканирование отменено; медиатека оставлена без изменений");
            return;
        }
        let count = result.tracks.len();
        let missing_roots = result.missing_roots.len();
        let unreadable = result.unreadable_directories;
        let skipped = result.skipped_directories;
        let truncated = result.truncated;
        let scanned_roots = result.scanned_roots.clone();
        let mut tracks = result.tracks;
        let mut newly_missing = 0;
        if full {
            let current_paths: Vec<PathBuf> =
                tracks.iter().map(|track| track.path.clone()).collect();
            let current_set: HashSet<PathBuf> = current_paths.iter().cloned().collect();
            if unreadable == 0 {
                let mut missing_paths = std::mem::take(&mut self.settings.missing_paths);
                newly_missing = reconcile_missing_paths(
                    &self.settings.indexed_paths,
                    &current_paths,
                    &mut missing_paths,
                );
                self.settings.missing_paths = missing_paths;
                self.settings.indexed_paths = current_paths;
                self.save();
            }
            // Файлы, которые остались на диске, но не попали в этот проход
            // (например, папка была недоступна), сохраняются в медиатеке.
            // Проверка идёт через множество, чтобы не сканировать список
            // целиком на каждый трек.
            let mut known = current_set;
            for old in &self.library {
                if !known.contains(&old.path) && old.path.is_file() {
                    known.insert(old.path.clone());
                    tracks.push(old.clone());
                }
            }
        } else {
            tracks = library::merge_partial_scan(
                std::mem::take(&mut self.library),
                tracks,
                &scanned_roots,
            );
        }
        let mut cover_count = 0;
        for track in &mut tracks {
            if track.cover.is_some() {
                if cover_count >= library::MAX_CACHED_COVERS {
                    track.cover = None;
                } else {
                    cover_count += 1;
                }
            }
        }
        self.library = tracks;
        if let Some(path) = self
            .queue
            .current
            .and_then(|index| self.queue.tracks.get(index))
            .cloned()
        {
            self.request_metadata(&path);
        }
        self.refresh_list();
        self.save_library_cache();
        let mut note = if count == 0 {
            "Сканирование завершено: MP3 не найдено. Проверьте выбранные папки, права доступа и подключение диска".to_owned()
        } else if full {
            format!("Медиатека обновлена: {count} треков")
        } else {
            format!("Выбранные папки пересканированы: {count} треков")
        };
        if newly_missing > 0 {
            note.push_str(&format!(
                "; пропали/перемещены: {newly_missing} — см. «Пропавшие файлы»"
            ));
        }
        if missing_roots > 0 {
            note.push_str(&format!("; недоступных папок: {missing_roots}"));
        }
        if unreadable > 0 {
            note.push_str(&format!("; папок без доступа: {unreadable}"));
        }
        if skipped > 0 {
            note.push_str(&format!("; пропущено системных: {skipped}"));
        }
        if truncated {
            note.push_str(&format!(
                "; достигнут предел сканирования ({} треков или слишком глубокая структура)",
                library::MAX_SCAN_TRACKS
            ));
        }
        if self.scan_progress.directories > 0 {
            note.push_str(&format!(
                "; прочитано папок: {}",
                self.scan_progress.directories
            ));
        }
        if scanned_root_count > 0 {
            note.push_str(&format!("; источников: {scanned_root_count}"));
        }
        self.set_status(&note);
        self.scan_progress = ScanProgress::default();
    }
    fn play_path(&mut self, index: usize) {
        let Some(path) = self.queue.select(index) else {
            return;
        };
        if !path.is_file() {
            let _ = self.audio.set_state(gst::State::Null);
            self.playback_state.apply_play_result(Err(()));
            self.play_button.set_label("▶");
            self.set_status(&format!(
                "Файл не найден или недоступен: {}",
                path.display()
            ));
            return;
        }
        self.request_metadata(&path);
        let uri = gio::File::for_path(&path).uri();
        if let Err(error) = self.audio.set_state(gst::State::Null) {
            self.playback_state.apply_play_result(Err(()));
            self.play_button.set_label("▶");
            self.set_status(&audio::playback_error_message(
                "playbin",
                &format!("Не удалось подготовить pipeline для нового файла: {error}"),
                None,
            ));
            return;
        }
        self.audio.set_uri(uri.as_str());
        match self.audio.set_state(gst::State::Playing) {
            Ok(_) => {
                self.playback_state.apply_play_result(Ok::<(), ()>(()));
                let metadata = self.track_for_path(&path);
                self.display_track(&metadata);
                self.play_button.set_label("⏸");
                self.set_status("Воспроизведение");
                self.settings.recent.retain(|recent| recent != &path);
                self.settings.recent.insert(0, path.clone());
                self.settings.recent.truncate(50);
                if matches!(self.page, LibraryPage::Queue | LibraryPage::NowPlaying) {
                    self.refresh_list();
                } else {
                    self.update_current_track_rows();
                }
                if self.page == LibraryPage::Queue {
                    if let Some(visible_index) =
                        self.visible_paths.iter().position(|item| item == &path)
                    {
                        if let Some(row) = self.list.row_at_index(visible_index as i32) {
                            self.list.select_row(Some(&row));
                        }
                    }
                }
            }
            Err(error) => {
                self.playback_state.apply_play_result(Err(()));
                self.play_button.set_label("▶");
                self.set_status(&audio::playback_error_message(
                    "playbin",
                    &format!("Не удалось запустить pipeline: {error}"),
                    None,
                ));
            }
        }
    }
    fn add_paths(&mut self, paths: Vec<PathBuf>) {
        self.add_paths_with_playback(paths, false);
    }

    fn open_paths(&mut self, paths: Vec<PathBuf>) {
        self.add_paths_with_playback(paths, true);
    }

    fn add_paths_with_playback(&mut self, paths: Vec<PathBuf>, play_first_incoming: bool) {
        let mut added = 0;
        let mut metadata_paths = Vec::new();
        let mut play_target = None;
        for path in paths {
            if path.is_file() && library::is_audio_file(&path) {
                if play_target.is_none() {
                    play_target = Some(path.clone());
                }
                if !self.queue.tracks.contains(&path) {
                    if self.queue.append([path.clone()]) > 0 {
                        metadata_paths.push(path);
                        added += 1;
                    } else {
                        self.set_status("Очередь достигла предела в 30 000 треков");
                    }
                }
            } else if path.is_file() {
                self.set_status(&format!(
                    "Формат не распознан как аудио: {}",
                    path.display()
                ));
            }
        }
        if let Some(path) = &play_target {
            metadata_paths.push(path.clone());
        }
        self.request_metadata_batch(metadata_paths, false);
        if added > 0 || (play_first_incoming && play_target.is_some()) {
            self.page = LibraryPage::Queue;
            self.sort_control.set_sensitive(false);
            self.filter = None;
            self.sync_nav_selection();
        }
        self.refresh_list();
        if added > 0 {
            self.set_status(&format!("Добавлено в очередь: {added}"));
        }
        if play_first_incoming {
            if let Some(index) = play_target
                .as_ref()
                .and_then(|path| self.queue.tracks.iter().position(|item| item == path))
            {
                self.play_path(index);
            }
        } else if self.queue.current.is_none() && !self.queue.tracks.is_empty() {
            self.play_path(0);
        }
    }
    fn refresh_list(&mut self) {
        let scroll_position = self.scroll.vadjustment().value();
        let selected_name = self
            .list
            .selected_row()
            .map(|row| row.widget_name().to_string());
        let selected_path = selected_name
            .as_deref()
            .and_then(|name| name.strip_prefix("track:"))
            .and_then(|index| index.parse::<usize>().ok())
            .and_then(|index| self.visible_paths.get(index))
            .cloned();
        let selected_group = selected_name
            .as_deref()
            .and_then(|name| name.strip_prefix("group:"))
            .and_then(|index| index.parse::<usize>().ok())
            .and_then(|index| self.group_actions.get(index))
            .cloned();
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        self.visible_paths.clear();
        self.group_actions.clear();
        self.row_count = 0;
        self.selected_row.set(None);
        let query = self.search.text().to_string().to_lowercase();
        match self.page {
            LibraryPage::Queue => {
                self.heading.set_text("Очередь воспроизведения");
                for index in 0..self.queue.tracks.len() {
                    if self.row_count >= MAX_VISIBLE_ROWS {
                        break;
                    }
                    let path = self.queue.tracks[index].clone();
                    let track = self.track_for_path(&path);
                    if query.is_empty()
                        || format!("{} {} {}", track.title, track.artist, track.album)
                            .to_lowercase()
                            .contains(&query)
                    {
                        self.append_track(&track);
                    }
                }
            }
            LibraryPage::Tracks => {
                self.heading.set_text("Все треки");
                let filter = self.filter.clone();
                let mut indexes: Vec<usize> = self
                    .library
                    .iter()
                    .enumerate()
                    .filter_map(|(i, t)| {
                        let searchable =
                            format!("{} {} {}", t.title, t.artist, t.album).to_lowercase();
                        if !query.is_empty() && !searchable.contains(&query) {
                            return None;
                        }
                        let matches = match &filter {
                            Some(GroupAction::Artist(v)) => &t.artist == v,
                            Some(GroupAction::Album { album, artist }) => {
                                &t.album == album && &t.artist == artist
                            }
                            Some(GroupAction::Folder(v)) | Some(GroupAction::Source(v)) => {
                                t.path.starts_with(v)
                            }
                            Some(GroupAction::Playlist(_)) => false,
                            None => true,
                        };
                        matches.then_some(i)
                    })
                    .collect();
                let album_page = matches!(filter, Some(GroupAction::Album { .. }));
                indexes.sort_by(|&ai, &bi| {
                    let a = &self.library[ai];
                    let b = &self.library[bi];
                    if album_page {
                        return library::compare_album_order(a, b);
                    }
                    match self.sort {
                        SortMode::Title => a.title.to_lowercase().cmp(&b.title.to_lowercase()),
                        SortMode::Artist => a
                            .artist
                            .to_lowercase()
                            .cmp(&b.artist.to_lowercase())
                            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase())),
                        SortMode::Album => a
                            .album
                            .to_lowercase()
                            .cmp(&b.album.to_lowercase())
                            .then_with(|| library::compare_album_order(a, b)),
                    }
                });
                for i in indexes.into_iter().take(MAX_VISIBLE_ROWS) {
                    let track = self.library[i].clone();
                    self.append_track(&track);
                }
            }
            LibraryPage::Artists => {
                self.heading.set_text("Исполнители");
                let mut groups = std::collections::BTreeMap::<String, usize>::new();
                for t in &self.library {
                    *groups.entry(t.artist.clone()).or_default() += 1;
                }
                for (name, count) in groups {
                    if query.is_empty() || name.to_lowercase().contains(&query) {
                        self.append_group(
                            &format!("{name}\n{count} треков"),
                            GroupAction::Artist(name),
                        );
                    }
                }
            }
            LibraryPage::Albums => {
                self.heading.set_text("Альбомы");
                let mut groups = std::collections::BTreeMap::<(String, String), usize>::new();
                for t in &self.library {
                    *groups
                        .entry((t.album.clone(), t.artist.clone()))
                        .or_default() += 1;
                }
                for ((album, artist), count) in groups {
                    if query.is_empty()
                        || format!("{album} {artist}").to_lowercase().contains(&query)
                    {
                        self.append_group(
                            &format!("{album}\n{artist} · {count} треков"),
                            GroupAction::Album { album, artist },
                        );
                    }
                }
            }
            LibraryPage::Folders => {
                self.heading.set_text("Папки и источники");
                let roots = self.settings.music_folders.clone();
                if !roots.is_empty() {
                    self.append_header("ИСТОЧНИКИ СКАНИРОВАНИЯ");
                }
                for root in roots {
                    let enabled = self.settings.is_folder_enabled(&root);
                    let available = root.is_dir();
                    let count = self
                        .library
                        .iter()
                        .filter(|track| track.path.starts_with(&root))
                        .count();
                    let state = if !available {
                        "недоступна"
                    } else if enabled {
                        "в индексе"
                    } else {
                        "отключена"
                    };
                    let text = format!(
                        "{}\n{} · {state} · {count} треков",
                        self.display_folder(&root),
                        root.display()
                    );
                    if query.is_empty() || text.to_lowercase().contains(&query) {
                        self.append_group(&text, GroupAction::Source(root));
                    }
                }
                let groups = library::folder_groups(&self.library, MAX_VISIBLE_ROWS);
                if !groups.is_empty() {
                    self.append_header("ПАПКИ С НАЙДЕННОЙ МУЗЫКОЙ");
                }
                for (folder, count) in groups {
                    let text = format!("{}\n{count} треков", self.display_folder(&folder));
                    if query.is_empty() || text.to_lowercase().contains(&query) {
                        self.append_group(&text, GroupAction::Folder(folder));
                    }
                }
            }
            LibraryPage::Equalizer => {
                self.heading.set_text("Эквалайзер");
            }
            LibraryPage::Playlists => {
                self.heading.set_text("Плейлисты");
                for playlist in self.settings.playlists.clone() {
                    if query.is_empty() || playlist.name.to_lowercase().contains(&query) {
                        self.append_group(
                            &format!("{}\n{} треков", playlist.name, playlist.tracks.len()),
                            GroupAction::Playlist(playlist.name),
                        );
                    }
                }
            }
            LibraryPage::PlaylistTracks => {
                self.heading
                    .set_text(self.selected_playlist.as_deref().unwrap_or("Плейлист"));
                if let Some(playlist_index) = self
                    .selected_playlist
                    .as_ref()
                    .and_then(|name| self.settings.playlists.iter().position(|p| &p.name == name))
                {
                    let count = self.settings.playlists[playlist_index].tracks.len();
                    for i in 0..count {
                        if self.row_count >= MAX_VISIBLE_ROWS {
                            break;
                        }
                        let path = self.settings.playlists[playlist_index].tracks[i].clone();
                        let track = self.track_for_path(&path);
                        if query.is_empty()
                            || format!("{} {} {}", track.title, track.artist, track.album)
                                .to_lowercase()
                                .contains(&query)
                        {
                            self.append_track(&track);
                        }
                    }
                }
            }
            LibraryPage::NowPlaying => {
                self.heading.set_text("Сейчас играет");
                if let Some(path) = self.queue.current.and_then(|i| self.queue.tracks.get(i)) {
                    let track = self.track_for_path(path);
                    self.append_row(
                        &format!(
                            "♫\n{}\n{}\n{} · {}",
                            track.title,
                            track.artist,
                            track.album,
                            display_duration(track.duration_seconds)
                        ),
                        "now-playing",
                    );
                } else {
                    self.append_row("Ничего не играет", "now-playing");
                }
            }
            LibraryPage::Missing => {
                self.heading
                    .set_text("Пропавшие файлы — можно убрать из медиатеки");
                for i in 0..self.settings.missing_paths.len() {
                    if self.row_count >= MAX_VISIBLE_ROWS {
                        break;
                    }
                    let path = self.settings.missing_paths[i].clone();
                    let track = self.track_for_path(&path);
                    self.append_track(&track);
                }
            }
        }
        if self.row_count == 0 {
            let (title, detail) = if !query.is_empty() {
                (
                    "Ничего не найдено",
                    "Измените запрос или очистите поле поиска.",
                )
            } else {
                match self.page {
                    LibraryPage::Queue => (
                        "Очередь пока пуста",
                        "Откройте аудиофайлы или выберите трек в медиатеке.",
                    ),
                    LibraryPage::Tracks => (
                        "Медиатека пуста",
                        "Добавьте папку с музыкой или откройте отдельные аудиофайлы.",
                    ),
                    LibraryPage::Artists => (
                        "Исполнители появятся здесь",
                        "Добавьте музыкальную папку, чтобы собрать медиатеку.",
                    ),
                    LibraryPage::Albums => (
                        "Альбомов пока нет",
                        "Добавьте музыкальную папку, чтобы собрать медиатеку.",
                    ),
                    LibraryPage::Folders => (
                        "Папки и источники не добавлены",
                        "Добавьте папку или найдите музыку на дисках: источники можно включать, отключать и пересканировать.",
                    ),
                    LibraryPage::Playlists => (
                        "Плейлистов пока нет",
                        "Создайте плейлист или импортируйте файл M3U из меню.",
                    ),
                    LibraryPage::PlaylistTracks => (
                        "Плейлист пуст",
                        "Добавьте треки из медиатеки или откройте другой плейлист.",
                    ),
                    LibraryPage::NowPlaying => (
                        "Ничего не играет",
                        "Выберите аудиофайл, чтобы начать воспроизведение.",
                    ),
                    LibraryPage::Missing => (
                        "Пропавших файлов нет",
                        "После сканирования перемещённые файлы появятся здесь.",
                    ),
                    LibraryPage::Equalizer => (
                        "Эквалайзер",
                        "Панель эквалайзера открыта в основной области.",
                    ),
                }
            };
            self.append_empty_state(title, detail);
        }
        if self.row_count >= MAX_VISIBLE_ROWS {
            self.set_status(
                "Показаны первые 1000 записей; уточните запрос поиска для просмотра остальных",
            );
        }
        self.update_action_visibility();
        let restore_name = selected_path
            .and_then(|path| {
                self.visible_paths
                    .iter()
                    .position(|visible| visible == &path)
                    .map(|index| format!("track:{index}"))
            })
            .or_else(|| {
                selected_group.and_then(|action| {
                    self.group_actions
                        .iter()
                        .position(|visible| visible == &action)
                        .map(|index| format!("group:{index}"))
                })
            });
        if let Some(restore_name) = restore_name {
            for index in 0..self.row_count {
                if let Some(row) = self.list.row_at_index(index as i32) {
                    if row.widget_name() == restore_name {
                        self.list.select_row(Some(&row));
                        break;
                    }
                }
            }
        }
        self.scroll.vadjustment().set_value(scroll_position);
    }
    fn update_current_track_rows(&self) {
        let current_path = self
            .queue
            .current
            .and_then(|current| self.queue.tracks.get(current));
        let mut child = self.list.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            let Ok(row) = widget.downcast::<gtk::ListBoxRow>() else {
                continue;
            };
            let is_current = row
                .widget_name()
                .strip_prefix("track:")
                .and_then(|value| value.parse::<usize>().ok())
                .and_then(|index| self.visible_paths.get(index))
                .is_some_and(|path| Some(path) == current_path);
            if is_current {
                row.add_css_class("current-track");
            } else {
                row.remove_css_class("current-track");
            }
            if let Some(content) = row.child().and_downcast::<gtk::Box>() {
                if let Some(indicator) = content.first_child().and_downcast::<gtk::Label>() {
                    indicator.set_text(if is_current { "♫" } else { "♪" });
                }
            }
        }
    }

    fn update_action_visibility(&self) {
        let in_playlist = self.page == LibraryPage::PlaylistTracks;
        let has_visible_tracks = !self.visible_paths.is_empty();
        let editable_order = has_visible_tracks
            && matches!(self.page, LibraryPage::Queue | LibraryPage::PlaylistTracks);
        let removable = has_visible_tracks
            && matches!(
                self.page,
                LibraryPage::Queue | LibraryPage::PlaylistTracks | LibraryPage::Missing
            );
        let show_create = self.page == LibraryPage::Playlists;
        let show_playlist_management = in_playlist && self.selected_playlist.is_some();
        let show_add_to_playlist = self.selected_playlist.is_some()
            && matches!(
                self.page,
                LibraryPage::Queue | LibraryPage::Tracks | LibraryPage::PlaylistTracks
            );
        self.create_playlist_control.set_visible(show_create);
        self.rename_playlist_control
            .set_visible(show_playlist_management);
        self.delete_playlist_control
            .set_visible(show_playlist_management);
        self.add_playlist_tracks_control
            .set_visible(show_add_to_playlist);
        self.move_up_control.set_visible(editable_order);
        self.move_down_control.set_visible(editable_order);
        self.remove_track_control.set_visible(removable);
        self.actions_container.set_visible(
            show_create
                || show_playlist_management
                || show_add_to_playlist
                || editable_order
                || removable,
        );
        self.scan_ui
            .folders_actions
            .set_visible(self.page == LibraryPage::Folders);
    }
    fn sync_nav_selection(&self) {
        let active_page = if self.page == LibraryPage::PlaylistTracks {
            LibraryPage::Playlists
        } else {
            self.page
        };
        for (page, button) in &self.nav_buttons {
            if *page == active_page {
                button.add_css_class("active");
            } else {
                button.remove_css_class("active");
            }
        }
    }
    fn set_page(&mut self, page: LibraryPage) {
        self.list.unselect_all();
        self.page = page;
        let library_visible = page != LibraryPage::Equalizer;
        self.stack
            .set_visible_child_name(if library_visible { "library" } else { "eq" });
        self.search.set_sensitive(library_visible);
        self.sort_control.set_sensitive(page == LibraryPage::Tracks);
        self.filter = None;
        self.selected_row.set(None);
        self.selected_group.set(None);
        self.sync_nav_selection();
        if page == LibraryPage::Equalizer {
            self.heading.set_text("Эквалайзер");
            self.visible_paths.clear();
            self.group_actions.clear();
            self.row_count = 0;
            self.sync_eq_controls();
            self.scan_ui.folders_actions.set_visible(false);
            self.actions_container.set_visible(false);
            return;
        }
        self.refresh_list();
    }
    fn create_playlist(&mut self, name: String) {
        let name = name.trim().to_owned();
        if name.is_empty() {
            self.set_status("Введите название плейлиста");
            return;
        }
        if self
            .settings
            .playlists
            .iter()
            .any(|p| p.name.eq_ignore_ascii_case(&name))
        {
            self.set_status("Плейлист с таким названием уже существует");
            return;
        }
        self.settings.playlists.push(Playlist {
            name: name.clone(),
            tracks: vec![],
        });
        self.selected_playlist = Some(name);
        self.save();
        self.set_page(LibraryPage::PlaylistTracks);
    }
    fn rename_selected_playlist(&mut self, name: String) {
        let name = name.trim().to_owned();
        if name.is_empty() {
            self.set_status("Введите название плейлиста");
            return;
        }
        let Some(old) = self.selected_playlist.clone() else {
            self.set_status("Сначала выберите плейлист");
            return;
        };
        if self
            .settings
            .playlists
            .iter()
            .any(|p| p.name != old && p.name.eq_ignore_ascii_case(&name))
        {
            self.set_status("Плейлист с таким названием уже существует");
            return;
        }
        let renamed = if let Some(item) = self.settings.playlists.iter_mut().find(|p| p.name == old)
        {
            item.name = name.clone();
            true
        } else {
            false
        };
        if renamed {
            self.selected_playlist = Some(name);
            self.save();
            self.refresh_list();
        }
    }
    fn delete_selected_playlist(&mut self) {
        let Some(name) = self.selected_playlist.clone() else {
            self.set_status("Сначала выберите плейлист");
            return;
        };
        self.settings.playlists.retain(|p| p.name != name);
        self.selected_playlist = None;
        self.save();
        self.set_page(LibraryPage::Playlists);
    }
    fn add_visible_tracks_to_playlist(&mut self) {
        let Some(name) = self.selected_playlist.clone() else {
            self.set_status("Выберите плейлист, затем нажмите «Добавить список»");
            return;
        };
        let paths = if let Some(index) = self
            .selected_row
            .get()
            .filter(|i| *i < self.visible_paths.len())
        {
            vec![self.visible_paths[index].clone()]
        } else if self.page == LibraryPage::Queue {
            self.queue.tracks.clone()
        } else {
            self.visible_paths.clone()
        };
        let added = self
            .settings
            .playlists
            .iter_mut()
            .find(|p| p.name == name)
            .map(|item| item.add_paths(paths));
        if let Some(added) = added {
            self.save();
            self.refresh_list();
            self.set_status(&format!("Добавлено в плейлист: {added}"));
        }
    }
    fn remove_selected_track(&mut self) {
        let Some(index) = self.selected_row.get() else {
            self.set_status("Выберите трек в списке");
            return;
        };
        let Some(path) = self.visible_paths.get(index).cloned() else {
            return;
        };
        match self.page {
            LibraryPage::Queue => {
                let Some(queue_index) = self.queue.tracks.iter().position(|p| p == &path) else {
                    return;
                };
                if self.queue.current == Some(queue_index) {
                    let _ = self.audio.set_state(gst::State::Null);
                    self.playback_state.stop();
                    self.track_title.set_text("Ничего не играет");
                    self.track_artist.set_text("Выберите аудиофайл");
                    self.cover_image.set_paintable(None::<&gtk::gdk::Texture>);
                    self.now_picture.set_paintable(None::<&gtk::gdk::Texture>);
                    self.cover_fallback.set_visible(true);
                    self.play_button.set_label("▶");
                }
                self.queue.remove(queue_index);
                self.set_status("Трек удалён из очереди; файл на диске не изменён");
            }
            LibraryPage::PlaylistTracks => {
                let removed = self
                    .selected_playlist
                    .as_ref()
                    .and_then(|name| self.settings.playlists.iter_mut().find(|p| &p.name == name))
                    .is_some_and(|playlist| playlist.remove_path(&path));
                if removed {
                    self.save();
                    self.set_status("Трек удалён из плейлиста; файл на диске не изменён");
                }
            }
            LibraryPage::Missing => {
                self.settings.missing_paths.retain(|p| p != &path);
                self.save();
                self.set_status("Пропавший путь убран из медиатеки; исходные данные не удалены");
            }
            _ => {
                self.set_status(
                    "Убрать запись можно в очереди и плейлистах; треки медиатеки скрываются отключением папки-источника на странице «Папки»",
                );
                return;
            }
        }
        self.refresh_list();
    }
    fn move_selected_track(&mut self, direction: isize) {
        let Some(visible_index) = self.selected_row.get() else {
            self.set_status("Выберите трек в списке");
            return;
        };
        let target_visible = visible_index as isize + direction;
        if target_visible < 0 || target_visible >= self.visible_paths.len() as isize {
            return;
        }
        let source_path = self.visible_paths[visible_index].clone();
        let target_path = self.visible_paths[target_visible as usize].clone();
        match self.page {
            LibraryPage::Queue => {
                let Some(from) = self.queue.tracks.iter().position(|p| p == &source_path) else {
                    return;
                };
                let Some(to) = self.queue.tracks.iter().position(|p| p == &target_path) else {
                    return;
                };
                self.queue.move_item(from, to);
            }
            LibraryPage::PlaylistTracks => {
                let moved = self
                    .selected_playlist
                    .as_ref()
                    .and_then(|name| self.settings.playlists.iter_mut().find(|p| &p.name == name))
                    .is_some_and(|playlist| playlist.move_path(&source_path, &target_path));
                if moved {
                    self.save();
                }
            }
            _ => {
                self.set_status("Изменение порядка доступно в очереди и плейлистах");
                return;
            }
        }
        self.refresh_list();
    }
    fn request_metadata(&mut self, path: &Path) {
        // Текущий трек читается принудительно: после загрузки кэша
        // метаданные есть, а обложку нужно дочитать с диска.
        self.request_metadata_batch([path.to_path_buf()], true);
    }

    fn request_metadata_batch(&mut self, paths: impl IntoIterator<Item = PathBuf>, force: bool) {
        let mut pending = Vec::new();
        for path in paths {
            if (force || !self.library.iter().any(|track| track.path == path))
                && self.metadata_pending.insert(path.clone())
            {
                pending.push(path);
            }
        }
        let paths = pending;
        if paths.is_empty() {
            return;
        }
        let sender = self.metadata_tx.clone();
        let cached_covers = self
            .library
            .iter()
            .filter(|track| track.cover.is_some())
            .count();
        let mut cover_budget = library::MAX_CACHED_COVERS.saturating_sub(cached_covers);
        std::thread::spawn(move || {
            for path in paths {
                let track = library::read_track_with_cover_budget(&path, &mut cover_budget);
                if sender.send(track).is_err() {
                    break;
                }
            }
        });
    }

    fn display_track(&self, metadata: &Track) {
        self.track_title.set_text(&metadata.title);
        self.track_artist.set_text(&metadata.artist);
        let texture = metadata
            .cover
            .as_ref()
            .and_then(|bytes| {
                gtk::gdk::Texture::from_bytes(&glib::Bytes::from(bytes.as_ref())).ok()
            })
            .filter(|image| image.width() <= 2048 && image.height() <= 2048);
        self.cover_image.set_paintable(texture.as_ref());
        self.now_picture.set_paintable(texture.as_ref());
        self.cover_fallback.set_visible(texture.is_none());
    }

    fn track_for_path(&self, path: &Path) -> Track {
        self.library
            .iter()
            .find(|t| t.path.as_path() == path)
            .cloned()
            .unwrap_or_else(|| Track {
                path: path.to_path_buf(),
                title: path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("Неизвестное название")
                    .to_owned(),
                artist: "Исполнитель не указан".into(),
                album: "Альбом не указан".into(),
                disc_number: None,
                track_number: None,
                duration_seconds: 0,
                cover: None,
            })
    }
    fn append_track(&mut self, track: &Track) {
        if self.row_count >= MAX_VISIBLE_ROWS {
            return;
        }
        let index = self.visible_paths.len();
        self.visible_paths.push(track.path.clone());
        self.row_count += 1;

        let is_current = self
            .queue
            .current
            .and_then(|current| self.queue.tracks.get(current))
            .is_some_and(|path| path == &track.path);
        let row = gtk::ListBoxRow::new();
        row.set_widget_name(&format!("track:{index}"));
        row.set_activatable(true);
        row.set_selectable(true);
        row.add_css_class("library-track-row");
        if is_current {
            row.add_css_class("current-track");
        }

        let leading = gtk::Label::new(Some(if is_current { "♫" } else { "♪" }));
        leading.add_css_class("track-indicator");
        let text = gtk::Box::new(gtk::Orientation::Vertical, 3);
        text.set_hexpand(true);
        text.set_valign(gtk::Align::Center);
        let title = gtk::Label::new(Some(&track.title));
        title.set_xalign(0.0);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        title.set_single_line_mode(true);
        title.add_css_class("library-track-title");
        let details = gtk::Label::new(Some(&format!("{}  ·  {}", track.artist, track.album)));
        details.set_xalign(0.0);
        details.set_ellipsize(gtk::pango::EllipsizeMode::End);
        details.set_single_line_mode(true);
        details.add_css_class("library-track-details");
        text.append(&title);
        text.append(&details);

        let duration = gtk::Label::new(Some(&display_duration(track.duration_seconds)));
        duration.add_css_class("track-duration");
        duration.set_valign(gtk::Align::Center);

        let content = gtk::Box::new(gtk::Orientation::Horizontal, 14);
        content.add_css_class("library-track-content");
        content.append(&leading);
        content.append(&text);
        content.append(&duration);
        row.set_child(Some(&content));
        self.list.append(&row);
    }

    fn append_empty_state(&mut self, title: &str, detail: &str) {
        self.row_count += 1;
        let icon = gtk::Label::new(Some("♫"));
        icon.add_css_class("empty-state-icon");
        let heading = gtk::Label::new(Some(title));
        heading.add_css_class("empty-state-title");
        let description = gtk::Label::new(Some(detail));
        description.add_css_class("empty-state-description");
        description.set_wrap(true);
        description.set_justify(gtk::Justification::Center);
        description.set_max_width_chars(60);
        let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
        content.add_css_class("empty-state");
        content.set_halign(gtk::Align::Center);
        content.set_valign(gtk::Align::Center);
        content.set_margin_top(48);
        content.set_margin_bottom(48);
        content.append(&icon);
        content.append(&heading);
        content.append(&description);
        let row = gtk::ListBoxRow::new();
        row.set_widget_name("empty-state-row");
        row.set_selectable(false);
        row.set_activatable(false);
        row.add_css_class("empty-state-row");
        row.set_child(Some(&content));
        self.list.append(&row);
        self.row_count += 1;
    }
    /// Заголовок секции внутри списка: не выбирается и не активируется.
    fn append_header(&mut self, text: &str) {
        if self.row_count >= MAX_VISIBLE_ROWS {
            return;
        }
        self.row_count += 1;
        let label = gtk::Label::new(Some(text));
        label.set_xalign(0.0);
        label.add_css_class("list-header");
        let row = gtk::ListBoxRow::new();
        row.set_widget_name("header");
        row.set_selectable(false);
        row.set_activatable(false);
        row.add_css_class("list-header-row");
        row.set_child(Some(&label));
        self.list.append(&row);
    }

    fn append_group(&mut self, text: &str, action: GroupAction) {
        if self.row_count >= MAX_VISIBLE_ROWS {
            return;
        }
        let index = self.group_actions.len();
        self.group_actions.push(action);
        self.append_row(text, &format!("group:{index}"));
    }
    fn append_row(&mut self, text: &str, name: &str) {
        if self.row_count >= MAX_VISIBLE_ROWS {
            return;
        }
        self.row_count += 1;
        let label = gtk::Label::new(Some(text));
        label.set_xalign(0.0);
        label.add_css_class("track-label");
        label.set_wrap(true);
        let row = gtk::ListBoxRow::new();
        row.set_activatable(true);
        row.set_selectable(true);
        row.set_widget_name(name);
        if name == "now-playing" {
            label.add_css_class("now-playing-text");
            row.add_css_class("now-playing-row");
            let art = gtk::Overlay::new();
            art.set_size_request(300, 300);
            art.set_child(Some(&self.now_picture));
            let fallback = gtk::Label::new(Some("♫"));
            fallback.add_css_class("now-cover-placeholder");
            fallback.set_visible(self.now_picture.paintable().is_none());
            art.add_overlay(&fallback);
            let stage = gtk::Box::new(gtk::Orientation::Vertical, 18);
            stage.set_halign(gtk::Align::Center);
            stage.set_valign(gtk::Align::Center);
            stage.append(&art);
            stage.append(&label);
            row.set_child(Some(&stage));
        } else {
            row.set_child(Some(&label));
        }
        self.list.append(&row);
    }
    fn activate_row(&mut self, row: &gtk::ListBoxRow) {
        let name = row.widget_name();
        if let Some(index) = name
            .strip_prefix("track:")
            .and_then(|s| s.parse::<usize>().ok())
        {
            if let Some(path) = self.visible_paths.get(index).cloned() {
                if !self.queue.tracks.contains(&path) {
                    self.queue.tracks.push(path.clone());
                }
                if let Some(i) = self.queue.tracks.iter().position(|p| p == &path) {
                    self.play_path(i);
                }
            }
        } else if let Some(index) = name
            .strip_prefix("group:")
            .and_then(|s| s.parse::<usize>().ok())
        {
            if let Some(action) = self.group_actions.get(index).cloned() {
                match action {
                    GroupAction::Playlist(name) => {
                        let paths = self
                            .settings
                            .playlists
                            .iter()
                            .find(|playlist| playlist.name == name)
                            .map(|playlist| playlist.tracks.clone())
                            .unwrap_or_default();
                        self.request_metadata_batch(
                            paths
                                .into_iter()
                                .filter(|path| path.is_file() && library::is_audio_file(path)),
                            false,
                        );
                        self.selected_playlist = Some(name);
                        self.page = LibraryPage::PlaylistTracks;
                        self.sort_control.set_sensitive(false);
                    }
                    GroupAction::Folder(path) | GroupAction::Source(path) => {
                        self.filter = Some(GroupAction::Folder(path));
                        self.page = LibraryPage::Tracks;
                        self.sort_control.set_sensitive(true);
                    }
                    other => {
                        self.filter = Some(other);
                        self.page = LibraryPage::Tracks;
                        self.sort_control.set_sensitive(true);
                    }
                }
                self.sync_nav_selection();
                self.refresh_list();
            }
        }
    }
    fn toggle_play(&mut self) {
        if self.playback_state == PlaybackState::Playing {
            let result = self.audio.set_state(gst::State::Paused).map(|_| ());
            self.playback_state.apply_pause_result(result);
            self.play_button.set_label("▶");
            if self.playback_state == PlaybackState::Paused {
                self.set_status("Пауза");
            } else {
                self.set_status("Не удалось приостановить воспроизведение");
            }
        } else if self.queue.current.is_some() {
            let result = self.audio.set_state(gst::State::Playing).map(|_| ());
            self.playback_state.apply_play_result(result);
            self.play_button
                .set_label(if self.playback_state == PlaybackState::Playing {
                    "⏸"
                } else {
                    "▶"
                });
            self.set_status(if self.playback_state == PlaybackState::Playing {
                "Воспроизведение"
            } else {
                "Не удалось возобновить воспроизведение"
            });
        } else if !self.queue.tracks.is_empty() {
            self.play_path(0);
        } else {
            self.set_status("Сначала откройте аудиофайл");
        }
    }
    fn stop(&mut self) {
        let result = self.audio.set_state(gst::State::Null).map(|_| ());
        if result.is_ok() {
            self.playback_state.stop();
            self.play_button.set_label("▶");
            self.set_status("Остановлено");
        } else {
            self.playback_state.apply_play_result(Err(()));
            self.play_button.set_label("▶");
            self.set_status("Не удалось остановить аудиодвижок");
        }
    }
    fn add_selected_to_queue(&mut self) {
        let Some(index) = self.selected_row.get() else {
            self.set_status("Выберите трек из медиатеки или плейлиста");
            return;
        };
        let Some(path) = self.visible_paths.get(index).cloned() else {
            return;
        };
        if self.queue.tracks.contains(&path) {
            self.set_status("Трек уже есть в очереди");
            return;
        }
        if self.queue.append([path]) == 0 {
            self.set_status("Очередь достигла предела в 30 000 треков");
            return;
        }
        if self.page != LibraryPage::Queue {
            self.refresh_list();
        }
        self.set_status("Трек добавлен в очередь; файл на диске не изменён");
    }

    fn clear_queue(&mut self) {
        let _ = self.audio.set_state(gst::State::Null);
        self.playback_state.stop();
        self.queue.clear();
        self.track_title.set_text("Ничего не играет");
        self.track_artist.set_text("Выберите аудиофайл");
        self.cover_image.set_paintable(None::<&gtk::gdk::Texture>);
        self.now_picture.set_paintable(None::<&gtk::gdk::Texture>);
        self.cover_fallback.set_visible(true);
        self.play_button.set_label("▶");
        self.refresh_list();
        self.set_status("Очередь очищена; файлы на диске не изменены");
    }
    fn next(&mut self, direction: isize) {
        let mode = self.settings.repeat;
        if let Some(i) = self.queue.current {
            let count = self.queue.tracks.len();
            if direction < 0 && self.settings.shuffle && count > 1 {
                if let Some(path) = self.queue.previous_played() {
                    if let Some(index) = self.queue.tracks.iter().position(|item| item == &path) {
                        self.play_path(index);
                    }
                } else {
                    self.play_path(i);
                }
                return;
            }
            if direction > 0 && i + 1 == count && mode == RepeatMode::One {
                self.play_path(i);
                return;
            }
            if direction > 0 && self.settings.shuffle && count > 1 {
                let choice = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.as_nanos() as usize)
                    .unwrap_or(0);
                if self
                    .queue
                    .step_shuffled(choice, mode == RepeatMode::All)
                    .is_some()
                {
                    if let Some(next) = self.queue.current {
                        self.play_path(next);
                    }
                } else {
                    let _ = self.audio.set_state(gst::State::Null);
                    self.playback_state.stop();
                    self.play_button.set_label("▶");
                    self.set_status("Перемешанная очередь завершена");
                }
                return;
            }
        }
        if let Some(path) = self.queue.step(direction, mode) {
            let i = self.queue.current.unwrap_or(0);
            if path.is_file() {
                self.play_path(i);
            } else {
                let _ = self.audio.set_state(gst::State::Null);
                self.playback_state.apply_play_result(Err(()));
                self.play_button.set_label("▶");
                self.set_status(&format!(
                    "Трек отсутствует или недоступен: {}",
                    path.display()
                ));
            }
        } else if direction > 0 {
            let _ = self.audio.set_state(gst::State::Null);
            self.playback_state.stop();
            self.play_button.set_label("▶");
            self.set_status("Очередь завершена");
        }
    }
}

/// Округление значений ползунка до 0.5 дБ, чтобы подписи и свойства
/// GStreamer не расходились из-за плавающей точки.
fn round_half(value: f64) -> f64 {
    (value * 2.0).round() / 2.0
}

fn format_time(seconds: u64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn display_duration(seconds: u64) -> String {
    if seconds == 0 {
        "—:—".to_owned()
    } else {
        format_time(seconds)
    }
}
fn reconcile_missing_paths(
    previous: &[PathBuf],
    current: &[PathBuf],
    missing: &mut Vec<PathBuf>,
) -> usize {
    let current_set: HashSet<PathBuf> = current.iter().cloned().collect();
    let mut added = 0;
    missing.retain(|path| !current_set.contains(path));
    for path in previous {
        if missing.len() >= library::MAX_SCAN_TRACKS {
            break;
        }
        if !current_set.contains(path) && !missing.contains(path) {
            missing.push(path.clone());
            added += 1;
        }
    }
    added
}
fn default_music_folders() -> Vec<PathBuf> {
    dirs::audio_dir()
        .or_else(|| dirs::home_dir().map(|home| home.join("Music")))
        .into_iter()
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shortcut {
    PlayPause,
    Stop,
    Mute,
    Equalizer,
    SeekBackward,
    SeekForward,
    Previous,
    Next,
}

/// Одиночные клавиши без модификаторов: Space, S, M, E, стрелки.
/// Shift+стрелки листают треки, стрелки без Shift перематывают.
fn shortcut_for_key(key: gtk::gdk::Key, shift: bool) -> Option<Shortcut> {
    if key == gtk::gdk::Key::Left {
        return Some(if shift {
            Shortcut::Previous
        } else {
            Shortcut::SeekBackward
        });
    }
    if key == gtk::gdk::Key::Right {
        return Some(if shift {
            Shortcut::Next
        } else {
            Shortcut::SeekForward
        });
    }
    match key
        .to_unicode()
        .map(|character| character.to_ascii_lowercase())
    {
        Some(' ') => Some(Shortcut::PlayPause),
        Some('s') => Some(Shortcut::Stop),
        Some('m') => Some(Shortcut::Mute),
        Some('e') => Some(Shortcut::Equalizer),
        _ => None,
    }
}

fn focus_is_text_input(mut focus: Option<gtk::Widget>) -> bool {
    while let Some(widget) = focus {
        if widget.is::<gtk::Entry>()
            || widget.is::<gtk::SearchEntry>()
            || widget.is::<gtk::TextView>()
        {
            return true;
        }
        focus = widget.parent();
    }
    false
}

pub(crate) fn run() -> glib::ExitCode {
    let app = gtk::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_OPEN)
        .build();
    let state: Rc<RefCell<Option<Rc<RefCell<Player>>>>> = Rc::new(RefCell::new(None));
    let activate_state = state.clone();
    app.connect_activate(move |app| {
        if activate_state.borrow().is_none() {
            build_ui(app, &activate_state);
        }
    });
    let open_state = state.clone();
    app.connect_open(move |app, files, _| {
        if open_state.borrow().is_none() {
            build_ui(app, &open_state);
        }
        let paths = files.iter().filter_map(|f| f.path()).collect();
        if let Some(player) = open_state.borrow().as_ref() {
            player.borrow_mut().open_paths(paths);
        }
    });
    app.run_with_args(&std::env::args().collect::<Vec<_>>())
}

fn show_startup_error(app: &gtk::Application, message: &str) {
    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title("NexoraMusic — ошибка запуска")
        .default_width(520)
        .default_height(210)
        .build();
    let label = gtk::Label::new(Some(message));
    label.set_wrap(true);
    label.set_margin_top(28);
    label.set_margin_bottom(28);
    label.set_margin_start(28);
    label.set_margin_end(28);
    label.add_css_class("muted");
    window.set_child(Some(&label));
    window.present();
}

fn build_ui(app: &gtk::Application, state: &Rc<RefCell<Option<Rc<RefCell<Player>>>>>) {
    if let Err(e) = gst::init() {
        show_startup_error(app, &format!("Не удалось запустить GStreamer: {e}. Установите пакеты gstreamer и gst-plugins-base."));
        return;
    }
    let config = domain::settings_file_path(dirs::config_dir());
    let cache_path = domain::library_cache_file_path(dirs::config_dir());
    let mut settings = Settings::load(&config);
    if settings.music_folders.is_empty() {
        settings.music_folders = default_music_folders();
        let _ = settings.save(&config);
    }
    settings.volume = settings.volume.clamp(0.0, 1.0);
    // Кэш читается до создания окна: библиотека доступна сразу,
    // а сканирование дисков идёт в фоне и обновляет её.
    let cached_library = library::load_track_cache(&cache_path);
    let audio = match AudioEngine::new(settings.volume) {
        Ok(engine) => engine,
        Err(error) => {
            show_startup_error(
                app,
                &format!("{error}. Установите пакеты gstreamer и gst-plugins-base."),
            );
            return;
        }
    };
    let eq_support = audio.eq_support();
    let ui = ui::build(app, &settings, eq_support);
    let ui::UiWidgets {
        window,
        stack,
        queue_nav,
        tracks_nav,
        artists_nav,
        albums_nav,
        folders_nav,
        playlists_nav,
        now_playing_nav,
        missing_nav,
        eq_nav,
        folder_button,
        rescan_button,
        open_button,
        reset_button,
        heading,
        search,
        sort_dropdown,
        actions,
        create_playlist_button,
        rename_playlist_button,
        delete_playlist_button,
        add_list_button,
        move_up_button,
        move_down_button,
        remove_track_button,
        list,
        scroll,
        status,
        cover_image,
        cover_fallback,
        now_picture,
        title,
        artist,
        prev,
        play,
        stop,
        next,
        repeat,
        shuffle,
        time,
        seek,
        volume,
        mute,
        eq,
        scan,
        track_menu,
        group_menu,
    } = ui;
    let (metadata_tx, metadata_rx) = mpsc::channel();
    let player = Rc::new(RefCell::new(Player {
        audio,
        queue: Queue::new(),
        playback_state: PlaybackState::Stopped,
        library: cached_library,
        page: LibraryPage::Queue,
        sort: SortMode::Title,
        filter: None,
        selected_playlist: None,
        selected_row: Rc::new(Cell::new(None)),
        selected_group: Rc::new(Cell::new(None)),
        visible_paths: Vec::new(),
        group_actions: Vec::new(),
        row_count: 0,
        metadata_tx,
        metadata_rx,
        metadata_pending: HashSet::new(),
        scan_rx: None,
        scan_job: None,
        scan_roots: None,
        scan_full: false,
        scan_pending: None,
        scan_request: None,
        scan_progress: ScanProgress::default(),
        cache_path,
        home: dirs::home_dir(),
        settings_dirty_at: None,
        eq_controls_updating: Rc::new(Cell::new(false)),
        updating_toggles: Rc::new(Cell::new(false)),
        eq_support,
        peak_db: None,
        clip_until: None,
        settings,
        settings_path: config,
        stack: stack.clone(),
        play_button: play.clone(),
        track_title: title,
        track_artist: artist,
        status,
        time_label: time,
        seek: seek.clone(),
        list: list.clone(),
        scroll: scroll.clone(),
        actions_container: actions,
        nav_buttons: vec![
            (LibraryPage::Queue, queue_nav.clone()),
            (LibraryPage::Tracks, tracks_nav.clone()),
            (LibraryPage::Artists, artists_nav.clone()),
            (LibraryPage::Albums, albums_nav.clone()),
            (LibraryPage::Folders, folders_nav.clone()),
            (LibraryPage::Playlists, playlists_nav.clone()),
            (LibraryPage::NowPlaying, now_playing_nav.clone()),
            (LibraryPage::Missing, missing_nav.clone()),
            (LibraryPage::Equalizer, eq_nav.clone()),
        ],
        create_playlist_control: create_playlist_button.clone(),
        rename_playlist_control: rename_playlist_button.clone(),
        delete_playlist_control: delete_playlist_button.clone(),
        add_playlist_tracks_control: add_list_button.clone(),
        move_up_control: move_up_button.clone(),
        move_down_control: move_down_button.clone(),
        remove_track_control: remove_track_button.clone(),
        search: search.clone(),
        sort_control: sort_dropdown.clone(),
        volume_control: volume.clone(),
        shuffle_control: shuffle.clone(),
        repeat_control: repeat.clone(),
        mute_control: mute.clone(),
        cover_image: cover_image.clone(),
        cover_fallback: cover_fallback.clone(),
        now_picture: now_picture.clone(),
        heading: heading.clone(),
        updating_seek: Rc::new(Cell::new(false)),
        updating_shuffle: Rc::new(Cell::new(false)),
        eq,
        scan_ui: scan,
        track_menu,
        group_menu,
        muted: false,
        closed: false,
    }));
    *state.borrow_mut() = Some(player.clone());
    {
        let mut x = player.borrow_mut();
        x.sync_eq_controls();
        // Эквалайзер восстанавливается из настроек: включённым он был
        // сохранён, значит DSP подключается сразу, иначе остаётся bypass.
        x.apply_eq();
        x.refresh_list();
        if !x.library.is_empty() {
            x.set_status(&format!(
                "Медиатека загружена из кэша: {} треков; обновление в фоне",
                x.library.len()
            ));
        }
    }
    let p = player.clone();
    play.connect_clicked(move |_| p.borrow_mut().toggle_play());
    let p = player.clone();
    prev.connect_clicked(move |_| p.borrow_mut().next(-1));
    let p = player.clone();
    stop.connect_clicked(move |_| p.borrow_mut().stop());
    let p = player.clone();
    next.connect_clicked(move |_| p.borrow_mut().next(1));
    let p = player.clone();
    repeat.connect_clicked(move |b| {
        let mut x = p.borrow_mut();
        x.settings.repeat = x.settings.repeat.next();
        b.set_label(x.settings.repeat.label());
        x.save();
    });
    let p = player.clone();
    let shuffle_update_guard = player.borrow().updating_shuffle.clone();
    shuffle.connect_toggled(move |b| {
        if shuffle_update_guard.get() {
            return;
        }
        let mut x = p.borrow_mut();
        x.settings.shuffle = b.is_active();
        x.save();
    });
    let p = player.clone();
    volume.connect_value_changed(move |s| {
        let mut x = p.borrow_mut();
        let v = s.value();
        x.settings.volume = v;
        x.audio.set_volume(if x.muted { 0.0 } else { v });
    });
    let p = player.clone();
    let toggle_guard = player.borrow().updating_toggles.clone();
    mute.connect_toggled(move |b| {
        if toggle_guard.get() {
            return;
        }
        let mut x = p.borrow_mut();
        x.muted = b.is_active();
        let v = if x.muted { 0.0 } else { x.settings.volume };
        x.audio.set_volume(v);
        b.set_label(if x.muted { "×" } else { "◖" });
    });
    let p = player.clone();
    let seek_update_guard = player.borrow().updating_seek.clone();
    seek.connect_value_changed(move |s| {
        if seek_update_guard.get() {
            return;
        }
        let mut x = p.borrow_mut();
        let seconds = s.value().max(0.0) as u64;
        if !x.audio.seek_seconds(seconds) {
            x.set_status("Не удалось переместиться по текущему аудиофайлу");
        }
    });
    let p = player.clone();
    list.connect_row_activated(move |_, row| p.borrow_mut().activate_row(row));
    let selected_row = player.borrow().selected_row.clone();
    let selected_group = player.borrow().selected_group.clone();
    list.connect_row_selected(move |_, row| {
        let name = row
            .map(|row| row.widget_name().to_string())
            .unwrap_or_default();
        selected_row.set(
            name.strip_prefix("track:")
                .and_then(|value| value.parse::<usize>().ok()),
        );
        selected_group.set(
            name.strip_prefix("group:")
                .and_then(|value| value.parse::<usize>().ok()),
        );
    });
    let p = player.clone();
    queue_nav.connect_clicked(move |_| p.borrow_mut().set_page(LibraryPage::Queue));
    let p = player.clone();
    tracks_nav.connect_clicked(move |_| p.borrow_mut().set_page(LibraryPage::Tracks));
    let p = player.clone();
    artists_nav.connect_clicked(move |_| p.borrow_mut().set_page(LibraryPage::Artists));
    let p = player.clone();
    albums_nav.connect_clicked(move |_| p.borrow_mut().set_page(LibraryPage::Albums));
    let p = player.clone();
    folders_nav.connect_clicked(move |_| p.borrow_mut().set_page(LibraryPage::Folders));
    let p = player.clone();
    playlists_nav.connect_clicked(move |_| p.borrow_mut().set_page(LibraryPage::Playlists));
    let p = player.clone();
    now_playing_nav.connect_clicked(move |_| p.borrow_mut().set_page(LibraryPage::NowPlaying));
    let p = player.clone();
    missing_nav.connect_clicked(move |_| p.borrow_mut().set_page(LibraryPage::Missing));
    let p = player.clone();
    eq_nav.connect_clicked(move |_| p.borrow_mut().set_page(LibraryPage::Equalizer));
    let p = player.clone();
    create_playlist_button.connect_clicked(move |_| show_playlist_name_dialog(&p, None));
    let p = player.clone();
    rename_playlist_button.connect_clicked(move |_| {
        let name = p.borrow().selected_playlist.clone();
        if let Some(name) = name {
            show_playlist_name_dialog(&p, Some(name));
        } else {
            p.borrow()
                .set_status("Сначала откройте плейлист для переименования");
        }
    });
    let p = player.clone();
    delete_playlist_button.connect_clicked(move |_| confirm_delete_playlist(&p));
    let p = player.clone();
    add_list_button.connect_clicked(move |_| p.borrow_mut().add_visible_tracks_to_playlist());
    let p = player.clone();
    move_up_button.connect_clicked(move |_| p.borrow_mut().move_selected_track(-1));
    let p = player.clone();
    move_down_button.connect_clicked(move |_| p.borrow_mut().move_selected_track(1));
    let p = player.clone();
    remove_track_button.connect_clicked(move |_| p.borrow_mut().remove_selected_track());
    let p = player.clone();
    search.connect_search_changed(move |_| p.borrow_mut().refresh_list());
    let p = player.clone();
    sort_dropdown.connect_selected_notify(move |d| {
        let mut x = p.borrow_mut();
        x.sort = match d.selected() {
            1 => SortMode::Artist,
            2 => SortMode::Album,
            _ => SortMode::Title,
        };
        x.refresh_list();
    });
    let p = player.clone();
    folder_button.connect_clicked(move |_| open_folder(&p));
    let p = player.clone();
    rescan_button.connect_clicked(move |_| request_full_scan(&p));
    let p = player.clone();
    open_button.connect_clicked(move |_| open_files(&p));
    let p = player.clone();
    reset_button.connect_clicked(move |_| confirm_reset_settings(&p));
    let eq_guard = player.borrow().eq_controls_updating.clone();
    let eq_toggle = player.borrow().eq.toggle.clone();
    let p = player.clone();
    let guard = eq_guard.clone();
    eq_toggle.connect_active_notify(move |switch| {
        if guard.get() {
            return;
        }
        p.borrow_mut().set_eq_enabled(switch.is_active());
    });
    let band_scales = player.borrow().eq.band_scales.clone();
    for scale in band_scales {
        let p = player.clone();
        let guard = eq_guard.clone();
        scale.connect_value_changed(move |_| {
            if guard.get() {
                return;
            }
            p.borrow_mut().read_eq_controls();
        });
    }
    let preamp_scale = player.borrow().eq.preamp.clone();
    let p = player.clone();
    let guard = eq_guard.clone();
    preamp_scale.connect_value_changed(move |_| {
        if guard.get() {
            return;
        }
        p.borrow_mut().read_eq_controls();
    });
    let q_scale = player.borrow().eq.q_scale.clone();
    let p = player.clone();
    let guard = eq_guard.clone();
    q_scale.connect_value_changed(move |_| {
        if guard.get() {
            return;
        }
        p.borrow_mut().read_eq_controls();
    });
    let limiter_switch = player.borrow().eq.limiter.clone();
    let p = player.clone();
    let guard = eq_guard.clone();
    limiter_switch.connect_active_notify(move |_| {
        if guard.get() {
            return;
        }
        p.borrow_mut().read_eq_controls();
    });
    let limiter_threshold = player.borrow().eq.limiter_threshold.clone();
    let p = player.clone();
    let guard = eq_guard.clone();
    limiter_threshold.connect_value_changed(move |_| {
        if guard.get() {
            return;
        }
        p.borrow_mut().read_eq_controls();
    });
    let preset_dropdown = player.borrow().eq.preset.clone();
    let p = player.clone();
    let guard = eq_guard.clone();
    preset_dropdown.connect_selected_notify(move |dropdown| {
        if guard.get() {
            return;
        }
        let index = dropdown.selected();
        p.borrow_mut().apply_eq_preset(index);
    });
    let flat_button = player.borrow().eq.flat.clone();
    let p = player.clone();
    flat_button.connect_clicked(move |_| p.borrow_mut().flatten_eq());
    let slot_a = player.borrow().eq.slot_a.clone();
    let slot_b = player.borrow().eq.slot_b.clone();
    let p = player.clone();
    let guard = eq_guard.clone();
    slot_a.connect_toggled(move |button| {
        if guard.get() || !button.is_active() {
            return;
        }
        p.borrow_mut().switch_eq_slot(0);
    });
    let p = player.clone();
    let guard = eq_guard.clone();
    slot_b.connect_toggled(move |button| {
        if guard.get() || !button.is_active() {
            return;
        }
        p.borrow_mut().switch_eq_slot(1);
    });
    let scan_cancel = player.borrow().scan_ui.cancel.clone();
    let p = player.clone();
    scan_cancel.connect_clicked(move |_| p.borrow_mut().cancel_scan());
    let disks_button = player.borrow().scan_ui.disks.clone();
    let p = player.clone();
    disks_button.connect_clicked(move |_| show_disks_dialog(&p));
    let mp3_only = player.borrow().scan_ui.mp3_only.clone();
    let p = player.clone();
    let toggle_guard = player.borrow().updating_toggles.clone();
    mp3_only.connect_toggled(move |check| {
        if toggle_guard.get() {
            return;
        }
        let mut x = p.borrow_mut();
        x.settings.mp3_only = check.is_active();
        x.save();
        x.set_status(if check.is_active() {
            "Сканирование ограничено файлами MP3; нажмите F5 для пересканирования"
        } else {
            "Сканирование всех поддерживаемых аудиоформатов; нажмите F5"
        });
    });
    // Контекстное меню по правому клику на строке списка.
    let menu_list = list.clone();
    let track_menu_ref = player.borrow().track_menu.clone();
    let group_menu_ref = player.borrow().group_menu.clone();
    let row_gesture = gtk::GestureClick::new();
    row_gesture.set_button(3);
    row_gesture.connect_pressed(move |_, _, x_position, y_position| {
        let Some(row) = menu_list.row_at_y(y_position as i32) else {
            return;
        };
        let name = row.widget_name().to_string();
        if name == "header" || name == "empty-state-row" {
            return;
        }
        menu_list.select_row(Some(&row));
        let menu = if name.starts_with("track:") {
            &track_menu_ref
        } else {
            &group_menu_ref
        };
        if menu.parent().is_some() {
            menu.unparent();
        }
        menu.set_parent(&row);
        menu.set_pointing_to(Some(&gtk::gdk::Rectangle::new(
            x_position as i32,
            y_position as i32,
            1,
            1,
        )));
        menu.popup();
    });
    list.add_controller(row_gesture);

    let p = player.clone();
    window.connect_close_request(move |_| {
        let mut x = p.borrow_mut();
        x.save();
        let _ = x.audio.set_state(gst::State::Null);
        x.closed = true;
        glib::Propagation::Proceed
    });
    let key_controller = gtk::EventControllerKey::new();
    key_controller.set_propagation_phase(gtk::PropagationPhase::Capture);
    let p = player.clone();
    let key_window = window.clone();
    key_controller.connect_key_pressed(move |_, key, _, modifiers| {
        // В поле поиска клавиши остаются текстом; сочетания с Ctrl/Alt/Super
        // обрабатывают акселераторы меню.
        if focus_is_text_input(gtk::prelude::RootExt::focus(&key_window)) {
            return glib::Propagation::Proceed;
        }
        if modifiers.intersects(
            gtk::gdk::ModifierType::CONTROL_MASK
                | gtk::gdk::ModifierType::ALT_MASK
                | gtk::gdk::ModifierType::SUPER_MASK,
        ) {
            return glib::Propagation::Proceed;
        }
        if key == gtk::gdk::Key::Delete {
            p.borrow_mut().remove_selected_track();
            return glib::Propagation::Stop;
        }
        let shift = modifiers.contains(gtk::gdk::ModifierType::SHIFT_MASK);
        let Some(shortcut) = shortcut_for_key(key, shift) else {
            return glib::Propagation::Proceed;
        };
        let mut x = p.borrow_mut();
        match shortcut {
            Shortcut::PlayPause => x.toggle_play(),
            Shortcut::Stop => x.stop(),
            Shortcut::Mute => x.toggle_mute(),
            Shortcut::Equalizer => {
                let target = if x.page == LibraryPage::Equalizer {
                    LibraryPage::Queue
                } else {
                    LibraryPage::Equalizer
                };
                x.set_page(target);
            }
            Shortcut::SeekBackward => x.seek_relative(-SEEK_STEP_SECONDS),
            Shortcut::SeekForward => x.seek_relative(SEEK_STEP_SECONDS),
            Shortcut::Previous => x.next(-1),
            Shortcut::Next => x.next(1),
        }
        drop(x);
        glib::Propagation::Stop
    });
    window.add_controller(key_controller);
    let p = player.clone();
    let drop_target = gtk::DropTarget::new(gdk_file_list_type(), gtk::gdk::DragAction::COPY);
    drop_target.connect_drop(move |_, value, _, _| {
        if let Ok(files) = value.get::<gtk::gdk::FileList>() {
            let paths = files.files().iter().filter_map(|f| f.path()).collect();
            p.borrow_mut().add_paths(paths);
            return true;
        }
        false
    });
    window.add_controller(drop_target);
    let p = player.clone();
    glib::timeout_add_local(Duration::from_millis(200), move || {
        let mut x = p.borrow_mut();
        if x.closed {
            return glib::ControlFlow::Break;
        }
        // Отложенный запуск сканирования: заявка создаётся из обработчиков,
        // где нельзя занять второй RefCell-заём Player.
        if let Some((roots, full)) = x.scan_request.take() {
            drop(x);
            start_scan_worker(&p, roots, full);
            x = p.borrow_mut();
        }
        let scan_message = x.scan_rx.as_ref().map(|rx| rx.try_recv());
        match scan_message {
            Some(Ok(ScanEvent::Progress(progress))) => x.apply_scan_progress(progress),
            Some(Ok(ScanEvent::Done(result))) => x.finish_scan(*result),
            Some(Err(TryRecvError::Disconnected)) => {
                x.scan_rx = None;
                x.scan_job = None;
                x.scan_pending = None;
                x.scan_ui.row.set_visible(false);
                x.set_status("Сканирование завершилось с ошибкой");
            }
            Some(Err(TryRecvError::Empty)) | None => {}
        }
        let mut metadata_changed = false;
        while let Ok(mut track) = x.metadata_rx.try_recv() {
            x.metadata_pending.remove(&track.path);
            if track.cover.is_some()
                && x.library.iter().filter(|item| item.cover.is_some()).count()
                    >= library::MAX_CACHED_COVERS
            {
                track.cover = None;
            }
            let is_current = x
                .queue
                .current
                .and_then(|index| x.queue.tracks.get(index))
                .is_some_and(|path| path == &track.path);
            if is_current {
                x.display_track(&track);
            }
            if let Some(index) = x.library.iter().position(|item| item.path == track.path) {
                x.library[index] = track;
            } else {
                x.library.push(track);
            }
            metadata_changed = true;
        }
        if metadata_changed {
            x.refresh_list();
        }
        let events = x.audio.poll_events();
        if let Some(failure) = events.failure {
            let _ = x.audio.set_state(gst::State::Null);
            x.playback_state.apply_play_result(Err(()));
            x.play_button.set_label("▶");
            x.set_status(&audio::playback_error_message(
                &failure.source,
                &failure.message,
                failure.debug.as_deref(),
            ));
        } else if events.eos {
            let mode = x.settings.repeat;
            if mode == RepeatMode::One {
                if let Some(index) = x.queue.current {
                    x.play_path(index);
                }
            } else {
                x.next(1);
            }
        }
        x.update_eq_meter(events.peak_db);
        let position = x.audio.position_seconds();
        let duration = x.audio.duration_seconds();
        x.updating_seek.set(true);
        x.seek.set_range(0.0, duration.max(1) as f64);
        x.seek.set_value(position.min(duration.max(1)) as f64);
        x.seek.set_sensitive(duration > 0);
        x.updating_seek.set(false);
        if duration > 0 {
            x.time_label.set_text(&format!(
                "{} / {}",
                format_time(position.min(duration)),
                format_time(duration)
            ));
        } else {
            x.time_label.set_text("—:— / —:—");
        }
        x.flush_dirty_settings();
        glib::ControlFlow::Continue
    });
    request_full_scan(&player);
    install_actions(app, &player);
    window.present();
}

fn install_actions(app: &gtk::Application, player: &Rc<RefCell<Player>>) {
    let mut bind = |name: &str, accelerator: Option<&str>, callback: Box<dyn Fn() + 'static>| {
        let action = gio::SimpleAction::new(name, None);
        action.connect_activate(move |_, _| callback());
        app.add_action(&action);
        if let Some(accelerator) = accelerator {
            app.set_accels_for_action(&format!("app.{name}"), &[accelerator]);
        }
    };
    let p = player.clone();
    bind(
        "open-files",
        Some("<Primary>o"),
        Box::new(move || open_files(&p)),
    );
    let p = player.clone();
    bind("add-folder", None, Box::new(move || open_folder(&p)));
    let app_ref = app.clone();
    let p = player.clone();
    bind(
        "quit",
        Some("<Primary>q"),
        Box::new(move || {
            let mut player = p.borrow_mut();
            player.save();
            let _ = player.audio.set_state(gst::State::Null);
            player.closed = true;
            drop(player);
            app_ref.quit();
        }),
    );
    let p = player.clone();
    bind(
        "rescan",
        Some("F5"),
        Box::new(move || request_full_scan(&p)),
    );
    let p = player.clone();
    bind(
        "search",
        Some("<Primary>f"),
        Box::new(move || {
            p.borrow().search.grab_focus();
        }),
    );
    let p = player.clone();
    bind(
        "play-pause",
        None,
        Box::new(move || p.borrow_mut().toggle_play()),
    );
    let p = player.clone();
    bind("stop", None, Box::new(move || p.borrow_mut().stop()));
    let p = player.clone();
    bind(
        "previous",
        Some("<Primary>Left"),
        Box::new(move || p.borrow_mut().next(-1)),
    );
    let p = player.clone();
    bind(
        "next",
        Some("<Primary>Right"),
        Box::new(move || p.borrow_mut().next(1)),
    );
    let p = player.clone();
    bind(
        "repeat",
        None,
        Box::new(move || {
            let mut player = p.borrow_mut();
            player.settings.repeat = player.settings.repeat.next();
            let label = player.settings.repeat.label();
            player.repeat_control.set_label(label);
            player.save();
        }),
    );
    let p = player.clone();
    bind(
        "shuffle",
        None,
        Box::new(move || {
            let mut player = p.borrow_mut();
            let enabled = !player.settings.shuffle;
            player.settings.shuffle = enabled;
            player.updating_shuffle.set(true);
            player.shuffle_control.set_active(enabled);
            player.updating_shuffle.set(false);
            player.save();
        }),
    );
    let p = player.clone();
    bind(
        "queue-add-selected",
        None,
        Box::new(move || p.borrow_mut().add_selected_to_queue()),
    );
    let p = player.clone();
    bind(
        "clear-queue",
        None,
        Box::new(move || p.borrow_mut().clear_queue()),
    );
    let p = player.clone();
    bind(
        "remove-selected",
        None,
        Box::new(move || p.borrow_mut().remove_selected_track()),
    );
    let p = player.clone();
    bind(
        "new-playlist",
        None,
        Box::new(move || show_playlist_name_dialog(&p, None)),
    );
    let p = player.clone();
    bind(
        "import-playlist",
        None,
        Box::new(move || import_playlist(&p)),
    );
    let p = player.clone();
    bind(
        "export-playlist",
        None,
        Box::new(move || export_playlist(&p)),
    );
    let p = player.clone();
    bind(
        "play-selected",
        None,
        Box::new(move || p.borrow_mut().play_selected()),
    );
    let p = player.clone();
    bind(
        "open-selected",
        None,
        Box::new(move || p.borrow_mut().open_selected_group()),
    );
    let p = player.clone();
    bind(
        "show-in-folder",
        None,
        Box::new(move || p.borrow_mut().reveal_selected()),
    );
    let p = player.clone();
    bind(
        "scan-selected",
        None,
        Box::new(move || p.borrow_mut().rescan_selected_folder()),
    );
    let p = player.clone();
    bind(
        "toggle-source",
        None,
        Box::new(move || p.borrow_mut().toggle_selected_source()),
    );
    let p = player.clone();
    bind(
        "remove-source",
        None,
        Box::new(move || p.borrow_mut().remove_selected_source()),
    );
    let p = player.clone();
    bind(
        "scan-volumes",
        None,
        Box::new(move || show_disks_dialog(&p)),
    );
    let p = player.clone();
    bind(
        "cancel-scan",
        None,
        Box::new(move || p.borrow_mut().cancel_scan()),
    );
    let p = player.clone();
    bind(
        "seek-back",
        None,
        Box::new(move || p.borrow_mut().seek_relative(-SEEK_STEP_SECONDS)),
    );
    let p = player.clone();
    bind(
        "seek-forward",
        None,
        Box::new(move || p.borrow_mut().seek_relative(SEEK_STEP_SECONDS)),
    );
    let p = player.clone();
    bind("mute", None, Box::new(move || p.borrow_mut().toggle_mute()));
    for (name, page) in [
        ("view-queue", LibraryPage::Queue),
        ("view-tracks", LibraryPage::Tracks),
        ("view-folders", LibraryPage::Folders),
        ("view-equalizer", LibraryPage::Equalizer),
        ("view-now-playing", LibraryPage::NowPlaying),
    ] {
        let p = player.clone();
        bind(name, None, Box::new(move || p.borrow_mut().set_page(page)));
    }
    let p = player.clone();
    bind("about", None, Box::new(move || show_about(&p)));
}

/// Список локальных дисков и точек монтирования с отметками. Выбранные
/// тома становятся источниками медиатеки и сразу попадают в сканирование.
fn show_disks_dialog(player: &Rc<RefCell<Player>>) {
    let volumes = library::discover_volumes();
    if volumes.is_empty() {
        player.borrow().set_status(
            "Локальные диски не найдены: проверьте /proc/mounts и подключение носителей",
        );
        return;
    }
    let parent = player.borrow().list.root().and_downcast::<gtk::Window>();
    let dialog = gtk::Window::builder()
        .title("Музыка на дисках")
        .default_width(560)
        .default_height(420)
        .modal(true)
        .build();
    dialog.set_transient_for(parent.as_ref());
    let layout = gtk::Box::new(gtk::Orientation::Vertical, 12);
    layout.set_margin_top(18);
    layout.set_margin_bottom(18);
    layout.set_margin_start(18);
    layout.set_margin_end(18);
    let caption = gtk::Label::new(Some(
        "Отметьте диски и папки, которые нужно добавить в медиатеку. Сканирование выполняется в фоне и может быть отменено.",
    ));
    caption.set_wrap(true);
    caption.set_xalign(0.0);
    caption.add_css_class("page-caption");
    layout.append(&caption);
    let scroll = gtk::ScrolledWindow::builder().vexpand(true).build();
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    list.add_css_class("track-list");
    let mut rows: Vec<(PathBuf, gtk::CheckButton, bool)> = Vec::new();
    for volume in &volumes {
        let row = gtk::ListBoxRow::new();
        row.set_selectable(false);
        let already_added = player
            .borrow()
            .settings
            .music_folders
            .iter()
            .any(|root| root == &volume.mount_point);
        let state = if already_added {
            "уже в медиатеке"
        } else if volume.removable {
            "съёмный носитель"
        } else {
            "постоянный диск"
        };
        let label_text = format!(
            "{} — {} ({}, {state})",
            volume.label,
            player.borrow().display_folder(&volume.mount_point),
            volume.filesystem
        );
        let check = gtk::CheckButton::with_label(&label_text);
        check.set_active(already_added);
        check.set_margin_top(6);
        check.set_margin_bottom(6);
        check.set_margin_start(10);
        check.set_margin_end(10);
        row.set_child(Some(&check));
        list.append(&row);
        rows.push((volume.mount_point.clone(), check, already_added));
    }
    scroll.set_child(Some(&list));
    layout.append(&scroll);
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label("Отмена");
    let accept = gtk::Button::with_label("Добавить и сканировать");
    accept.add_css_class("accent-button");
    buttons.append(&cancel);
    buttons.append(&accept);
    layout.append(&buttons);
    dialog.set_child(Some(&layout));
    let d = dialog.clone();
    cancel.connect_clicked(move |_| d.close());
    let p = player.clone();
    let d = dialog.clone();
    accept.connect_clicked(move |_| {
        let selected: Vec<PathBuf> = rows
            .iter()
            .filter(|(_, check, _)| check.is_active())
            .map(|(path, _, _)| path.clone())
            .collect();
        if selected.is_empty() {
            p.borrow()
                .set_status("Не выбрано ни одного диска для сканирования");
            d.close();
            return;
        }
        {
            let mut x = p.borrow_mut();
            for mount_point in &selected {
                x.settings.set_folder_enabled(mount_point, true);
            }
            x.settings.add_music_folders(selected.clone());
            x.save();
            x.set_page(LibraryPage::Folders);
            x.set_status(&format!("Добавлено источников: {}", selected.len()));
        }
        let all = p.borrow().settings.enabled_music_folders();
        p.borrow_mut().scan_request = Some((all, true));
        d.close();
    });
    dialog.present();
}

fn import_playlist(player: &Rc<RefCell<Player>>) {
    let parent = player.borrow().list.root().and_downcast::<gtk::Window>();
    let dialog = gtk::FileChooserNative::new(
        Some("Импортировать плейлист M3U"),
        parent.as_ref(),
        gtk::FileChooserAction::Open,
        Some("Импортировать"),
        Some("Отмена"),
    );
    let filter = gtk::FileFilter::new();
    filter.set_name(Some("Плейлисты M3U"));
    filter.add_suffix("m3u");
    filter.add_suffix("m3u8");
    dialog.add_filter(&filter);
    dialog.connect_response({
        let player = player.clone();
        move |dialog, response| {
            if response == gtk::ResponseType::Accept {
                let result = dialog
                    .file()
                    .and_then(|file| file.path())
                    .ok_or_else(|| "Не удалось получить путь к файлу".to_owned())
                    .and_then(|path| {
                        let tracks = domain::read_m3u(&path).map_err(|error| error.to_string())?;
                        if tracks.is_empty() {
                            return Err("В плейлисте нет треков".to_owned());
                        }
                        let mut player = player.borrow_mut();
                        let base = path
                            .file_stem()
                            .and_then(|stem| stem.to_str())
                            .unwrap_or("Импортированный плейлист")
                            .to_owned();
                        let mut name = base.clone();
                        let mut suffix = 2;
                        while player
                            .settings
                            .playlists
                            .iter()
                            .any(|playlist| playlist.name.eq_ignore_ascii_case(&name))
                        {
                            name = format!("{base} ({suffix})");
                            suffix += 1;
                        }
                        player.request_metadata_batch(
                            tracks
                                .iter()
                                .filter(|track| track.is_file() && library::is_audio_file(track))
                                .cloned(),
                            false,
                        );
                        player.settings.playlists.push(Playlist {
                            name: name.clone(),
                            tracks,
                        });
                        player.selected_playlist = Some(name);
                        player.save();
                        player.set_page(LibraryPage::PlaylistTracks);
                        Ok(())
                    });
                if let Err(error) = result {
                    player
                        .borrow()
                        .set_status(&format!("Не удалось импортировать M3U: {error}"));
                }
            }
            dialog.destroy();
        }
    });
    dialog.show();
}

fn export_playlist(player: &Rc<RefCell<Player>>) {
    let selected = player.borrow().selected_playlist.clone();
    let Some(selected) = selected else {
        player
            .borrow()
            .set_status("Откройте плейлист, чтобы экспортировать его в M3U");
        return;
    };
    let (tracks, parent) = {
        let player = player.borrow();
        let Some(playlist) = player
            .settings
            .playlists
            .iter()
            .find(|playlist| playlist.name == selected)
        else {
            player.set_status("Плейлист не найден");
            return;
        };
        (
            playlist.tracks.clone(),
            player.list.root().and_downcast::<gtk::Window>(),
        )
    };
    let dialog = gtk::FileChooserNative::new(
        Some("Экспортировать плейлист M3U"),
        parent.as_ref(),
        gtk::FileChooserAction::Save,
        Some("Экспортировать"),
        Some("Отмена"),
    );
    let safe_name = selected.replace('/', "_").replace('\\', "_");
    dialog.set_current_name(&format!("{safe_name}.m3u"));
    dialog.connect_response({
        let player = player.clone();
        move |dialog, response| {
            if response == gtk::ResponseType::Accept {
                let result = dialog
                    .file()
                    .and_then(|file| file.path())
                    .ok_or_else(|| "Не удалось получить путь к файлу".to_owned())
                    .and_then(|mut path| {
                        if library::is_audio_file(&path)
                            || tracks.iter().any(|track| track == &path)
                        {
                            return Err(
                                "Экспорт отменён: нельзя записывать плейлист поверх аудиофайла"
                                    .to_owned(),
                            );
                        }
                        if !path
                            .extension()
                            .and_then(|ext| ext.to_str())
                            .is_some_and(|ext| {
                                ext.eq_ignore_ascii_case("m3u") || ext.eq_ignore_ascii_case("m3u8")
                            })
                        {
                            path.set_extension("m3u");
                        }
                        domain::write_m3u(&path, &tracks).map_err(|error| error.to_string())
                    });
                match result {
                    Ok(()) => player.borrow().set_status(
                        "Плейлист экспортирован в M3U; музыкальные файлы не копировались",
                    ),
                    Err(error) => player
                        .borrow()
                        .set_status(&format!("Не удалось экспортировать M3U: {error}")),
                }
            }
            dialog.destroy();
        }
    });
    dialog.show();
}

fn show_about(player: &Rc<RefCell<Player>>) {
    let parent = player.borrow().list.root().and_downcast::<gtk::Window>();
    let gst_version = gst::version_string();
    let (config_path, cache_path, dsp, eq_enabled) = {
        let player = player.borrow();
        (
            player.settings_path.display().to_string(),
            player.cache_path.display().to_string(),
            player.eq_support.describe(),
            player.settings.eq.enabled,
        )
    };
    let message = format!(
        "NexoraMusic {}\nЛокальный проигрыватель GTK4 + GStreamer\nGStreamer: {gst_version}\nНастройки: {config_path}\nКэш медиатеки: {cache_path}\n{dsp}\nЭквалайзер сейчас: {}\nПоддержка декодеров зависит от установленных GStreamer plugins. Звук выводится через системный аудиовыход. Сеть не используется.",
        env!("CARGO_PKG_VERSION"),
        if eq_enabled { "включён" } else { "выключен (bypass)" }
    );
    let dialog = gtk::Window::builder()
        .title("О NexoraMusic — диагностика")
        .default_width(480)
        .default_height(260)
        .modal(true)
        .build();
    dialog.set_transient_for(parent.as_ref());
    let label = gtk::Label::new(Some(&message));
    label.set_wrap(true);
    label.set_margin_top(24);
    label.set_margin_bottom(24);
    label.set_margin_start(24);
    label.set_margin_end(24);
    dialog.set_child(Some(&label));
    dialog.present();
}

fn gdk_file_list_type() -> glib::Type {
    gtk::gdk::FileList::static_type()
}
fn open_files(player: &Rc<RefCell<Player>>) {
    let window = player.borrow().list.root().and_downcast::<gtk::Window>();
    let dialog = gtk::FileChooserNative::new(
        Some("Открыть аудиофайлы"),
        window.as_ref(),
        gtk::FileChooserAction::Open,
        Some("Открыть"),
        Some("Отмена"),
    );
    dialog.set_select_multiple(true);
    let filter = gtk::FileFilter::new();
    filter.set_name(Some("Аудиофайлы"));
    for ext in library::AUDIO_EXTENSIONS {
        filter.add_suffix(ext);
    }
    dialog.add_filter(&filter);
    dialog.connect_response({
        let p = player.clone();
        move |d, response| {
            if response == gtk::ResponseType::Accept {
                let files = d.files();
                let mut paths = vec![];
                for i in 0..files.n_items() {
                    if let Some(f) = files
                        .item(i)
                        .and_then(|o| o.downcast::<gio::File>().ok())
                        .and_then(|f| f.path())
                    {
                        paths.push(f);
                    }
                }
                p.borrow_mut().open_paths(paths);
            }
            d.destroy();
        }
    });
    dialog.show();
}
fn show_playlist_name_dialog(player: &Rc<RefCell<Player>>, existing: Option<String>) {
    let parent = player.borrow().list.root().and_downcast::<gtk::Window>();
    let dialog = gtk::Window::builder()
        .title(if existing.is_some() {
            "Переименовать плейлист"
        } else {
            "Новый плейлист"
        })
        .default_width(390)
        .modal(true)
        .build();
    dialog.set_transient_for(parent.as_ref());
    let layout = gtk::Box::new(gtk::Orientation::Vertical, 12);
    layout.set_margin_top(20);
    layout.set_margin_bottom(20);
    layout.set_margin_start(20);
    layout.set_margin_end(20);
    let entry = gtk::Entry::new();
    entry.set_placeholder_text(Some("Название плейлиста"));
    if let Some(name) = existing.as_ref() {
        entry.set_text(name);
    }
    layout.append(&entry);
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label("Отмена");
    let save = gtk::Button::with_label("Сохранить");
    save.add_css_class("accent-button");
    buttons.append(&cancel);
    buttons.append(&save);
    layout.append(&buttons);
    dialog.set_child(Some(&layout));
    let d = dialog.clone();
    cancel.connect_clicked(move |_| d.close());
    let d = dialog.clone();
    let p = player.clone();
    let value = entry.clone();
    save.connect_clicked(move |_| {
        let name = value.text().to_string();
        if existing.is_some() {
            p.borrow_mut().rename_selected_playlist(name);
        } else {
            p.borrow_mut().create_playlist(name);
        }
        d.close();
    });
    dialog.present();
    entry.grab_focus();
}
fn confirm_delete_playlist(player: &Rc<RefCell<Player>>) {
    let name = player.borrow().selected_playlist.clone();
    let Some(name) = name else {
        player
            .borrow()
            .set_status("Сначала откройте плейлист для удаления");
        return;
    };
    let parent = player.borrow().list.root().and_downcast::<gtk::Window>();
    let dialog = gtk::Window::builder()
        .title("Удалить плейлист?")
        .default_width(420)
        .modal(true)
        .build();
    dialog.set_transient_for(parent.as_ref());
    let layout = gtk::Box::new(gtk::Orientation::Vertical, 12);
    layout.set_margin_top(20);
    layout.set_margin_bottom(20);
    layout.set_margin_start(20);
    layout.set_margin_end(20);
    let label = gtk::Label::new(Some(&format!(
        "Удалить плейлист «{name}»? Исходные аудиофайлы останутся на диске."
    )));
    label.set_wrap(true);
    layout.append(&label);
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label("Отмена");
    let delete = gtk::Button::with_label("Удалить");
    buttons.append(&cancel);
    buttons.append(&delete);
    layout.append(&buttons);
    dialog.set_child(Some(&layout));
    let d = dialog.clone();
    cancel.connect_clicked(move |_| d.close());
    let d = dialog.clone();
    let p = player.clone();
    delete.connect_clicked(move |_| {
        p.borrow_mut().delete_selected_playlist();
        d.close();
    });
    dialog.present();
}
fn confirm_reset_settings(player: &Rc<RefCell<Player>>) {
    let parent = player.borrow().list.root().and_downcast::<gtk::Window>();
    let dialog = gtk::Window::builder()
        .title("Сбросить настройки?")
        .default_width(440)
        .modal(true)
        .build();
    dialog.set_transient_for(parent.as_ref());
    let layout = gtk::Box::new(gtk::Orientation::Vertical, 12);
    layout.set_margin_top(20);
    layout.set_margin_bottom(20);
    layout.set_margin_start(20);
    layout.set_margin_end(20);
    let label = gtk::Label::new(Some("Громкость, режим повтора, перемешивание, папки медиатеки и история вернутся к значениям по умолчанию. Пользовательские плейлисты и аудиофайлы сохранятся."));
    label.set_wrap(true);
    layout.append(&label);
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label("Отмена");
    let reset = gtk::Button::with_label("Сбросить");
    buttons.append(&cancel);
    buttons.append(&reset);
    layout.append(&buttons);
    dialog.set_child(Some(&layout));
    let d = dialog.clone();
    cancel.connect_clicked(move |_| d.close());
    let d = dialog.clone();
    let p = player.clone();
    reset.connect_clicked(move |_| {
        let (volume, shuffle, mute, sort) = {
            let mut x = p.borrow_mut();
            x.settings.volume = DEFAULT_VOLUME;
            x.settings.repeat = RepeatMode::Off;
            x.settings.shuffle = false;
            x.settings.music_folders = default_music_folders();
            x.settings.disabled_folders.clear();
            x.settings.recent.clear();
            x.settings.indexed_paths.clear();
            x.settings.missing_paths.clear();
            x.settings.mp3_only = false;
            // Эквалайзер возвращается к заводскому состоянию: выключен,
            // оба слота A/B пустые, DSP отключён от вывода.
            x.settings.eq = crate::eq::EqSettings::default();
            x.audio.clear_eq();
            x.sort = SortMode::Title;
            x.muted = false;
            x.audio.set_volume(DEFAULT_VOLUME);
            x.repeat_control.set_label(RepeatMode::Off.label());
            x.updating_toggles.set(true);
            x.scan_ui.mp3_only.set_active(false);
            x.updating_toggles.set(false);
            x.sync_eq_controls();
            x.save();
            (
                x.volume_control.clone(),
                x.shuffle_control.clone(),
                x.mute_control.clone(),
                x.sort_control.clone(),
            )
        };
        volume.set_value(DEFAULT_VOLUME);
        shuffle.set_active(false);
        mute.set_active(false);
        sort.set_selected(0);
        request_full_scan(&p);
        d.close();
    });
    dialog.present();
}
fn open_folder(player: &Rc<RefCell<Player>>) {
    let parent = player.borrow().list.root().and_downcast::<gtk::Window>();
    let dialog = gtk::FileChooserNative::new(
        Some("Добавить папки с музыкой"),
        parent.as_ref(),
        gtk::FileChooserAction::SelectFolder,
        Some("Добавить"),
        Some("Отмена"),
    );
    dialog.set_select_multiple(true);
    dialog.connect_response({
        let p = player.clone();
        move |d, response| {
            if response == gtk::ResponseType::Accept {
                let files = d.files();
                let roots: Vec<PathBuf> = (0..files.n_items())
                    .filter_map(|i| {
                        files
                            .item(i)
                            .and_then(|o| o.downcast::<gio::File>().ok())
                            .and_then(|f| f.path())
                    })
                    .filter(|path| path.is_dir())
                    .collect();
                if !roots.is_empty() {
                    {
                        let mut x = p.borrow_mut();
                        for root in &roots {
                            x.settings.set_folder_enabled(root, true);
                        }
                        let added = x.settings.add_music_folders(roots.clone());
                        x.save();
                        x.set_page(LibraryPage::Folders);
                        x.set_status(&format!(
                            "Добавлено папок: {added}; сканирование начинается"
                        ));
                    }
                    let all = p.borrow().settings.enabled_music_folders();
                    p.borrow_mut().scan_request = Some((all, true));
                }
            }
            d.destroy();
        }
    });
    dialog.show();
}
/// Полное пересканирование всех включённых источников.
fn request_full_scan(player: &Rc<RefCell<Player>>) {
    let roots = player.borrow().settings.enabled_music_folders();
    if roots.is_empty() {
        player
            .borrow()
            .set_status("Сначала добавьте папку с музыкой или найдите музыку на дисках");
        return;
    }
    player.borrow_mut().scan_request = Some((roots, true));
}

/// Запускает фоновое сканирование и передаёт прогресс в интерфейс.
/// `full` отличает полное обновление медиатеки от пересканирования
/// выбранной папки, при котором остальные записи сохраняются.
fn start_scan_worker(player: &Rc<RefCell<Player>>, roots: Vec<PathBuf>, full: bool) {
    if roots.is_empty() {
        player
            .borrow()
            .set_status("Сначала добавьте папку с музыкой или найдите музыку на дисках");
        return;
    }
    let (sender, receiver) = mpsc::channel::<ScanEvent>();
    let cancel = Arc::new(AtomicBool::new(false));
    let options = ScanOptions {
        mp3_only: player.borrow().settings.mp3_only,
    };
    {
        let mut x = player.borrow_mut();
        if x.scan_rx.is_some() {
            x.scan_pending = Some((roots, full));
            x.set_status("Сканирование уже идёт; следующая задача начнётся после завершения");
            return;
        }
        x.scan_rx = Some(receiver);
        x.scan_job = Some(cancel.clone());
        x.scan_roots = Some(roots.clone());
        x.scan_full = full;
        x.scan_progress = ScanProgress::default();
        x.scan_ui.row.set_visible(true);
        x.scan_ui
            .label
            .set_text(&format!("Сканирование: {} папок…", roots.len()));
        x.set_status(&format!(
            "Сканирование в фоне: {} · {}",
            roots.len(),
            if full {
                "полное обновление"
            } else {
                "только выбранные папки"
            }
        ));
    }
    let progress_sender = sender.clone();
    let roots_for_scan = roots;
    std::thread::spawn(move || {
        let result = scan_roots_with(&roots_for_scan, options, &cancel, move |progress| {
            let _ = progress_sender.send(ScanEvent::Progress(progress));
        });
        let _ = sender.send(ScanEvent::Done(Box::new(result)));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_key_shortcuts_map_to_transport_and_seeking() {
        assert_eq!(
            shortcut_for_key(gtk::gdk::Key::space, false),
            Some(Shortcut::PlayPause)
        );
        assert_eq!(
            shortcut_for_key(gtk::gdk::Key::s, false),
            Some(Shortcut::Stop)
        );
        assert_eq!(
            shortcut_for_key(gtk::gdk::Key::m, false),
            Some(Shortcut::Mute)
        );
        assert_eq!(
            shortcut_for_key(gtk::gdk::Key::e, false),
            Some(Shortcut::Equalizer)
        );
        assert_eq!(
            shortcut_for_key(gtk::gdk::Key::Left, false),
            Some(Shortcut::SeekBackward)
        );
        assert_eq!(
            shortcut_for_key(gtk::gdk::Key::Right, false),
            Some(Shortcut::SeekForward)
        );
        assert_eq!(
            shortcut_for_key(gtk::gdk::Key::Left, true),
            Some(Shortcut::Previous)
        );
        assert_eq!(
            shortcut_for_key(gtk::gdk::Key::Right, true),
            Some(Shortcut::Next)
        );
        assert_eq!(shortcut_for_key(gtk::gdk::Key::x, false), None);
    }

    #[test]
    fn queue_moves_and_wraps_only_in_repeat_all() {
        let a = PathBuf::from("one.mp3");
        let b = PathBuf::from("two.mp3");
        let mut q = Queue::new();
        q.append([a.clone(), b.clone()]);
        assert_eq!(q.select(0), Some(a.clone()));
        assert_eq!(q.step(1, RepeatMode::Off), Some(b));
        assert_eq!(q.step(1, RepeatMode::Off), None);
        assert_eq!(q.step(1, RepeatMode::All), Some(a));
    }
    #[test]
    fn queue_deduplicates_paths_and_rejects_bad_index() {
        let a = PathBuf::from("a.ogg");
        let mut q = Queue::new();
        q.append([a.clone(), a.clone()]);
        assert_eq!(q.tracks.len(), 1);
        assert_eq!(q.select(9), None);
    }
    #[test]
    fn queue_remove_and_reorder_keep_current_track_identity() {
        let paths = [
            PathBuf::from("a.mp3"),
            PathBuf::from("b.mp3"),
            PathBuf::from("c.mp3"),
        ];
        let mut q = Queue::new();
        q.append(paths.clone());
        q.select(1);
        assert!(q.move_item(1, 2));
        assert_eq!(q.current, Some(2));
        assert_eq!(q.tracks[2], paths[1]);
        q.remove(0);
        assert_eq!(q.current, Some(1));
        assert_eq!(q.tracks[1], paths[1]);
        q.remove(1);
        assert_eq!(q.current, None);
        assert_eq!(q.remove(9), None);
    }
    #[test]
    fn playlists_dedupe_remove_reorder_and_keep_unicode_paths() {
        let first = PathBuf::from("/home/user/Музыка/мой трек.flac");
        let second = PathBuf::from("/home/user/Музыка/другой трек.mp3");
        let mut playlist = Playlist {
            name: "Любимое".into(),
            tracks: vec![],
        };
        assert_eq!(
            playlist.add_paths([first.clone(), second.clone(), first.clone()]),
            2
        );
        assert!(playlist.move_path(&first, &second));
        assert_eq!(playlist.tracks, vec![second.clone(), first.clone()]);
        assert!(playlist.remove_path(&second));
        assert!(!playlist.remove_path(&second));
        assert_eq!(playlist.tracks, vec![first]);
    }
    #[test]
    fn rescan_reports_missing_paths_and_clears_them_when_restored() {
        let old = vec![
            PathBuf::from("/music/old.mp3"),
            PathBuf::from("/music/keep.flac"),
        ];
        let current = vec![
            PathBuf::from("/music/keep.flac"),
            PathBuf::from("/music/new.ogg"),
        ];
        let mut missing = Vec::new();
        assert_eq!(reconcile_missing_paths(&old, &current, &mut missing), 1);
        assert_eq!(missing, vec![PathBuf::from("/music/old.mp3")]);
        let restored = vec![
            PathBuf::from("/music/old.mp3"),
            PathBuf::from("/music/keep.flac"),
        ];
        assert_eq!(reconcile_missing_paths(&old, &restored, &mut missing), 0);
        assert!(missing.is_empty());
    }
    #[test]
    fn settings_round_trip_and_corrupt_file_falls_back() {
        let dir = std::env::temp_dir().join(format!("nexoramusic-test-{}", std::process::id()));
        let path = dir.join("settings.json");
        let mut s = Settings::default();
        s.volume = 0.22;
        s.repeat = RepeatMode::One;
        s.playlists.push(Playlist {
            name: "Тест".into(),
            tracks: vec![PathBuf::from("/музыка/мой трек.flac")],
        });
        s.save(&path).unwrap();
        let loaded = Settings::load(&path);
        assert_eq!(loaded.volume, 0.22);
        assert_eq!(loaded.repeat, RepeatMode::One);
        assert_eq!(
            loaded.playlists[0].tracks[0],
            PathBuf::from("/музыка/мой трек.flac")
        );
        fs::write(&path, b"bad json").unwrap();
        assert_eq!(Settings::load(&path).volume, DEFAULT_VOLUME);
        let _ = fs::remove_dir_all(dir);
    }
}
