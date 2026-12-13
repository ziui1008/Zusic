//! Bounded LRU local disk cache for online preview audio streams.
//!
//! Stores fetched preview tracks under `%LOCALAPPDATA%\zusic\cache\preview` keyed by
//! `sha256(source | identifier | quality)` alongside a sanitized `index.json` manifest
//! (which also preserves cleaned LRC lyrics so cache hits stream via `BufReader<File>`
//! with zero RAM buffering and full synced lyrics).

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zusic_core::{now_epoch_seconds, AppError, ErrorCode, QualityPreference, SongInfo};

const INDEX_FILE_NAME: &str = "index.json";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreviewCacheStats {
    pub entry_count: usize,
    pub total_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct CachedPreviewHit {
    pub path: PathBuf,
    pub ext: String,
    pub lyric: Option<String>,
    pub lyric_translation: Option<String>,
    pub duration_s: Option<u64>,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
struct CacheEntry {
    file_name: String,
    ext: String,
    size_bytes: u64,
    duration_s: Option<u64>,
    lyric: Option<String>,
    lyric_translation: Option<String>,
    last_accessed: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
struct CacheManifest {
    entries: HashMap<String, CacheEntry>,
}

pub struct PreviewAudioCache {
    dir: PathBuf,
    manifest: Mutex<CacheManifest>,
}

impl PreviewAudioCache {
    pub fn open(dir: PathBuf) -> Self {
        let manifest = Self::load_manifest(&dir);
        Self {
            dir,
            manifest: Mutex::new(manifest),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn cache_key(song: &SongInfo, quality: QualityPreference) -> Option<String> {
        let src = song.source.as_deref()?.trim();
        let ident = song.identifier.as_deref()?.trim();
        if src.is_empty() || ident.is_empty() {
            return None;
        }
        let mut hasher = Sha256::new();
        hasher.update(src.as_bytes());
        hasher.update(b"|");
        hasher.update(ident.as_bytes());
        hasher.update(b"|");
        hasher.update(quality.as_str().as_bytes());
        Some(hex::encode(hasher.finalize()))
    }

    fn load_manifest(dir: &Path) -> CacheManifest {
        let idx_path = dir.join(INDEX_FILE_NAME);
        let Ok(raw) = fs::read_to_string(&idx_path) else {
            return CacheManifest::default();
        };
        let mut manifest: CacheManifest = serde_json::from_str(&raw).unwrap_or_default();
        // Prune stale index entries whose backing files were manually removed.
        manifest.entries.retain(|_, entry| {
            let p = dir.join(&entry.file_name);
            p.is_file() && p.metadata().map(|m| m.len() > 0).unwrap_or(false)
        });
        manifest
    }

    fn save_manifest_locked(&self, manifest: &CacheManifest) {
        if fs::create_dir_all(&self.dir).is_err() {
            return;
        }
        let Ok(serialized) = serde_json::to_string_pretty(manifest) else {
            return;
        };
        let target = self.dir.join(INDEX_FILE_NAME);
        let suffix = &Uuid::new_v4().simple().to_string()[..8];
        let tmp = self.dir.join(format!("{INDEX_FILE_NAME}.{suffix}.tmp"));
        if let Ok(mut f) = File::create(&tmp) {
            if f.write_all(serialized.as_bytes()).is_ok() && f.sync_all().is_ok() {
                drop(f);
                if fs::rename(&tmp, &target).is_err() {
                    let _ = fs::remove_file(&tmp);
                }
            } else {
                let _ = fs::remove_file(&tmp);
            }
        }
    }

    pub fn lookup(&self, song: &SongInfo, quality: QualityPreference) -> Option<CachedPreviewHit> {
        let key = Self::cache_key(song, quality)?;
        let mut guard = self.manifest.lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.entries.get_mut(&key)?;
        let file_path = self.dir.join(&entry.file_name);
        let actual_len = fs::metadata(&file_path)
            .ok()
            .filter(|m| m.is_file() && m.len() > 0)
            .map(|m| m.len());
        let Some(size_bytes) = actual_len else {
            guard.entries.remove(&key);
            self.save_manifest_locked(&guard);
            return None;
        };
        entry.last_accessed = now_epoch_seconds();
        entry.size_bytes = size_bytes;
        let hit = CachedPreviewHit {
            path: file_path,
            ext: entry.ext.clone(),
            lyric: entry.lyric.clone(),
            lyric_translation: entry.lyric_translation.clone(),
            duration_s: entry.duration_s,
            size_bytes,
        };
        self.save_manifest_locked(&guard);
        Some(hit)
    }

    pub fn put(
        &self,
        song: &SongInfo,
        quality: QualityPreference,
        bytes: &[u8],
        max_bytes: u64,
    ) -> Option<PathBuf> {
        if max_bytes == 0 || bytes.is_empty() || (bytes.len() as u64) > max_bytes {
            return None;
        }
        let key = Self::cache_key(song, quality)?;
        if fs::create_dir_all(&self.dir).is_err() {
            return None;
        }
        let ext = song
            .ext
            .as_deref()
            .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|s| {
                !s.is_empty() && s.len() <= 8 && s.chars().all(|c| c.is_ascii_alphanumeric())
            })
            .unwrap_or_else(|| "mp3".to_string());
        let file_name = format!("{key}.{ext}");
        let target = self.dir.join(&file_name);
        let suffix = &Uuid::new_v4().simple().to_string()[..8];
        let tmp = self.dir.join(format!("{file_name}.{suffix}.tmp"));

        {
            let mut file = File::create(&tmp).ok()?;
            file.write_all(bytes).ok()?;
            file.sync_all().ok()?;
        }
        if fs::rename(&tmp, &target).is_err() {
            let _ = fs::remove_file(&tmp);
            return None;
        }

        let now = now_epoch_seconds();
        let mut guard = self.manifest.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = guard.entries.get(&key) {
            if prev.file_name != file_name {
                let _ = fs::remove_file(self.dir.join(&prev.file_name));
            }
        }
        guard.entries.insert(
            key.clone(),
            CacheEntry {
                file_name,
                ext,
                size_bytes: bytes.len() as u64,
                duration_s: song.duration_s,
                lyric: song.lyric.clone().filter(|l| !l.trim().is_empty()),
                lyric_translation: song
                    .lyric_translation
                    .clone()
                    .filter(|l| !l.trim().is_empty()),
                last_accessed: now,
            },
        );
        self.evict_if_needed_locked(&mut guard, max_bytes, &key);
        self.save_manifest_locked(&guard);
        Some(target)
    }

    fn evict_if_needed_locked(
        &self,
        manifest: &mut CacheManifest,
        max_bytes: u64,
        protected_key: &str,
    ) {
        let mut total: u64 = manifest.entries.values().map(|e| e.size_bytes).sum();
        if total <= max_bytes {
            return;
        }
        let mut order: Vec<(String, f64, u64)> = manifest
            .entries
            .iter()
            .filter(|(k, _)| k.as_str() != protected_key)
            .map(|(k, e)| (k.clone(), e.last_accessed, e.size_bytes))
            .collect();
        order.sort_by(|a, b| a.1.total_cmp(&b.1));
        for (k, _, sz) in order {
            if total <= max_bytes {
                break;
            }
            if let Some(removed) = manifest.entries.remove(&k) {
                let _ = fs::remove_file(self.dir.join(&removed.file_name));
                total = total.saturating_sub(sz);
            }
        }
    }

    pub fn stats(&self) -> PreviewCacheStats {
        let guard = self.manifest.lock().unwrap_or_else(|e| e.into_inner());
        let entry_count = guard.entries.len();
        let total_bytes = guard.entries.values().map(|e| e.size_bytes).sum();
        PreviewCacheStats {
            entry_count,
            total_bytes,
        }
    }

    pub fn clear(&self) -> Result<u64, AppError> {
        let mut guard = self.manifest.lock().unwrap_or_else(|e| e.into_inner());
        let mut freed: u64 = 0;
        for (_, entry) in guard.entries.drain() {
            let path = self.dir.join(&entry.file_name);
            if path.is_file() && fs::remove_file(&path).is_ok() {
                freed = freed.saturating_add(entry.size_bytes);
            }
        }
        // Also remove any orphan files inside the cache directory.
        if let Ok(read_dir) = fs::read_dir(&self.dir) {
            for item in read_dir.flatten() {
                let p = item.path();
                if p.is_file() {
                    let _ = fs::remove_file(&p);
                }
            }
        }
        self.save_manifest_locked(&guard);
        if self.dir.exists() && fs::read_dir(&self.dir).is_err() {
            return Err(AppError::new(
                ErrorCode::DownloadFailed,
                format!("无法清理试听缓存目录: {}", self.dir.display()),
            ));
        }
        Ok(freed)
    }
}
