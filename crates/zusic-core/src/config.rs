//! Application configuration, persistence, proxy settings, and 4-layer request override merging.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use directories::{BaseDirs, UserDirs};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CookieInput {
    Map(BTreeMap<String, String>),
    Raw(String),
}

impl Default for CookieInput {
    fn default() -> Self {
        Self::Map(BTreeMap::new())
    }
}

impl CookieInput {
    pub fn to_map(&self) -> BTreeMap<String, String> {
        match self {
            Self::Map(m) => m.clone(),
            Self::Raw(s) => parse_cookies_str_to_map(s),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.to_map().is_empty()
    }
}

impl From<BTreeMap<String, String>> for CookieInput {
    fn from(map: BTreeMap<String, String>) -> Self {
        Self::Map(map)
    }
}

impl From<String> for CookieInput {
    fn from(raw: String) -> Self {
        Self::Raw(raw)
    }
}

impl From<&str> for CookieInput {
    fn from(raw: &str) -> Self {
        Self::Raw(raw.to_string())
    }
}

/// Parse a cookie string (JSON object or `k=v; k2=v2`) into a `BTreeMap<String, String>`.
pub fn parse_cookies_str_to_map(input: &str) -> BTreeMap<String, String> {
    let text = input.trim();
    if text.is_empty() {
        return BTreeMap::new();
    }

    if text.starts_with('{') {
        if let Ok(serde_json::Value::Object(obj)) = serde_json::from_str::<serde_json::Value>(text)
        {
            let mut map = BTreeMap::new();
            for (k, v) in obj {
                let val = match v {
                    serde_json::Value::Null => String::new(),
                    serde_json::Value::String(s) => s,
                    other => other.to_string(),
                };
                map.insert(k, val);
            }
            return map;
        }
    }

    let mut result = BTreeMap::new();
    for part in text.split(';') {
        let item = part.trim();
        if let Some((k, v)) = item.split_once('=') {
            let key = k.trim();
            if !key.is_empty() {
                let mut val = v.trim();
                if val.len() >= 2 && val.starts_with('"') && val.ends_with('"') {
                    val = &val[1..val.len() - 1];
                }
                result.insert(key.to_string(), val.to_string());
            }
        }
    }
    result
}

pub fn default_work_dir() -> String {
    let music_dir = UserDirs::new()
        .and_then(|u| u.audio_dir().map(Path::to_path_buf))
        .or_else(|| UserDirs::new().map(|u| u.home_dir().join("Music")))
        .unwrap_or_else(|| PathBuf::from("."));
    music_dir
        .join("zusic_outputs")
        .to_string_lossy()
        .into_owned()
}

pub fn default_config_path() -> PathBuf {
    BaseDirs::new()
        .map(|b| b.config_dir().join("zusic").join("config.json"))
        .unwrap_or_else(|| PathBuf::from("config.json"))
}

pub fn default_history_path() -> PathBuf {
    BaseDirs::new()
        .map(|b| b.config_dir().join("zusic").join("history.json"))
        .unwrap_or_else(|| PathBuf::from("history.json"))
}

pub fn default_playlists_path() -> PathBuf {
    BaseDirs::new()
        .map(|b| b.config_dir().join("zusic").join("playlists.json"))
        .unwrap_or_else(|| PathBuf::from("playlists.json"))
}

pub fn default_session_path() -> PathBuf {
    BaseDirs::new()
        .map(|b| b.config_dir().join("zusic").join("session.json"))
        .unwrap_or_else(|| PathBuf::from("session.json"))
}

pub fn default_preview_cache_dir() -> PathBuf {
    BaseDirs::new()
        .map(|b| {
            b.data_local_dir()
                .join("zusic")
                .join("cache")
                .join("preview")
        })
        .unwrap_or_else(|| PathBuf::from("cache").join("preview"))
}

pub fn default_qimei_cache_path() -> PathBuf {
    BaseDirs::new()
        .map(|b| {
            b.data_local_dir()
                .join("zusic")
                .join("cache")
                .join("qq_qimei.json")
        })
        .unwrap_or_else(|| PathBuf::from("cache").join("qq_qimei.json"))
}

pub fn default_log_dir() -> PathBuf {
    BaseDirs::new()
        .map(|b| b.data_local_dir().join("zusic").join("Logs"))
        .unwrap_or_else(|| PathBuf::from("logs"))
}

pub fn default_tools_dir() -> PathBuf {
    BaseDirs::new()
        .map(|b| b.data_local_dir().join("zusic").join("bin"))
        .unwrap_or_else(|| PathBuf::from("bin"))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SourceOverrideConfig {
    pub enabled: bool,
    pub search_size_per_source: Option<usize>,
    pub thread_count: Option<usize>,
    pub search_cookies: CookieInput,
    pub parse_cookies: CookieInput,
    pub download_cookies: CookieInput,
    pub headers: BTreeMap<String, String>,
    pub proxies: BTreeMap<String, String>,
}

impl Default for SourceOverrideConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            search_size_per_source: None,
            thread_count: None,
            search_cookies: CookieInput::default(),
            parse_cookies: CookieInput::default(),
            download_cookies: CookieInput::default(),
            headers: BTreeMap::new(),
            proxies: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ProxyConfig {
    pub http: String,
    pub https: String,
    pub auto_set_proxies: bool,
}

impl ProxyConfig {
    pub fn to_proxies_map(&self) -> BTreeMap<String, String> {
        let mut proxies = BTreeMap::new();
        let http = self.http.trim();
        if !http.is_empty() {
            proxies.insert("http".to_string(), http.to_string());
        }
        let https = self.https.trim();
        if !https.is_empty() {
            proxies.insert("https".to_string(), https.to_string());
        }
        if proxies.is_empty() && self.auto_set_proxies {
            tracing::warn!(
                "auto_set_proxies is enabled but 'freeproxy' / auto-proxy discovery is not configured; falling back to no proxy."
            );
        }
        proxies
    }
}

pub fn default_enabled_sources() -> Vec<String> {
    vec![
        "NeteaseMusicClient".to_string(),
        "QQMusicClient".to_string(),
        "KuwoMusicClient".to_string(),
    ]
}

pub fn default_preview_quality() -> crate::models::QualityPreference {
    crate::models::QualityPreference::Standard
}

pub fn default_source_search_timeout_s() -> f64 {
    15.0
}

pub fn default_true() -> bool {
    true
}

pub fn default_preview_cache_max_mb() -> u64 {
    512
}

pub fn default_download_filename_template() -> String {
    "{title} - {artist}".to_string()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub work_dir: String,
    pub organize_by_source_and_query: bool,
    pub enabled_sources: Vec<String>,
    pub search_size_per_source: usize,
    pub search_size_per_page: usize,
    pub strict_limit_search_size_per_page: bool,
    pub default_threads: usize,
    pub max_retries: usize,
    pub timeout_connect_s: f64,
    pub timeout_read_s: f64,
    #[serde(default = "default_source_search_timeout_s")]
    pub source_search_timeout_s: f64,
    pub verify_tls: bool,
    pub random_update_ua: bool,
    pub maintain_session: bool,
    pub enable_search_curl_cffi: bool,
    pub enable_parse_curl_cffi: bool,
    pub enable_download_curl_cffi: bool,
    pub auto_supplement_tags: bool,
    pub overwrite_tags: bool,
    #[serde(default)]
    pub quality_preference: crate::models::QualityPreference,
    #[serde(default = "default_preview_quality")]
    pub preview_quality: crate::models::QualityPreference,
    #[serde(default)]
    pub theme_mode: crate::models::ThemeMode,
    #[serde(default)]
    pub accent_color: crate::models::AccentColor,
    #[serde(default)]
    pub search_history: Vec<String>,
    #[serde(default = "default_true")]
    pub close_to_tray: bool,
    #[serde(default = "default_true")]
    pub enable_global_hotkeys: bool,
    #[serde(default = "default_true")]
    pub enable_smtc: bool,
    #[serde(default = "default_preview_cache_max_mb")]
    pub preview_cache_max_mb: u64,
    #[serde(default = "default_true")]
    pub auto_switch_source_on_fail: bool,
    #[serde(default = "default_true")]
    pub auto_skip_on_play_error: bool,
    #[serde(default = "default_download_filename_template")]
    pub download_filename_template: String,
    #[serde(default)]
    pub filename_conflict_policy: crate::models::FilenameConflictPolicy,
    #[serde(default = "default_true")]
    pub show_bilingual_lyrics: bool,
    #[serde(default)]
    pub audio_output_device: Option<String>,
    #[serde(default)]
    pub custom_resolvers: Vec<crate::models::CustomResolverConfig>,
    pub auto_check_env_on_startup: bool,
    pub auto_install_missing_deps: bool,
    pub proxy: ProxyConfig,
    pub global_headers: BTreeMap<String, String>,
    pub global_cookies: CookieInput,
    pub source_overrides: BTreeMap<String, SourceOverrideConfig>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            work_dir: default_work_dir(),
            organize_by_source_and_query: true,
            enabled_sources: default_enabled_sources(),
            search_size_per_source: 5,
            search_size_per_page: 10,
            strict_limit_search_size_per_page: true,
            default_threads: 5,
            max_retries: 3,
            timeout_connect_s: 10.0,
            timeout_read_s: 20.0,
            source_search_timeout_s: default_source_search_timeout_s(),
            verify_tls: true,
            random_update_ua: false,
            maintain_session: false,
            enable_search_curl_cffi: false,
            enable_parse_curl_cffi: false,
            enable_download_curl_cffi: false,
            auto_supplement_tags: true,
            overwrite_tags: false,
            quality_preference: crate::models::QualityPreference::LosslessFirst,
            preview_quality: default_preview_quality(),
            theme_mode: crate::models::ThemeMode::Light,
            accent_color: crate::models::AccentColor::Ocean,
            search_history: Vec::new(),
            close_to_tray: true,
            enable_global_hotkeys: true,
            enable_smtc: true,
            preview_cache_max_mb: default_preview_cache_max_mb(),
            auto_switch_source_on_fail: true,
            auto_skip_on_play_error: true,
            download_filename_template: default_download_filename_template(),
            filename_conflict_policy: crate::models::FilenameConflictPolicy::Rename,
            show_bilingual_lyrics: true,
            audio_output_device: None,
            custom_resolvers: Vec::new(),
            auto_check_env_on_startup: true,
            auto_install_missing_deps: true,
            proxy: ProxyConfig::default(),
            global_headers: BTreeMap::new(),
            global_cookies: CookieInput::default(),
            source_overrides: BTreeMap::new(),
        }
    }
}

