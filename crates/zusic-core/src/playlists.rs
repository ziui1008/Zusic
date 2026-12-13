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

    pub fn create_playlist_with_tracks(
        &mut self,
        name: &str,
        songs: &[SongInfo],
        now: f64,
    ) -> Option<LocalPlaylist> {
        let created = self.create_playlist(name, now)?;
        let pid = created.id.clone();
        if let Some(pl) = self.playlists.iter_mut().find(|p| p.id == pid) {
            let mut seen = HashSet::new();
            for song in songs {
                let entry = LocalTrackEntry::from_song(song, now);
                if let Some(key) = entry.track_key() {
                    if !seen.insert(key) {
                        continue;
                    }
                }
                pl.tracks.push(entry);
                if pl.tracks.len() >= MAX_TRACKS_PER_PLAYLIST {
                    break;
                }
            }
            pl.updated_at = now;
            return Some(pl.clone());
        }
        Some(created)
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

/// Supported local playlist interchange formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaylistExportFormat {
    Json,
    M3u,
    Lxmc,
}

impl PlaylistExportFormat {
    pub fn from_path(path: &Path) -> Self {
        match path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .as_deref()
        {
            Some("m3u" | "m3u8") => Self::M3u,
            Some("lxmc") => Self::Lxmc,
            _ => Self::Json,
        }
    }
}

/// Imported playlist payload ready to persist into `LocalPlaylistStore`.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportedPlaylist {
    pub name: String,
    pub tracks: Vec<LocalTrackEntry>,
    pub format: PlaylistExportFormat,
}

fn zusic_source_to_lx_code(source: &str) -> &'static str {
    match source {
        "NeteaseMusicClient" => "wy",
        "QQMusicClient" => "tx",
        "KuwoMusicClient" => "kw",
        "KugouMusicClient" => "kg",
        "MiguMusicClient" => "mg",
        _ => "kw",
    }
}

fn lx_code_to_zusic_source(code: &str) -> String {
    match code.trim().to_ascii_lowercase().as_str() {
        "wy" | "netease" | "neteasemusicclient" => "NeteaseMusicClient".to_string(),
        "tx" | "qq" | "qqmusicclient" => "QQMusicClient".to_string(),
        "kw" | "kuwo" | "kuwomusicclient" => "KuwoMusicClient".to_string(),
        "kg" | "kugou" | "kugoumusicclient" => "KugouMusicClient".to_string(),
        "mg" | "migu" | "migumusicclient" => "MiguMusicClient".to_string(),
        "bilibili" | "bilibilimusicclient" => "BilibiliMusicClient".to_string(),
        "qianqian" | "qianqianmusicclient" => "QianqianMusicClient".to_string(),
        "ximalaya" | "ximalayamusicclient" => "XimalayaMusicClient".to_string(),
        other if !other.is_empty() => other.to_string(),
        _ => "NeteaseMusicClient".to_string(),
    }
}

fn parse_interval_seconds(text: &str) -> Option<u64> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parts: Vec<&str> = trimmed.split(':').collect();
    match parts.len() {
        2 => {
            let m = parts[0].trim().parse::<u64>().ok()?;
            let s = parts[1].trim().parse::<u64>().ok()?;
            Some(m.saturating_mul(60).saturating_add(s))
        }
        3 => {
            let h = parts[0].trim().parse::<u64>().ok()?;
            let m = parts[1].trim().parse::<u64>().ok()?;
            let s = parts[2].trim().parse::<u64>().ok()?;
            Some(
                h.saturating_mul(3600)
                    .saturating_add(m.saturating_mul(60))
                    .saturating_add(s),
            )
        }
        _ => trimmed.parse::<u64>().ok(),
    }
}

fn format_mm_ss(duration_s: Option<u64>, fallback: &str) -> String {
    if let Some(sec) = duration_s.filter(|&s| s > 0) {
        format!("{:02}:{:02}", sec / 60, sec % 60)
    } else if !fallback.trim().is_empty() {
        fallback.trim().to_string()
    } else {
        "00:00".to_string()
    }
}

/// Export a `LocalPlaylist` to sanitized JSON bytes.
pub fn export_playlist_json(playlist: &LocalPlaylist) -> Result<Vec<u8>, String> {
    let payload = serde_json::json!({
        "format": "zusic_playlist_v1",
        "name": playlist.name,
        "tracks": playlist.tracks,
    });
    serde_json::to_vec_pretty(&payload).map_err(|e| format!("序列化歌单 JSON 失败: {e}"))
}

