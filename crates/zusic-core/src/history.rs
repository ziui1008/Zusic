//! Lightweight, sanitized download history persistence (`history.json`).
//!
//! Intentionally stores only compact track metadata and saved file paths — never
//! raw API payloads (`raw_data`), temporary signed URLs, or authentication cookies.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::config::default_history_path;
use crate::models::SongInfo;

pub const MAX_HISTORY_ENTRIES: usize = 2000;

/// Compute a stable normalized deduplication key for a song across Search, Playlist, and History.
pub fn song_history_key(song: &SongInfo) -> Option<String> {
    build_history_key(
        song.source.as_deref(),
        song.identifier.as_deref(),
        song.song_name.as_deref(),
        song.singers.as_deref(),
    )
}

fn build_history_key(
    source: Option<&str>,
    identifier: Option<&str>,
    song_name: Option<&str>,
    singers: Option<&str>,
) -> Option<String> {
    let src = source.unwrap_or("").trim().to_ascii_lowercase();
    let id = identifier.unwrap_or("").trim();
    if !src.is_empty() && !id.is_empty() {
        return Some(format!("{src}::id::{id}"));
    }
    let name = song_name.unwrap_or("").trim().to_ascii_lowercase();
    if name.is_empty() {
        return None;
    }
    let artist = singers.unwrap_or("").trim().to_ascii_lowercase();
    Some(format!("{src}::meta::{name}::{artist}"))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DownloadHistoryEntry {
    pub source: String,
    pub identifier: String,
    pub song_name: String,
    pub singers: String,
    pub album: String,
    pub ext: String,
    pub bitrate: Option<u32>,
    pub file_size_bytes: u64,
    pub saved_path: String,
    pub completed_at: f64,
}

impl Default for DownloadHistoryEntry {
    fn default() -> Self {
        Self {
            source: String::new(),
            identifier: String::new(),
            song_name: String::new(),
            singers: String::new(),
            album: String::new(),
            ext: String::new(),
            bitrate: None,
            file_size_bytes: 0,
            saved_path: String::new(),
            completed_at: 0.0,
        }
    }
}

impl DownloadHistoryEntry {
    pub fn from_song_and_path(
        song: &SongInfo,
        saved_path: &str,
        file_size_bytes: u64,
        completed_at: f64,
    ) -> Self {
        let size = if file_size_bytes > 0 {
            file_size_bytes
        } else {
            song.file_size_bytes.unwrap_or(0)
        };
        Self {
            source: song.source.clone().unwrap_or_default(),
            identifier: song.identifier.clone().unwrap_or_default(),
            song_name: song.song_name.clone().unwrap_or_default(),
            singers: song.singers.clone().unwrap_or_default(),
            album: song.album.clone().unwrap_or_default(),
            ext: song.ext.clone().unwrap_or_default(),
            bitrate: song.bitrate,
            file_size_bytes: size,
            saved_path: saved_path.to_string(),
            completed_at,
        }
    }

    pub fn history_key(&self) -> Option<String> {
        build_history_key(
            Some(&self.source),
            Some(&self.identifier),
            Some(&self.song_name),
            Some(&self.singers),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct DownloadHistoryStore {
    pub entries: Vec<DownloadHistoryEntry>,
}

impl DownloadHistoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entries(&self) -> &[DownloadHistoryEntry] {
        &self.entries
    }

    pub fn record(&mut self, entry: DownloadHistoryEntry) {
        if let Some(new_key) = entry.history_key() {
            self.entries
                .retain(|existing| existing.history_key().as_deref() != Some(new_key.as_str()));
        } else if !entry.saved_path.is_empty() {
            self.entries
                .retain(|existing| existing.saved_path != entry.saved_path);
        }
        self.entries.insert(0, entry);
        if self.entries.len() > MAX_HISTORY_ENTRIES {
            self.entries.truncate(MAX_HISTORY_ENTRIES);
        }
    }

    pub fn contains_song(&self, song: &SongInfo) -> bool {
        let Some(key) = song_history_key(song) else {
            return false;
        };
        self.entries
            .iter()
            .any(|e| e.history_key().as_deref() == Some(key.as_str()))
    }

    pub fn history_keys(&self) -> HashSet<String> {
        self.entries
            .iter()
            .filter_map(DownloadHistoryEntry::history_key)
            .collect()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn load(path: Option<&Path>) -> Self {
        let target = path
            .map(Path::to_path_buf)
            .unwrap_or_else(default_history_path);
        if !target.exists() {
            return Self::default();
        }
        let raw = match fs::read_to_string(&target) {
            Ok(text) => text,
            Err(err) => {
                tracing::warn!(
                    "Failed to read download history {}: {}; starting empty.",
                    target.display(),
                    err
                );
                return Self::default();
            }
        };
        match serde_json::from_str::<DownloadHistoryStore>(&raw) {
            Ok(mut store) => {
                if store.entries.len() > MAX_HISTORY_ENTRIES {
                    store.entries.truncate(MAX_HISTORY_ENTRIES);
                }
                store
            }
            Err(err) => {
                let backup = target.with_extension("json.corrupt");
                let _ = fs::copy(&target, &backup);
                tracing::warn!(
                    "Failed to parse download history {} ({}); backed up to {} and starting empty.",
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
            .unwrap_or_else(default_history_path);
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
                .unwrap_or("history.json"),
            suffix
        );
        let tmp_path = target.with_file_name(tmp_name);

        {
            let mut file = File::create(&tmp_path)?;
            file.write_all(serialized.as_bytes())?;
            file.sync_all()?;
        }

        // On Windows, `fs::rename` replaces existing files atomically via ReplaceFile/MoveFileEx
        // semantics; transient failures are usually brief AV/indexer sharing violations. Never
        // delete `&target` before a successful rename — retry with short backoff and preserve
        // `&target` if all attempts fail.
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
