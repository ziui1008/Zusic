//! Core domain models, enums, application errors, and Windows path legalization.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Exact set of valid audio file extensions from `core/models.py:17-35`.
pub const VALID_AUDIO_EXTS_LIST: &[&str] = &[
    // common
    "aac", "aax", "aaxc", "ac3", "adts", "aif", "aifc", "aiff", "alac", "amr", "ape", "au", "avr",
    "awb", "caf", "cda", "dff", "dfsf", "dsf", "dss", "mdl", "dts", "dtshd", "ec3", "f32", "f64",
    "flac", "gsm", "hca", "htk", "iff", "ima", "ircam", "kar", "kss", "l16", "la", "m15", "m3u8",
    "m4a", "m4b", "hes", "m4p", "m4r", "m4s", "mat4", "mat5", "med", "mid", "midi", "mlp", "mod",
    "mo3", "mp1", "mp2", "mp3", "mpa", "mpc", "mpc2k", "mp+", "mpp", "ult", "gym", "msv", "mt2",
    "mtm", "mxmf", "nist", "nsa", "nsf", "oga", "ogg", "okt", "oma", "ofr", "ofs", "opus", "paf",
    "pcm", "psf", "psf1", "psf2", "ptm", "gsf", "pvf", "qsf", "ra", "ram", "raw", "rf64", "rmi",
    "rmj", "rmm", "rmx", "roq", "s3m", "sap", "sd2", "sds", "sf", "shn", "sid", "mptm", "ul", "xm",
    "gbs", "spu", "spx", "ssf", "stm", "snd", "tak", "thd", "tta", "spc", "sd2f", "umx", "usf",
    "miniusf", "voc", "vgm", "vgz", "wav", "wave", "w64", "it", "far", "wax", "wma", "wve", "wv",
    "wvx", "xi", "8svx", "16svx", "2sf", "3ga", "669", "aa3", "amf", "at3", "at9", "dmf", "weba",
    "mka", // special and encrypted
    "mflac", "mgg", "qmcflac", "qmc0", "qmc3", "qmcogg", "bkcmp3", "bkcflac", "tkm", "kgm", "vpr",
    "kwm", "ncm", "mg3d", "rar",
];

static VALID_AUDIO_EXTS_SET: OnceLock<HashSet<&'static str>> = OnceLock::new();

pub fn valid_audio_exts() -> &'static HashSet<&'static str> {
    VALID_AUDIO_EXTS_SET.get_or_init(|| VALID_AUDIO_EXTS_LIST.iter().copied().collect())
}

pub fn map_ext_alias(ext: &str) -> &str {
    match ext {
        "mpeg" | "mpga" | "x-mp3" | "x-mpeg" => "mp3",
        "wave" | "x-wav" => "wav",
        "oga" | "x-ogg" => "ogg",
        "x-flac" => "flac",
        "x-aac" => "aac",
        "x-m4a" | "mp4a" => "m4a",
        other => other,
    }
}

/// Normalize an audio file extension to lowercase without a leading dot.
pub fn normalize_ext(ext: Option<&str>) -> Option<String> {
    let raw = ext?;
    let cleaned = raw.trim().to_ascii_lowercase();
    let cleaned = cleaned.trim_start_matches('.');
    if cleaned.is_empty() || cleaned == "null" || cleaned == "none" {
        return None;
    }
    Some(map_ext_alias(cleaned).to_string())
}