impl AppConfig {
    pub fn normalized(mut self) -> Self {
        if self.work_dir.trim().is_empty() {
            self.work_dir = default_work_dir();
        }
        self.default_threads = self.default_threads.max(1);
        self.max_retries = self.max_retries.max(1);
        if !self.timeout_connect_s.is_finite() || self.timeout_connect_s <= 0.0 {
            self.timeout_connect_s = 10.0;
        }
        self.timeout_connect_s = self.timeout_connect_s.clamp(0.5, 300.0);
        if !self.timeout_read_s.is_finite() || self.timeout_read_s <= 0.0 {
            self.timeout_read_s = 20.0;
        }
        self.timeout_read_s = self.timeout_read_s.clamp(0.5, 300.0);
        if !self.source_search_timeout_s.is_finite() {
            self.source_search_timeout_s = default_source_search_timeout_s();
        }
        self.source_search_timeout_s = self.source_search_timeout_s.clamp(2.0, 120.0);
        self.preview_cache_max_mb = self.preview_cache_max_mb.min(16_384);
        if self.download_filename_template.trim().is_empty() {
            self.download_filename_template = default_download_filename_template();
        }
        self.audio_output_device = self
            .audio_output_device
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        for cr in &mut self.custom_resolvers {
            if !cr.timeout_s.is_finite() || cr.timeout_s <= 0.0 {
                cr.timeout_s = 8.0;
            }
            cr.timeout_s = cr.timeout_s.clamp(1.0, 60.0);
        }
        self
    }

