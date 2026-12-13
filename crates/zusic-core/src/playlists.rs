//! Sanitized local playlists & Favorites persistence (`playlists.json`).
//!
//! Inspired by LX Music's "我的列表" (`我喜欢的音乐` + custom local playlists).
//! Intentionally stores only compact track metadata — never signed URLs, `raw_data`, or cookies.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::config::default_playlists_path;
use crate::history::song_history_key;
use crate::models::SongInfo;

pub const FAVORITES_PLAYLIST_ID: &str = "favorites";
pub const FAVORITES_PLAYLIST_NAME: &str = "我喜欢的音乐";
pub const MAX_LOCAL_PLAYLISTS: usize = 64;
pub const MAX_TRACKS_PER_PLAYLIST: usize = 2000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct LocalTrackEntry {
    pub source: String,
    pub identifier: String,
    pub song_name: String,
    pub singers: String,
    pub album: String,
    pub duration: String,
    pub duration_s: Option<u64>,
    pub ext: String,
    pub cover_url: Option<String>,
    pub added_at: f64,
}

impl LocalTrackEntry {
    pub fn from_song(song: &SongInfo, added_at: f64) -> Self {
        Self {
            source: song.source.clone().unwrap_or_default(),
            identifier: song.identifier.clone().unwrap_or_default(),
            song_name: song.song_name.clone().unwrap_or_default(),
            singers: song.singers.clone().unwrap_or_default(),
            album: song.album.clone().unwrap_or_default(),
            duration: song.duration.clone().unwrap_or_default(),
            duration_s: song.duration_s,
            ext: song.ext.clone().unwrap_or_default(),
            cover_url: song.cover_url.clone().filter(|u| !u.trim().is_empty()),
            added_at,
        }
    }

    pub fn to_song_info(&self) -> SongInfo {
        SongInfo {
            source: (!self.source.trim().is_empty()).then(|| self.source.clone()),
            identifier: (!self.identifier.trim().is_empty()).then(|| self.identifier.clone()),
            song_name: (!self.song_name.trim().is_empty()).then(|| self.song_name.clone()),
            singers: (!self.singers.trim().is_empty()).then(|| self.singers.clone()),
            album: (!self.album.trim().is_empty()).then(|| self.album.clone()),
            duration: (!self.duration.trim().is_empty()).then(|| self.duration.clone()),
            duration_s: self.duration_s,
            ext: (!self.ext.trim().is_empty()).then(|| self.ext.clone()),
            cover_url: self.cover_url.clone(),
            ..Default::default()
        }
    }

