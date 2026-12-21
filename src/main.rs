use gio::prelude::*;
use gst::prelude::*;
use gtk::prelude::*;
use serde::{Deserialize, Serialize};
use std::{cell::{Cell, RefCell}, collections::HashSet, fs, path::{Path, PathBuf}, rc::Rc, sync::mpsc::{self, Receiver, TryRecvError}, time::Duration};
mod library;
use library::{scan_roots, ScanResult, Track};

const APP_ID: &str = "org.nexora.Music";
const DEFAULT_VOLUME: f64 = 0.35;
const MAX_VISIBLE_ROWS: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum RepeatMode { Off, All, One }
impl Default for RepeatMode { fn default() -> Self { Self::Off } }
impl RepeatMode {
    fn next(self) -> Self { match self { Self::Off => Self::All, Self::All => Self::One, Self::One => Self::Off } }
    fn label(self) -> &'static str { match self { Self::Off => "Повтор: выкл.", Self::All => "Повтор: всё", Self::One => "Повтор: трек" } }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Playlist { name: String, tracks: Vec<PathBuf> }
impl Playlist {
    fn add_paths(&mut self, paths: impl IntoIterator<Item=PathBuf>) -> usize {
        let before=self.tracks.len(); for path in paths { if !self.tracks.contains(&path) { self.tracks.push(path); } } self.tracks.len()-before
    }
    fn remove_path(&mut self, path: &Path) -> bool {
        if let Some(index)=self.tracks.iter().position(|p|p.as_path()==path) { self.tracks.remove(index); true } else { false }
    }
    fn move_path(&mut self, from: &Path, to: &Path) -> bool {
        let Some(from)=self.tracks.iter().position(|p|p.as_path()==from) else { return false; };
        let Some(to)=self.tracks.iter().position(|p|p.as_path()==to) else { return false; };
        self.tracks.swap(from,to); true
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    volume: f64,
    repeat: RepeatMode,
    shuffle: bool,
    playlists: Vec<Playlist>,
    recent: Vec<PathBuf>,
    music_folders: Vec<PathBuf>,
    indexed_paths: Vec<PathBuf>,
    missing_paths: Vec<PathBuf>,
}
impl Default for Settings {
    fn default() -> Self { Self { volume: DEFAULT_VOLUME, repeat: RepeatMode::Off, shuffle: false, playlists: vec![], recent: vec![], music_folders: vec![], indexed_paths: vec![], missing_paths: vec![] } }
}
impl Settings {
    fn load(path: &Path) -> Self { fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default() }
    fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() { fs::create_dir_all(parent)?; }
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?)?;
        fs::rename(tmp, path)
    }
}