    pub fn save(&self, config_path: Option<&Path>) -> std::io::Result<PathBuf> {
        let target = config_path
            .map(Path::to_path_buf)
            .unwrap_or_else(default_config_path);
        if let Some(parent) = target.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let payload = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let tmp_name = format!(
            "{}.{}.tmp",
            target
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("config.json"),
            &nonce[..8]
        );
        let tmp_path = target.with_file_name(tmp_name);
        {
            let mut f = fs::File::create(&tmp_path)?;
            f.write_all(payload.as_bytes())?;
            f.sync_all()?;
        }
        let mut last_err: Option<std::io::Error> = None;
        for attempt in 0..6u64 {
            match fs::rename(&tmp_path, &target) {
                Ok(()) => {
                    last_err = None;
                    break;
                }
                Err(err) => {
                    let retryable = err.kind() == std::io::ErrorKind::PermissionDenied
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

    pub fn load(config_path: Option<&Path>) -> Self {
        let target = config_path
            .map(Path::to_path_buf)
            .unwrap_or_else(default_config_path);
        if !target.exists() {
            return Self::default();
        }
        match fs::read_to_string(&target) {
            Ok(raw) => match serde_json::from_str::<Self>(&raw) {
                Ok(cfg) => cfg.normalized(),
                Err(exc) => {
                    let backup_name = format!(
                        "{}.corrupt",
                        target
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("config.json")
                    );
                    let backup_path = target.with_file_name(backup_name);
                    let _ = fs::copy(&target, &backup_path);
                    tracing::warn!(
                        "Failed to parse config from {} ({}); backed up to {} and using defaults.",
                        target.display(),
                        exc,
                        backup_path.display()
                    );
                    Self::default()
                }
            },
            Err(exc) => {
                tracing::warn!(
                    "Failed to read config from {} ({}); using defaults.",
                    target.display(),
                    exc
                );
                Self::default()
            }
        }
    }

    pub fn get_source_override(&self, source_id: Option<&str>) -> Option<&SourceOverrideConfig> {
        let sid = source_id?;
        if sid.is_empty() {
            return None;
        }
        self.source_overrides.get(sid)
    }

    pub fn effective_search_size(
        &self,
        source_id: Option<&str>,
        explicit_limit: Option<usize>,
    ) -> usize {
        if let Some(limit) = explicit_limit {
            if limit > 0 {
                return limit;
            }
        }
        if let Some(ov) = self.get_source_override(source_id) {
            if let Some(sz) = ov.search_size_per_source {
                if sz > 0 {
                    return sz;
                }
            }
        }
        self.search_size_per_source.max(1)
    }

    pub fn effective_threads(&self, source_id: Option<&str>) -> usize {
        if let Some(ov) = self.get_source_override(source_id) {
            if let Some(tc) = ov.thread_count {
                if tc > 0 {
                    return tc;
                }
            }
        }
        self.default_threads.max(1)
    }

    pub fn enable_tls_impersonate(&self, phase: RequestPhase) -> bool {
        match phase {
            RequestPhase::Search => self.enable_search_curl_cffi,
            RequestPhase::Parse => self.enable_parse_curl_cffi,
            RequestPhase::Download => self.enable_download_curl_cffi,
        }
    }

    pub fn resolve_request_options(
        &self,
        source_id: Option<&str>,
        phase: RequestPhase,
        base_headers: Option<&BTreeMap<String, String>>,
        base_cookies: Option<&CookieInput>,
        base_proxies: Option<&BTreeMap<String, String>>,
        request_overrides: Option<&RequestOverrides>,
    ) -> ResolvedRequestOptions {
        merge_request_overrides(
            Some(self),
            source_id,
            phase,
            base_headers,
            base_cookies,
            base_proxies,
            request_overrides,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum RequestPhase {
    #[default]
    Search,
    Parse,
    Download,
}

impl RequestPhase {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "parse" => Self::Parse,
            "download" => Self::Download,
            _ => Self::Search,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RequestOverrides {
    pub headers: BTreeMap<String, String>,
    pub cookies: Option<CookieInput>,
    pub proxies: BTreeMap<String, String>,
    pub timeout_connect_s: Option<f64>,
    pub timeout_read_s: Option<f64>,
    pub verify: Option<bool>,
    pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedRequestOptions {
    pub headers: BTreeMap<String, String>,
    pub cookies: BTreeMap<String, String>,
    pub proxies: BTreeMap<String, String>,
    pub timeout_connect_s: f64,
    pub timeout_read_s: f64,
    pub verify: bool,
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Merge request options across 4 layers with owned deep-copy isolation:
fn insert_header_ci(map: &mut BTreeMap<String, String>, key: String, val: String) {
    if let Some(existing) = map.keys().find(|k| k.eq_ignore_ascii_case(&key)).cloned() {
        map.remove(&existing);
    }
    map.insert(key, val);
}

/// 1. Base phase defaults (`base_headers`, `base_cookies`, `base_proxies`)
/// 2. Global config (`global_headers`, `global_cookies`, `proxy`)
/// 3. Per-source override (`headers`, `<phase>_cookies`, `proxies`)
/// 4. Per-call `request_overrides` (`headers`, `cookies`, `proxies`, `timeout`, `verify`, `extra`)
pub fn merge_request_overrides(
    config: Option<&AppConfig>,
    source_id: Option<&str>,
    phase: RequestPhase,
    base_headers: Option<&BTreeMap<String, String>>,
    base_cookies: Option<&CookieInput>,
    base_proxies: Option<&BTreeMap<String, String>>,
    request_overrides: Option<&RequestOverrides>,
) -> ResolvedRequestOptions {
    let default_cfg;
    let cfg = match config {
        Some(c) => c,
        None => {
            default_cfg = AppConfig::default();
            &default_cfg
        }
    };

    let mut merged_headers = BTreeMap::new();
    if let Some(bh) = base_headers {
        for (k, v) in bh {
            insert_header_ci(&mut merged_headers, k.clone(), v.clone());
        }
    }

    let mut merged_cookies = base_cookies.map(CookieInput::to_map).unwrap_or_default();

    let mut merged_proxies = BTreeMap::new();
    if let Some(bp) = base_proxies {
        for (k, v) in bp {
            if !v.is_empty() {
                merged_proxies.insert(k.clone(), v.clone());
            }
        }
    }

    // 2. Global config layer
    for (k, v) in &cfg.global_headers {
        insert_header_ci(&mut merged_headers, k.clone(), v.clone());
    }
    let global_cookies = cfg.global_cookies.to_map();
    for (k, v) in global_cookies {
        merged_cookies.insert(k, v);
    }
    for (k, v) in cfg.proxy.to_proxies_map() {
        merged_proxies.insert(k, v);
    }

    // 3. Per-source override layer
    if let Some(ov) = cfg.get_source_override(source_id) {
        for (k, v) in &ov.headers {
            insert_header_ci(&mut merged_headers, k.clone(), v.clone());
        }
        let phase_cookies = match phase {
            RequestPhase::Search => ov.search_cookies.to_map(),
            RequestPhase::Parse => ov.parse_cookies.to_map(),
            RequestPhase::Download => ov.download_cookies.to_map(),
        };
        for (k, v) in phase_cookies {
            merged_cookies.insert(k, v);
        }
        for (k, v) in &ov.proxies {
            if !v.is_empty() {
                merged_proxies.insert(k.clone(), v.clone());
            }
        }
    }

    // 4. Per-call request_overrides layer
    let mut timeout_connect_s = cfg.timeout_connect_s;
    let mut timeout_read_s = cfg.timeout_read_s;
    let mut verify = cfg.verify_tls;
    let mut extra = BTreeMap::new();

    if let Some(call) = request_overrides {
        for (k, v) in &call.headers {
            insert_header_ci(&mut merged_headers, k.clone(), v.clone());
        }
        if let Some(ref call_cookies) = call.cookies {
            for (k, v) in call_cookies.to_map() {
                merged_cookies.insert(k, v);
            }
        }
        for (k, v) in &call.proxies {
            if !v.is_empty() {
                merged_proxies.insert(k.clone(), v.clone());
            }
        }
        if let Some(tc) = call.timeout_connect_s {
            timeout_connect_s = tc;
        }
        if let Some(tr) = call.timeout_read_s {
            timeout_read_s = tr;
        }
        if let Some(v) = call.verify {
            verify = v;
        }
        for (k, v) in &call.extra {
            extra.insert(k.clone(), v.clone());
        }
    }

    ResolvedRequestOptions {
        headers: merged_headers,
        cookies: merged_cookies,
        proxies: merged_proxies,
        timeout_connect_s,
        timeout_read_s,
        verify,
        extra,
    }
}
