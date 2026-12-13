//! Source adapter trait, context, shared base helper, pagination, and playlist resolution.

use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Local;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use zusic_core::{
    is_valid_audio_ext, sanitize_filepath_windows, AppConfig, AppError, AudioProbeResult,
    CookieInput, ErrorCode, PlaylistResult, QualityPreference, RequestOverrides, RequestPhase,
    ResolvedRequestOptions, SongInfo,
};
use zusic_net::{
    clean_lrc, legalize_string, AudioProbe, HttpClient, HttpRequestOptions, TransportResponse,
    DEFAULT_USER_AGENT,
};

pub type ProgressCallback = Arc<dyn Fn(&str, usize, usize) + Send + Sync>;
pub const BOOTSTRAP_CACHE_TTL: Duration = Duration::from_secs(300);
pub const META_CHECKED_SENTINEL: &str = "__zusic_meta_checked";

pub fn is_meta_checked(val: &serde_json::Value) -> bool {
    val.get(META_CHECKED_SENTINEL)
        .and_then(serde_json::Value::as_bool)
        == Some(true)
}

pub fn mark_meta_checked(val: &mut serde_json::Value) {
    if let Some(obj) = val.as_object_mut() {
        obj.insert(
            META_CHECKED_SENTINEL.to_string(),
            serde_json::Value::Bool(true),
        );
    }
}