#[derive(Debug, Clone)]
struct Queue { tracks: Vec<PathBuf>, current: Option<usize> }
impl Queue {
    fn new() -> Self { Self { tracks: vec![], current: None } }
    fn append(&mut self, paths: impl IntoIterator<Item=PathBuf>) { for p in paths { if !self.tracks.contains(&p) { self.tracks.push(p); } } }
    fn select(&mut self, i: usize) -> Option<PathBuf> { if i < self.tracks.len() { self.current=Some(i); self.tracks.get(i).cloned() } else { None } }
    fn remove(&mut self, index: usize) -> Option<PathBuf> {
        if index>=self.tracks.len() { return None; }
        if self.current==Some(index) { self.current=None; }
        else if self.current.is_some_and(|current|current>index) { self.current=self.current.map(|current|current-1); }
        Some(self.tracks.remove(index))
    }
    fn move_item(&mut self, from: usize, to: usize) -> bool {
        if from>=self.tracks.len() || to>=self.tracks.len() { return false; }
        self.tracks.swap(from,to);
        if self.current==Some(from) { self.current=Some(to); } else if self.current==Some(to) { self.current=Some(from); }
        true
    }
    fn step(&mut self, direction: isize, repeat: RepeatMode) -> Option<PathBuf> {
        if self.tracks.is_empty() { return None; }
        if self.current.is_none() { return if direction>0 { self.select(0) } else { None }; }
        let old = self.current.unwrap_or(0);
        let next = old as isize + direction;
        let idx = if (0..self.tracks.len() as isize).contains(&next) { next as usize }
            else if repeat == RepeatMode::All { if direction > 0 { 0 } else { self.tracks.len()-1 } }
            else { return None };
        self.select(idx)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LibraryPage { Queue, Tracks, Artists, Albums, Folders, Playlists, PlaylistTracks, NowPlaying, Missing }
#[derive(Debug, Clone, Copy)]
enum SortMode { Title, Artist, Album }
#[derive(Debug, Clone)]
enum GroupAction { Artist(String), Album{album:String,artist:String}, Folder(PathBuf), Playlist(String) }

struct Player {
    pipeline: gst::Element,
    bus: gst::Bus,
    queue: Queue,
    library: Vec<Track>,
    page: LibraryPage,
    sort: SortMode,
    filter: Option<GroupAction>,
    selected_playlist: Option<String>,
    selected_row: Rc<Cell<Option<usize>>>,
    visible_paths: Vec<PathBuf>,
    group_actions: Vec<GroupAction>,
    row_count: usize,
    scan_rx: Option<Receiver<ScanResult>>,
    scan_roots: Option<Vec<PathBuf>>,
    scan_again: bool,
    settings: Settings,
    settings_path: PathBuf,
    play_button: gtk::Button,
    track_title: gtk::Label,
    track_artist: gtk::Label,
    status: gtk::Label,
    time_label: gtk::Label,
    seek: gtk::Scale,
    list: gtk::ListBox,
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
    updating_seek: bool,
    muted: bool,
    closed: bool,
}
impl Player {
    fn save(&self) { if let Err(e)=self.settings.save(&self.settings_path) { self.set_status(&format!("Не удалось сохранить настройки: {e}")); } }
    fn set_status(&self, text: &str) { self.status.set_text(text); }
    fn play_path(&mut self, index: usize) {
        let Some(path) = self.queue.select(index) else { return; };
        if !path.exists() { self.set_status(&format!("Файл не найден: {}", path.display())); return; }
        let uri = gio::File::for_path(&path).uri();
        let _ = self.pipeline.set_state(gst::State::Null);
        self.pipeline.set_property("uri", uri.as_str());
        match self.pipeline.set_state(gst::State::Playing) {
            Ok(_) => {
                let metadata=self.track_for_path(&path);
                self.track_title.set_text(&metadata.title);
                self.track_artist.set_text(&metadata.artist);
                let texture=metadata.cover.as_ref().and_then(|bytes|gtk::gdk::Texture::from_bytes(&glib::Bytes::from(bytes.as_ref())).ok()).filter(|image|image.width()<=2048 && image.height()<=2048);
                self.cover_image.set_paintable(texture.as_ref()); self.now_picture.set_paintable(texture.as_ref());
                self.cover_fallback.set_visible(texture.is_none());
                self.play_button.set_label("⏸");
                self.set_status("Воспроизведение");
                self.settings.recent.retain(|recent|recent!=&path);
                self.settings.recent.insert(0,path.clone());
                self.settings.recent.truncate(50);
                if self.page==LibraryPage::Queue { if let Some(row)=self.list.row_at_index(index as i32) { self.list.select_row(Some(&row)); } }
                if self.page==LibraryPage::NowPlaying { self.refresh_list(); }
            }
            Err(e) => self.set_status(&format!("Не удалось запустить воспроизведение: {e}")),
        }
    }
    fn add_paths(&mut self, paths: Vec<PathBuf>) {
        let supported = ["mp3", "flac", "wav", "ogg", "oga", "opus", "m4a", "aac", "aif", "aiff"];
        let mut added = 0;
        for p in paths {
            if p.is_file() && p.extension().and_then(|x| x.to_str()).is_some_and(|x| supported.iter().any(|s| s.eq_ignore_ascii_case(x))) {
                if !self.queue.tracks.contains(&p) { self.queue.tracks.push(p); added += 1; }
            } else if p.is_file() { self.set_status(&format!("Формат не распознан как аудио: {}", p.display())); }
        }
        if added > 0 { self.page=LibraryPage::Queue; self.sort_control.set_sensitive(false); self.filter=None; }
        self.refresh_list();
        if added > 0 { self.set_status(&format!("Добавлено в очередь: {added}")); }
        if self.queue.current.is_none() && !self.queue.tracks.is_empty() { self.play_path(0); }
    }
    fn refresh_list(&mut self) {
        while let Some(child)=self.list.first_child() { self.list.remove(&child); }
        self.visible_paths.clear(); self.group_actions.clear(); self.row_count=0; self.selected_row.set(None);
        let query=self.search.text().to_string().to_lowercase();
        match self.page {
            LibraryPage::Queue => {
                self.heading.set_text("Очередь воспроизведения");
                for index in 0..self.queue.tracks.len() {
                    if self.row_count>=MAX_VISIBLE_ROWS { break; }
                    let path=self.queue.tracks[index].clone(); let track=self.track_for_path(&path);
                    if query.is_empty() || format!("{} {} {}",track.title,track.artist,track.album).to_lowercase().contains(&query) { self.append_track(&track); }
                }
            }
            LibraryPage::Tracks => {
                self.heading.set_text("Все треки");
                let filter=self.filter.clone();
                let mut indexes:Vec<usize>=self.library.iter().enumerate().filter_map(|(i,t)| {
                    let searchable=format!("{} {} {}",t.title,t.artist,t.album).to_lowercase();
                    if !query.is_empty() && !searchable.contains(&query) { return None; }
                    let matches=match &filter {
                        Some(GroupAction::Artist(v))=>&t.artist==v,
                        Some(GroupAction::Album{album,artist})=>&t.album==album && &t.artist==artist,
                        Some(GroupAction::Folder(v))=>t.path.starts_with(v),
                        Some(GroupAction::Playlist(_))=>false,
                        None=>true,
                    };
                    matches.then_some(i)
                }).collect();
                indexes.sort_by(|&ai,&bi| { let a=&self.library[ai]; let b=&self.library[bi]; match self.sort {
                    SortMode::Title=>a.title.to_lowercase().cmp(&b.title.to_lowercase()),
                    SortMode::Artist=>a.artist.to_lowercase().cmp(&b.artist.to_lowercase()).then_with(||a.title.to_lowercase().cmp(&b.title.to_lowercase())),
                    SortMode::Album=>a.album.to_lowercase().cmp(&b.album.to_lowercase()).then_with(||a.title.to_lowercase().cmp(&b.title.to_lowercase())),
                }});
                for i in indexes.into_iter().take(MAX_VISIBLE_ROWS) { let track=self.library[i].clone(); self.append_track(&track); }
            }
            LibraryPage::Artists => {
                self.heading.set_text("Исполнители");
                let mut groups=std::collections::BTreeMap::<String,usize>::new();
                for t in &self.library { *groups.entry(t.artist.clone()).or_default()+=1; }
                for (name,count) in groups { if query.is_empty() || name.to_lowercase().contains(&query) { self.append_group(&format!("{name}\n{count} треков"),GroupAction::Artist(name)); } }
            }
            LibraryPage::Albums => {
                self.heading.set_text("Альбомы");
                let mut groups=std::collections::BTreeMap::<(String,String),usize>::new();
                for t in &self.library { *groups.entry((t.album.clone(),t.artist.clone())).or_default()+=1; }
                for ((album,artist),count) in groups { if query.is_empty() || format!("{album} {artist}").to_lowercase().contains(&query) { self.append_group(&format!("{album}\n{artist} · {count} треков"),GroupAction::Album{album,artist}); } }
            }
            LibraryPage::Folders => {
                self.heading.set_text("Папки с музыкой");
                for folder in self.settings.music_folders.clone() { if query.is_empty() || folder.to_string_lossy().to_lowercase().contains(&query) { self.append_group(&folder.display().to_string(),GroupAction::Folder(folder)); } }
            }
            LibraryPage::Playlists => {
                self.heading.set_text("Плейлисты");
                for playlist in self.settings.playlists.clone() { if query.is_empty() || playlist.name.to_lowercase().contains(&query) { self.append_group(&format!("{}\n{} треков",playlist.name,playlist.tracks.len()),GroupAction::Playlist(playlist.name)); } }
            }
            LibraryPage::PlaylistTracks => {
                self.heading.set_text(self.selected_playlist.as_deref().unwrap_or("Плейлист"));
                if let Some(playlist_index)=self.selected_playlist.as_ref().and_then(|name|self.settings.playlists.iter().position(|p|&p.name==name)) {
                    let count=self.settings.playlists[playlist_index].tracks.len();
                    for i in 0..count {
                        if self.row_count>=MAX_VISIBLE_ROWS { break; }
                        let path=self.settings.playlists[playlist_index].tracks[i].clone(); let track=self.track_for_path(&path);
                        if query.is_empty() || format!("{} {} {}",track.title,track.artist,track.album).to_lowercase().contains(&query) { self.append_track(&track); }
                    }
                }
            }
            LibraryPage::NowPlaying => {
                self.heading.set_text("Сейчас играет");
                if let Some(path)=self.queue.current.and_then(|i|self.queue.tracks.get(i)) {
                    let track=self.track_for_path(path);
                    self.append_row(&format!("♫\n{}\n{}\n{} · {}",track.title,track.artist,track.album,format_time(track.duration_seconds)),"now-playing");
                } else { self.append_row("Ничего не играет","now-playing"); }
            }
            LibraryPage::Missing => {
                self.heading.set_text("Пропавшие файлы — можно убрать из медиатеки");
                for i in 0..self.settings.missing_paths.len() { if self.row_count>=MAX_VISIBLE_ROWS { break; } let path=self.settings.missing_paths[i].clone(); let track=self.track_for_path(&path); self.append_track(&track); }
            }
        }
        if self.row_count>=MAX_VISIBLE_ROWS { self.set_status("Показаны первые 1000 записей; уточните запрос поиска для просмотра остальных"); }
    }
    fn set_page(&mut self, page: LibraryPage) { self.page=page; self.sort_control.set_sensitive(page==LibraryPage::Tracks); self.filter=None; self.selected_row.set(None); self.refresh_list(); }
    fn create_playlist(&mut self, name: String) {
        let name=name.trim().to_owned();
        if name.is_empty() { self.set_status("Введите название плейлиста"); return; }
        if self.settings.playlists.iter().any(|p|p.name.eq_ignore_ascii_case(&name)) { self.set_status("Плейлист с таким названием уже существует"); return; }
        self.settings.playlists.push(Playlist{name:name.clone(),tracks:vec![]}); self.selected_playlist=Some(name); self.save(); self.set_page(LibraryPage::PlaylistTracks);
    }
    fn rename_selected_playlist(&mut self, name: String) {
        let name=name.trim().to_owned();
        if name.is_empty() { self.set_status("Введите название плейлиста"); return; }
        let Some(old)=self.selected_playlist.clone() else { self.set_status("Сначала выберите плейлист"); return; };
        if self.settings.playlists.iter().any(|p|p.name!=old && p.name.eq_ignore_ascii_case(&name)) { self.set_status("Плейлист с таким названием уже существует"); return; }
        let renamed=if let Some(item)=self.settings.playlists.iter_mut().find(|p|p.name==old) { item.name=name.clone(); true } else { false };
        if renamed { self.selected_playlist=Some(name); self.save(); self.refresh_list(); }
    }
    fn delete_selected_playlist(&mut self) {
        let Some(name)=self.selected_playlist.clone() else { self.set_status("Сначала выберите плейлист"); return; };
        self.settings.playlists.retain(|p|p.name!=name); self.selected_playlist=None; self.save(); self.set_page(LibraryPage::Playlists);
    }
    fn add_visible_tracks_to_playlist(&mut self) {
        let Some(name)=self.selected_playlist.clone() else { self.set_status("Выберите плейлист, затем нажмите «Добавить список»"); return; };
        let paths=if let Some(index)=self.selected_row.get().filter(|i|*i<self.visible_paths.len()) { vec![self.visible_paths[index].clone()] } else if self.page==LibraryPage::Queue { self.queue.tracks.clone() } else { self.visible_paths.clone() };
        let added=self.settings.playlists.iter_mut().find(|p|p.name==name).map(|item|item.add_paths(paths));
        if let Some(added)=added { self.save(); self.refresh_list(); self.set_status(&format!("Добавлено в плейлист: {added}")); }
    }
    fn remove_selected_track(&mut self) {
        let Some(index)=self.selected_row.get() else { self.set_status("Выберите трек в списке"); return; };
        let Some(path)=self.visible_paths.get(index).cloned() else { return; };
        match self.page {
            LibraryPage::Queue=>{
                let Some(queue_index)=self.queue.tracks.iter().position(|p|p==&path) else { return; };
                if self.queue.current==Some(queue_index) { let _=self.pipeline.set_state(gst::State::Null); self.track_title.set_text("Ничего не играет"); self.track_artist.set_text("Выберите аудиофайл"); self.cover_image.set_paintable(None::<&gtk::gdk::Texture>); self.now_picture.set_paintable(None::<&gtk::gdk::Texture>); self.cover_fallback.set_visible(true); self.play_button.set_label("▶"); }
                self.queue.remove(queue_index); self.set_status("Трек удалён из очереди; файл на диске не изменён");
            }
            LibraryPage::PlaylistTracks=>{
                let removed=self.selected_playlist.as_ref().and_then(|name|self.settings.playlists.iter_mut().find(|p|&p.name==name)).is_some_and(|playlist|playlist.remove_path(&path));
                if removed { self.save(); self.set_status("Трек удалён из плейлиста; файл на диске не изменён"); }
            }
            LibraryPage::Missing=>{
                self.settings.missing_paths.retain(|p|p!=&path); self.save(); self.set_status("Пропавший путь убран из медиатеки; исходные данные не удалены");
            }
            _=>{ self.set_status("Удаление доступно только в очереди и пользовательских плейлистах"); return; }
        }
        self.refresh_list();
    }
    fn move_selected_track(&mut self, direction: isize) {
        let Some(visible_index)=self.selected_row.get() else { self.set_status("Выберите трек в списке"); return; };
        let target_visible=visible_index as isize+direction;
        if target_visible<0 || target_visible>=self.visible_paths.len() as isize { return; }
        let source_path=self.visible_paths[visible_index].clone(); let target_path=self.visible_paths[target_visible as usize].clone();
        match self.page {
            LibraryPage::Queue=>{
                let Some(from)=self.queue.tracks.iter().position(|p|p==&source_path) else { return; };
                let Some(to)=self.queue.tracks.iter().position(|p|p==&target_path) else { return; };
                self.queue.move_item(from,to);
            }
            LibraryPage::PlaylistTracks=>{
                let moved=self.selected_playlist.as_ref().and_then(|name|self.settings.playlists.iter_mut().find(|p|&p.name==name)).is_some_and(|playlist|playlist.move_path(&source_path,&target_path));
                if moved { self.save(); }
            }
            _=>{ self.set_status("Изменение порядка доступно в очереди и плейлистах"); return; }
        }
        self.refresh_list();
    }
    fn track_for_path(&self, path: &Path) -> Track {
        self.library.iter().find(|t|t.path.as_path()==path).cloned().unwrap_or_else(||Track {
            path:path.to_path_buf(), title:path.file_stem().and_then(|s|s.to_str()).unwrap_or("Неизвестное название").to_owned(),
            artist:"Исполнитель не указан".into(), album:"Альбом не указан".into(), duration_seconds:0, cover:None,
        })
    }
    fn append_track(&mut self, track: &Track) {
        if self.row_count>=MAX_VISIBLE_ROWS { return; }
        let index=self.visible_paths.len(); self.visible_paths.push(track.path.clone());
        self.append_row(&format!("{}\n{} · {} · {}",track.title,track.artist,track.album,format_time(track.duration_seconds)),&format!("track:{index}"));
    }
    fn append_group(&mut self, text: &str, action: GroupAction) {
        if self.row_count>=MAX_VISIBLE_ROWS { return; }
        let index=self.group_actions.len(); self.group_actions.push(action);
        self.append_row(text,&format!("group:{index}"));
    }
    fn append_row(&mut self, text: &str, name: &str) {
        if self.row_count>=MAX_VISIBLE_ROWS { return; }
        self.row_count+=1;
        let label=gtk::Label::new(Some(text)); label.set_xalign(0.0); label.add_css_class("track-label"); label.set_wrap(true);
        let row=gtk::ListBoxRow::new(); row.set_activatable(true); row.set_selectable(true); row.set_widget_name(name);
        if name=="now-playing" {
            label.add_css_class("now-playing-text"); row.add_css_class("now-playing-row");
            let art=gtk::Overlay::new(); art.set_size_request(300,300); art.set_child(Some(&self.now_picture));
            let fallback=gtk::Label::new(Some("♫")); fallback.add_css_class("now-cover-placeholder"); fallback.set_visible(self.now_picture.paintable().is_none()); art.add_overlay(&fallback);
            let stage=gtk::Box::new(gtk::Orientation::Vertical,18); stage.set_halign(gtk::Align::Center); stage.set_valign(gtk::Align::Center); stage.append(&art); stage.append(&label); row.set_child(Some(&stage));
        } else { row.set_child(Some(&label)); }
        self.list.append(&row);
    }
    fn activate_row(&mut self, row: &gtk::ListBoxRow) {
        let name=row.widget_name();
        if let Some(index)=name.strip_prefix("track:").and_then(|s|s.parse::<usize>().ok()) {
            if let Some(path)=self.visible_paths.get(index).cloned() {
                if !self.queue.tracks.contains(&path) { self.queue.tracks.push(path.clone()); }
                if let Some(i)=self.queue.tracks.iter().position(|p|p==&path) { self.play_path(i); }
            }
        } else if let Some(index)=name.strip_prefix("group:").and_then(|s|s.parse::<usize>().ok()) {
            if let Some(action)=self.group_actions.get(index).cloned() {
                match action {
                    GroupAction::Playlist(name)=>{ self.selected_playlist=Some(name); self.page=LibraryPage::PlaylistTracks; self.sort_control.set_sensitive(false); }
                    GroupAction::Folder(path)=>{ self.filter=Some(GroupAction::Folder(path)); self.page=LibraryPage::Tracks; self.sort_control.set_sensitive(true); }
                    other=>{ self.filter=Some(other); self.page=LibraryPage::Tracks; self.sort_control.set_sensitive(true); }
                }
                self.refresh_list();
            }
        }
    }
    fn toggle_play(&mut self) {
        match self.pipeline.current_state() {
            gst::State::Playing => { let _=self.pipeline.set_state(gst::State::Paused); self.play_button.set_label("▶"); self.set_status("Пауза"); }
            _ if self.queue.current.is_some() => { let _=self.pipeline.set_state(gst::State::Playing); self.play_button.set_label("⏸"); self.set_status("Воспроизведение"); }
            _ if !self.queue.tracks.is_empty() => self.play_path(0),
            _ => self.set_status("Сначала откройте аудиофайл"),
        }
    }
    fn stop(&mut self) {
        let _=self.pipeline.set_state(gst::State::Null);
        self.play_button.set_label("▶");
        self.set_status("Остановлено");
    }
    fn next(&mut self, direction: isize) {
        let mode=self.settings.repeat;
        if let Some(i)=self.queue.current {
            let count=self.queue.tracks.len();
            if direction > 0 && i+1==count && mode==RepeatMode::One { self.play_path(i); return; }
            if direction > 0 && self.settings.shuffle && count > 1 {
                let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d|d.as_nanos() as usize).unwrap_or(0);
                let mut next=now % (count-1);
                if next >= i { next+=1; }
                self.play_path(next);
                return;
            }
        }
        if let Some(path)=self.queue.step(direction, mode) {
            let i=self.queue.current.unwrap_or(0);
            if path.exists() { self.play_path(i); } else { self.set_status(&format!("Трек отсутствует: {}", path.display())); }
        } else if direction > 0 {
            let _=self.pipeline.set_state(gst::State::Null);
            self.play_button.set_label("▶");
            self.set_status("Очередь завершена");
        }
    }
}

fn format_time(seconds: u64) -> String { format!("{}:{:02}", seconds/60, seconds%60) }
fn reconcile_missing_paths(previous: &[PathBuf], current: &[PathBuf], missing: &mut Vec<PathBuf>) -> usize {
    let current_set:HashSet<PathBuf>=current.iter().cloned().collect(); let mut added=0;
    missing.retain(|path|!current_set.contains(path));
    for path in previous { if missing.len()>=library::MAX_SCAN_TRACKS { break; } if !current_set.contains(path) && !missing.contains(path) { missing.push(path.clone()); added+=1; } }
    added
}
fn default_music_folders() -> Vec<PathBuf> {
    dirs::audio_dir().or_else(||dirs::home_dir().map(|home|home.join("Music"))).into_iter().collect()
}
fn main() -> glib::ExitCode {
    let app=gtk::Application::builder().application_id(APP_ID).flags(gio::ApplicationFlags::HANDLES_OPEN).build();
    let state: Rc<RefCell<Option<Rc<RefCell<Player>>>>> = Rc::new(RefCell::new(None));
    let activate_state=state.clone();
    app.connect_activate(move |app| { if activate_state.borrow().is_none() { build_ui(app, &activate_state); } });
    let open_state=state.clone();
    app.connect_open(move |app, files, _| {
        if open_state.borrow().is_none() { build_ui(app, &open_state); }
        let paths=files.iter().filter_map(|f| f.path()).collect();
        if let Some(player)=open_state.borrow().as_ref() { player.borrow_mut().add_paths(paths); }
    });
    app.run_with_args(&std::env::args().collect::<Vec<_>>())
}

fn show_startup_error(app: &gtk::Application, message: &str) {
    let window=gtk::ApplicationWindow::builder().application(app).title("NexoraMusic — ошибка запуска").default_width(520).default_height(210).build();
    let label=gtk::Label::new(Some(message)); label.set_wrap(true); label.set_margin_top(28); label.set_margin_bottom(28); label.set_margin_start(28); label.set_margin_end(28); label.add_css_class("muted");
    window.set_child(Some(&label)); window.present();
}

fn build_ui(app: &gtk::Application, state: &Rc<RefCell<Option<Rc<RefCell<Player>>>>>) {
    if let Err(e)=gst::init() { show_startup_error(app, &format!("Не удалось запустить GStreamer: {e}. Установите пакеты gstreamer и gst-plugins-base.")); return; }
    let config=dirs::config_dir().unwrap_or_else(|| PathBuf::from("." )).join("nexoramusic/settings.json");
    let mut settings=Settings::load(&config);
    if settings.music_folders.is_empty() {
        settings.music_folders=default_music_folders();
        let _=settings.save(&config);
    }
    settings.volume=settings.volume.clamp(0.0,1.0);
    let pipeline=match gst::ElementFactory::make("playbin").build() {
        Ok(p)=>p,
        Err(e)=>{ show_startup_error(app, &format!("GStreamer playbin недоступен: {e}. Установите gstreamer и gst-plugins-base.")); return; }
    };
    let bus=match pipeline.bus() { Some(b)=>b, None=>{ show_startup_error(app, "У аудиодвижка отсутствует системная шина сообщений."); return; } };
    let _=pipeline.set_property("volume",settings.volume);
    let window=gtk::ApplicationWindow::builder().application(app).title("NexoraMusic").default_width(1080).default_height(720).build();
    window.set_widget_name("nexoramusic-window");
    window.add_css_class("nexora-window");
    let root=gtk::Box::new(gtk::Orientation::Vertical,0);
    let content=gtk::Box::new(gtk::Orientation::Horizontal,0);
    let sidebar=gtk::Box::new(gtk::Orientation::Vertical,12); sidebar.set_width_request(220); sidebar.add_css_class("sidebar");
    let brand=gtk::Label::new(Some("NEXORA\nMUSIC")); brand.add_css_class("brand"); brand.set_xalign(0.0); sidebar.append(&brand);
    let nav=gtk::Label::new(Some("МЕДИАТЕКА")); nav.add_css_class("section-label"); nav.set_xalign(0.0); sidebar.append(&nav);
    let queue_nav=gtk::Button::with_label("♫  Очередь"); let tracks_nav=gtk::Button::with_label("Все треки");
    let artists_nav=gtk::Button::with_label("Исполнители"); let albums_nav=gtk::Button::with_label("Альбомы"); let folders_nav=gtk::Button::with_label("Папки");
    let playlists_nav=gtk::Button::with_label("Плейлисты"); let now_playing_nav=gtk::Button::with_label("Сейчас играет"); let missing_nav=gtk::Button::with_label("Пропавшие файлы");
    for b in [&queue_nav,&tracks_nav,&artists_nav,&albums_nav,&folders_nav,&playlists_nav,&now_playing_nav,&missing_nav] { b.add_css_class("nav-button"); sidebar.append(b); }
    let spacer=gtk::Box::new(gtk::Orientation::Vertical,0); spacer.set_vexpand(true); sidebar.append(&spacer);
    let folder_button=gtk::Button::with_label("＋  Добавить папку"); folder_button.add_css_class("accent-button"); sidebar.append(&folder_button);
    let rescan_button=gtk::Button::with_label("Пересканировать"); rescan_button.add_css_class("nav-button"); sidebar.append(&rescan_button);
    let open_button=gtk::Button::with_label("Открыть файлы"); open_button.add_css_class("nav-button"); sidebar.append(&open_button);
    let reset_button=gtk::Button::with_label("Сбросить настройки"); reset_button.add_css_class("nav-button"); sidebar.append(&reset_button);
    let main=gtk::Box::new(gtk::Orientation::Vertical,14); main.set_hexpand(true); main.set_vexpand(true); main.set_margin_top(26); main.set_margin_start(28); main.set_margin_end(28); main.set_margin_bottom(18);
    let heading=gtk::Label::new(Some("Очередь воспроизведения")); heading.add_css_class("page-title"); heading.set_xalign(0.0); main.append(&heading);
    let search=gtk::SearchEntry::new(); search.set_placeholder_text(Some("Поиск по названию, исполнителю или альбому")); main.append(&search);
    let sort_dropdown=gtk::DropDown::from_strings(&["Сортировка: название","Сортировка: исполнитель","Сортировка: альбом"]); sort_dropdown.set_halign(gtk::Align::Start); sort_dropdown.set_sensitive(false); main.append(&sort_dropdown);
    let hint=gtk::Label::new(Some("Откройте аудиофайлы или перетащите их сюда. Исходные файлы не изменяются.")); hint.add_css_class("muted"); hint.set_xalign(0.0); hint.set_wrap(true); main.append(&hint);
    let actions=gtk::Box::new(gtk::Orientation::Horizontal,6);
    let create_playlist_button=gtk::Button::with_label("Новый плейлист"); let rename_playlist_button=gtk::Button::with_label("Переименовать");
    let delete_playlist_button=gtk::Button::with_label("Удалить плейлист"); let add_list_button=gtk::Button::with_label("Добавить выбранное / список");
    let move_up_button=gtk::Button::with_label("↑"); let move_down_button=gtk::Button::with_label("↓"); let remove_track_button=gtk::Button::with_label("Убрать трек");
    for button in [&create_playlist_button,&rename_playlist_button,&delete_playlist_button,&add_list_button,&move_up_button,&move_down_button,&remove_track_button] { actions.append(button); }
    main.append(&actions);
    let scroll=gtk::ScrolledWindow::builder().hexpand(true).vexpand(true).build();
    let list=gtk::ListBox::new(); list.set_selection_mode(gtk::SelectionMode::Single); list.add_css_class("track-list"); scroll.set_child(Some(&list)); main.append(&scroll);
    let status=gtk::Label::new(Some("Готово к воспроизведению")); status.add_css_class("status"); status.set_xalign(0.0); main.append(&status);
    content.append(&sidebar); content.append(&main); root.append(&content);
    let playerbar=gtk::Box::new(gtk::Orientation::Horizontal,14); playerbar.set_margin_top(12); playerbar.set_margin_bottom(12); playerbar.set_margin_start(18); playerbar.set_margin_end(18); playerbar.add_css_class("player-bar");
    let cover_image=gtk::Picture::new(); cover_image.set_size_request(52,52); cover_image.set_can_shrink(true);
    let cover_fallback=gtk::Label::new(Some("♫")); cover_fallback.add_css_class("cover-placeholder");
    let cover_box=gtk::Overlay::new(); cover_box.set_size_request(52,52); cover_box.set_child(Some(&cover_image)); cover_box.add_overlay(&cover_fallback);
    let now_picture=gtk::Picture::new(); now_picture.set_size_request(300,300); now_picture.set_can_shrink(true);
    let info=gtk::Box::new(gtk::Orientation::Vertical,3); info.set_width_request(190);
    let title=gtk::Label::new(Some("Ничего не играет")); title.set_xalign(0.0); title.set_ellipsize(gtk::pango::EllipsizeMode::End); title.add_css_class("track-title");
    let artist=gtk::Label::new(Some("Выберите аудиофайл")); artist.set_xalign(0.0); artist.add_css_class("muted"); info.append(&title); info.append(&artist);
    let prev=gtk::Button::with_label("|◀"); let play=gtk::Button::with_label("▶"); play.add_css_class("play-button"); let stop=gtk::Button::with_label("■"); stop.set_tooltip_text(Some("Остановить")); let next=gtk::Button::with_label("▶|");
    let repeat=gtk::Button::with_label(settings.repeat.label()); let shuffle=gtk::ToggleButton::with_label("⤨"); shuffle.set_active(settings.shuffle); shuffle.set_tooltip_text(Some("Случайный следующий трек"));
    let time=gtk::Label::new(Some("0:00 / 0:00")); time.set_width_request(95);
    let seek=gtk::Scale::with_range(gtk::Orientation::Horizontal,0.0,1.0,1.0); seek.set_hexpand(true); seek.set_draw_value(false); seek.set_sensitive(false);
    let volume=gtk::Scale::with_range(gtk::Orientation::Horizontal,0.0,1.0,0.01); volume.set_value(settings.volume); volume.set_draw_value(false); volume.set_width_request(100); volume.set_tooltip_text(Some("Громкость"));
    let mute=gtk::ToggleButton::with_label("◖" ); mute.set_tooltip_text(Some("Выключить звук"));
    playerbar.append(&cover_box); playerbar.append(&info); playerbar.append(&prev); playerbar.append(&play); playerbar.append(&stop); playerbar.append(&next); playerbar.append(&repeat); playerbar.append(&shuffle); playerbar.append(&time); playerbar.append(&seek); playerbar.append(&volume); playerbar.append(&mute);
    root.append(&playerbar); window.set_child(Some(&root));
    let css=gtk::CssProvider::new(); css.load_from_data(include_str!("style.css"));
    gtk::style_context_add_provider_for_display(&gtk::gdk::Display::default().expect("No display"), &css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    let player=Rc::new(RefCell::new(Player { pipeline, bus, queue: Queue::new(), library:Vec::new(), page:LibraryPage::Queue, sort:SortMode::Title, filter:None, selected_playlist:None, selected_row:Rc::new(Cell::new(None)), visible_paths:Vec::new(), group_actions:Vec::new(), row_count:0, scan_rx:None, scan_roots:None, scan_again:false, settings, settings_path:config, play_button:play.clone(), track_title:title, track_artist:artist, status, time_label:time, seek:seek.clone(), list:list.clone(), search:search.clone(), sort_control:sort_dropdown.clone(), volume_control:volume.clone(), shuffle_control:shuffle.clone(), repeat_control:repeat.clone(), mute_control:mute.clone(), cover_image:cover_image.clone(), cover_fallback:cover_fallback.clone(), now_picture:now_picture.clone(), heading:heading.clone(), updating_seek:false, muted:false, closed:false }));
    *state.borrow_mut()=Some(player.clone());
    let p=player.clone(); play.connect_clicked(move |_| p.borrow_mut().toggle_play());
    let p=player.clone(); prev.connect_clicked(move |_| p.borrow_mut().next(-1));
    let p=player.clone(); stop.connect_clicked(move |_| p.borrow_mut().stop());
    let p=player.clone(); next.connect_clicked(move |_| p.borrow_mut().next(1));
    let p=player.clone(); repeat.connect_clicked(move |b| { let mut x=p.borrow_mut(); x.settings.repeat=x.settings.repeat.next(); b.set_label(x.settings.repeat.label()); x.save(); });
    let p=player.clone(); shuffle.connect_toggled(move |b| { let mut x=p.borrow_mut(); x.settings.shuffle=b.is_active(); x.save(); });
    let p=player.clone(); volume.connect_value_changed(move |s| { let mut x=p.borrow_mut(); let v=s.value(); x.settings.volume=v; let _=x.pipeline.set_property("volume", if x.muted {0.0} else {v}); });
    let p=player.clone(); mute.connect_toggled(move |b| { let mut x=p.borrow_mut(); x.muted=b.is_active(); let v=if x.muted {0.0} else {x.settings.volume}; let _=x.pipeline.set_property("volume",v); b.set_label(if x.muted {"×"} else {"◖"}); });
    let p=player.clone(); seek.connect_value_changed(move |s| { let mut x=p.borrow_mut(); if !x.updating_seek { let seconds=s.value().max(0.0) as u64; let _=x.pipeline.seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT, gst::ClockTime::from_seconds(seconds)); } });
    let p=player.clone(); list.connect_row_activated(move |_, row| p.borrow_mut().activate_row(row));
    let selected_row=player.borrow().selected_row.clone();
    list.connect_row_selected(move |_, row| { let index=row.and_then(|r|r.widget_name().strip_prefix("track:").and_then(|s|s.parse::<usize>().ok())); selected_row.set(index); });
    let p=player.clone(); queue_nav.connect_clicked(move |_| p.borrow_mut().set_page(LibraryPage::Queue));
    let p=player.clone(); tracks_nav.connect_clicked(move |_| p.borrow_mut().set_page(LibraryPage::Tracks));
    let p=player.clone(); artists_nav.connect_clicked(move |_| p.borrow_mut().set_page(LibraryPage::Artists));
    let p=player.clone(); albums_nav.connect_clicked(move |_| p.borrow_mut().set_page(LibraryPage::Albums));
    let p=player.clone(); folders_nav.connect_clicked(move |_| p.borrow_mut().set_page(LibraryPage::Folders));
    let p=player.clone(); playlists_nav.connect_clicked(move |_| p.borrow_mut().set_page(LibraryPage::Playlists));
    let p=player.clone(); now_playing_nav.connect_clicked(move |_| p.borrow_mut().set_page(LibraryPage::NowPlaying));
    let p=player.clone(); missing_nav.connect_clicked(move |_| p.borrow_mut().set_page(LibraryPage::Missing));
    let p=player.clone(); create_playlist_button.connect_clicked(move |_| show_playlist_name_dialog(&p,None));
    let p=player.clone(); rename_playlist_button.connect_clicked(move |_| { let name=p.borrow().selected_playlist.clone(); if let Some(name)=name { show_playlist_name_dialog(&p,Some(name)); } else { p.borrow().set_status("Сначала откройте плейлист для переименования"); } });
    let p=player.clone(); delete_playlist_button.connect_clicked(move |_| confirm_delete_playlist(&p));
    let p=player.clone(); add_list_button.connect_clicked(move |_| p.borrow_mut().add_visible_tracks_to_playlist());
    let p=player.clone(); move_up_button.connect_clicked(move |_| p.borrow_mut().move_selected_track(-1));
    let p=player.clone(); move_down_button.connect_clicked(move |_| p.borrow_mut().move_selected_track(1));
    let p=player.clone(); remove_track_button.connect_clicked(move |_| p.borrow_mut().remove_selected_track());
    let p=player.clone(); search.connect_search_changed(move |_| p.borrow_mut().refresh_list());
    let p=player.clone(); sort_dropdown.connect_selected_notify(move |d| { let mut x=p.borrow_mut(); x.sort=match d.selected() { 1=>SortMode::Artist, 2=>SortMode::Album, _=>SortMode::Title }; x.refresh_list(); });
    let p=player.clone(); folder_button.connect_clicked(move |_| open_folder(&p));
    let p=player.clone(); rescan_button.connect_clicked(move |_| start_scan(&p));
    let p=player.clone(); open_button.connect_clicked(move |_| open_files(&p));
    let p=player.clone(); reset_button.connect_clicked(move |_| confirm_reset_settings(&p));
    let p=player.clone(); window.connect_close_request(move |_| { let mut x=p.borrow_mut(); x.save(); let _=x.pipeline.set_state(gst::State::Null); x.closed=true; glib::Propagation::Proceed });
    let p=player.clone();
    let drop_target=gtk::DropTarget::new(gdk_file_list_type(), gtk::gdk::DragAction::COPY);
    drop_target.connect_drop(move |_, value, _, _| {
        if let Ok(files)=value.get::<gtk::gdk::FileList>() { let paths=files.files().iter().filter_map(|f| f.path()).collect(); p.borrow_mut().add_paths(paths); return true; }
        false
    });
    window.add_controller(drop_target);
    let p=player.clone();
    glib::timeout_add_local(Duration::from_millis(200), move || {
        let mut x=p.borrow_mut();
        if x.closed { return glib::ControlFlow::Break; }
        let mut rescan_after=false;
        let scan_message=x.scan_rx.as_ref().map(|rx|rx.try_recv());
        match scan_message {
            Some(Ok(result))=>{
                x.scan_rx=None;
                rescan_after=x.scan_again || x.scan_roots.as_ref().is_some_and(|roots| roots!=&x.settings.music_folders);
                x.scan_again=false; x.scan_roots=None;
                let count=result.tracks.len(); let missing_roots=result.missing_roots.len(); let unreadable=result.unreadable_directories; let truncated=result.truncated;
                let current_paths:Vec<PathBuf>=result.tracks.iter().map(|t|t.path.clone()).collect();
                let current_set:HashSet<PathBuf>=current_paths.iter().cloned().collect();
                let mut newly_missing=0;
                if unreadable==0 {
                    let mut missing_paths=std::mem::take(&mut x.settings.missing_paths);
                    newly_missing=reconcile_missing_paths(&x.settings.indexed_paths,&current_paths,&mut missing_paths);
                    x.settings.missing_paths=missing_paths;
                    x.settings.indexed_paths=current_paths;
                    x.save();
                }
                let mut tracks=result.tracks;
                if unreadable>0 { for old in &x.library { if old.path.exists() && !current_set.contains(&old.path) { tracks.push(old.clone()); } } }
                x.library=tracks; x.refresh_list();
                let mut note=format!("Медиатека обновлена: {count} треков");
                if newly_missing>0 { note.push_str(&format!("; пропали/перемещены: {newly_missing}. Их можно убрать на странице «Пропавшие файлы»")); }
                if missing_roots>0 { note.push_str(&format!("; папок не найдено: {missing_roots}")); }
                if unreadable>0 { note.push_str(&format!("; папок не удалось прочитать: {unreadable}")); }
                if truncated { note.push_str(&format!("; достигнут предел сканирования ({} треков или слишком глубокая структура папок)",library::MAX_SCAN_TRACKS)); }
                x.set_status(&note);
            }
            Some(Err(TryRecvError::Disconnected))=>{ x.scan_rx=None; x.scan_roots=None; x.scan_again=false; x.set_status("Сканирование завершилось с ошибкой"); }
            _=>{}
        }
        if let Some(msg)=x.bus.timed_pop_filtered(gst::ClockTime::ZERO, &[gst::MessageType::Eos, gst::MessageType::Error]) {
            match msg.view() {
                gst::MessageView::Eos(..) => { let mode=x.settings.repeat; if mode==RepeatMode::One { if let Some(i)=x.queue.current { x.play_path(i); } } else { x.next(1); } },
                gst::MessageView::Error(err) => { x.set_status(&format!("Ошибка аудио: {}", err.error())); x.play_button.set_label("▶"); },
                _=>{}
            }
        }
        let pos=x.pipeline.query_position::<gst::ClockTime>().map(|v|v.seconds()).unwrap_or(0);
        let dur=x.pipeline.query_duration::<gst::ClockTime>().map(|v|v.seconds()).unwrap_or(0);
        x.updating_seek=true; x.seek.set_range(0.0, dur.max(1) as f64); x.seek.set_value(pos as f64); x.seek.set_sensitive(dur>0); x.updating_seek=false;
        x.time_label.set_text(&format!("{} / {}",format_time(pos),format_time(dur)));
        drop(x);
        if rescan_after { start_scan(&p); }
        glib::ControlFlow::Continue
    });
    if !player.borrow().settings.music_folders.is_empty() { start_scan(&player); }
    window.present();
}
fn gdk_file_list_type() -> glib::Type { gtk::gdk::FileList::static_type() }
fn open_files(player: &Rc<RefCell<Player>>) {
    let window=player.borrow().list.root().and_downcast::<gtk::Window>();
    let dialog=gtk::FileChooserNative::new(Some("Открыть аудиофайлы"), window.as_ref(), gtk::FileChooserAction::Open, Some("Открыть"), Some("Отмена"));
    dialog.set_select_multiple(true);
    let filter=gtk::FileFilter::new(); filter.set_name(Some("Аудиофайлы"));
    for ext in ["mp3","flac","wav","ogg","oga","opus","m4a","aac","aif","aiff"] { filter.add_suffix(ext); }
    dialog.add_filter(&filter);
    dialog.connect_response({ let p=player.clone(); move |d, response| {
        if response==gtk::ResponseType::Accept { let files=d.files(); let mut paths=vec![]; for i in 0..files.n_items() { if let Some(f)=files.item(i).and_then(|o| o.downcast::<gio::File>().ok()).and_then(|f| f.path()) { paths.push(f); } } p.borrow_mut().add_paths(paths); }
        d.destroy();
    }});
    dialog.show();
}
fn show_playlist_name_dialog(player: &Rc<RefCell<Player>>, existing: Option<String>) {
    let parent=player.borrow().list.root().and_downcast::<gtk::Window>();
    let dialog=gtk::Window::builder().title(if existing.is_some(){"Переименовать плейлист"}else{"Новый плейлист"}).default_width(390).modal(true).build();
    dialog.set_transient_for(parent.as_ref());
    let layout=gtk::Box::new(gtk::Orientation::Vertical,12); layout.set_margin_top(20); layout.set_margin_bottom(20); layout.set_margin_start(20); layout.set_margin_end(20);
    let entry=gtk::Entry::new(); entry.set_placeholder_text(Some("Название плейлиста")); if let Some(name)=existing.as_ref(){entry.set_text(name);} layout.append(&entry);
    let buttons=gtk::Box::new(gtk::Orientation::Horizontal,8); buttons.set_halign(gtk::Align::End);
    let cancel=gtk::Button::with_label("Отмена"); let save=gtk::Button::with_label("Сохранить"); save.add_css_class("accent-button"); buttons.append(&cancel); buttons.append(&save); layout.append(&buttons); dialog.set_child(Some(&layout));
    let d=dialog.clone(); cancel.connect_clicked(move |_|d.close());
    let d=dialog.clone(); let p=player.clone(); let value=entry.clone(); save.connect_clicked(move |_| { let name=value.text().to_string(); if existing.is_some(){p.borrow_mut().rename_selected_playlist(name);}else{p.borrow_mut().create_playlist(name);} d.close(); });
    dialog.present(); entry.grab_focus();
}
fn confirm_delete_playlist(player: &Rc<RefCell<Player>>) {
    let name=player.borrow().selected_playlist.clone();
    let Some(name)=name else { player.borrow().set_status("Сначала откройте плейлист для удаления"); return; };
    let parent=player.borrow().list.root().and_downcast::<gtk::Window>();
    let dialog=gtk::Window::builder().title("Удалить плейлист?").default_width(420).modal(true).build(); dialog.set_transient_for(parent.as_ref());
    let layout=gtk::Box::new(gtk::Orientation::Vertical,12); layout.set_margin_top(20); layout.set_margin_bottom(20); layout.set_margin_start(20); layout.set_margin_end(20);
    let label=gtk::Label::new(Some(&format!("Удалить плейлист «{name}»? Исходные аудиофайлы останутся на диске."))); label.set_wrap(true); layout.append(&label);
    let buttons=gtk::Box::new(gtk::Orientation::Horizontal,8); buttons.set_halign(gtk::Align::End); let cancel=gtk::Button::with_label("Отмена"); let delete=gtk::Button::with_label("Удалить"); buttons.append(&cancel); buttons.append(&delete); layout.append(&buttons); dialog.set_child(Some(&layout));
    let d=dialog.clone(); cancel.connect_clicked(move |_|d.close()); let d=dialog.clone(); let p=player.clone(); delete.connect_clicked(move |_|{p.borrow_mut().delete_selected_playlist();d.close();}); dialog.present();
}
fn confirm_reset_settings(player: &Rc<RefCell<Player>>) {
    let parent=player.borrow().list.root().and_downcast::<gtk::Window>();
    let dialog=gtk::Window::builder().title("Сбросить настройки?").default_width(440).modal(true).build(); dialog.set_transient_for(parent.as_ref());
    let layout=gtk::Box::new(gtk::Orientation::Vertical,12); layout.set_margin_top(20); layout.set_margin_bottom(20); layout.set_margin_start(20); layout.set_margin_end(20);
    let label=gtk::Label::new(Some("Громкость, режим повтора, перемешивание, папки медиатеки и история вернутся к значениям по умолчанию. Пользовательские плейлисты и аудиофайлы сохранятся.")); label.set_wrap(true); layout.append(&label);
    let buttons=gtk::Box::new(gtk::Orientation::Horizontal,8); buttons.set_halign(gtk::Align::End); let cancel=gtk::Button::with_label("Отмена"); let reset=gtk::Button::with_label("Сбросить"); buttons.append(&cancel); buttons.append(&reset); layout.append(&buttons); dialog.set_child(Some(&layout));
    let d=dialog.clone(); cancel.connect_clicked(move |_|d.close());
    let d=dialog.clone(); let p=player.clone(); reset.connect_clicked(move |_| {
        let (volume,shuffle,mute,sort)={
            let mut x=p.borrow_mut();
            x.settings.volume=DEFAULT_VOLUME; x.settings.repeat=RepeatMode::Off; x.settings.shuffle=false; x.settings.music_folders=default_music_folders(); x.settings.recent.clear(); x.settings.indexed_paths.clear(); x.settings.missing_paths.clear();
            x.sort=SortMode::Title; x.muted=false; let _=x.pipeline.set_property("volume",DEFAULT_VOLUME); x.repeat_control.set_label(RepeatMode::Off.label());
            x.save(); (x.volume_control.clone(),x.shuffle_control.clone(),x.mute_control.clone(),x.sort_control.clone())
        };
        volume.set_value(DEFAULT_VOLUME); shuffle.set_active(false); mute.set_active(false); sort.set_selected(0); start_scan(&p); d.close();
    });
    dialog.present();
}
fn open_folder(player: &Rc<RefCell<Player>>) {
    let parent=player.borrow().list.root().and_downcast::<gtk::Window>();
    let dialog=gtk::FileChooserNative::new(Some("Добавить папки с музыкой"),parent.as_ref(),gtk::FileChooserAction::SelectFolder,Some("Добавить"),Some("Отмена"));
    dialog.set_select_multiple(true);
    dialog.connect_response({ let p=player.clone(); move |d,response| {
        if response==gtk::ResponseType::Accept {
            let files=d.files(); let roots:Vec<PathBuf>=(0..files.n_items()).filter_map(|i|files.item(i).and_then(|o|o.downcast::<gio::File>().ok()).and_then(|f|f.path())).filter(|path|path.is_dir()).collect();
            if !roots.is_empty() {
                { let mut x=p.borrow_mut(); for root in roots { if !x.settings.music_folders.contains(&root) { x.settings.music_folders.push(root); } } x.settings.music_folders.sort(); x.save(); x.set_page(LibraryPage::Folders); }
                start_scan(&p);
            }
        }
        d.destroy();
    }});
    dialog.show();
}
fn start_scan(player: &Rc<RefCell<Player>>) {
    let roots=player.borrow().settings.music_folders.clone();
    if roots.is_empty() { player.borrow().set_status("Сначала добавьте папку с музыкой"); return; }
    let (sender,receiver)=mpsc::channel();
    {
        let mut x=player.borrow_mut();
        if x.scan_rx.is_some() { x.scan_again=true; x.set_status("Добавлена папка; повторное сканирование начнётся после текущего"); return; }
        x.scan_roots=Some(roots.clone()); x.scan_rx=Some(receiver); x.set_status("Сканирование медиатеки в фоне…");
    }
    std::thread::spawn(move || { let result=scan_roots(&roots); let _=sender.send(result); });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn queue_moves_and_wraps_only_in_repeat_all() {
        let a=PathBuf::from("one.mp3"); let b=PathBuf::from("two.mp3"); let mut q=Queue::new(); q.append([a.clone(),b.clone()]);
        assert_eq!(q.select(0),Some(a.clone())); assert_eq!(q.step(1,RepeatMode::Off),Some(b)); assert_eq!(q.step(1,RepeatMode::Off),None);
        assert_eq!(q.step(1,RepeatMode::All),Some(a));
    }
    #[test] fn queue_deduplicates_paths_and_rejects_bad_index() { let a=PathBuf::from("a.ogg"); let mut q=Queue::new(); q.append([a.clone(),a.clone()]); assert_eq!(q.tracks.len(),1); assert_eq!(q.select(9),None); }
    #[test] fn queue_remove_and_reorder_keep_current_track_identity() {
        let paths=[PathBuf::from("a.mp3"),PathBuf::from("b.mp3"),PathBuf::from("c.mp3")]; let mut q=Queue::new(); q.append(paths.clone()); q.select(1);
        assert!(q.move_item(1,2)); assert_eq!(q.current,Some(2)); assert_eq!(q.tracks[2],paths[1]);
        q.remove(0); assert_eq!(q.current,Some(1)); assert_eq!(q.tracks[1],paths[1]);
        q.remove(1); assert_eq!(q.current,None); assert_eq!(q.remove(9),None);
    }
    #[test] fn playlists_dedupe_remove_reorder_and_keep_unicode_paths() {
        let first=PathBuf::from("/home/user/Музыка/мой трек.flac"); let second=PathBuf::from("/home/user/Музыка/другой трек.mp3");
        let mut playlist=Playlist{name:"Любимое".into(),tracks:vec![]}; assert_eq!(playlist.add_paths([first.clone(),second.clone(),first.clone()]),2);
        assert!(playlist.move_path(&first,&second)); assert_eq!(playlist.tracks,vec![second.clone(),first.clone()]);
        assert!(playlist.remove_path(&second)); assert!(!playlist.remove_path(&second)); assert_eq!(playlist.tracks,vec![first]);
    }
    #[test] fn rescan_reports_missing_paths_and_clears_them_when_restored() {
        let old=vec![PathBuf::from("/music/old.mp3"),PathBuf::from("/music/keep.flac")];
        let current=vec![PathBuf::from("/music/keep.flac"),PathBuf::from("/music/new.ogg")]; let mut missing=Vec::new();
        assert_eq!(reconcile_missing_paths(&old,&current,&mut missing),1); assert_eq!(missing,vec![PathBuf::from("/music/old.mp3")]);
        let restored=vec![PathBuf::from("/music/old.mp3"),PathBuf::from("/music/keep.flac")];
        assert_eq!(reconcile_missing_paths(&old,&restored,&mut missing),0); assert!(missing.is_empty());
    }
    #[test] fn settings_round_trip_and_corrupt_file_falls_back() {
        let dir=std::env::temp_dir().join(format!("nexoramusic-test-{}",std::process::id())); let path=dir.join("settings.json");
        let mut s=Settings::default(); s.volume=0.22; s.repeat=RepeatMode::One; s.playlists.push(Playlist{name:"Тест".into(),tracks:vec![PathBuf::from("/музыка/мой трек.flac")]});
        s.save(&path).unwrap(); let loaded=Settings::load(&path); assert_eq!(loaded.volume,0.22); assert_eq!(loaded.repeat,RepeatMode::One); assert_eq!(loaded.playlists[0].tracks[0],PathBuf::from("/музыка/мой трек.flac"));
        fs::write(&path,b"bad json").unwrap(); assert_eq!(Settings::load(&path).volume,DEFAULT_VOLUME); let _=fs::remove_dir_all(dir);
    }
}
