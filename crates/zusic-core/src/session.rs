//! Sanitized playback session persistence (`session.json`).
//!
//! Stores playback queue metadata, current position, volume/mute, play mode, lyrics styling,
//! and Desktop Floating Lyrics geometry so Zusic restores cleanly across restarts as a daily
//! desktop music player. Intentionally stores ONLY compact sanitized `LocalTrackEntry` items —
//! never signed URLs, `raw_data`, or cookies.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::config::default_session_path;
use crate::playlists::LocalTrackEntry;

pub const MAX_SESSION_QUEUE_TRACKS: usize = 500;

fn default_desktop_lyrics_font_size() -> f32 {
    24.0
}

fn default_desktop_lyrics_true() -> bool {
    true
}

fn default_desktop_lyrics_opacity() -> f32 {
    0.92
}

fn default_desktop_lyrics_color_preset() -> String {
    "accent".to_string()
}

fn default_volume() -> f32 {
    0.85
}

fn default_play_mode() -> String {
    "list_loop".to_string()
}

fn default_lyrics_font_size() -> f32 {
    15.0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopLyricsSession {
    pub open: bool,
    pub locked: bool,
    #[serde(default = "default_desktop_lyrics_font_size")]
    pub font_size: f32,
    pub pos_x: Option<f32>,
    pub pos_y: Option<f32>,
    pub width: Option<f32>,
    pub height: Option<f32>,
    #[serde(default = "default_desktop_lyrics_true")]
    pub show_translation: bool,
    #[serde(default = "default_desktop_lyrics_true")]
    pub dual_line: bool,
    #[serde(default = "default_desktop_lyrics_opacity")]
    pub opacity: f32,
    #[serde(default = "default_desktop_lyrics_color_preset")]
    pub color_preset: String,
}

impl Default for DesktopLyricsSession {
    fn default() -> Self {
        Self {
            open: false,
            locked: false,
            font_size: default_desktop_lyrics_font_size(),
            pos_x: None,
            pos_y: None,
            width: None,
            height: None,
            show_translation: true,
            dual_line: true,
            opacity: default_desktop_lyrics_opacity(),
            color_preset: default_desktop_lyrics_color_preset(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaybackSession {
    pub queue: Vec<LocalTrackEntry>,
    pub queue_index: Option<usize>,
    pub position_ms: u64,
    #[serde(default = "default_volume")]
    pub volume: f32,
    pub muted: bool,
    #[serde(default = "default_play_mode")]
    pub play_mode: String,
    pub lyrics_offset_ms: i64,
    #[serde(default = "default_lyrics_font_size")]
    pub lyrics_font_size: f32,
    pub desktop_lyrics: DesktopLyricsSession,
}

impl Default for PlaybackSession {
    fn default() -> Self {
        Self {
            queue: Vec::new(),
            queue_index: None,
            position_ms: 0,
            volume: default_volume(),
            muted: false,
            play_mode: default_play_mode(),
            lyrics_offset_ms: 0,
            lyrics_font_size: default_lyrics_font_size(),
            desktop_lyrics: DesktopLyricsSession::default(),
        }
    }
}

impl PlaybackSession {
    pub fn normalized(mut self) -> Self {
        if self.queue.len() > MAX_SESSION_QUEUE_TRACKS {
            self.queue.truncate(MAX_SESSION_QUEUE_TRACKS);
        }
        self.queue_index = self.queue_index.and_then(|idx| {
            if self.queue.is_empty() {
                None
            } else {
                Some(idx.min(self.queue.len() - 1))
            }
        });
        if !self.volume.is_finite() {
            self.volume = default_volume();
        }
        self.volume = self.volume.clamp(0.0, 1.0);
        self.lyrics_offset_ms = self.lyrics_offset_ms.clamp(-30_000, 30_000);
        if !self.lyrics_font_size.is_finite() {
            self.lyrics_font_size = default_lyrics_font_size();
        }
        self.lyrics_font_size = self.lyrics_font_size.clamp(12.0, 26.0);
        if !self.desktop_lyrics.font_size.is_finite() {
            self.desktop_lyrics.font_size = default_desktop_lyrics_font_size();
        }
        self.desktop_lyrics.font_size = self.desktop_lyrics.font_size.clamp(16.0, 38.0);
        self.desktop_lyrics.pos_x = self
            .desktop_lyrics
            .pos_x
            .filter(|v| v.is_finite() && (-4000.0..=12000.0).contains(v));
        self.desktop_lyrics.pos_y = self
            .desktop_lyrics
            .pos_y
            .filter(|v| v.is_finite() && (-4000.0..=8000.0).contains(v));
        self.desktop_lyrics.width = self
            .desktop_lyrics
            .width
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(320.0, 1800.0));
        self.desktop_lyrics.height = self
            .desktop_lyrics
            .height
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(88.0, 480.0));
        if !self.desktop_lyrics.opacity.is_finite() {
            self.desktop_lyrics.opacity = default_desktop_lyrics_opacity();
        }
        self.desktop_lyrics.opacity = self.desktop_lyrics.opacity.clamp(0.35, 1.0);
        if self.desktop_lyrics.color_preset.trim().is_empty() {
            self.desktop_lyrics.color_preset = default_desktop_lyrics_color_preset();
        }
        self
    }

    pub fn load(path: Option<&Path>) -> Self {
        let target = path
            .map(Path::to_path_buf)
            .unwrap_or_else(default_session_path);
        if !target.exists() {
            return Self::default();
        }
        let raw = match fs::read_to_string(&target) {
            Ok(text) => text,
            Err(err) => {
                tracing::warn!(
                    "Failed to read playback session {}: {}; starting clean.",
                    target.display(),
                    err
                );
                return Self::default();
            }
        };
        match serde_json::from_str::<PlaybackSession>(&raw) {
            Ok(session) => session.normalized(),
            Err(err) => {
                let backup = target.with_extension("json.corrupt");
                let _ = fs::copy(&target, &backup);
                tracing::warn!(
                    "Failed to parse playback session {} ({}); backed up to {} and starting clean.",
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
            .unwrap_or_else(default_session_path);
        if let Some(parent) = target.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let normalized = self.clone().normalized();
        let serialized = serde_json::to_string_pretty(&normalized)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

        let suffix = &Uuid::new_v4().simple().to_string()[..8];
        let tmp_name = format!(
            "{}.{}.tmp",
            target
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("session.json"),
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