/// Merge authoritative metadata from an original `SongInfo` into a freshly resolved playable `SongInfo`
/// when the refreshed resolution omitted non-URL fields (such as authoritative duration, lyrics, or cover).
pub fn merge_resolved_playable(original: &SongInfo, mut resolved: SongInfo) -> SongInfo {
    if resolved.source.as_deref().is_none_or(str::is_empty) {
        resolved.source = original.source.clone();
    }
    if resolved.root_source.as_deref().is_none_or(str::is_empty) {
        resolved.root_source = original.root_source.clone();
    }
    if resolved.identifier.as_deref().is_none_or(str::is_empty) {
        resolved.identifier = original.identifier.clone();
    }
    if resolved
        .song_name
        .as_deref()
        .is_none_or(|s| s.is_empty() || s == "NULL")
    {
        resolved.song_name = original.song_name.clone();
    }
    if resolved
        .singers
        .as_deref()
        .is_none_or(|s| s.is_empty() || s == "NULL")
    {
        resolved.singers = original.singers.clone();
    }
    if resolved
        .album
        .as_deref()
        .is_none_or(|s| s.is_empty() || s == "NULL")
    {
        resolved.album = original.album.clone();
    }
    if resolved.duration_s.unwrap_or(0) == 0 && original.duration_s.unwrap_or(0) > 0 {
        resolved.duration_s = original.duration_s;
        resolved.duration = original.duration.clone();
    } else if resolved
        .duration
        .as_deref()
        .is_none_or(|s| s.is_empty() || s == "-:-:-")
    {
        resolved.duration = original.duration.clone();
    }
    if resolved
        .lyric
        .as_deref()
        .is_none_or(|s| s.is_empty() || s == "NULL")
    {
        resolved.lyric = original.lyric.clone();
    }
    if resolved
        .cover_url
        .as_deref()
        .is_none_or(|s| s.is_empty() || s == "NULL")
    {
        resolved.cover_url = original.cover_url.clone();
    }
    if resolved.parent_folder.is_none() {
        resolved.parent_folder = original.parent_folder.clone();
    }
    if resolved.work_dir == "./" && original.work_dir != "./" {
        resolved.work_dir = original.work_dir.clone();
    }
    resolved
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceMetadata {
    pub source_id: String,
    pub display_name: String,
    pub supports_search: bool,
    pub supports_playlist: bool,
    pub supports_episodes: bool,
    pub default_search_size: usize,
    pub default_threads: usize,
}

impl SourceMetadata {
    pub fn new(source_id: impl Into<String>, display_name: impl Into<String>) -> Self {
        Self {
            source_id: source_id.into(),
            display_name: display_name.into(),
            supports_search: true,
            supports_playlist: false,
            supports_episodes: false,
            default_search_size: 5,
            default_threads: 5,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SearchOptions {
    pub limit: Option<usize>,
    pub rule: BTreeMap<String, serde_json::Value>,
    pub request_overrides: Option<RequestOverrides>,
    /// When `true`, skip per-track playable URL resolution during search (two-stage lazy search).
    pub metadata_only: bool,
}

#[derive(Clone)]
pub struct AdapterContext {
    pub config: AppConfig,
    pub http_client: Arc<HttpClient>,
    pub audio_probe: Arc<AudioProbe>,
}

impl AdapterContext {
    pub fn new(
        config: AppConfig,
        http_client: Arc<HttpClient>,
        audio_probe: Arc<AudioProbe>,
    ) -> Self {
        Self {
            config,
            http_client,
            audio_probe,
        }
    }

    pub fn from_http_client(http_client: Arc<HttpClient>) -> Self {
        let config = http_client.config();
        let audio_probe = Arc::new(AudioProbe::new(Arc::clone(&http_client)));
        Self {
            config,
            http_client,
            audio_probe,
        }
    }
}

#[async_trait]
pub trait SourceAdapter: Send + Sync {
    fn metadata(&self) -> &SourceMetadata;

    async fn search(
        &self,
        ctx: &AdapterContext,
        keyword: &str,
        opts: SearchOptions,
        cancel: CancellationToken,
        on_progress: Option<ProgressCallback>,
    ) -> Result<Vec<SongInfo>, AppError>;

    fn can_handle_playlist(&self, _playlist_url: &str) -> bool {
        false
    }

    async fn can_handle_playlist_async(
        &self,
        _ctx: &AdapterContext,
        playlist_url: &str,
        cancel: CancellationToken,
    ) -> Result<bool, AppError> {
        if cancel.is_cancelled() {
            return Err(AppError::cancelled(
                format!("{} operation cancelled.", self.metadata().source_id),
                Some(&self.metadata().source_id),
            ));
        }
        Ok(self.can_handle_playlist(playlist_url))
    }

    async fn parse_playlist(
        &self,
        _ctx: &AdapterContext,
        _playlist_url: &str,
        _opts: RequestOverrides,
        cancel: CancellationToken,
        _on_progress: Option<ProgressCallback>,
    ) -> Result<PlaylistResult, AppError> {
        if cancel.is_cancelled() {
            return Err(AppError::cancelled(
                format!("{} operation cancelled.", self.metadata().source_id),
                Some(&self.metadata().source_id),
            ));
        }
        Err(AppError::with_source(
            ErrorCode::UnsupportedUrl,
            format!(
                "{} does not support playlist parsing.",
                self.metadata().source_id
            ),
            Some(&self.metadata().source_id),
        ))
    }

    /// Resolve or refresh a playable download URL for a track using the requested quality preference.
    ///
    /// Default implementation returns the existing `SongInfo` if it already has a valid `download_url`;
    /// mainstream source adapters override this to refresh expired signed URLs and honor quality tiers.
    async fn resolve_playable(
        &self,
        _ctx: &AdapterContext,
        song: &SongInfo,
        _quality: QualityPreference,
        _request_overrides: Option<&RequestOverrides>,
        cancel: CancellationToken,
    ) -> Result<SongInfo, AppError> {
        if cancel.is_cancelled() {
            return Err(AppError::cancelled(
                format!("{} operation cancelled.", self.metadata().source_id),
                Some(&self.metadata().source_id),
            ));
        }
        if song.with_valid_download_url() {
            Ok(song.clone())
        } else {
            Err(AppError::with_source(
                ErrorCode::ParseFailed,
                format!(
                    "{} has no playable URL and does not implement on-demand resolution.",
                    self.metadata().source_id
                ),
                Some(&self.metadata().source_id),
            ))
        }
    }
}

#[derive(Debug, Clone)]
pub struct BaseAdapterHelper {
    pub source_id: String,
    pub default_search_headers: BTreeMap<String, String>,
    pub default_parse_headers: BTreeMap<String, String>,
    pub default_download_headers: BTreeMap<String, String>,
    pub default_search_cookies: BTreeMap<String, String>,
    pub default_parse_cookies: BTreeMap<String, String>,
    pub default_download_cookies: BTreeMap<String, String>,
}

impl BaseAdapterHelper {
    pub fn new(source_id: impl Into<String>) -> Self {
        let mut default_headers = BTreeMap::new();
        default_headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
        Self {
            source_id: source_id.into(),
            default_search_headers: default_headers.clone(),
            default_parse_headers: default_headers.clone(),
            default_download_headers: default_headers,
            default_search_cookies: BTreeMap::new(),
            default_parse_cookies: BTreeMap::new(),
            default_download_cookies: BTreeMap::new(),
        }
    }

    pub fn normalize_url(url: &str) -> String {
        let text = url.trim();
        if text.is_empty() {
            return String::new();
        }
        if !text.contains("://") {
            format!("https://{text}")
        } else {
            text.to_string()
        }
    }

    pub fn check_cancelled(&self, cancel: &CancellationToken) -> Result<(), AppError> {
        if cancel.is_cancelled() {
            return Err(AppError::cancelled(
                format!("{} operation cancelled.", self.source_id),
                Some(&self.source_id),
            ));
        }
        Ok(())
    }

    pub fn phase_defaults(
        &self,
        phase: RequestPhase,
    ) -> (&BTreeMap<String, String>, &BTreeMap<String, String>) {
        match phase {
            RequestPhase::Search => (&self.default_search_headers, &self.default_search_cookies),
            RequestPhase::Parse => (&self.default_parse_headers, &self.default_parse_cookies),
            RequestPhase::Download => (
                &self.default_download_headers,
                &self.default_download_cookies,
            ),
        }
    }

    pub fn resolve_options(
        &self,
        ctx: &AdapterContext,
        phase: RequestPhase,
        extra_headers: Option<&BTreeMap<String, String>>,
        extra_cookies: Option<&BTreeMap<String, String>>,
        request_overrides: Option<&RequestOverrides>,
    ) -> ResolvedRequestOptions {
        let (base_h, base_c) = self.phase_defaults(phase);
        let mut headers = base_h.clone();
        if let Some(eh) = extra_headers {
            for (k, v) in eh {
                headers.insert(k.clone(), v.clone());
            }
        }
        let mut cookies = base_c.clone();
        if let Some(ec) = extra_cookies {
            for (k, v) in ec {
                cookies.insert(k.clone(), v.clone());
            }
        }
        let cookie_input = CookieInput::Map(cookies);
        ctx.config.resolve_request_options(
            Some(&self.source_id),
            phase,
            Some(&headers),
            Some(&cookie_input),
            None,
            request_overrides,
        )
    }

    /// Return cookies supplied by config/source-override/per-call overrides (excluding adapter defaults).
    pub fn get_user_cookies(
        &self,
        ctx: &AdapterContext,
        phase: RequestPhase,
        request_overrides: Option<&RequestOverrides>,
    ) -> BTreeMap<String, String> {
        ctx.config
            .resolve_request_options(
                Some(&self.source_id),
                phase,
                None,
                None,
                None,
                request_overrides,
            )
            .cookies
    }

    pub fn effective_cookies(
        &self,
        ctx: &AdapterContext,
        phase: RequestPhase,
        request_overrides: Option<&RequestOverrides>,
    ) -> BTreeMap<String, String> {
        self.resolve_options(ctx, phase, None, None, request_overrides)
            .cookies
    }

    pub fn has_user_cookies(
        &self,
        ctx: &AdapterContext,
        phase: RequestPhase,
        request_overrides: Option<&RequestOverrides>,
    ) -> bool {
        !self
            .get_user_cookies(ctx, phase, request_overrides)
            .is_empty()
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn request(
        &self,
        ctx: &AdapterContext,
        is_post: bool,
        url: &str,
        phase: RequestPhase,
        extra_headers: Option<&BTreeMap<String, String>>,
        extra_cookies: Option<&BTreeMap<String, String>>,
        request_overrides: Option<&RequestOverrides>,
        body: Option<Vec<u8>>,
        cancel: &CancellationToken,
    ) -> Result<TransportResponse, AppError> {
        self.check_cancelled(cancel)?;
        let (base_h, base_c) = self.phase_defaults(phase);
        let mut headers = base_h.clone();
        if let Some(eh) = extra_headers {
            for (k, v) in eh {
                headers.insert(k.clone(), v.clone());
            }
        }
        let mut cookies = base_c.clone();
        if let Some(ec) = extra_cookies {
            for (k, v) in ec {
                cookies.insert(k.clone(), v.clone());
            }
        }
        let opts = HttpRequestOptions {
            source_id: Some(self.source_id.clone()),
            phase,
            base_headers: headers,
            base_cookies: Some(CookieInput::Map(cookies)),
            request_overrides: request_overrides.cloned(),
            body,
            ..Default::default()
        };
        if is_post {
            ctx.http_client.post(url, opts, cancel.clone()).await
        } else {
            ctx.http_client.get(url, opts, cancel.clone()).await
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn get(
        &self,
        ctx: &AdapterContext,
        url: &str,
        phase: RequestPhase,
        extra_headers: Option<&BTreeMap<String, String>>,
        extra_cookies: Option<&BTreeMap<String, String>>,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<TransportResponse, AppError> {
        self.request(
            ctx,
            false,
            url,
            phase,
            extra_headers,
            extra_cookies,
            request_overrides,
            None,
            cancel,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn post(
        &self,
        ctx: &AdapterContext,
        url: &str,
        phase: RequestPhase,
        extra_headers: Option<&BTreeMap<String, String>>,
        extra_cookies: Option<&BTreeMap<String, String>>,
        request_overrides: Option<&RequestOverrides>,
        body: Option<Vec<u8>>,
        cancel: &CancellationToken,
    ) -> Result<TransportResponse, AppError> {
        self.request(
            ctx,
            true,
            url,
            phase,
            extra_headers,
            extra_cookies,
            request_overrides,
            body,
            cancel,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn request_with_retry_cap(
        &self,
        ctx: &AdapterContext,
        is_post: bool,
        url: &str,
        phase: RequestPhase,
        extra_headers: Option<&BTreeMap<String, String>>,
        extra_cookies: Option<&BTreeMap<String, String>>,
        request_overrides: Option<&RequestOverrides>,
        body: Option<Vec<u8>>,
        max_retries: Option<usize>,
        cancel: &CancellationToken,
    ) -> Result<TransportResponse, AppError> {
        self.check_cancelled(cancel)?;
        let (base_h, base_c) = self.phase_defaults(phase);
        let mut headers = base_h.clone();
        if let Some(eh) = extra_headers {
            for (k, v) in eh {
                headers.insert(k.clone(), v.clone());
            }
        }
        let mut cookies = base_c.clone();
        if let Some(ec) = extra_cookies {
            for (k, v) in ec {
                cookies.insert(k.clone(), v.clone());
            }
        }
        let opts = HttpRequestOptions {
            source_id: Some(self.source_id.clone()),
            phase,
            base_headers: headers,
            base_cookies: Some(CookieInput::Map(cookies)),
            request_overrides: request_overrides.cloned(),
            body,
            max_retries,
            ..Default::default()
        };
        if is_post {
            ctx.http_client.post(url, opts, cancel.clone()).await
        } else {
            ctx.http_client.get(url, opts, cancel.clone()).await
        }
    }

    fn is_first_party_probe_host(url: &str) -> bool {
        let Some(host) = url::Url::parse(url)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
        else {
            return false;
        };
        const FIRST_PARTY_SUFFIXES: &[&str] = &[
            "163.com",
            "126.net",
            "qq.com",
            "kugou.com",
            "kuwo.cn",
            "migu.cn",
            "91q.com",
            "bilibili.com",
            "bilivideo.com",
            "bilivideo.cn",
            "ximalaya.com",
            "xmcdn.com",
            "127.0.0.1",
            "localhost",
        ];
        FIRST_PARTY_SUFFIXES
            .iter()
            .any(|s| host == *s || host.ends_with(&format!(".{s}")))
    }

    pub async fn probe_audio(
        &self,
        ctx: &AdapterContext,
        url: &str,
        phase: RequestPhase,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<AudioProbeResult, AppError> {
        self.check_cancelled(cancel)?;
        let is_first_party = Self::is_first_party_probe_host(url);
        let probe_cookies = if !self.default_download_cookies.is_empty() && is_first_party {
            Some(&self.default_download_cookies)
        } else {
            None
        };
        let sanitized_overrides = if is_first_party {
            None
        } else {
            request_overrides.map(|ro| {
                let mut clean = ro.clone();
                clean.cookies = None;
                clean.headers.retain(|k, _| {
                    !k.eq_ignore_ascii_case("cookie") && !k.eq_ignore_ascii_case("authorization")
                });
                clean
            })
        };
        let effective_overrides = if is_first_party {
            request_overrides
        } else {
            sanitized_overrides.as_ref()
        };
        ctx.audio_probe
            .probe(
                url,
                Some(&self.source_id),
                phase,
                Some(&self.default_download_headers),
                probe_cookies,
                effective_overrides,
                cancel.clone(),
            )
            .await
    }

    pub async fn resolve_playlist_url(
        &self,
        ctx: &AdapterContext,
        playlist_url: &str,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<String, AppError> {
        self.check_cancelled(cancel)?;
        let normalized = Self::normalize_url(playlist_url);
        if normalized.is_empty() {
            return Ok(String::new());
        }
        ctx.http_client
            .resolve_redirect_url(
                &normalized,
                Some(&self.source_id),
                RequestPhase::Parse,
                request_overrides.cloned(),
                cancel.clone(),
            )
            .await
    }

    pub fn effective_search_limits(
        &self,
        ctx: &AdapterContext,
        limit: Option<usize>,
    ) -> (usize, usize) {
        let total_limit = ctx
            .config
            .effective_search_size(Some(&self.source_id), limit);
        let page_size = total_limit.min(ctx.config.search_size_per_page.max(1));
        (total_limit, page_size)
    }

    pub fn effective_threads(&self, ctx: &AdapterContext) -> usize {
        ctx.config.effective_threads(Some(&self.source_id)).max(1)
    }

    /// Guarded lossless bitrate heuristic:
    /// only evaluate `file_size_bytes * 8 < 320000 * duration_s` when both
    /// `file_size_bytes > 0` and `duration_s > 0.0` (chunked / HEAD-less CDNs with
    /// unknown size must not discard valid lossless tracks).
    pub fn is_below_320kbps(file_size_bytes: u64, duration_s: f64) -> bool {
        if file_size_bytes == 0 || !duration_s.is_finite() || duration_s <= 0.0 {
            return false;
        }
        (file_size_bytes as f64) * 8.0 < 320_000.0 * duration_s
    }

    pub fn remove_duplicates(songs: Vec<SongInfo>) -> Vec<SongInfo> {
        let mut unique = Vec::with_capacity(songs.len());
        let mut seen_ids = HashSet::new();
        for song in songs {
            if let Some(ref ident) = song.identifier {
                if !ident.is_empty() && !seen_ids.insert(ident.clone()) {
                    continue;
                }
            }
            unique.push(song);
        }
        unique
    }

    /// Compute logical target `work_dir` without creating any directories on disk.
    pub fn construct_logical_work_dir(&self, ctx: &AdapterContext, label: &str) -> String {
        let base_root = {
            let w = ctx.config.work_dir.trim();
            if w.is_empty() {
                "."
            } else {
                w
            }
        };
        let raw_dir = if ctx.config.organize_by_source_and_query {
            let timestamp = Local::now().format("%Y-%m-%d-%H-%M-%S").to_string();
            let safe_label = SongInfo::sanitize_component(Some(label), "search");
            Path::new(base_root)
                .join(&self.source_id)
                .join(format!("{timestamp} {safe_label}"))
        } else {
            Path::new(base_root).join(&self.source_id)
        };
        sanitize_filepath_windows(&raw_dir)
            .to_string_lossy()
            .into_owned()
    }

    /// Assign logical `work_dir` (and episode `parent_folder`) without touching disk.
    pub fn assign_work_dirs(
        &self,
        ctx: &AdapterContext,
        songs: Vec<SongInfo>,
        label: &str,
    ) -> Vec<SongInfo> {
        let work_dir = self.construct_logical_work_dir(ctx, label);
        let mut out = Vec::with_capacity(songs.len());
        for mut song in songs {
            song.work_dir = work_dir.clone();
            if let Some(ref mut eps) = song.episodes {
                if !eps.is_empty() {
                    let parent_label = SongInfo::sanitize_component(
                        Some(&format!(
                            "{} - {}",
                            song.song_name.as_deref().unwrap_or("Album"),
                            song.singers.as_deref().unwrap_or("Unknown")
                        )),
                        "episodes",
                    );
                    let ep_dir =
                        sanitize_filepath_windows(&Path::new(&work_dir).join(&parent_label))
                            .to_string_lossy()
                            .into_owned();
                    for ep in eps.iter_mut() {
                        ep.work_dir = ep_dir.clone();
                        if ep.parent_folder.as_deref().unwrap_or("").is_empty() {
                            ep.parent_folder = Some(parent_label.clone());
                        }
                    }
                }
            }
            out.push(song);
        }
        out
    }

    pub fn is_valid_song(song: &SongInfo) -> bool {
        if !song.with_valid_download_url() {
            return false;
        }
        if let Some(ref eps) = song.episodes {
            if !eps.is_empty() {
                return eps.iter().all(|ep| is_valid_audio_ext(ep.ext.as_deref()));
            }
        }
        is_valid_audio_ext(song.ext.as_deref())
    }

    /// Validity predicate for two-stage lazy search results that carry metadata and an adapter
    /// identifier without having resolved a playable audio URL yet.
    pub fn is_valid_metadata_song(song: &SongInfo) -> bool {
        let has_source = song.source.as_deref().is_some_and(|s| !s.trim().is_empty());
        let has_name = song
            .song_name
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty() && s != "NULL");
        let has_ident = song
            .identifier
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        has_source && has_name && (has_ident || song.with_valid_download_url())
    }

    pub async fn resolve_items_concurrently<T, R, F, Fut>(
        &self,
        items: Vec<T>,
        max_concurrency: usize,
        cancel: &CancellationToken,
        item_fn: F,
    ) -> Result<Vec<R>, AppError>
    where
        T: Send + 'static,
        R: Send + 'static,
        F: Fn(T, CancellationToken) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<R, AppError>> + Send + 'static,
    {
        self.resolve_items_concurrently_with_progress(items, max_concurrency, cancel, None, item_fn)
            .await
    }

    pub async fn resolve_items_concurrently_with_progress<T, R, F, Fut>(
        &self,
        items: Vec<T>,
        max_concurrency: usize,
        cancel: &CancellationToken,
        on_progress: Option<&ProgressCallback>,
        item_fn: F,
    ) -> Result<Vec<R>, AppError>
    where
        T: Send + 'static,
        R: Send + 'static,
        F: Fn(T, CancellationToken) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<R, AppError>> + Send + 'static,
    {
        self.resolve_items_concurrently_with_early_stop(
            items,
            max_concurrency,
            None,
            cancel,
            on_progress,
            item_fn,
            |_| true,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn resolve_items_concurrently_with_early_stop<T, R, F, Fut, P>(
        &self,
        items: Vec<T>,
        max_concurrency: usize,
        target_valid: Option<usize>,
        cancel: &CancellationToken,
        on_progress: Option<&ProgressCallback>,
        item_fn: F,
        is_valid: P,
    ) -> Result<Vec<R>, AppError>
    where
        T: Send + 'static,
        R: Send + 'static,
        F: Fn(T, CancellationToken) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<R, AppError>> + Send + 'static,
        P: Fn(&R) -> bool,
    {
        self.check_cancelled(cancel)?;
        let total = items.len();
        if total == 0 {
            return Ok(Vec::new());
        }
        let target_limit = target_valid.filter(|&n| n > 0);

        let max_workers = max_concurrency.clamp(1, 8).min(total).max(1);
        let sem = Arc::new(Semaphore::new(max_workers));
        let item_fn = Arc::new(item_fn);
        let child_cancel = cancel.child_token();

        let mut join_set: JoinSet<(usize, Result<R, AppError>)> = JoinSet::new();
        for (idx, item) in items.into_iter().enumerate() {
            self.check_cancelled(cancel)?;
            let sem_clone = Arc::clone(&sem);
            let cancel_clone = child_cancel.clone();
            let fn_clone = Arc::clone(&item_fn);

            join_set.spawn(async move {
                let _permit = match sem_clone.acquire_owned().await {
                    Ok(p) => p,
                    Err(_) => {
                        return (
                            idx,
                            Err(AppError::cancelled(
                                "Item resolution semaphore closed",
                                None,
                            )),
                        );
                    }
                };
                if cancel_clone.is_cancelled() {
                    return (
                        idx,
                        Err(AppError::cancelled("Item resolution cancelled", None)),
                    );
                }
                let res = fn_clone(item, cancel_clone).await;
                (idx, res)
            });
        }

        let mut slots: Vec<Option<R>> = (0..total).map(|_| None).collect();
        let mut completed = 0usize;
        let mut valid_count = 0usize;

        loop {
            if cancel.is_cancelled() {
                child_cancel.cancel();
                join_set.abort_all();
                return Err(AppError::cancelled(
                    "Item resolution cancelled.",
                    Some(&self.source_id),
                ));
            }
            tokio::select! {
                _ = cancel.cancelled() => {
                    child_cancel.cancel();
                    join_set.abort_all();
                    return Err(AppError::cancelled("Item resolution cancelled.", Some(&self.source_id)));
                }
                joined = join_set.join_next() => {
                    match joined {
                        None => break,
                        Some(Ok((idx, Ok(val)))) => {
                            let ok = is_valid(&val);
                            slots[idx] = Some(val);
                            completed += 1;
                            if ok {
                                valid_count += 1;
                            }
                            if let Some(cb) = on_progress {
                                let reported_total = target_limit.unwrap_or(total);
                                let reported_done = if target_limit.is_some() {
                                    valid_count.min(reported_total)
                                } else {
                                    completed
                                };
                                cb(&self.source_id, reported_done, reported_total);
                            }
                            if let Some(limit) = target_limit {
                                if valid_count >= limit {
                                    child_cancel.cancel();
                                    join_set.abort_all();
                                    break;
                                }
                            }
                        }
                        Some(Ok((idx, Err(err)))) => {
                            if err.code == ErrorCode::Cancelled {
                                if cancel.is_cancelled() {
                                    child_cancel.cancel();
                                    join_set.abort_all();
                                    return Err(AppError::with_source(
                                        ErrorCode::Cancelled,
                                        err.message,
                                        Some(&self.source_id),
                                    ));
                                }
                                continue;
                            }
                            tracing::warn!(
                                "{} item #{} resolution failed: {}",
                                self.source_id,
                                idx + 1,
                                err
                            );
                            completed += 1;
                            if let Some(cb) = on_progress {
                                if target_limit.is_none() {
                                    cb(&self.source_id, completed, total);
                                }
                            }
                        }
                        Some(Err(join_err)) => {
                            if join_err.is_cancelled() && !cancel.is_cancelled() {
                                continue;
                            }
                            tracing::warn!("{} item task panicked: {}", self.source_id, join_err);
                            completed += 1;
                            if let Some(cb) = on_progress {
                                if target_limit.is_none() {
                                    cb(&self.source_id, completed, total);
                                }
                            }
                        }
                    }
                }
            }
        }

        let collected: Vec<R> = slots.into_iter().flatten().collect();
        if let Some(limit) = target_limit {
            Ok(collected
                .into_iter()
                .filter(|item| is_valid(item))
                .take(limit)
                .collect())
        } else {
            Ok(collected)
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn run_paginated_search<P, F, Fut>(
        &self,
        ctx: &AdapterContext,
        keyword: &str,
        opts: &SearchOptions,
        cancel: &CancellationToken,
        on_progress: Option<&ProgressCallback>,
        pages: Vec<P>,
        page_fn: F,
    ) -> Result<Vec<SongInfo>, AppError>
    where
        P: Send + 'static,
        F: Fn(AdapterContext, String, P, usize, Option<RequestOverrides>, CancellationToken) -> Fut
            + Send
            + Sync
            + 'static,
        Fut: Future<Output = Result<Vec<SongInfo>, AppError>> + Send + 'static,
    {
        let page_fn = Arc::new(page_fn);
        self.run_paginated_search_with_progress(
            ctx,
            keyword,
            opts,
            cancel,
            on_progress,
            pages,
            move |ctx, kw, page, page_size, ro, cancel, _sub_prog| {
                let f = Arc::clone(&page_fn);
                async move { f(ctx, kw, page, page_size, ro, cancel).await }
            },
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn run_paginated_search_with_progress<P, F, Fut>(
        &self,
        ctx: &AdapterContext,
        keyword: &str,
        opts: &SearchOptions,
        cancel: &CancellationToken,
        on_progress: Option<&ProgressCallback>,
        pages: Vec<P>,
        page_fn: F,
    ) -> Result<Vec<SongInfo>, AppError>
    where
        P: Send + 'static,
        F: Fn(
                AdapterContext,
                String,
                P,
                usize,
                Option<RequestOverrides>,
                CancellationToken,
                Option<ProgressCallback>,
            ) -> Fut
            + Send
            + Sync
            + 'static,
        Fut: Future<Output = Result<Vec<SongInfo>, AppError>> + Send + 'static,
    {
        self.check_cancelled(cancel)?;
        let kw = keyword.trim();
        if kw.is_empty() {
            return Err(AppError::with_source(
                ErrorCode::InvalidInput,
                "Search keyword must not be empty.",
                Some(&self.source_id),
            ));
        }
        let (total_limit, page_size) = self.effective_search_limits(ctx, opts.limit);
        let total_pages = pages.len();
        if total_pages == 0 {
            return Ok(Vec::new());
        }

        let max_workers = self.effective_threads(ctx).min(total_pages).max(1);
        let sem = Arc::new(Semaphore::new(max_workers));
        let page_fn = Arc::new(page_fn);
        let item_sub_progress = if total_pages == 1 {
            on_progress.cloned()
        } else {
            None
        };

        if let Some(cb) = on_progress {
            cb(&self.source_id, 0, total_pages);
        }

        let mut join_set: JoinSet<(usize, Result<Vec<SongInfo>, AppError>)> = JoinSet::new();
        for (idx, page_item) in pages.into_iter().enumerate() {
            self.check_cancelled(cancel)?;
            let sem_clone = Arc::clone(&sem);
            let ctx_clone = ctx.clone();
            let kw_owned = kw.to_string();
            let ro_clone = opts.request_overrides.clone();
            let cancel_clone = cancel.clone();
            let fn_clone = Arc::clone(&page_fn);
            let sub_prog_clone = item_sub_progress.clone();

            join_set.spawn(async move {
                let _permit = match sem_clone.acquire_owned().await {
                    Ok(p) => p,
                    Err(_) => {
                        return (
                            idx,
                            Err(AppError::cancelled("Search semaphore closed", None)),
                        );
                    }
                };
                if cancel_clone.is_cancelled() {
                    return (idx, Err(AppError::cancelled("Search cancelled", None)));
                }
                let res = fn_clone(
                    ctx_clone,
                    kw_owned,
                    page_item,
                    page_size,
                    ro_clone,
                    cancel_clone,
                    sub_prog_clone,
                )
                .await;
                (idx, res)
            });
        }

        let mut page_results: Vec<Vec<SongInfo>> = vec![Vec::new(); total_pages];
        let mut completed_pages = 0usize;

        loop {
            if cancel.is_cancelled() {
                join_set.abort_all();
                return Err(AppError::cancelled(
                    "Search cancelled.",
                    Some(&self.source_id),
                ));
            }
            tokio::select! {
                _ = cancel.cancelled() => {
                    join_set.abort_all();
                    return Err(AppError::cancelled("Search cancelled.", Some(&self.source_id)));
                }
                joined = join_set.join_next() => {
                    match joined {
                        None => break,
                        Some(Ok((idx, Ok(items)))) => {
                            page_results[idx] = items;
                            completed_pages += 1;
                            if let Some(cb) = on_progress {
                                cb(&self.source_id, completed_pages, total_pages);
                            }
                        }
                        Some(Ok((idx, Err(err)))) => {
                            if err.code == ErrorCode::Cancelled {
                                join_set.abort_all();
                                return Err(AppError::with_source(
                                    ErrorCode::Cancelled,
                                    err.message,
                                    Some(&self.source_id),
                                ));
                            }
                            tracing::warn!(
                                "{} search page {} failed: {}",
                                self.source_id,
                                idx + 1,
                                err
                            );
                            completed_pages += 1;
                            if let Some(cb) = on_progress {
                                cb(&self.source_id, completed_pages, total_pages);
                            }
                        }
                        Some(Err(join_err)) => {
                            tracing::warn!("{} search task panicked: {}", self.source_id, join_err);
                            completed_pages += 1;
                            if let Some(cb) = on_progress {
                                cb(&self.source_id, completed_pages, total_pages);
                            }
                        }
                    }
                }
            }
        }

        let mut ordered = Vec::new();
        for page_vec in page_results {
            ordered.extend(page_vec);
        }

        let deduped = Self::remove_duplicates(ordered);
        let mut valid: Vec<SongInfo> = if opts.metadata_only {
            deduped
                .into_iter()
                .filter(Self::is_valid_metadata_song)
                .collect()
        } else {
            deduped.into_iter().filter(Self::is_valid_song).collect()
        };
        if ctx.config.strict_limit_search_size_per_page && total_limit > 0 {
            valid.truncate(total_limit);
        }

        Ok(self.assign_work_dirs(ctx, valid, kw))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn resolve_playlist_tracks<T, F, Fut>(
        &self,
        ctx: &AdapterContext,
        tracks: Vec<T>,
        playlist_id: &str,
        playlist_name: &str,
        playlist_url: &str,
        cancel: &CancellationToken,
        on_progress: Option<&ProgressCallback>,
        parse_track_fn: F,
    ) -> Result<PlaylistResult, AppError>
    where
        T: Send + 'static,
        F: Fn(AdapterContext, T, CancellationToken) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<SongInfo, AppError>> + Send + 'static,
    {
        self.check_cancelled(cancel)?;
        let total = tracks.len();
        let fallback_name = format!("playlist-{playlist_id}");
        let raw_name = if playlist_name.trim().is_empty() {
            fallback_name.as_str()
        } else {
            playlist_name
        };
        let clean_name = legalize_string(raw_name, true, 255, true, &fallback_name);

        if total == 0 {
            return Ok(PlaylistResult {
                source: self.source_id.clone(),
                playlist_id: playlist_id.to_string(),
                playlist_name: clean_name,
                playlist_url: playlist_url.to_string(),
                tracks: Vec::new(),
                failed_count: 0,
                warnings: Vec::new(),
            });
        }

        let max_workers = self.effective_threads(ctx).min(total).max(1);
        let sem = Arc::new(Semaphore::new(max_workers));
        let parse_fn = Arc::new(parse_track_fn);

        if let Some(cb) = on_progress {
            cb(&self.source_id, 0, total);
        }

        let mut join_set: JoinSet<(usize, Result<SongInfo, AppError>)> = JoinSet::new();
        for (idx, item) in tracks.into_iter().enumerate() {
            self.check_cancelled(cancel)?;
            let sem_clone = Arc::clone(&sem);
            let ctx_clone = ctx.clone();
            let cancel_clone = cancel.clone();
            let fn_clone = Arc::clone(&parse_fn);

            join_set.spawn(async move {
                let _permit = match sem_clone.acquire_owned().await {
                    Ok(p) => p,
                    Err(_) => {
                        return (
                            idx,
                            Err(AppError::cancelled("Playlist semaphore closed", None)),
                        );
                    }
                };
                if cancel_clone.is_cancelled() {
                    return (
                        idx,
                        Err(AppError::cancelled("Playlist parsing cancelled", None)),
                    );
                }
                let res = fn_clone(ctx_clone, item, cancel_clone).await;
                (idx, res)
            });
        }

        let mut resolved_slots: Vec<Option<SongInfo>> = vec![None; total];
        let mut warnings = Vec::new();
        let mut failed_count = 0usize;
        let mut completed = 0usize;

        loop {
            if cancel.is_cancelled() {
                join_set.abort_all();
                return Err(AppError::cancelled(
                    "Playlist parsing cancelled.",
                    Some(&self.source_id),
                ));
            }
            tokio::select! {
                _ = cancel.cancelled() => {
                    join_set.abort_all();
                    return Err(AppError::cancelled("Playlist parsing cancelled.", Some(&self.source_id)));
                }
                joined = join_set.join_next() => {
                    match joined {
                        None => break,
                        Some(Ok((idx, Ok(song)))) => {
                            if Self::is_valid_song(&song) {
                                resolved_slots[idx] = Some(song);
                            } else {
                                failed_count += 1;
                                warnings.push(format!("Track #{} returned no valid audio URL.", idx + 1));
                            }
                            completed += 1;
                            if let Some(cb) = on_progress {
                                cb(&self.source_id, completed, total);
                            }
                        }
                        Some(Ok((idx, Err(err)))) => {
                            if err.code == ErrorCode::Cancelled {
                                join_set.abort_all();
                                return Err(AppError::with_source(
                                    ErrorCode::Cancelled,
                                    err.message,
                                    Some(&self.source_id),
                                ));
                            }
                            failed_count += 1;
                            warnings.push(format!("Track #{} failed: {}", idx + 1, err));
                            completed += 1;
                            if let Some(cb) = on_progress {
                                cb(&self.source_id, completed, total);
                            }
                        }
                        Some(Err(join_err)) => {
                            failed_count += 1;
                            warnings.push(format!("Track #{} failed: {}", 0, join_err));
                            completed += 1;
                            if let Some(cb) = on_progress {
                                cb(&self.source_id, completed, total);
                            }
                        }
                    }
                }
            }
        }

        let valid_tracks = Self::remove_duplicates(resolved_slots.into_iter().flatten().collect());
        let valid_tracks = self.assign_work_dirs(ctx, valid_tracks, &clean_name);

        Ok(PlaylistResult {
            source: self.source_id.clone(),
            playlist_id: playlist_id.to_string(),
            playlist_name: clean_name,
            playlist_url: playlist_url.to_string(),
            tracks: valid_tracks,
            failed_count,
            warnings,
        })
    }
}

/// URL-encode `(key, value)` pairs as `application/x-www-form-urlencoded` string.
pub fn encode_form_pairs<'a, I>(pairs: I) -> String
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    let mut ser = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        ser.append_pair(k, v);
    }
    ser.finish()
}

/// Helper to build a URL with query parameters.
pub fn build_url_with_query<'a, I>(base: &str, pairs: I) -> String
where
    I: IntoIterator<Item = (&'a str, &'a str)>,
{
    let qs = encode_form_pairs(pairs);
    if base.ends_with('?') || base.ends_with('&') {
        format!("{base}{qs}")
    } else if base.contains('?') {
        format!("{base}&{qs}")
    } else {
        format!("{base}?{qs}")
    }
}

/// Helper to construct a metadata-only `SongInfo` during two-stage lazy search
/// without probing or fetching an audio stream URL yet.
#[allow(clippy::too_many_arguments)]
pub fn build_metadata_song_info(
    source_id: &str,
    raw_data: serde_json::Value,
    song_name: Option<&str>,
    singers: Option<&str>,
    album: Option<&str>,
    ext_hint: Option<&str>,
    identifier: &str,
    duration_s: u64,
    cover_url: Option<String>,
) -> SongInfo {
    let ext = ext_hint.and_then(|e| {
        if e.eq_ignore_ascii_case("NULL") || e.trim().is_empty() {
            None
        } else {
            zusic_core::normalize_ext(Some(e))
        }
    });
    let duration = if duration_s > 0 {
        Some(zusic_net::seconds_to_hms(duration_s as f64))
    } else {
        None
    };

    SongInfo {
        raw_data,
        source: Some(source_id.to_string()),
        song_name: Some(legalize_string(
            song_name.unwrap_or(""),
            true,
            255,
            true,
            "NULL",
        )),
        singers: Some(legalize_string(
            singers.unwrap_or(""),
            true,
            255,
            true,
            "NULL",
        )),
        album: Some(legalize_string(
            album.unwrap_or(""),
            true,
            255,
            true,
            "NULL",
        )),
        ext,
        identifier: Some(identifier.to_string()),
        duration_s: (duration_s > 0).then_some(duration_s),
        duration,
        cover_url,
        ..Default::default()
    }
}

/// Helper to convert a probed `AudioProbeResult` + metadata into `SongInfo`.
#[allow(clippy::too_many_arguments)]
pub fn build_song_info(
    source_id: &str,
    raw_data: serde_json::Value,
    song_name: Option<&str>,
    singers: Option<&str>,
    album: Option<&str>,
    probe: AudioProbeResult,
    identifier: &str,
    duration_s: u64,
    lyric: Option<String>,
    cover_url: Option<String>,
    downloaded_contents: Option<Vec<u8>>,
) -> SongInfo {
    let ext = if probe.ext.eq_ignore_ascii_case("NULL") || probe.ext.is_empty() {
        None
    } else {
        zusic_core::normalize_ext(Some(&probe.ext))
    };
    let file_size = if probe.file_size.is_empty() || probe.file_size == "NULL" {
        None
    } else {
        Some(probe.file_size.clone())
    };
    let download_url = if probe.download_url.is_empty() {
        None
    } else {
        Some(probe.download_url.clone())
    };
    let cleaned_lyric = lyric.and_then(|l| {
        let c = clean_lrc(Some(&l));
        if c.is_empty() || c == "NULL" {
            None
        } else {
            Some(c)
        }
    });

    SongInfo {
        raw_data,
        source: Some(source_id.to_string()),
        song_name: Some(legalize_string(
            song_name.unwrap_or(""),
            true,
            255,
            true,
            "NULL",
        )),
        singers: Some(legalize_string(
            singers.unwrap_or(""),
            true,
            255,
            true,
            "NULL",
        )),
        album: Some(legalize_string(
            album.unwrap_or(""),
            true,
            255,
            true,
            "NULL",
        )),
        ext,
        file_size_bytes: Some(probe.file_size_bytes),
        file_size,
        identifier: Some(identifier.to_string()),
        duration_s: Some(duration_s),
        duration: Some(zusic_net::seconds_to_hms(duration_s as f64)),
        lyric: cleaned_lyric,
        cover_url,
        download_url,
        download_url_status: Some(probe),
        downloaded_contents,
        ..Default::default()
    }
}

/// Helper to read a string from `serde_json::Value` safely (handling strings and numbers).
pub fn json_as_string(val: Option<&serde_json::Value>) -> Option<String> {
    let v = val?;
    match v {
        serde_json::Value::Null => None,
        serde_json::Value::String(s) => {
            if s.is_empty() {
                None
            } else {
                Some(s.clone())
            }
        }
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Helper to read an `f64` from `serde_json::Value` safely.
pub fn json_as_f64(val: Option<&serde_json::Value>) -> Option<f64> {
    let v = val?;
    match v {
        serde_json::Value::Number(n) => n.as_f64(),
        serde_json::Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}