/// Export a `LocalPlaylist` to standard UTF-8 M3U8 (`#EXTM3U` + `#EXTINF` + Zusic metadata comments).
pub fn export_playlist_m3u(playlist: &LocalPlaylist) -> Vec<u8> {
    let mut out = String::new();
    out.push_str("#EXTM3U\n");
    out.push_str(&format!("#PLAYLIST:{}\n", playlist.name.replace('\n', " ")));
    for tr in &playlist.tracks {
        let sec = tr
            .duration_s
            .or_else(|| parse_interval_seconds(&tr.duration))
            .unwrap_or(0);
        let artist = if tr.singers.trim().is_empty() {
            "未知歌手"
        } else {
            tr.singers.trim()
        };
        let title = if tr.song_name.trim().is_empty() {
            "未知歌曲"
        } else {
            tr.song_name.trim()
        };
        out.push_str(&format!("#EXTINF:{sec},{artist} - {title}\n"));
        out.push_str(&format!(
            "#EXTZUSIC:source={};id={};album={};ext={}\n",
            tr.source,
            tr.identifier,
            tr.album.replace([';', '\n'], " "),
            tr.ext
        ));
        out.push_str(&format!(
            "zusic://{}/{}\n",
            if tr.source.is_empty() {
                "unknown"
            } else {
                &tr.source
            },
            if tr.identifier.is_empty() {
                title
            } else {
                &tr.identifier
            }
        ));
    }
    out.into_bytes()
}

/// Export a `LocalPlaylist` to LX Music `.lxmc` compatible JSON (`playListPart_v2`).
pub fn export_playlist_lxmc(playlist: &LocalPlaylist) -> Result<Vec<u8>, String> {
    let list: Vec<serde_json::Value> = playlist
        .tracks
        .iter()
        .map(|tr| {
            let lx_src = zusic_source_to_lx_code(&tr.source);
            let song_id = if tr.identifier.trim().is_empty() {
                Uuid::new_v4().simple().to_string()
            } else {
                tr.identifier.clone()
            };
            serde_json::json!({
                "id": format!("{lx_src}_{song_id}"),
                "name": tr.song_name,
                "singer": tr.singers,
                "source": lx_src,
                "interval": format_mm_ss(tr.duration_s, &tr.duration),
                "meta": {
                    "songId": song_id,
                    "albumName": tr.album,
                    "picUrl": tr.cover_url.clone().unwrap_or_default(),
                }
            })
        })
        .collect();

    let payload = serde_json::json!({
        "type": "playListPart_v2",
        "data": {
            "id": playlist.id,
            "name": playlist.name,
            "list": list,
        }
    });
    serde_json::to_vec_pretty(&payload).map_err(|e| format!("序列化 LX Music 歌单失败: {e}"))
}

pub fn export_playlist_bytes(
    playlist: &LocalPlaylist,
    format: PlaylistExportFormat,
) -> Result<Vec<u8>, String> {
    match format {
        PlaylistExportFormat::Json => export_playlist_json(playlist),
        PlaylistExportFormat::M3u => Ok(export_playlist_m3u(playlist)),
        PlaylistExportFormat::Lxmc => export_playlist_lxmc(playlist),
    }
}

fn try_decompress_lxmc(bytes: &[u8]) -> Option<String> {
    use std::io::Read;
    // Try zlib wrapper first
    let mut zlib = flate2::read::ZlibDecoder::new(bytes);
    let mut out = String::new();
    if zlib.read_to_string(&mut out).is_ok() && !out.trim().is_empty() {
        return Some(out);
    }
    // Try raw deflate
    out.clear();
    let mut raw = flate2::read::DeflateDecoder::new(bytes);
    if raw.read_to_string(&mut out).is_ok() && !out.trim().is_empty() {
        return Some(out);
    }
    // Try gzip
    out.clear();
    let mut gz = flate2::read::GzDecoder::new(bytes);
    if gz.read_to_string(&mut out).is_ok() && !out.trim().is_empty() {
        return Some(out);
    }
    None
}