    pub fn track_key(&self) -> Option<String> {
        song_history_key(&self.to_song_info())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct LocalPlaylist {
    pub id: String,
    pub name: String,
    pub created_at: f64,
    pub updated_at: f64,
    pub tracks: Vec<LocalTrackEntry>,
}

impl LocalPlaylist {
    pub fn is_favorites(&self) -> bool {
        self.id == FAVORITES_PLAYLIST_ID
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalPlaylistStore {
    pub playlists: Vec<LocalPlaylist>,
}

impl Default for LocalPlaylistStore {
    fn default() -> Self {
        let mut store = Self {
            playlists: Vec::new(),
        };
        store.ensure_favorites();
        store
    }
}

impl LocalPlaylistStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn ensure_favorites(&mut self) {
        if let Some(pos) = self
            .playlists
            .iter()
            .position(|p| p.id == FAVORITES_PLAYLIST_ID)
        {
            if pos != 0 {
                let fav = self.playlists.remove(pos);
                self.playlists.insert(0, fav);
            }
            if self.playlists[0].name.trim().is_empty() {
                self.playlists[0].name = FAVORITES_PLAYLIST_NAME.to_string();
            }
        } else {
            self.playlists.insert(
                0,
                LocalPlaylist {
                    id: FAVORITES_PLAYLIST_ID.to_string(),
                    name: FAVORITES_PLAYLIST_NAME.to_string(),
                    created_at: 0.0,
                    updated_at: 0.0,
                    tracks: Vec::new(),
                },
            );
        }
    }

    pub fn playlists(&self) -> &[LocalPlaylist] {
        &self.playlists
    }

    pub fn get(&self, id: &str) -> Option<&LocalPlaylist> {
        self.playlists.iter().find(|p| p.id == id)
    }

    pub fn favorite_keys(&self) -> HashSet<String> {
        self.get(FAVORITES_PLAYLIST_ID)
            .map(|pl| {
                pl.tracks
                    .iter()
                    .filter_map(LocalTrackEntry::track_key)
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn is_favorite(&self, song: &SongInfo) -> bool {
        let Some(key) = song_history_key(song) else {
            return false;
        };
        self.get(FAVORITES_PLAYLIST_ID).is_some_and(|pl| {
            pl.tracks
                .iter()
                .any(|t| t.track_key().as_deref() == Some(key.as_str()))
        })
    }

    /// Toggle `song` in the built-in Favorites playlist. Returns `true` if now favorited.
    pub fn toggle_favorite(&mut self, song: &SongInfo, now: f64) -> bool {
        self.ensure_favorites();
        let Some(key) = song_history_key(song) else {
            return false;
        };
        if let Some(fav) = self.playlists.first_mut() {
            if let Some(pos) = fav
                .tracks
                .iter()
                .position(|t| t.track_key().as_deref() == Some(key.as_str()))
            {
                fav.tracks.remove(pos);
                fav.updated_at = now;
                return false;
            }
            fav.tracks.insert(0, LocalTrackEntry::from_song(song, now));
            if fav.tracks.len() > MAX_TRACKS_PER_PLAYLIST {
                fav.tracks.truncate(MAX_TRACKS_PER_PLAYLIST);
            }
            fav.updated_at = now;
            return true;
        }
        false
    }

    pub fn create_playlist(&mut self, name: &str, now: f64) -> Option<LocalPlaylist> {
        self.ensure_favorites();
        let trimmed = name.trim();
        if trimmed.is_empty() || self.playlists.len() >= MAX_LOCAL_PLAYLISTS {
            return None;
        }
        let pl = LocalPlaylist {
            id: format!("pl_{}", &Uuid::new_v4().simple().to_string()[..12]),
            name: trimmed.chars().take(40).collect(),
            created_at: now,
            updated_at: now,
            tracks: Vec::new(),
        };
        self.playlists.push(pl.clone());
        Some(pl)
    }

    pub fn rename_playlist(&mut self, id: &str, new_name: &str, now: f64) -> bool {
        if id == FAVORITES_PLAYLIST_ID {
            return false;
        }
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return false;
        }
        if let Some(pl) = self.playlists.iter_mut().find(|p| p.id == id) {
            pl.name = trimmed.chars().take(40).collect();
            pl.updated_at = now;
            return true;
        }
        false
    }

    pub fn delete_playlist(&mut self, id: &str) -> bool {
        if id == FAVORITES_PLAYLIST_ID {
            return false;
        }
        let before = self.playlists.len();
        self.playlists.retain(|p| p.id != id);
        self.playlists.len() != before
    }

    pub fn add_song(&mut self, playlist_id: &str, song: &SongInfo, now: f64) -> bool {
        self.ensure_favorites();
        let Some(key) = song_history_key(song) else {
            return false;
        };
        let Some(pl) = self.playlists.iter_mut().find(|p| p.id == playlist_id) else {
            return false;
        };
        pl.tracks
            .retain(|t| t.track_key().as_deref() != Some(key.as_str()));
        pl.tracks.insert(0, LocalTrackEntry::from_song(song, now));
        if pl.tracks.len() > MAX_TRACKS_PER_PLAYLIST {
            pl.tracks.truncate(MAX_TRACKS_PER_PLAYLIST);
        }
        pl.updated_at = now;
        true
    }

    pub fn remove_song(&mut self, playlist_id: &str, track_key: &str, now: f64) -> bool {
        let Some(pl) = self.playlists.iter_mut().find(|p| p.id == playlist_id) else {
            return false;
        };
        let before = pl.tracks.len();
        pl.tracks
            .retain(|t| t.track_key().as_deref() != Some(track_key));
        if pl.tracks.len() != before {
            pl.updated_at = now;
            true
        } else {
            false
        }
    }

    pub fn load(path: Option<&Path>) -> Self {
        let target = path
            .map(Path::to_path_buf)
            .unwrap_or_else(default_playlists_path);
        if !target.exists() {
            return Self::default();
        }
        let raw = match fs::read_to_string(&target) {
            Ok(text) => text,
            Err(err) => {
                tracing::warn!(
                    "Failed to read local playlists {}: {}; starting empty.",
                    target.display(),
                    err
                );
                return Self::default();
            }
        };
        match serde_json::from_str::<LocalPlaylistStore>(&raw) {
            Ok(mut store) => {
                store.ensure_favorites();
                if store.playlists.len() > MAX_LOCAL_PLAYLISTS {
                    store.playlists.truncate(MAX_LOCAL_PLAYLISTS);
                }
                for pl in &mut store.playlists {
                    if pl.tracks.len() > MAX_TRACKS_PER_PLAYLIST {
                        pl.tracks.truncate(MAX_TRACKS_PER_PLAYLIST);
                    }
                }
                store
            }
            Err(err) => {
                let backup = target.with_extension("json.corrupt");
                let _ = fs::copy(&target, &backup);
                tracing::warn!(
                    "Failed to parse local playlists {} ({}); backed up to {} and starting empty.",
                    target.display(),
                    err,
                    backup.display()
                );
                Self::default()
            }
        }
    }

    pub fn save(&self, path: Option<&Path>) -> io::Result<PathBuf> {
        let target = path
            .map(Path::to_path_buf)
            .unwrap_or_else(default_playlists_path);
        if let Some(parent) = target.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let serialized = serde_json::to_string_pretty(self)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        let suffix = &Uuid::new_v4().simple().to_string()[..8];
        let tmp_name = format!(
            "{}.{}.tmp",
            target
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("playlists.json"),
            suffix
        );
        let tmp_path = target.with_file_name(tmp_name);
        {
            let mut file = File::create(&tmp_path)?;
            file.write_all(serialized.as_bytes())?;
            file.sync_all()?;
        }

        let mut last_err: Option<io::Error> = None;
        for attempt in 0..6u64 {
            match fs::rename(&tmp_path, &target) {
                Ok(()) => {
                    last_err = None;
                    break;
                }
                Err(err) => {
                    let retryable = err.kind() == io::ErrorKind::PermissionDenied
                        || matches!(err.raw_os_error(), Some(5 | 32));
                    last_err = Some(err);
                    if !retryable || attempt == 5 {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10 * (attempt + 1)));
                }
            }
        }
        if let Some(err) = last_err {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }
        Ok(target)
    }
}
