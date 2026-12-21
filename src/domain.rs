use serde::{Deserialize, Serialize};
use std::{fs, path::{Path, PathBuf}};

pub(crate) const DEFAULT_VOLUME: f64 = 0.35;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum RepeatMode { Off, All, One }
impl Default for RepeatMode { fn default() -> Self { Self::Off } }
impl RepeatMode {
    pub(crate) fn next(self) -> Self { match self { Self::Off => Self::All, Self::All => Self::One, Self::One => Self::Off } }
    pub(crate) fn label(self) -> &'static str { match self { Self::Off => "Повтор: выкл.", Self::All => "Повтор: всё", Self::One => "Повтор: трек" } }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Playlist { pub(crate) name: String, pub(crate) tracks: Vec<PathBuf> }
impl Playlist {
    pub(crate) fn add_paths(&mut self, paths: impl IntoIterator<Item=PathBuf>) -> usize {
        let before=self.tracks.len(); for path in paths { if !self.tracks.contains(&path) { self.tracks.push(path); } } self.tracks.len()-before
    }
    pub(crate) fn remove_path(&mut self, path: &Path) -> bool {
        if let Some(index)=self.tracks.iter().position(|p|p.as_path()==path) { self.tracks.remove(index); true } else { false }
    }
    pub(crate) fn move_path(&mut self, from: &Path, to: &Path) -> bool {
        let Some(from)=self.tracks.iter().position(|p|p.as_path()==from) else { return false; };
        let Some(to)=self.tracks.iter().position(|p|p.as_path()==to) else { return false; };
        self.tracks.swap(from,to); true
    }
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
    pub(crate) indexed_paths: Vec<PathBuf>,
    pub(crate) missing_paths: Vec<PathBuf>,
}
impl Default for Settings {
    fn default() -> Self { Self { volume: DEFAULT_VOLUME, repeat: RepeatMode::Off, shuffle: false, playlists: vec![], recent: vec![], music_folders: vec![], indexed_paths: vec![], missing_paths: vec![] } }
}
impl Settings {
    pub(crate) fn load(path: &Path) -> Self { fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default() }
    pub(crate) fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() { fs::create_dir_all(parent)?; }
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?)?;
        fs::rename(tmp, path)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Queue { pub(crate) tracks: Vec<PathBuf>, pub(crate) current: Option<usize> }
impl Queue {
    pub(crate) fn new() -> Self { Self { tracks: vec![], current: None } }
    pub(crate) fn append(&mut self, paths: impl IntoIterator<Item=PathBuf>) { for p in paths { if !self.tracks.contains(&p) { self.tracks.push(p); } } }
    pub(crate) fn select(&mut self, i: usize) -> Option<PathBuf> { if i < self.tracks.len() { self.current=Some(i); self.tracks.get(i).cloned() } else { None } }
    pub(crate) fn remove(&mut self, index: usize) -> Option<PathBuf> {
        if index>=self.tracks.len() { return None; }
        if self.current==Some(index) { self.current=None; }
        else if self.current.is_some_and(|current|current>index) { self.current=self.current.map(|current|current-1); }
        Some(self.tracks.remove(index))
    }
    pub(crate) fn move_item(&mut self, from: usize, to: usize) -> bool {
        if from>=self.tracks.len() || to>=self.tracks.len() { return false; }
        self.tracks.swap(from,to);
        if self.current==Some(from) { self.current=Some(to); } else if self.current==Some(to) { self.current=Some(from); }
        true
    }
    pub(crate) fn step(&mut self, direction: isize, repeat: RepeatMode) -> Option<PathBuf> {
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