fn parse_lx_track_item(item: &serde_json::Value, now: f64) -> Option<LocalTrackEntry> {
    let obj = item.as_object()?;
    let song_name = obj
        .get("name")
        .or_else(|| obj.get("song_name"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?
        .to_string();
    let singers = obj
        .get("singer")
        .or_else(|| obj.get("singers"))
        .or_else(|| obj.get("artist"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let src_raw = obj.get("source").and_then(|v| v.as_str()).unwrap_or("wy");
    let source = lx_code_to_zusic_source(src_raw);
    let meta = obj.get("meta").and_then(|v| v.as_object());
    let identifier = meta
        .and_then(|m| {
            m.get("songId")
                .or_else(|| m.get("songmid"))
                .or_else(|| m.get("hash"))
        })
        .and_then(|v| {
            v.as_str()
                .map(str::to_string)
                .or_else(|| v.as_i64().map(|n| n.to_string()))
                .or_else(|| v.as_u64().map(|n| n.to_string()))
        })
        .or_else(|| {
            obj.get("songmid")
                .or_else(|| obj.get("identifier"))
                .or_else(|| obj.get("id"))
                .and_then(|v| v.as_str())
                .map(|raw| {
                    raw.split_once('_')
                        .map(|(_, rest)| rest.to_string())
                        .unwrap_or_else(|| raw.to_string())
                })
        })
        .unwrap_or_default();
    let album = meta
        .and_then(|m| m.get("albumName"))
        .or_else(|| obj.get("albumName"))
        .or_else(|| obj.get("album"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let cover_url = meta
        .and_then(|m| m.get("picUrl"))
        .or_else(|| obj.get("img"))
        .or_else(|| obj.get("cover_url"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let duration_txt = obj
        .get("interval")
        .or_else(|| obj.get("duration"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let duration_s = obj
        .get("duration_s")
        .and_then(|v| v.as_u64())
        .or_else(|| parse_interval_seconds(&duration_txt));

    Some(LocalTrackEntry {
        source,
        identifier,
        song_name,
        singers,
        album,
        duration: duration_txt,
        duration_s,
        ext: obj
            .get("ext")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        cover_url,
        added_at: now,
    })
}

/// Import a playlist from LX Music `.lxmc` bytes (plain JSON or zlib/deflate compressed).
pub fn import_playlist_lxmc(
    bytes: &[u8],
    default_name: &str,
    now: f64,
) -> Result<ImportedPlaylist, String> {
    let text = match std::str::from_utf8(bytes) {
        Ok(s) if s.trim_start().starts_with('{') || s.trim_start().starts_with('[') => {
            s.to_string()
        }
        _ => try_decompress_lxmc(bytes).ok_or_else(|| {
            "无法解码 .lxmc 文件（既不是明文 JSON 也不是有效压缩流）。".to_string()
        })?,
    };
    let val: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("解析 .lxmc JSON 失败: {e}"))?;

    let (name, arr) = if let Some(data) = val.get("data") {
        if let Some(list) = data.get("list").and_then(|v| v.as_array()) {
            let n = data
                .get("name")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(default_name)
                .to_string();
            (n, list.clone())
        } else if let Some(user_lists) = data.get("userList").and_then(|v| v.as_array()) {
            let first = user_lists
                .first()
                .ok_or_else(|| "LX 歌单为空。".to_string())?;
            let n = first
                .get("name")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(default_name)
                .to_string();
            let list = first
                .get("list")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            (n, list)
        } else if let Some(arr) = data.as_array() {
            (default_name.to_string(), arr.clone())
        } else {
            return Err("未在 .lxmc 文件中找到有效歌曲列表。".to_string());
        }
    } else if let Some(list) = val.get("list").and_then(|v| v.as_array()) {
        let n = val
            .get("name")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(default_name)
            .to_string();
        (n, list.clone())
    } else if let Some(arr) = val.as_array() {
        (default_name.to_string(), arr.clone())
    } else {
        return Err("不支持的 .lxmc 数据结构。".to_string());
    };

    let tracks: Vec<LocalTrackEntry> = arr
        .iter()
        .filter_map(|item| parse_lx_track_item(item, now))
        .take(MAX_TRACKS_PER_PLAYLIST)
        .collect();
    if tracks.is_empty() {
        return Err("导入的 .lxmc 歌单不包含任何可识别歌曲。".to_string());
    }
    Ok(ImportedPlaylist {
        name,
        tracks,
        format: PlaylistExportFormat::Lxmc,
    })
}

/// Import a playlist from Zusic or generic JSON bytes.
pub fn import_playlist_json(
    bytes: &[u8],
    default_name: &str,
    now: f64,
) -> Result<ImportedPlaylist, String> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| "JSON 歌单文件不是有效的 UTF-8 文本。".to_string())?;
    let val: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("解析歌单 JSON 失败: {e}"))?;

    // If this is actually an LX Music JSON saved with .json extension, handle it seamlessly.
    if val
        .get("type")
        .and_then(|v| v.as_str())
        .is_some_and(|t| t.starts_with("playList"))
    {
        return import_playlist_lxmc(bytes, default_name, now);
    }

    let name = val
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_name)
        .to_string();

    let raw_tracks = val
        .get("tracks")
        .or_else(|| val.get("list"))
        .or_else(|| val.get("songs"))
        .and_then(|v| v.as_array())
        .or_else(|| val.as_array())
        .ok_or_else(|| "JSON 歌单中未找到 tracks/list 数组。".to_string())?;

    let mut tracks = Vec::new();
    for item in raw_tracks.iter().take(MAX_TRACKS_PER_PLAYLIST) {
        if let Ok(mut entry) = serde_json::from_value::<LocalTrackEntry>(item.clone()) {
            if !entry.song_name.trim().is_empty() {
                if entry.added_at <= 0.0 {
                    entry.added_at = now;
                }
                tracks.push(entry);
                continue;
            }
        }
        if let Some(entry) = parse_lx_track_item(item, now) {
            tracks.push(entry);
        }
    }
    if tracks.is_empty() {
        return Err("JSON 歌单中没有可导入的有效歌曲。".to_string());
    }
    Ok(ImportedPlaylist {
        name,
        tracks,
        format: PlaylistExportFormat::Json,
    })
}

/// Import a playlist from UTF-8 M3U / M3U8 text.
pub fn import_playlist_m3u(
    bytes: &[u8],
    default_name: &str,
    now: f64,
) -> Result<ImportedPlaylist, String> {
    let text = String::from_utf8_lossy(bytes);
    let mut playlist_name = default_name.to_string();
    let mut tracks = Vec::new();

    let mut pending_duration_s: Option<u64> = None;
    let mut pending_artist = String::new();
    let mut pending_title = String::new();
    let mut pending_source = String::new();
    let mut pending_id = String::new();
    let mut pending_album = String::new();
    let mut pending_ext = String::new();

    for raw_line in text.lines() {
        let line = raw_line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#PLAYLIST:") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                playlist_name = trimmed.to_string();
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXTINF:") {
            if let Some((dur_part, label)) = rest.split_once(',') {
                if let Ok(sec) = dur_part.trim().parse::<i64>() {
                    if sec > 0 {
                        pending_duration_s = Some(sec as u64);
                    }
                }
                let lbl = label.trim();
                if let Some((a, t)) = lbl.split_once(" - ") {
                    pending_artist = a.trim().to_string();
                    pending_title = t.trim().to_string();
                } else {
                    pending_title = lbl.to_string();
                }
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXTZUSIC:") {
            for part in rest.split(';') {
                if let Some((k, v)) = part.split_once('=') {
                    match k.trim() {
                        "source" => pending_source = v.trim().to_string(),
                        "id" => pending_id = v.trim().to_string(),
                        "album" => pending_album = v.trim().to_string(),
                        "ext" => pending_ext = v.trim().to_string(),
                        _ => {}
                    }
                }
            }
            continue;
        }
        if line.starts_with('#') {
            continue;
        }

        // URI or file path line finalizes the pending entry.
        if let Some(rest) = line.strip_prefix("zusic://") {
            if let Some((src, id)) = rest.split_once('/') {
                if pending_source.is_empty() && src != "unknown" {
                    pending_source = src.to_string();
                }
                if pending_id.is_empty() {
                    pending_id = id.to_string();
                }
            }
        } else if pending_title.is_empty() {
            let p = Path::new(line);
            if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                if let Some((a, t)) = stem.split_once(" - ") {
                    pending_artist = a.trim().to_string();
                    pending_title = t.trim().to_string();
                } else {
                    pending_title = stem.trim().to_string();
                }
            }
            if pending_ext.is_empty() {
                if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
                    pending_ext = ext.to_ascii_lowercase();
                }
            }
        }

        if !pending_title.is_empty() {
            let dur_str = format_mm_ss(pending_duration_s, "");
            tracks.push(LocalTrackEntry {
                source: if pending_source.is_empty() {
                    "NeteaseMusicClient".to_string()
                } else {
                    pending_source.clone()
                },
                identifier: pending_id.clone(),
                song_name: pending_title.clone(),
                singers: pending_artist.clone(),
                album: pending_album.clone(),
                duration: if pending_duration_s.is_some() {
                    dur_str
                } else {
                    String::new()
                },
                duration_s: pending_duration_s,
                ext: pending_ext.clone(),
                cover_url: None,
                added_at: now,
            });
            if tracks.len() >= MAX_TRACKS_PER_PLAYLIST {
                break;
            }
        }

        pending_duration_s = None;
        pending_artist.clear();
        pending_title.clear();
        pending_source.clear();
        pending_id.clear();
        pending_album.clear();
        pending_ext.clear();
    }

    if tracks.is_empty() {
        return Err("M3U 歌单中没有可导入的歌曲条目。".to_string());
    }
    Ok(ImportedPlaylist {
        name: playlist_name,
        tracks,
        format: PlaylistExportFormat::M3u,
    })
}

/// Auto-detect playlist format by file extension (or content) and import it.
pub fn import_playlist_bytes(
    file_name: &str,
    bytes: &[u8],
    now: f64,
) -> Result<ImportedPlaylist, String> {
    let path = Path::new(file_name);
    let default_name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("导入的歌单");
    match PlaylistExportFormat::from_path(path) {
        PlaylistExportFormat::M3u => import_playlist_m3u(bytes, default_name, now),
        PlaylistExportFormat::Lxmc => import_playlist_lxmc(bytes, default_name, now),
        PlaylistExportFormat::Json => import_playlist_json(bytes, default_name, now),
    }
}