pub fn is_valid_audio_ext(ext: Option<&str>) -> bool {
    match normalize_ext(ext) {
        Some(norm) => valid_audio_exts().contains(norm.as_str()),
        None => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskStatus {
    Queued,
    Downloading,
    Paused,
    Tagging,
    Completed,
    Failed,
    Cancelled,
}

impl TaskStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Downloading => "downloading",
            Self::Paused => "paused",
            Self::Tagging => "tagging",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

impl fmt::Display for TaskStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FilenameConflictPolicy {
    #[default]
    Rename,
    Skip,
    Overwrite,
}

impl FilenameConflictPolicy {
    pub const ALL: [FilenameConflictPolicy; 3] = [Self::Rename, Self::Skip, Self::Overwrite];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Rename => "rename",
            Self::Skip => "skip",
            Self::Overwrite => "overwrite",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChartKind {
    Soaring,
    Hot,
    NewSongs,
}

impl ChartKind {
    pub const ALL: [ChartKind; 3] = [Self::Soaring, Self::Hot, Self::NewSongs];

    pub fn id(&self) -> &'static str {
        match self {
            Self::Soaring => "soaring",
            Self::Hot => "hot",
            Self::NewSongs => "new_songs",
        }
    }

    pub fn label_zh(&self) -> &'static str {
        match self {
            Self::Soaring => "飙升榜",
            Self::Hot => "热歌榜",
            Self::NewSongs => "新歌榜",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChartDescriptor {
    pub source: String,
    pub kind: ChartKind,
    pub chart_id: String,
    pub title: String,
    pub subtitle: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchSuggestion {
    pub text: String,
    pub source: String,
}

/// Declarative JSON-template custom resolver endpoint (Phase 3 / v0.8.0).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomResolverConfig {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    /// Target source IDs (e.g. `["NeteaseMusicClient", "QQMusicClient"]`); empty = all sources.
    pub target_sources: Vec<String>,
    /// HTTP method (`GET` or `POST`).
    pub method: String,
    /// URL template supporting `{source}`, `{source_short}`, `{id}`, `{title}`, `{artist}`, `{quality}`.
    pub url_template: String,
    /// Optional JSON/text body template for POST requests.
    pub body_template: Option<String>,
    /// Optional extra headers.
    pub headers: BTreeMap<String, String>,
    /// Dot-separated JSON path to audio URL (e.g. `"data.url"` or `"url"`).
    pub url_json_path: String,
    /// Optional dot-separated JSON path to extension (e.g. `"data.type"`).
    pub ext_json_path: Option<String>,
    /// Optional dot-separated JSON path to bitrate (kbps).
    pub bitrate_json_path: Option<String>,
    /// Optional dot-separated JSON path to LRC lyrics.
    pub lyric_json_path: Option<String>,
    /// Request timeout in seconds.
    pub timeout_s: f64,
}

impl Default for CustomResolverConfig {
    fn default() -> Self {
        Self {
            id: Uuid::new_v4().simple().to_string(),
            name: "自定义解析源".to_string(),
            enabled: true,
            target_sources: Vec::new(),
            method: "GET".to_string(),
            url_template: String::new(),
            body_template: None,
            headers: BTreeMap::new(),
            url_json_path: "data.url".to_string(),
            ext_json_path: None,
            bitrate_json_path: None,
            lyric_json_path: None,
            timeout_s: 8.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum QualityPreference {
    #[default]
    LosslessFirst,
    High320k,
    Standard,
}

impl QualityPreference {
    pub const ALL: [QualityPreference; 3] = [Self::LosslessFirst, Self::High320k, Self::Standard];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::LosslessFirst => "lossless_first",
            Self::High320k => "high_320k",
            Self::Standard => "standard",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    #[default]
    Light,
    Dark,
}

impl ThemeMode {
    pub const ALL: [ThemeMode; 2] = [Self::Light, Self::Dark];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub fn toggled(self) -> Self {
        match self {
            Self::Light => Self::Dark,
            Self::Dark => Self::Light,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AccentColor {
    #[default]
    Ocean,
    Emerald,
    Rose,
    Amber,
    Violet,
}

impl AccentColor {
    pub const ALL: [AccentColor; 5] = [
        Self::Ocean,
        Self::Emerald,
        Self::Rose,
        Self::Amber,
        Self::Violet,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Ocean => "ocean",
            Self::Emerald => "emerald",
            Self::Rose => "rose",
            Self::Amber => "amber",
            Self::Violet => "violet",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Ocean => Self::Emerald,
            Self::Emerald => Self::Rose,
            Self::Rose => Self::Amber,
            Self::Amber => Self::Violet,
            Self::Violet => Self::Ocean,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PlaybackStatus {
    #[default]
    Idle,
    Loading,
    Playing,
    Paused,
    Error,
}

impl PlaybackStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Loading => "loading",
            Self::Playing => "playing",
            Self::Paused => "paused",
            Self::Error => "error",
        }
    }

    /// Returns true only when active audio loading or playback requires UI repainting.
    /// Paused, Idle, and Error states return false so the GUI drops back to 0 Hz idle repaint.
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Loading | Self::Playing)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaybackSnapshot {
    pub status: PlaybackStatus,
    pub song: Option<SongInfo>,
    pub position_ms: u64,
    pub duration_ms: Option<u64>,
    pub volume: f32,
    pub muted: bool,
    pub can_seek: bool,
    #[serde(default)]
    pub ended_naturally: bool,
    #[serde(default)]
    pub spectrum: [f32; 16],
    pub error: Option<String>,
}

impl Default for PlaybackSnapshot {
    fn default() -> Self {
        Self {
            status: PlaybackStatus::Idle,
            song: None,
            position_ms: 0,
            duration_ms: None,
            volume: 0.85,
            muted: false,
            can_seek: false,
            ended_naturally: false,
            spectrum: [0.0; 16],
            error: None,
        }
    }
}

impl fmt::Display for QualityPreference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidInput,
    NetworkError,
    AuthRequired,
    UnsupportedUrl,
    ParseFailed,
    AudioProbeFailed,
    DownloadFailed,
    TaggingFailed,
    Cancelled,
}

impl ErrorCode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::InvalidInput => "invalid_input",
            Self::NetworkError => "network_error",
            Self::AuthRequired => "auth_required",
            Self::UnsupportedUrl => "unsupported_url",
            Self::ParseFailed => "parse_failed",
            Self::AudioProbeFailed => "audio_probe_failed",
            Self::DownloadFailed => "download_failed",
            Self::TaggingFailed => "tagging_failed",
            Self::Cancelled => "cancelled",
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, thiserror::Error)]
pub struct AppError {
    pub code: ErrorCode,
    pub message: String,
    pub source: Option<String>,
    #[source]
    pub cause: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl AppError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            source: None,
            cause: None,
        }
    }

    pub fn with_source(code: ErrorCode, message: impl Into<String>, source: Option<&str>) -> Self {
        Self {
            code,
            message: message.into(),
            source: source.filter(|s| !s.is_empty()).map(str::to_string),
            cause: None,
        }
    }

    pub fn with_cause<E>(
        code: ErrorCode,
        message: impl Into<String>,
        source: Option<&str>,
        cause: E,
    ) -> Self
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        Self {
            code,
            message: message.into(),
            source: source.filter(|s| !s.is_empty()).map(str::to_string),
            cause: Some(Box::new(cause)),
        }
    }

    pub fn cancelled(message: impl Into<String>, source: Option<&str>) -> Self {
        Self::with_source(ErrorCode::Cancelled, message, source)
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(ref src) = self.source {
            if !src.is_empty() {
                return write!(f, "[{src}] {}: {}", self.code.as_str(), self.message);
            }
        }
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioProbeResult {
    pub ok: bool,
    pub ctype: String,
    pub ext: String,
    pub original_download_url: String,
    pub download_url: String,
    pub file_size: String,
    pub file_size_bytes: u64,
    pub method: String,
    pub status_code: u16,
    pub reason: Vec<String>,
}

impl Default for AudioProbeResult {
    fn default() -> Self {
        Self {
            ok: false,
            ctype: String::new(),
            ext: "NULL".to_string(),
            original_download_url: String::new(),
            download_url: String::new(),
            file_size: "NULL".to_string(),
            file_size_bytes: 0,
            method: String::new(),
            status_code: 0,
            reason: Vec::new(),
        }
    }
}

fn default_chunk_size() -> usize {
    1024 * 1024
}

fn default_protocol() -> String {
    "HTTP".to_string()
}

fn default_song_work_dir() -> String {
    "./".to_string()
}

fn default_raw_data() -> serde_json::Value {
    serde_json::Value::Object(serde_json::Map::new())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SongInfo {
    #[serde(default = "default_raw_data")]
    pub raw_data: serde_json::Value,
    pub source: Option<String>,
    pub root_source: Option<String>,
    pub song_name: Option<String>,
    pub singers: Option<String>,
    pub album: Option<String>,
    pub ext: Option<String>,
    pub file_size_bytes: Option<u64>,
    pub file_size: Option<String>,
    pub duration_s: Option<u64>,
    pub duration: Option<String>,
    pub bitrate: Option<u32>,
    pub codec: Option<String>,
    pub samplerate: Option<u32>,
    pub channels: Option<u8>,
    pub lyric: Option<String>,
    pub lyric_translation: Option<String>,
    pub cover_url: Option<String>,
    pub episodes: Option<Vec<SongInfo>>,
    pub download_url: Option<String>,
    pub download_url_status: Option<AudioProbeResult>,
    pub default_download_headers: BTreeMap<String, String>,
    pub default_download_cookies: BTreeMap<String, String>,
    pub downloaded_contents: Option<Vec<u8>>,
    #[serde(default = "default_chunk_size")]
    pub chunk_size: usize,
    #[serde(default = "default_protocol")]
    pub protocol: String,
    #[serde(default = "default_song_work_dir")]
    pub work_dir: String,
    #[serde(rename = "_save_path")]
    pub save_path_override: Option<String>,
    pub identifier: Option<String>,
    pub parent_folder: Option<String>,
}

impl Default for SongInfo {
    fn default() -> Self {
        Self {
            raw_data: default_raw_data(),
            source: None,
            root_source: None,
            song_name: None,
            singers: None,
            album: None,
            ext: None,
            file_size_bytes: None,
            file_size: None,
            duration_s: None,
            duration: None,
            bitrate: None,
            codec: None,
            samplerate: None,
            channels: None,
            lyric: None,
            lyric_translation: None,
            cover_url: None,
            episodes: None,
            download_url: None,
            download_url_status: None,
            default_download_headers: BTreeMap::new(),
            default_download_cookies: BTreeMap::new(),
            downloaded_contents: None,
            chunk_size: default_chunk_size(),
            protocol: default_protocol(),
            work_dir: default_song_work_dir(),
            save_path_override: None,
            identifier: None,
            parent_folder: None,
        }
    }
}

fn is_windows_illegal_filename_char(ch: char) -> bool {
    matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || ch.is_ascii_control()
}

fn is_windows_reserved_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Sanitize a single filename component for Windows (`pathvalidate` parity).
pub fn sanitize_filename_windows(value: &str, replacement: &str, max_len: Option<usize>) -> String {
    let mut replaced = String::with_capacity(value.len());
    for ch in value.chars() {
        if is_windows_illegal_filename_char(ch) {
            replaced.push_str(replacement);
        } else {
            replaced.push(ch);
        }
    }

    fn escape_reserved_component(raw: String) -> String {
        if let Some(dot_idx) = raw.find('.') {
            let (stem, rest) = raw.split_at(dot_idx);
            if is_windows_reserved_name(stem.trim_end_matches([' ', '.'])) {
                format!("{stem}_{rest}")
            } else {
                raw
            }
        } else if is_windows_reserved_name(raw.trim_end_matches([' ', '.'])) {
            format!("{raw}_")
        } else {
            raw
        }
    }

    // Handle Windows reserved names (bare "CON", "CON.txt", and trailing-space "CON .txt")
    let out = escape_reserved_component(replaced);

    match max_len {
        Some(limit) if out.chars().count() > limit => {
            let truncated: String = out.chars().take(limit).collect();
            escape_reserved_component(truncated)
        }
        _ => out,
    }
}

/// Sanitize each path component for Windows while preserving drive prefix and roots.
pub fn sanitize_filepath_windows(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => out.push("."),
            Component::ParentDir => out.push(".."),
            Component::Normal(s) => {
                let raw = s.to_string_lossy();
                let cleaned = sanitize_filename_windows(&raw, "_", None);
                if !cleaned.is_empty() {
                    out.push(cleaned);
                }
            }
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// Resolve a path lexically to an absolute path without touching disk or adding `\\?\`.
pub fn lexical_absolute(path: &Path) -> PathBuf {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut normalized = PathBuf::new();
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => normalized.push(p.as_os_str()),
            Component::RootDir => normalized.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                // Only pop Normal components, preserve Prefix/RootDir
                if matches!(
                    normalized.components().next_back(),
                    Some(Component::Normal(_))
                ) {
                    normalized.pop();
                }
            }
            Component::Normal(s) => normalized.push(s),
        }
    }
    normalized
}

impl SongInfo {
    pub fn set_ext(&mut self, ext: Option<&str>) {
        self.ext = normalize_ext(ext);
    }

    pub fn normalize(&mut self) {
        if let Some(ref e) = self.ext {
            self.ext = normalize_ext(Some(e));
        }
        if self.protocol.trim().is_empty() {
            self.protocol = default_protocol();
        }
    }

    pub fn with_valid_download_url(&self) -> bool {
        if let Some(ref eps) = self.episodes {
            if !eps.is_empty() {
                return eps.iter().all(|ep| ep.with_valid_download_url());
            }
        }
        let has_contents = self
            .downloaded_contents
            .as_ref()
            .is_some_and(|bytes| !bytes.is_empty());
        let has_url = self
            .download_url
            .as_deref()
            .is_some_and(|u| u.starts_with("http"));
        let is_ok = self.download_url_status.as_ref().is_some_and(|st| st.ok);
        has_contents || (has_url && is_ok)
    }

    pub fn sanitize_component(value: Option<&str>, fallback: &str) -> String {
        let Some(raw) = value else {
            return fallback.to_string();
        };
        let text = raw.trim();
        if text.is_empty() || text.eq_ignore_ascii_case("null") || text.eq_ignore_ascii_case("none")
        {
            return fallback.to_string();
        }
        let cleaned = sanitize_filename_windows(text, "_", None);
        let cleaned = cleaned.trim_matches(|c| c == ' ' || c == '.');
        if cleaned.is_empty() {
            fallback.to_string()
        } else {
            cleaned.to_string()
        }
    }

    pub fn legalize_path_length(
        save_path: &str,
        max_path: usize,
        keep_ext: bool,
        with_hash_suffix: bool,
    ) -> Option<String> {
        let raw_path = save_path.trim();
        if raw_path.is_empty()
            || raw_path.eq_ignore_ascii_case("null")
            || raw_path.eq_ignore_ascii_case("none")
        {
            return None;
        }

        let mut hasher = Md5::new();
        hasher.update(raw_path.as_bytes());
        let digest = format!("{:x}", hasher.finalize());

        let src_path = Path::new(raw_path);
        let parent = src_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let output_dir = lexical_absolute(parent);
        let output_dir_str = output_dir.to_string_lossy();

        let ext = if keep_ext {
            src_path
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy()))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let stem = src_path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();

        let dir_len = output_dir_str.chars().count();
        let ext_len = ext.chars().count();

        if !with_hash_suffix {
            let overhead = dir_len + 1 + ext_len;
            let max_stem_len = max_path.saturating_sub(overhead).max(1);
            let was_truncated = stem.chars().count() > max_stem_len;
            let mut safe_stem: String = stem.chars().take(max_stem_len).collect();
            safe_stem = safe_stem.trim_end_matches([' ', '.']).to_string();
            if safe_stem.is_empty() {
                safe_stem = digest[..max_stem_len.min(8)].to_string();
            }
            if is_windows_reserved_name(&safe_stem) {
                safe_stem.push('_');
            }
            let candidate = output_dir.join(format!("{safe_stem}{ext}"));
            if !was_truncated || !candidate.exists() {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }

        for hash_len in [4usize, 6, 8, 10, 12] {
            let hash_suffix = format!("-{}", &digest[..hash_len]);
            let overhead = dir_len + 1 + hash_suffix.chars().count() + ext_len;
            let max_stem_len = max_path.saturating_sub(overhead).max(1);
            let mut safe_stem: String = stem.chars().take(max_stem_len).collect();
            safe_stem = safe_stem.trim_end_matches([' ', '.']).to_string();
            if safe_stem.is_empty() {
                safe_stem = digest[..hash_len].to_string();
            }
            let out_path = output_dir.join(format!("{safe_stem}{hash_suffix}{ext}"));
            if !out_path.exists() {
                return Some(out_path.to_string_lossy().into_owned());
            }
        }

        let fallback_full = Uuid::new_v4().simple().to_string();
        let fallback_hash = &fallback_full[..8];
        let hash_suffix = format!("-{fallback_hash}");
        let overhead = dir_len + 1 + hash_suffix.chars().count() + ext_len;
        let max_stem_len = max_path.saturating_sub(overhead).max(1);
        let mut safe_stem: String = stem.chars().take(max_stem_len).collect();
        safe_stem = safe_stem.trim_end_matches([' ', '.']).to_string();
        if safe_stem.is_empty() {
            safe_stem = fallback_hash.to_string();
        }
        let out_path = output_dir.join(format!("{safe_stem}{hash_suffix}{ext}"));
        Some(out_path.to_string_lossy().into_owned())
    }

    pub fn save_path(&self) -> Option<String> {
        if let Some(ref override_path) = self.save_path_override {
            return Self::legalize_path_length(override_path, 240, true, false);
        }

        let norm_ext = normalize_ext(self.ext.as_deref())?;
        if !valid_audio_exts().contains(norm_ext.as_str()) {
            return None;
        }

        let raw_song_name = self.song_name.as_deref()?.trim();
        if raw_song_name.is_empty()
            || raw_song_name.eq_ignore_ascii_case("null")
            || raw_song_name.eq_ignore_ascii_case("none")
        {
            return None;
        }

        let safe_name = Self::sanitize_component(Some(raw_song_name), "untitled");
        let safe_id = Self::sanitize_component(self.identifier.as_deref(), "");
        let raw_stem = if safe_id.is_empty() {
            safe_name
        } else {
            format!("{safe_name} - {safe_id}")
        };
        let stem = {
            let cleaned = sanitize_filename_windows(&raw_stem, "_", None);
            let trimmed = cleaned.trim_matches(|c| c == ' ' || c == '.');
            if trimmed.is_empty() {
                "untitled".to_string()
            } else {
                trimmed.to_string()
            }
        };

        let mut base_dir = {
            let w = self.work_dir.trim();
            if w.is_empty() {
                PathBuf::from(".")
            } else {
                PathBuf::from(w)
            }
        };
        if let Some(ref pf) = self.parent_folder {
            if !pf.trim().is_empty() {
                let safe_parent = Self::sanitize_component(Some(pf), "");
                if !safe_parent.is_empty()
                    && base_dir.file_name().and_then(|n| n.to_str()) != Some(safe_parent.as_str())
                {
                    base_dir = base_dir.join(safe_parent);
                }
            }
        }

        let sanitized_dir = sanitize_filepath_windows(&base_dir);
        let initial_candidate = sanitized_dir.join(format!("{stem}.{norm_ext}"));
        let mut legalized =
            Self::legalize_path_length(&initial_candidate.to_string_lossy(), 240, true, false)?;

        let mut idx = 1usize;
        while Path::new(&legalized).exists() {
            let prev_legalized = legalized.clone();
            let numbered_stem = format!("{stem} ({idx})");
            let candidate = sanitized_dir.join(format!("{numbered_stem}.{norm_ext}"));
            let next = Self::legalize_path_length(&candidate.to_string_lossy(), 240, true, false)?;
            if next == prev_legalized {
                legalized =
                    Self::legalize_path_length(&candidate.to_string_lossy(), 240, true, true)?;
            } else {
                legalized = next;
            }
            idx += 1;
            if idx > 10_000 {
                break;
            }
        }

        Some(legalized)
    }

    pub fn size_mb_value(&self) -> f64 {
        if let Some(bytes) = self.file_size_bytes {
            if bytes > 0 {
                return (bytes as f64) / (1024.0 * 1024.0);
            }
        }
        if let Some(ref s) = self.file_size {
            let trimmed = s.strip_suffix("MB").unwrap_or(s).trim();
            if let Ok(val) = trimmed.parse::<f64>() {
                return val;
            }
        }
        0.0
    }

    pub fn larger_than(&self, other: &SongInfo) -> bool {
        let a = self.file_size_bytes.unwrap_or(0);
        let b = other.file_size_bytes.unwrap_or(0);
        if a > 0 || b > 0 {
            return a > b;
        }
        self.size_mb_value() > other.size_mb_value()
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchRequest {
    pub keyword: String,
    pub sources: Vec<String>,
    pub search_size_per_source: Option<usize>,
    pub search_rules: BTreeMap<String, BTreeMap<String, serde_json::Value>>,
    /// When `true`, source adapters return search metadata immediately without per-track
    /// audio URL resolution/probing; playable URLs are resolved lazily on play or download.
    pub metadata_only: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PlaylistResult {
    pub source: String,
    pub playlist_id: String,
    pub playlist_name: String,
    pub playlist_url: String,
    pub tracks: Vec<SongInfo>,
    pub failed_count: usize,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DownloadTask {
    pub task_id: String,
    pub song_info: SongInfo,
    pub status: TaskStatus,
    pub bytes_downloaded: u64,
    pub total_bytes: u64,
    pub speed_bps: f64,
    pub progress_pct: f64,
    pub output_path: Option<String>,
    pub error_message: Option<String>,
    pub warning_message: Option<String>,
    pub created_at: f64,
    pub updated_at: f64,
}

impl Default for DownloadTask {
    fn default() -> Self {
        let now = crate::events::now_epoch_seconds();
        Self {
            task_id: String::new(),
            song_info: SongInfo::default(),
            status: TaskStatus::Queued,
            bytes_downloaded: 0,
            total_bytes: 0,
            speed_bps: 0.0,
            progress_pct: 0.0,
            output_path: None,
            error_message: None,
            warning_message: None,
            created_at: now,
            updated_at: now,
        }
    }
}

impl DownloadTask {
    pub fn new(task_id: impl Into<String>, song_info: SongInfo) -> Self {
        Self {
            task_id: task_id.into(),
            song_info,
            ..Self::default()
        }
    }
}
