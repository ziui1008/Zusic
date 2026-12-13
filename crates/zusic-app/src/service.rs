//! Headless `ZusicAppService` facade coordinating search, playlist parsing, downloads, covers, and config.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use tokio::sync::Semaphore;
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use zusic_core::{
    default_config_path, default_preview_cache_dir, default_tools_dir, export_playlist_bytes,
    import_playlist_bytes, now_epoch_seconds, song_history_key, AccentColor, AppConfig, AppError,
    AppEvent, ChartDescriptor, ChartKind, CookieInput, CustomResolverConfig, DownloadHistoryEntry,
    DownloadHistoryStore, DownloadTask, EnvironmentReport, ErrorCode, EventBus, LocalPlaylist,
    LocalPlaylistStore, LogEntry, PlaybackSession, PlaybackSnapshot, PlaylistExportFormat,
    PlaylistResult, QualityPreference, RequestOverrides, RequestPhase, RingBufferHandle,
    SearchRequest, SearchSuggestion, SongInfo, TaskStatus, ThemeMode,
};
use zusic_download::{
    check_environment_with_verify, install_ffmpeg_with_options, DownloadCompletedCallback,
    DownloadManager, EnvProgressCallback, DEFAULT_FFMPEG_MIRRORS,
};
use zusic_net::{
    AudioProbe, EndpointHealthSnapshot, HttpClient, HttpRequestOptions, HttpTransport,
};
use zusic_sources::{
    builtin_discover_charts, execute_single_custom_resolver, fetch_chart_tracks,
    fetch_search_suggestions, make_factory, resolve_with_custom_resolvers, AdapterContext,
    ProgressCallback, SearchOptions, SourceAdapter, SourceAdapterFactory, SourceMetadata,
    SourceRegistry, MAINSTREAM_FIVE_IDS,
};

use crate::fallback_match::rank_cross_source_candidates;
use crate::player::{list_audio_output_devices, AudioPlayer};
use crate::preview_cache::{PreviewAudioCache, PreviewCacheStats};
use crate::updater::{
    check_latest_release, download_and_verify_update, ReleaseUpdateInfo, VerifiedUpdateArtifact,
};

const DEFAULT_WORKER_THREADS: usize = 4;
const MAX_CONCURRENT_COVER_FETCHES: usize = 4;
const MAX_COVER_BYTES: usize = 8 * 1024 * 1024;
const MAX_PREVIEW_AUDIO_BYTES: usize = 80 * 1024 * 1024;

struct ServiceState {
    operations: HashMap<String, CancellationToken>,
    op_handles: HashMap<String, JoinHandle<()>>,
    in_flight_covers: HashMap<String, Vec<String>>,
    active_preview_op: Option<String>,
    ffmpeg_installing: bool,
    shutdown: bool,
}

pub struct ZusicAppServiceBuilder {
    config: Option<AppConfig>,
    config_path: Option<PathBuf>,
    history_path: Option<PathBuf>,
    playlists_path: Option<PathBuf>,
    session_path: Option<PathBuf>,
    preview_cache_dir: Option<Option<PathBuf>>,
    event_bus: Option<Arc<EventBus>>,
    transport: Option<Arc<dyn HttpTransport>>,
    http_client: Option<Arc<HttpClient>>,
    audio_probe: Option<Arc<AudioProbe>>,
    registry: Option<Arc<SourceRegistry>>,
    download_manager: Option<Arc<DownloadManager>>,
    audio_player: Option<Arc<AudioPlayer>>,
    mock_audio_player: bool,
    log_ring: Option<RingBufferHandle>,
    worker_threads: Option<usize>,
    tools_dir: Option<PathBuf>,
    ffmpeg_download_urls: Option<Vec<String>>,
    env_search_exe_dir: bool,
    env_search_system_path: bool,
    env_verify_exec: bool,
}

impl Default for ZusicAppServiceBuilder {
    fn default() -> Self {
        Self {
            config: None,
            config_path: None,
            history_path: None,
            playlists_path: None,
            session_path: None,
            preview_cache_dir: None,
            event_bus: None,
            transport: None,
            http_client: None,
            audio_probe: None,
            registry: None,
            download_manager: None,
            audio_player: None,
            mock_audio_player: false,
            log_ring: None,
            worker_threads: None,
            tools_dir: None,
            ffmpeg_download_urls: None,
            env_search_exe_dir: true,
            env_search_system_path: true,
            env_verify_exec: true,
        }
    }
}

impl ZusicAppServiceBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn config(mut self, config: AppConfig) -> Self {
        self.config = Some(config);
        self
    }

    pub fn config_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.config_path = Some(path.into());
        self
    }

    pub fn history_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.history_path = Some(path.into());
        self
    }

    pub fn playlists_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.playlists_path = Some(path.into());
        self
    }

    pub fn session_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.session_path = Some(path.into());
        self
    }

    pub fn preview_cache_dir(mut self, dir: Option<PathBuf>) -> Self {
        self.preview_cache_dir = Some(dir);
        self
    }

    pub fn event_bus(mut self, event_bus: Arc<EventBus>) -> Self {
        self.event_bus = Some(event_bus);
        self
    }

    pub fn transport(mut self, transport: Arc<dyn HttpTransport>) -> Self {
        self.transport = Some(transport);
        self
    }

    pub fn http_client(mut self, http_client: Arc<HttpClient>) -> Self {
        self.http_client = Some(http_client);
        self
    }

    pub fn audio_probe(mut self, audio_probe: Arc<AudioProbe>) -> Self {
        self.audio_probe = Some(audio_probe);
        self
    }

    pub fn registry(mut self, registry: Arc<SourceRegistry>) -> Self {
        self.registry = Some(registry);
        self
    }

    pub fn download_manager(mut self, download_manager: Arc<DownloadManager>) -> Self {
        self.download_manager = Some(download_manager);
        self
    }

    pub fn audio_player(mut self, audio_player: Arc<AudioPlayer>) -> Self {
        self.audio_player = Some(audio_player);
        self
    }

    pub fn mock_audio_player(mut self, enabled: bool) -> Self {
        self.mock_audio_player = enabled;
        self
    }

    pub fn log_ring(mut self, log_ring: RingBufferHandle) -> Self {
        self.log_ring = Some(log_ring);
        self
    }

    pub fn worker_threads(mut self, threads: usize) -> Self {
        self.worker_threads = Some(threads.max(1));
        self
    }

    pub fn tools_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.tools_dir = Some(dir.into());
        self
    }

    pub fn ffmpeg_download_urls(mut self, urls: Vec<String>) -> Self {
        self.ffmpeg_download_urls = Some(urls);
        self
    }

    pub fn env_search_exe_dir(mut self, enabled: bool) -> Self {
        self.env_search_exe_dir = enabled;
        self
    }

    pub fn env_search_system_path(mut self, enabled: bool) -> Self {
        self.env_search_system_path = enabled;
        self
    }

    pub fn env_verify_exec(mut self, enabled: bool) -> Self {
        self.env_verify_exec = enabled;
        self
    }

    pub fn build(self) -> ZusicAppService {
        let threads = self.worker_threads.unwrap_or(DEFAULT_WORKER_THREADS).max(1);
        let runtime = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(threads)
                .thread_name("zusic-app-worker")
                .enable_all()
                .build()
                .expect("failed to build ZusicAppService Tokio runtime"),
        );
        let runtime_handle = runtime.handle().clone();

        let resolved_config = match (self.config, &self.config_path) {
            (Some(cfg), _) => cfg,
            (None, Some(path)) => AppConfig::load(Some(path.as_path())),
            (None, None) => AppConfig::default(),
        };

        let event_bus = self.event_bus.unwrap_or_else(|| Arc::new(EventBus::new()));
        if let Some(ref ring) = self.log_ring {
            ring.set_event_bus(Some(Arc::clone(&event_bus)));
        }

        let http_client = match self.http_client {
            Some(client) => {
                client.update_config(resolved_config.clone());
                client
            }
            None => match self.transport {
                Some(t) => Arc::new(HttpClient::with_transport(resolved_config.clone(), t)),
                None => Arc::new(HttpClient::new(resolved_config.clone())),
            },
        };

        let audio_probe = self
            .audio_probe
            .unwrap_or_else(|| Arc::new(AudioProbe::new(Arc::clone(&http_client))));
        let registry = self
            .registry
            .unwrap_or_else(|| Arc::new(SourceRegistry::new(true)));
        let resolved_tools_dir = self.tools_dir.unwrap_or_else(default_tools_dir);
        let resolved_history_path = self.history_path.or_else(|| {
            self.config_path
                .as_ref()
                .map(|p| p.with_file_name("history.json"))
        });
        let initial_history = match resolved_history_path.as_deref() {
            Some(path) => DownloadHistoryStore::load(Some(path)),
            None => DownloadHistoryStore::new(),
        };
        let history = Arc::new(Mutex::new(initial_history));
        let history_save_lock = Arc::new(Mutex::new(()));
        let resolved_playlists_path = self.playlists_path.or_else(|| {
            self.config_path
                .as_ref()
                .map(|p| p.with_file_name("playlists.json"))
        });
        let initial_playlists = match resolved_playlists_path.as_deref() {
            Some(path) => LocalPlaylistStore::load(Some(path)),
            None => LocalPlaylistStore::new(),
        };
        let playlists = Arc::new(Mutex::new(initial_playlists));
        let playlists_save_lock = Arc::new(Mutex::new(()));
        let resolved_session_path = self.session_path.or_else(|| {
            self.config_path
                .as_ref()
                .map(|p| p.with_file_name("session.json"))
        });
        let session_save_lock = Arc::new(Mutex::new(()));
        let resolved_preview_cache_dir = match self.preview_cache_dir {
            Some(explicit) => explicit,
            None => self.config_path.as_ref().and_then(|p| {
                if *p == default_config_path() {
                    Some(default_preview_cache_dir())
                } else {
                    p.parent().map(|d| d.join("preview_cache"))
                }
            }),
        };
        let preview_cache =
            resolved_preview_cache_dir.map(|d| Arc::new(PreviewAudioCache::open(d)));
        let on_download_completed: DownloadCompletedCallback = {
            let history_store = Arc::clone(&history);
            let history_path = resolved_history_path.clone();
            let save_lock = Arc::clone(&history_save_lock);
            Arc::new(move |task: &DownloadTask| {
                let saved_path = task.output_path.as_deref().unwrap_or("");
                let entry = DownloadHistoryEntry::from_song_and_path(
                    &task.song_info,
                    saved_path,
                    task.bytes_downloaded,
                    task.updated_at,
                );
                {
                    let mut guard = history_store.lock().unwrap_or_else(|e| e.into_inner());
                    guard.record(entry);
                }
                if let Some(path) = history_path.as_deref() {
                    let _io_guard = save_lock.lock().unwrap_or_else(|e| e.into_inner());
                    let snapshot = history_store
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    if let Err(err) = snapshot.save(Some(path)) {
                        tracing::warn!(
                            "Failed to persist download history to {}: {}",
                            path.display(),
                            err
                        );
                    }
                }
            })
        };
        let download_manager = self.download_manager.unwrap_or_else(|| {
            Arc::new(
                DownloadManager::new(
                    resolved_config.clone(),
                    Arc::clone(&event_bus),
                    Arc::clone(&http_client),
                )
                .with_runtime_handle(runtime_handle.clone())
                .with_tools_dir(resolved_tools_dir.clone())
                .with_on_completed(on_download_completed),
            )
        });

        let audio_player = self.audio_player.unwrap_or_else(|| {
            if self.mock_audio_player {
                Arc::new(AudioPlayer::new_mock(Arc::clone(&event_bus)))
            } else {
                Arc::new(AudioPlayer::new(Arc::clone(&event_bus)))
            }
        });

        ZusicAppService {
            runtime: Mutex::new(Some(runtime)),
            runtime_handle,
            config: Arc::new(RwLock::new(resolved_config)),
            config_path: self.config_path,
            history_path: resolved_history_path,
            history,
            history_save_lock,
            playlists_path: resolved_playlists_path,
            playlists,
            playlists_save_lock,
            session_path: resolved_session_path,
            session_save_lock,
            preview_cache,
            chart_cache: Arc::new(Mutex::new(HashMap::new())),
            event_bus,
            http_client,
            audio_probe,
            registry,
            download_manager,
            audio_player,
            preview_switch_lock: Mutex::new(()),
            log_ring: self.log_ring,
            tools_dir: resolved_tools_dir,
            ffmpeg_download_urls: self.ffmpeg_download_urls.unwrap_or_else(|| {
                DEFAULT_FFMPEG_MIRRORS
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect()
            }),
            env_search_exe_dir: self.env_search_exe_dir,
            env_search_system_path: self.env_search_system_path,
            env_verify_exec: self.env_verify_exec,
            cover_fetch_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_COVER_FETCHES)),
            state: Arc::new(Mutex::new(ServiceState {
                operations: HashMap::new(),
                op_handles: HashMap::new(),
                in_flight_covers: HashMap::new(),
                active_preview_op: None,
                ffmpeg_installing: false,
                shutdown: false,
            })),
        }
    }
}

type ChartCacheMap = HashMap<(String, ChartKind), (Instant, Vec<SongInfo>)>;

/// Headless application service facade owning the shared Tokio runtime, config,
/// `EventBus`, `HttpClient`, `AudioProbe`, `SourceRegistry`, and `DownloadManager`.
pub struct ZusicAppService {
    runtime: Mutex<Option<Arc<tokio::runtime::Runtime>>>,
    runtime_handle: tokio::runtime::Handle,
    config: Arc<RwLock<AppConfig>>,
    config_path: Option<PathBuf>,
    history_path: Option<PathBuf>,
    history: Arc<Mutex<DownloadHistoryStore>>,
    history_save_lock: Arc<Mutex<()>>,
    playlists_path: Option<PathBuf>,
    playlists: Arc<Mutex<LocalPlaylistStore>>,
    playlists_save_lock: Arc<Mutex<()>>,
    session_path: Option<PathBuf>,
    session_save_lock: Arc<Mutex<()>>,
    preview_cache: Option<Arc<PreviewAudioCache>>,
    chart_cache: Arc<Mutex<ChartCacheMap>>,
    event_bus: Arc<EventBus>,
    http_client: Arc<HttpClient>,
    audio_probe: Arc<AudioProbe>,
    registry: Arc<SourceRegistry>,
    download_manager: Arc<DownloadManager>,
    audio_player: Arc<AudioPlayer>,
    preview_switch_lock: Mutex<()>,
    log_ring: Option<RingBufferHandle>,
    tools_dir: PathBuf,
    ffmpeg_download_urls: Vec<String>,
    env_search_exe_dir: bool,
    env_search_system_path: bool,
    env_verify_exec: bool,
    cover_fetch_semaphore: Arc<Semaphore>,
    state: Arc<Mutex<ServiceState>>,
}

impl ZusicAppService {
    /// Construct a `ZusicAppService`.
    ///
    /// When both `config` and `config_path` are `None` (e.g. in isolated tests),
    /// `AppConfig::default()` is used directly without reading `%APPDATA%`.
    pub fn new(
        config: Option<AppConfig>,
        config_path: Option<PathBuf>,
        transport: Option<Arc<dyn HttpTransport>>,
        log_ring: Option<RingBufferHandle>,
    ) -> Self {
        let mut builder = ZusicAppServiceBuilder::new();
        if let Some(cfg) = config {
            builder = builder.config(cfg);
        }
        if let Some(path) = config_path {
            builder = builder.config_path(path);
        }
        if let Some(t) = transport {
            builder = builder.transport(t);
        }
        if let Some(ring) = log_ring {
            builder = builder.log_ring(ring);
        }
        builder.build()
    }

    pub fn with_defaults() -> Self {
        Self::new(None, None, None, None)
    }

    pub fn builder() -> ZusicAppServiceBuilder {
        ZusicAppServiceBuilder::new()
    }

    pub fn config(&self) -> AppConfig {
        self.config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn config_path(&self) -> Option<PathBuf> {
        self.config_path.clone()
    }

    pub fn event_bus(&self) -> &Arc<EventBus> {
        &self.event_bus
    }

    pub fn http_client(&self) -> &Arc<HttpClient> {
        &self.http_client
    }

    pub fn audio_probe(&self) -> &Arc<AudioProbe> {
        &self.audio_probe
    }

    pub fn registry(&self) -> &Arc<SourceRegistry> {
        &self.registry
    }

    pub fn download_manager(&self) -> &Arc<DownloadManager> {
        &self.download_manager
    }

    pub fn runtime_handle(&self) -> tokio::runtime::Handle {
        self.runtime_handle.clone()
    }

    pub fn list_source_metadata(&self) -> Vec<SourceMetadata> {
        self.registry.list_metadata()
    }

    pub fn available_source_ids(&self) -> Vec<String> {
        self.registry.available_source_ids()
    }

    pub fn mainstream_five_ids(&self) -> &'static [&'static str] {
        MAINSTREAM_FIVE_IDS
    }

    pub fn register_source_adapter(
        &self,
        factory: Arc<dyn SourceAdapterFactory>,
    ) -> Result<String, AppError> {
        self.registry.register(factory)
    }

    pub fn register_adapter_fn<F>(
        &self,
        metadata: SourceMetadata,
        ctor: F,
    ) -> Result<String, AppError>
    where
        F: Fn() -> Arc<dyn SourceAdapter> + Send + Sync + 'static,
    {
        self.registry.register(make_factory(metadata, ctor))
    }

    fn resolve_search_sources(&self, request: &SearchRequest, cfg: &AppConfig) -> Vec<String> {
        if !request.sources.is_empty() {
            return request.sources.clone();
        }
        let mut resolved = Vec::new();
        for sid in &cfg.enabled_sources {
            if !self.registry.contains(sid) {
                continue;
            }
            if let Some(ov) = cfg.get_source_override(Some(sid)) {
                if !ov.enabled {
                    continue;
                }
            }
            resolved.push(sid.clone());
        }
        resolved
    }

    fn run_on_service_runtime<F, T>(&self, fut: F) -> Result<T, AppError>
    where
        F: Future<Output = Result<T, AppError>> + Send + 'static,
        T: Send + 'static,
    {
        {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.shutdown {
                return Err(AppError::cancelled(
                    "ZusicAppService has been shut down.",
                    None,
                ));
            }
        }
        // Check CurrentThread runtime BEFORE spawning so we never leak a background task on error.
        let current_flavor = tokio::runtime::Handle::try_current()
            .ok()
            .map(|h| h.runtime_flavor());
        if matches!(
            current_flavor,
            Some(tokio::runtime::RuntimeFlavor::CurrentThread)
        ) {
            return Err(AppError::new(
                ErrorCode::InvalidInput,
                "Cannot call blocking ZusicAppService sync API from a current-thread Tokio runtime.",
            ));
        }

        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        self.runtime_handle.spawn(async move {
            let res = fut.await;
            let _ = tx.send(res);
        });
        let recv_res = match current_flavor {
            Some(_) => {
                tracing::warn!(
                    "Blocking ZusicAppService sync API called inside a Tokio runtime thread; using block_in_place."
                );
                tokio::task::block_in_place(|| rx.recv())
            }
            None => rx.recv(),
        };
        recv_res.map_err(|_| {
            AppError::cancelled(
                "ZusicAppService runtime terminated before completion.",
                None,
            )
        })?
    }

    pub fn start_search(&self, request: SearchRequest) -> Result<String, AppError> {
        let op_id = Uuid::new_v4().simple().to_string();
        let cancel_token = CancellationToken::new();
        let cfg = self.config();
        let target_sources = self.resolve_search_sources(&request, &cfg);

        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.shutdown {
                return Err(AppError::cancelled(
                    "ZusicAppService has been shut down.",
                    None,
                ));
            }
            guard.op_handles.retain(|_, h| !h.is_finished());
            guard.operations.insert(op_id.clone(), cancel_token.clone());
        }

        self.event_bus.publish(AppEvent::SearchStarted {
            timestamp: now_epoch_seconds(),
            search_id: op_id.clone(),
            keyword: request.keyword.clone(),
            sources: target_sources.clone(),
        });

        let event_bus = Arc::clone(&self.event_bus);
        let http_client = Arc::clone(&self.http_client);
        let audio_probe = Arc::clone(&self.audio_probe);
        let registry = Arc::clone(&self.registry);
        let state = Arc::clone(&self.state);
        let op_id_task = op_id.clone();

        let jh = self.runtime_handle.spawn(async move {
            let (all_results, errors) = run_search_internal(
                &op_id_task,
                &request,
                &target_sources,
                &cfg,
                &cancel_token,
                &event_bus,
                &http_client,
                &audio_probe,
                &registry,
                true,
            )
            .await;

            {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                guard.operations.remove(&op_id_task);
            }

            event_bus.publish(AppEvent::SearchCompleted {
                timestamp: now_epoch_seconds(),
                search_id: op_id_task,
                keyword: request.keyword,
                results: all_results,
                errors,
                cancelled: cancel_token.is_cancelled(),
            });
        });

        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.shutdown {
                guard.op_handles.insert(op_id.clone(), jh);
            }
        }

        Ok(op_id)
    }

    pub async fn search_async(
        &self,
        request: SearchRequest,
        cancel: CancellationToken,
    ) -> Result<Vec<SongInfo>, AppError> {
        {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.shutdown {
                return Err(AppError::cancelled(
                    "ZusicAppService has been shut down.",
                    None,
                ));
            }
        }
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("Search cancelled.", None));
        }
        let keyword = request.keyword.trim();
        if keyword.is_empty() {
            return Err(AppError::new(
                ErrorCode::InvalidInput,
                "Search keyword must not be empty.",
            ));
        }
        let cfg = self.config();
        let target_sources = self.resolve_search_sources(&request, &cfg);
        let op_id = Uuid::new_v4().simple().to_string();

        let (results, _errors) = run_search_internal(
            &op_id,
            &request,
            &target_sources,
            &cfg,
            &cancel,
            &self.event_bus,
            &self.http_client,
            &self.audio_probe,
            &self.registry,
            false,
        )
        .await;

        if cancel.is_cancelled() {
            return Err(AppError::cancelled("Search cancelled.", None));
        }
        Ok(results)
    }

    pub fn search_sync(&self, request: SearchRequest) -> Result<Vec<SongInfo>, AppError> {
        let cfg = self.config();
        let target_sources = self.resolve_search_sources(&request, &cfg);
        if request.keyword.trim().is_empty() {
            return Err(AppError::new(
                ErrorCode::InvalidInput,
                "Search keyword must not be empty.",
            ));
        }
        let event_bus = Arc::clone(&self.event_bus);
        let http_client = Arc::clone(&self.http_client);
        let audio_probe = Arc::clone(&self.audio_probe);
        let registry = Arc::clone(&self.registry);
        self.run_on_service_runtime(async move {
            let op_id = Uuid::new_v4().simple().to_string();
            let cancel = CancellationToken::new();
            let (results, _errors) = run_search_internal(
                &op_id,
                &request,
                &target_sources,
                &cfg,
                &cancel,
                &event_bus,
                &http_client,
                &audio_probe,
                &registry,
                false,
            )
            .await;
            Ok(results)
        })
    }

    fn normalize_url(url: &str) -> String {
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

    pub async fn parse_playlist_async(
        &self,
        playlist_url: &str,
        cancel: &CancellationToken,
        on_progress: Option<ProgressCallback>,
    ) -> Result<PlaylistResult, AppError> {
        parse_playlist_internal(
            playlist_url,
            &self.config(),
            &self.http_client,
            &self.audio_probe,
            &self.registry,
            cancel,
            on_progress,
        )
        .await
    }

    pub fn parse_playlist(
        &self,
        playlist_url: &str,
        cancel: Option<&CancellationToken>,
        on_progress: Option<ProgressCallback>,
    ) -> Result<PlaylistResult, AppError> {
        let cancel_tok = cancel.cloned().unwrap_or_default();
        let url = playlist_url.to_string();
        let cfg = self.config();
        let http_client = Arc::clone(&self.http_client);
        let audio_probe = Arc::clone(&self.audio_probe);
        let registry = Arc::clone(&self.registry);
        self.run_on_service_runtime(async move {
            parse_playlist_internal(
                &url,
                &cfg,
                &http_client,
                &audio_probe,
                &registry,
                &cancel_tok,
                on_progress,
            )
            .await
        })
    }

    pub fn start_playlist_parse(&self, playlist_url: &str) -> Result<String, AppError> {
        let op_id = Uuid::new_v4().simple().to_string();
        let cancel_token = CancellationToken::new();

        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.shutdown {
                return Err(AppError::cancelled(
                    "ZusicAppService has been shut down.",
                    None,
                ));
            }
            guard.op_handles.retain(|_, h| !h.is_finished());
            guard.operations.insert(op_id.clone(), cancel_token.clone());
        }

        self.event_bus.publish(AppEvent::PlaylistStarted {
            timestamp: now_epoch_seconds(),
            request_id: op_id.clone(),
            playlist_url: playlist_url.to_string(),
        });
        self.event_bus.publish(AppEvent::PlaylistProgress {
            timestamp: now_epoch_seconds(),
            request_id: op_id.clone(),
            source: String::new(),
            completed: 0,
            total: 0,
            message: "正在识别歌单链接...".to_string(),
        });

        let cfg = self.config();
        let event_bus = Arc::clone(&self.event_bus);
        let http_client = Arc::clone(&self.http_client);
        let audio_probe = Arc::clone(&self.audio_probe);
        let registry = Arc::clone(&self.registry);
        let state = Arc::clone(&self.state);
        let op_id_task = op_id.clone();
        let url_owned = playlist_url.to_string();

        let jh = self.runtime_handle.spawn(async move {
            let bus_prog = Arc::clone(&event_bus);
            let req_id_prog = op_id_task.clone();
            let on_prog: ProgressCallback = Arc::new(move |src, completed, total| {
                bus_prog.publish(AppEvent::PlaylistProgress {
                    timestamp: now_epoch_seconds(),
                    request_id: req_id_prog.clone(),
                    source: src.to_string(),
                    completed,
                    total,
                    message: format!("{src}: {completed}/{total}"),
                });
            });

            let res = parse_playlist_internal(
                &url_owned,
                &cfg,
                &http_client,
                &audio_probe,
                &registry,
                &cancel_token,
                Some(on_prog),
            )
            .await;

            {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                guard.operations.remove(&op_id_task);
            }

            match res {
                Ok(result) => {
                    event_bus.publish(AppEvent::PlaylistCompleted {
                        timestamp: now_epoch_seconds(),
                        request_id: op_id_task,
                        source: result.source,
                        playlist_id: result.playlist_id,
                        playlist_name: result.playlist_name,
                        playlist_url: result.playlist_url,
                        tracks: result.tracks,
                        failed_count: result.failed_count,
                        warnings: result.warnings,
                        cancelled: cancel_token.is_cancelled(),
                    });
                }
                Err(err) => {
                    if err.code == ErrorCode::Cancelled || cancel_token.is_cancelled() {
                        event_bus.publish(AppEvent::PlaylistCompleted {
                            timestamp: now_epoch_seconds(),
                            request_id: op_id_task,
                            source: String::new(),
                            playlist_id: String::new(),
                            playlist_name: String::new(),
                            playlist_url: url_owned,
                            tracks: Vec::new(),
                            failed_count: 0,
                            warnings: Vec::new(),
                            cancelled: true,
                        });
                    } else {
                        event_bus.publish(AppEvent::PlaylistFailed {
                            timestamp: now_epoch_seconds(),
                            request_id: op_id_task,
                            playlist_url: url_owned,
                            error_message: err.to_string(),
                            error_code: err.code.as_str().to_string(),
                        });
                    }
                }
            }
        });

        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.shutdown {
                guard.op_handles.insert(op_id.clone(), jh);
            }
        }

        Ok(op_id)
    }

    pub fn cancel_operation(&self, op_id: &str) -> bool {
        let token = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.operations.get(op_id).cloned()
        };
        if let Some(tok) = token {
            tok.cancel();
            true
        } else {
            false
        }
    }

    pub fn cancel_all_operations(&self) -> usize {
        let tokens: Vec<CancellationToken> = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.operations.values().cloned().collect()
        };
        let count = tokens.len();
        for tok in tokens {
            tok.cancel();
        }
        count
    }

    pub async fn resolve_playable_async(
        &self,
        song: &SongInfo,
        quality: Option<QualityPreference>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        let cfg = self.config();
        let pref = quality.unwrap_or(cfg.quality_preference);
        let source_id = song
            .source
            .as_deref()
            .or(song.root_source.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let Some(sid) = source_id else {
            if song.with_valid_download_url() {
                return Ok(song.clone());
            }
            return Err(AppError::new(
                ErrorCode::InvalidInput,
                "SongInfo is missing a source identifier for playable resolution.",
            ));
        };
        let Ok(adapter) = self.registry.create(sid) else {
            if song.with_valid_download_url() {
                return Ok(song.clone());
            }
            return Err(AppError::with_source(
                ErrorCode::UnsupportedUrl,
                format!("No registered adapter found for source `{sid}`."),
                Some(sid),
            ));
        };
        let ctx = AdapterContext::new(
            cfg,
            Arc::clone(&self.http_client),
            Arc::clone(&self.audio_probe),
        );
        adapter
            .resolve_playable(&ctx, song, pref, None, cancel.clone())
            .await
    }

    pub fn resolve_playable_sync(
        &self,
        song: &SongInfo,
        quality: Option<QualityPreference>,
        cancel: Option<&CancellationToken>,
    ) -> Result<SongInfo, AppError> {
        let song_owned = song.clone();
        let cfg = self.config();
        let pref = quality.unwrap_or(cfg.quality_preference);
        let registry = Arc::clone(&self.registry);
        let http_client = Arc::clone(&self.http_client);
        let audio_probe = Arc::clone(&self.audio_probe);
        let cancel_tok = cancel.cloned().unwrap_or_default();
        self.run_on_service_runtime(async move {
            let source_id = song_owned
                .source
                .as_deref()
                .or(song_owned.root_source.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let Some(sid) = source_id else {
                if song_owned.with_valid_download_url() {
                    return Ok(song_owned);
                }
                return Err(AppError::new(
                    ErrorCode::InvalidInput,
                    "SongInfo is missing a source identifier for playable resolution.",
                ));
            };
            let Ok(adapter) = registry.create(sid) else {
                if song_owned.with_valid_download_url() {
                    return Ok(song_owned);
                }
                return Err(AppError::with_source(
                    ErrorCode::UnsupportedUrl,
                    format!("No registered adapter found for source `{sid}`."),
                    Some(sid),
                ));
            };
            let ctx = AdapterContext::new(cfg, http_client, audio_probe);
            adapter
                .resolve_playable(&ctx, &song_owned, pref, None, cancel_tok)
                .await
        })
    }

    pub fn enqueue_downloads(
        &self,
        songs: &[SongInfo],
        context_label: &str,
    ) -> Result<Vec<DownloadTask>, AppError> {
        {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.shutdown {
                return Err(AppError::cancelled(
                    "ZusicAppService has been shut down.",
                    None,
                ));
            }
        }
        self.download_manager.enqueue(songs, context_label)
    }

    pub fn pause_download(&self, task_id: &str) -> bool {
        self.download_manager.pause_task(task_id)
    }

    pub fn pause_all_downloads(&self) -> usize {
        self.download_manager.pause_all()
    }

    pub fn resume_download(&self, task_id: &str) -> Option<DownloadTask> {
        self.download_manager.resume_task(task_id)
    }

    pub fn cancel_download(&self, task_id: &str) -> bool {
        self.download_manager.cancel_task(task_id)
    }

    pub fn cancel_all_downloads(&self) -> usize {
        self.download_manager.cancel_all()
    }

    pub fn retry_failed_downloads(&self) -> Vec<DownloadTask> {
        self.download_manager.retry_failed()
    }

    pub fn clear_completed_downloads(&self, include_cancelled: bool) -> usize {
        self.download_manager.clear_completed(include_cancelled)
    }

    pub fn list_download_tasks(&self) -> Vec<DownloadTask> {
        self.download_manager.list_tasks()
    }

    pub fn get_download_task(&self, task_id: &str) -> Option<DownloadTask> {
        self.download_manager.get_task(task_id)
    }

    pub fn list_download_history(&self) -> Vec<DownloadHistoryEntry> {
        self.history
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries()
            .to_vec()
    }

    pub fn downloaded_history_keys(&self) -> HashSet<String> {
        self.history
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .history_keys()
    }

    fn persist_playlists_if_configured(&self) {
        let Some(path) = self.playlists_path.as_deref() else {
            return;
        };
        let _io_guard = self
            .playlists_save_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let snapshot = self
            .playlists
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Err(err) = snapshot.save(Some(path)) {
            tracing::warn!(
                "Failed to persist local playlists to {}: {}",
                path.display(),
                err
            );
        }
    }

    pub fn local_playlists(&self) -> Vec<LocalPlaylist> {
        self.playlists
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .playlists()
            .to_vec()
    }

    pub fn favorite_song_keys(&self) -> HashSet<String> {
        self.playlists
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .favorite_keys()
    }

    pub fn is_favorite(&self, song: &SongInfo) -> bool {
        self.playlists
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_favorite(song)
    }

    pub fn toggle_favorite(&self, song: &SongInfo) -> bool {
        let now = now_epoch_seconds();
        let favorited = self
            .playlists
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .toggle_favorite(song, now);
        self.persist_playlists_if_configured();
        favorited
    }

    pub fn create_local_playlist(&self, name: &str) -> Option<LocalPlaylist> {
        let now = now_epoch_seconds();
        let created = self
            .playlists
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .create_playlist(name, now);
        if created.is_some() {
            self.persist_playlists_if_configured();
        }
        created
    }

    pub fn save_tracks_as_local_playlist(
        &self,
        name: &str,
        songs: &[SongInfo],
    ) -> Option<LocalPlaylist> {
        let now = now_epoch_seconds();
        let created = self
            .playlists
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .create_playlist_with_tracks(name, songs, now);
        if created.is_some() {
            self.persist_playlists_if_configured();
        }
        created
    }

    pub fn import_local_playlist_from_path(&self, path: &Path) -> Result<LocalPlaylist, String> {
        let bytes = std::fs::read(path)
            .map_err(|e| format!("读取歌单文件失败 ({}): {e}", path.display()))?;
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("playlist.json");
        let now = now_epoch_seconds();
        let imported = import_playlist_bytes(file_name, &bytes, now)?;
        let songs: Vec<SongInfo> = imported.tracks.iter().map(|t| t.to_song_info()).collect();
        self.save_tracks_as_local_playlist(&imported.name, &songs)
            .ok_or_else(|| "本地歌单数量已达上限或名称无效，无法导入。".to_string())
    }

    pub fn export_local_playlist_to_path(
        &self,
        playlist_id: &str,
        path: &Path,
    ) -> Result<usize, String> {
        let playlist = self
            .playlists
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(playlist_id)
            .cloned()
            .ok_or_else(|| "未找到指定本地歌单。".to_string())?;
        let fmt = PlaylistExportFormat::from_path(path);
        let bytes = export_playlist_bytes(&playlist, fmt)?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                let _ = std::fs::create_dir_all(parent);
            }
        }
        std::fs::write(path, &bytes)
            .map_err(|e| format!("导出歌单文件失败 ({}): {e}", path.display()))?;
        Ok(playlist.tracks.len())
    }

    pub fn list_discover_charts(&self) -> Vec<ChartDescriptor> {
        builtin_discover_charts()
    }

    /// Asynchronously fetch official chart tracks with a 5-minute in-memory TTL cache.
    pub fn start_fetch_chart(
        &self,
        source: String,
        kind: ChartKind,
        limit: usize,
        force_refresh: bool,
        on_done: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> std::sync::mpsc::Receiver<Result<Vec<SongInfo>, String>> {
        let (tx, rx) = std::sync::mpsc::channel();
        let cache_key = (source.clone(), kind);
        if !force_refresh {
            let cached = {
                let guard = self.chart_cache.lock().unwrap_or_else(|e| e.into_inner());
                guard
                    .get(&cache_key)
                    .filter(|(ts, _)| ts.elapsed() < Duration::from_secs(300))
                    .map(|(_, tracks)| tracks.clone())
            };
            if let Some(tracks) = cached {
                let _ = tx.send(Ok(tracks));
                if let Some(cb) = on_done {
                    cb();
                }
                return rx;
            }
        }

        let http_client = Arc::clone(&self.http_client);
        let chart_cache = Arc::clone(&self.chart_cache);
        let cancel = CancellationToken::new();
        self.runtime_handle.spawn(async move {
            let res = fetch_chart_tracks(&http_client, &source, kind, limit, &cancel)
                .await
                .map_err(|e| e.message);
            if let Ok(ref tracks) = res {
                let mut guard = chart_cache.lock().unwrap_or_else(|e| e.into_inner());
                guard.insert(cache_key, (Instant::now(), tracks.clone()));
            }
            let _ = tx.send(res);
            if let Some(cb) = on_done {
                cb();
            }
        });
        rx
    }

    /// Return system audio output device names for Settings selection.
    pub fn list_audio_output_devices(&self) -> Vec<String> {
        list_audio_output_devices()
    }

    /// Switch the active audio output device (`None` = system default).
    pub fn set_audio_output_device(
        &self,
        device: Option<String>,
        save: bool,
    ) -> Result<AppConfig, AppError> {
        let mut cfg = self.config();
        cfg.audio_output_device = device;
        self.update_config(cfg, save)
    }

    /// Snapshot live endpoint latency, success rate, and circuit-breaker status.
    pub fn endpoint_health_snapshots(&self) -> Vec<EndpointHealthSnapshot> {
        self.http_client.health_tracker().snapshot()
    }

    /// Reset circuit-breaker state for a single endpoint (or all endpoints when `None`).
    pub fn reset_endpoint_health(&self, endpoint: Option<&str>) {
        match endpoint {
            Some(ep) => self.http_client.health_tracker().reset_endpoint(ep),
            None => self.http_client.health_tracker().reset(),
        }
    }

    /// Asynchronously test a declarative custom resolver against a sample song.
    pub fn start_test_custom_resolver(
        &self,
        resolver: CustomResolverConfig,
        on_done: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> std::sync::mpsc::Receiver<Result<String, String>> {
        let (tx, rx) = std::sync::mpsc::channel();
        let http_client = Arc::clone(&self.http_client);
        let cancel = CancellationToken::new();
        self.runtime_handle.spawn(async move {
            let sample = SongInfo {
                source: Some(
                    resolver
                        .target_sources
                        .first()
                        .cloned()
                        .unwrap_or_else(|| "NeteaseMusicClient".to_string()),
                ),
                identifier: Some("186016".to_string()),
                song_name: Some("晴天".to_string()),
                singers: Some("周杰伦".to_string()),
                ..Default::default()
            };
            let res = execute_single_custom_resolver(
                &http_client,
                &resolver,
                &sample,
                QualityPreference::Standard,
                &cancel,
            )
            .await
            .map(|s| {
                format!(
                    "测试通过：{} ({})",
                    s.download_url.as_deref().unwrap_or(""),
                    s.ext.as_deref().unwrap_or("mp3")
                )
            });
            let _ = tx.send(res);
            if let Some(cb) = on_done {
                cb();
            }
        });
        rx
    }

    /// Asynchronously check GitHub Latest Release metadata.
    pub fn start_check_update(
        &self,
        current_version: String,
        on_done: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> std::sync::mpsc::Receiver<Result<ReleaseUpdateInfo, String>> {
        let (tx, rx) = std::sync::mpsc::channel();
        let http_client = Arc::clone(&self.http_client);
        let cancel = CancellationToken::new();
        self.runtime_handle.spawn(async move {
            let res = check_latest_release(&http_client, &current_version, None, &cancel).await;
            let _ = tx.send(res);
            if let Some(cb) = on_done {
                cb();
            }
        });
        rx
    }

    /// Asynchronously download & Fail-Closed SHA-256 verify a release asset.
    pub fn start_download_verified_update(
        &self,
        info: ReleaseUpdateInfo,
        on_done: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> std::sync::mpsc::Receiver<Result<VerifiedUpdateArtifact, String>> {
        let (tx, rx) = std::sync::mpsc::channel();
        let http_client = Arc::clone(&self.http_client);
        let updates_dir = self.tools_dir.join("updates");
        let cancel = CancellationToken::new();
        self.runtime_handle.spawn(async move {
            let res = download_and_verify_update(&http_client, &info, &updates_dir, &cancel).await;
            let _ = tx.send(res);
            if let Some(cb) = on_done {
                cb();
            }
        });
        rx
    }

    /// Asynchronously fetch live search suggestions across NetEase, QQ, and Kuwo.
    pub fn start_fetch_suggestions(
        &self,
        keyword: String,
        on_done: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> std::sync::mpsc::Receiver<(String, Vec<SearchSuggestion>)> {
        let (tx, rx) = std::sync::mpsc::channel();
        let http_client = Arc::clone(&self.http_client);
        let cancel = CancellationToken::new();
        self.runtime_handle.spawn(async move {
            let suggestions = fetch_search_suggestions(&http_client, &keyword, &cancel).await;
            let _ = tx.send((keyword, suggestions));
            if let Some(cb) = on_done {
                cb();
            }
        });
        rx
    }

    pub fn rename_local_playlist(&self, id: &str, new_name: &str) -> bool {
        let now = now_epoch_seconds();
        let ok = self
            .playlists
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .rename_playlist(id, new_name, now);
        if ok {
            self.persist_playlists_if_configured();
        }
        ok
    }

    pub fn delete_local_playlist(&self, id: &str) -> bool {
        let ok = self
            .playlists
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .delete_playlist(id);
        if ok {
            self.persist_playlists_if_configured();
        }
        ok
    }

    pub fn add_song_to_local_playlist(&self, playlist_id: &str, song: &SongInfo) -> bool {
        let now = now_epoch_seconds();
        let ok = self
            .playlists
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .add_song(playlist_id, song, now);
        if ok {
            self.persist_playlists_if_configured();
        }
        ok
    }

    pub fn remove_song_from_local_playlist(&self, playlist_id: &str, track_key: &str) -> bool {
        let now = now_epoch_seconds();
        let ok = self
            .playlists
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove_song(playlist_id, track_key, now);
        if ok {
            self.persist_playlists_if_configured();
        }
        ok
    }

    pub fn record_search_history(&self, keyword: &str) {
        let trimmed = keyword.trim();
        if trimmed.is_empty() {
            return;
        }
        let mut cfg = self.config();
        cfg.search_history
            .retain(|k| !k.eq_ignore_ascii_case(trimmed));
        cfg.search_history.insert(0, trimmed.to_string());
        cfg.search_history.truncate(12);
        let _ = self.update_config(cfg, true);
    }

    pub fn remove_search_history(&self, keyword: &str) {
        let mut cfg = self.config();
        let before = cfg.search_history.len();
        cfg.search_history.retain(|k| k != keyword);
        if cfg.search_history.len() != before {
            let _ = self.update_config(cfg, true);
        }
    }

    pub fn clear_search_history(&self) {
        let mut cfg = self.config();
        if !cfg.search_history.is_empty() {
            cfg.search_history.clear();
            let _ = self.update_config(cfg, true);
        }
    }

    /// Enqueue songs for download using the configured `quality_preference`.
    pub fn start_resolve_and_enqueue_downloads(
        &self,
        songs: Vec<SongInfo>,
        context_label: String,
    ) -> Result<Vec<DownloadTask>, AppError> {
        let quality = self.config().quality_preference;
        self.start_resolve_and_enqueue_downloads_with_quality(songs, context_label, quality)
    }

    /// Enqueue songs for download at an explicit `QualityPreference` (e.g. chosen in the
    /// download quality modal). Tracks whose current URL already matches the requested quality
    /// enqueue immediately; missing or mismatched-quality tracks resolve concurrently in the
    /// background via `resolve_playable(..., quality, ...)` with graceful fallback to any
    /// pre-existing valid URL so tasks are never silently dropped.
    pub fn start_resolve_and_enqueue_downloads_with_quality(
        &self,
        songs: Vec<SongInfo>,
        context_label: String,
        quality: QualityPreference,
    ) -> Result<Vec<DownloadTask>, AppError> {
        {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.shutdown {
                return Err(AppError::cancelled(
                    "ZusicAppService has been shut down.",
                    None,
                ));
            }
        }
        let mut ready = Vec::new();
        let mut need_resolve = Vec::new();
        for s in songs {
            let has_adapter = s
                .source
                .as_deref()
                .or(s.root_source.as_deref())
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .is_some_and(|id| self.registry.contains(id));
            if s.with_valid_download_url()
                && (!has_adapter || song_matches_download_quality(&s, quality))
            {
                ready.push(s);
            } else {
                need_resolve.push(s);
            }
        }
        let immediate = if !ready.is_empty() {
            self.enqueue_downloads(&ready, &context_label)?
        } else {
            Vec::new()
        };
        if !need_resolve.is_empty() {
            let mut cfg = self.config();
            cfg.quality_preference = quality;
            let http_client = Arc::clone(&self.http_client);
            let audio_probe = Arc::clone(&self.audio_probe);
            let registry = Arc::clone(&self.registry);
            let dm = Arc::clone(&self.download_manager);
            let bus = Arc::clone(&self.event_bus);
            let cancel = CancellationToken::new();
            let label = context_label;
            self.runtime_handle.spawn(async move {
                let sem = Arc::new(Semaphore::new(4));
                let mut join_set = JoinSet::new();
                for song in need_resolve {
                    let sem_c = Arc::clone(&sem);
                    let cfg_c = cfg.clone();
                    let http_c = Arc::clone(&http_client);
                    let probe_c = Arc::clone(&audio_probe);
                    let reg_c = Arc::clone(&registry);
                    let dm_c = Arc::clone(&dm);
                    let bus_c = Arc::clone(&bus);
                    let cancel_c = cancel.clone();
                    let label_c = label.clone();
                    join_set.spawn(async move {
                        let Ok(_permit) = sem_c.acquire_owned().await else {
                            return;
                        };
                        if cancel_c.is_cancelled() {
                            return;
                        }
                        let mut resolve_error: Option<String> = None;
                        let resolved = match song
                            .source
                            .as_deref()
                            .or(song.root_source.as_deref())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .and_then(|sid| reg_c.create(sid).ok())
                        {
                            Some(adapter) => {
                                let ctx = AdapterContext::new(cfg_c, http_c, probe_c);
                                match adapter
                                    .resolve_playable(&ctx, &song, quality, None, cancel_c.clone())
                                    .await
                                {
                                    Ok(fresh) if fresh.with_valid_download_url() => Some(fresh),
                                    Ok(_) => {
                                        resolve_error =
                                            Some("未能解析出有效的音频直链".to_string());
                                        song.with_valid_download_url().then_some(song.clone())
                                    }
                                    Err(err) => {
                                        resolve_error = Some(err.to_string());
                                        song.with_valid_download_url().then_some(song.clone())
                                    }
                                }
                            }
                            None => {
                                resolve_error = Some("缺少可用的音源适配器".to_string());
                                song.with_valid_download_url().then_some(song.clone())
                            }
                        };
                        if let Some(target_song) = resolved {
                            let _ = dm_c.enqueue(&[target_song], &label_c);
                        } else if !cancel_c.is_cancelled() {
                            let err_msg = resolve_error.unwrap_or_else(|| {
                                "直链解析失败，该歌曲可能受版权或 VIP 限制".to_string()
                            });
                            tracing::warn!(
                                "On-demand download resolution failed for {:?}: {}",
                                song.song_name.as_deref().unwrap_or(""),
                                err_msg
                            );
                            bus_c.publish(AppEvent::DownloadStateChanged {
                                timestamp: now_epoch_seconds(),
                                task_id: format!("resolve-{}", Uuid::new_v4().simple()),
                                status: TaskStatus::Failed,
                                output_path: None,
                                error_message: Some(err_msg),
                                warning_message: None,
                                song_info: Some(Box::new(song)),
                            });
                        }
                    });
                }
                while join_set.join_next().await.is_some() {}
            });
        }
        Ok(immediate)
    }

    pub fn is_song_downloaded(&self, song: &SongInfo) -> bool {
        self.history
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_song(song)
    }

    pub fn clear_download_history(&self) -> Result<(), AppError> {
        {
            let mut guard = self.history.lock().unwrap_or_else(|e| e.into_inner());
            guard.clear();
        }
        if let Some(path) = self.history_path.as_deref() {
            let _io_guard = self
                .history_save_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let snapshot = self
                .history
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            snapshot.save(Some(path)).map_err(|e| {
                AppError::with_cause(
                    ErrorCode::InvalidInput,
                    format!("Failed to save download history: {e}"),
                    None,
                    e,
                )
            })?;
        }
        Ok(())
    }

    pub async fn fetch_cover_bytes_async(
        &self,
        cover_url: &str,
        song_info: Option<&SongInfo>,
        cancel: &CancellationToken,
    ) -> Result<Vec<u8>, AppError> {
        let (bytes, _) =
            fetch_cover_with_mime(&self.http_client, cover_url, song_info, cancel).await?;
        Ok(bytes)
    }

    pub fn fetch_cover_bytes(
        &self,
        cover_url: &str,
        song_info: Option<&SongInfo>,
        cancel: Option<&CancellationToken>,
    ) -> Result<Vec<u8>, AppError> {
        let url = cover_url.to_string();
        let song_owned = song_info.cloned();
        let cancel_tok = cancel.cloned().unwrap_or_default();
        let http_client = Arc::clone(&self.http_client);
        self.run_on_service_runtime(async move {
            let (bytes, _) =
                fetch_cover_with_mime(&http_client, &url, song_owned.as_ref(), &cancel_tok).await?;
            Ok(bytes)
        })
    }

    pub fn start_cover_fetch(
        &self,
        identifier: impl Into<String>,
        cover_url: impl Into<String>,
        song_info: Option<SongInfo>,
    ) -> String {
        let identifier = identifier.into();
        let cover_url = cover_url.into();
        let dedup_key = cover_url.trim().to_string();
        let op_id = Uuid::new_v4().simple().to_string();
        let cancel_token = CancellationToken::new();

        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.shutdown {
                return String::new();
            }
            guard.op_handles.retain(|_, h| !h.is_finished());
            if !dedup_key.is_empty() {
                if let Some(waiters) = guard.in_flight_covers.get_mut(&dedup_key) {
                    if !waiters.iter().any(|id| id == &identifier) {
                        waiters.push(identifier);
                    }
                    return op_id;
                }
                guard
                    .in_flight_covers
                    .insert(dedup_key.clone(), vec![identifier.clone()]);
            }
            guard.operations.insert(op_id.clone(), cancel_token.clone());
        }

        let http_client = Arc::clone(&self.http_client);
        let event_bus = Arc::clone(&self.event_bus);
        let state = Arc::clone(&self.state);
        let semaphore = Arc::clone(&self.cover_fetch_semaphore);
        let op_id_task = op_id.clone();

        let jh = self.runtime_handle.spawn(async move {
            let permit_res = tokio::select! {
                _ = cancel_token.cancelled() => Err(AppError::cancelled("Cover fetch cancelled.", None)),
                acquired = semaphore.acquire_owned() => acquired.map_err(|_| AppError::cancelled("Cover fetch semaphore closed.", None)),
            };

            let res = match permit_res {
                Ok(_permit) => {
                    fetch_cover_with_mime(
                        &http_client,
                        &cover_url,
                        song_info.as_ref(),
                        &cancel_token,
                    )
                    .await
                }
                Err(err) => Err(err),
            };

            let waiter_ids = {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                guard.operations.remove(&op_id_task);
                if !dedup_key.is_empty() {
                    guard
                        .in_flight_covers
                        .remove(&dedup_key)
                        .unwrap_or_else(|| vec![identifier])
                } else {
                    vec![identifier]
                }
            };

            match res {
                Ok((bytes, mime_type)) => {
                    let ts = now_epoch_seconds();
                    if waiter_ids.len() == 1 {
                        let waiter_id = waiter_ids.into_iter().next().unwrap();
                        event_bus.publish(AppEvent::CoverFetched {
                            timestamp: ts,
                            identifier: waiter_id,
                            cover_url,
                            image_bytes: bytes,
                            mime_type,
                            error: None,
                        });
                    } else {
                        for waiter_id in waiter_ids {
                            event_bus.publish(AppEvent::CoverFetched {
                                timestamp: ts,
                                identifier: waiter_id,
                                cover_url: cover_url.clone(),
                                image_bytes: bytes.clone(),
                                mime_type: mime_type.clone(),
                                error: None,
                            });
                        }
                    }
                }
                Err(err) => {
                    tracing::debug!("Cover preview fetch failed for {}: {}", cover_url, err);
                    let ts = now_epoch_seconds();
                    let err_msg = err.to_string();
                    for waiter_id in waiter_ids {
                        event_bus.publish(AppEvent::CoverFetched {
                            timestamp: ts,
                            identifier: waiter_id,
                            cover_url: cover_url.clone(),
                            image_bytes: Vec::new(),
                            mime_type: String::new(),
                            error: Some(err_msg.clone()),
                        });
                    }
                }
            }
        });

        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.shutdown {
                guard.op_handles.insert(op_id.clone(), jh);
            }
        }

        op_id
    }

    pub fn update_config(&self, new_config: AppConfig, save: bool) -> Result<AppConfig, AppError> {
        let cfg = new_config.normalized();
        {
            let mut guard = self.config.write().unwrap_or_else(|e| e.into_inner());
            *guard = cfg.clone();
        }
        self.http_client.update_config(cfg.clone());
        self.download_manager.update_config(cfg.clone());
        self.audio_player
            .set_output_device(cfg.audio_output_device.clone());
        if save {
            cfg.save(self.config_path.as_deref()).map_err(|e| {
                AppError::with_cause(
                    ErrorCode::InvalidInput,
                    format!("Failed to save config: {e}"),
                    None,
                    e,
                )
            })?;
        }
        Ok(cfg)
    }

    /// Update only the audio download quality preference and optionally persist to `config.json`.
    pub fn set_quality_preference(
        &self,
        quality: QualityPreference,
        save: bool,
    ) -> Result<AppConfig, AppError> {
        let mut cfg = self.config();
        cfg.quality_preference = quality;
        self.update_config(cfg, save)
    }

    /// Update only the online preview quality preference (defaults to `Standard` / 128k)
    /// and optionally persist to `config.json`.
    pub fn set_preview_quality(
        &self,
        quality: QualityPreference,
        save: bool,
    ) -> Result<AppConfig, AppError> {
        let mut cfg = self.config();
        cfg.preview_quality = quality;
        self.update_config(cfg, save)
    }

    /// Update only the UI theme mode (Light / Dark) and optionally persist to `config.json`.
    pub fn set_theme_mode(&self, theme_mode: ThemeMode, save: bool) -> Result<AppConfig, AppError> {
        let mut cfg = self.config();
        cfg.theme_mode = theme_mode;
        self.update_config(cfg, save)
    }

    /// Update only the UI accent color and optionally persist to `config.json`.
    pub fn set_accent_color(
        &self,
        accent_color: AccentColor,
        save: bool,
    ) -> Result<AppConfig, AppError> {
        let mut cfg = self.config();
        cfg.accent_color = accent_color;
        self.update_config(cfg, save)
    }

    pub fn playback_snapshot(&self) -> PlaybackSnapshot {
        self.audio_player.snapshot()
    }

    pub fn preview_toggle_pause(&self) -> PlaybackSnapshot {
        self.audio_player.toggle_pause()
    }

    pub fn preview_pause(&self) -> PlaybackSnapshot {
        self.audio_player.pause()
    }

    pub fn preview_resume(&self) -> PlaybackSnapshot {
        self.audio_player.resume()
    }

    pub fn preview_stop(&self) -> PlaybackSnapshot {
        let _switch_guard = self
            .preview_switch_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.cancel_active_preview_op();
        self.audio_player.stop(false)
    }

    pub fn preview_close(&self) -> PlaybackSnapshot {
        let _switch_guard = self
            .preview_switch_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        self.cancel_active_preview_op();
        self.audio_player.stop(true)
    }

    pub fn preview_seek(&self, position_ms: u64) -> PlaybackSnapshot {
        self.audio_player.seek(position_ms)
    }

    pub fn preview_set_volume(&self, volume: f32) -> PlaybackSnapshot {
        self.audio_player.set_volume(volume)
    }

    pub fn preview_toggle_mute(&self) -> PlaybackSnapshot {
        self.audio_player.toggle_mute()
    }

    fn cancel_active_preview_op(&self) {
        let prev = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let prev_id = guard.active_preview_op.take();
            if let Some(ref id) = prev_id {
                if let Some(tok) = guard.operations.remove(id) {
                    tok.cancel();
                }
            }
            prev_id
        };
        let _ = prev;
    }

    fn find_local_audio_file_for_song(&self, song: &SongInfo) -> Option<PathBuf> {
        let target_key = song_history_key(song)?;
        for task in self.download_manager.list_tasks() {
            if task.status == TaskStatus::Completed
                && song_history_key(&task.song_info).as_deref() == Some(target_key.as_str())
            {
                if let Some(ref path_str) = task.output_path {
                    let p = PathBuf::from(path_str);
                    if p.is_file() && p.metadata().map(|m| m.len() > 0).unwrap_or(false) {
                        return Some(p);
                    }
                }
            }
        }
        let history_guard = self.history.lock().unwrap_or_else(|e| e.into_inner());
        for entry in history_guard.entries() {
            if entry.history_key().as_deref() == Some(target_key.as_str()) {
                let p = PathBuf::from(&entry.saved_path);
                if p.is_file() && p.metadata().map(|m| m.len() > 0).unwrap_or(false) {
                    return Some(p);
                }
            }
        }
        None
    }

    pub fn load_session(&self) -> PlaybackSession {
        match self.session_path.as_deref() {
            Some(path) => PlaybackSession::load(Some(path)),
            None => PlaybackSession::default(),
        }
    }

    pub fn save_session(&self, session: &PlaybackSession) -> Result<(), AppError> {
        let Some(path) = self.session_path.as_deref() else {
            return Ok(());
        };
        let _io_guard = self
            .session_save_lock
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        session.save(Some(path)).map(|_| ()).map_err(|err| {
            AppError::new(
                ErrorCode::DownloadFailed,
                format!("保存播放会话失败: {err}"),
            )
        })
    }

    pub fn preview_cache_stats(&self) -> PreviewCacheStats {
        self.preview_cache
            .as_ref()
            .map(|c| c.stats())
            .unwrap_or_default()
    }

    pub fn clear_preview_cache(&self) -> Result<u64, AppError> {
        match self.preview_cache.as_ref() {
            Some(cache) => cache.clear(),
            None => Ok(0),
        }
    }

    /// Start preview playback directly from a local audio file on disk (streaming via `BufReader<File>`).
    pub fn start_preview_file(
        &self,
        song: SongInfo,
        file_path: PathBuf,
    ) -> Result<String, AppError> {
        self.start_preview_file_from(song, file_path, None)
    }

    /// Start preview playback directly from a local audio file on disk, optionally seeking to `initial_position_ms`.
    pub fn start_preview_file_from(
        &self,
        song: SongInfo,
        file_path: PathBuf,
        initial_position_ms: Option<u64>,
    ) -> Result<String, AppError> {
        let op_id = Uuid::new_v4().simple().to_string();
        let cancel_token = CancellationToken::new();

        let generation = {
            let _switch_guard = self
                .preview_switch_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if guard.shutdown {
                    return Err(AppError::cancelled(
                        "ZusicAppService has been shut down.",
                        None,
                    ));
                }
                if let Some(prev_id) = guard.active_preview_op.take() {
                    if let Some(prev_tok) = guard.operations.remove(&prev_id) {
                        prev_tok.cancel();
                    }
                }
                guard.op_handles.retain(|_, h| !h.is_finished());
                guard.operations.insert(op_id.clone(), cancel_token.clone());
                guard.active_preview_op = Some(op_id.clone());
            }
            self.audio_player.begin_loading(song.clone())
        };

        let player = Arc::clone(&self.audio_player);
        let state = Arc::clone(&self.state);
        let op_id_task = op_id.clone();

        let jh = self.runtime_handle.spawn(async move {
            let check_res: Result<(), String> = async {
                if cancel_token.is_cancelled() {
                    return Err("试听已取消".to_string());
                }
                let meta = tokio::fs::metadata(&file_path)
                    .await
                    .map_err(|err| format!("无法读取本地音频文件: {err}"))?;
                if meta.len() == 0 {
                    return Err("本地音频文件为空".to_string());
                }
                Ok(())
            }
            .await;

            {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                guard.operations.remove(&op_id_task);
                if guard.active_preview_op.as_deref() == Some(op_id_task.as_str()) {
                    guard.active_preview_op = None;
                }
            }

            if cancel_token.is_cancelled() {
                return;
            }
            match check_res {
                Ok(()) => {
                    if let Err(err) =
                        player.play_file_from(generation, song, file_path, initial_position_ms)
                    {
                        player.fail_loading(generation, err);
                    }
                }
                Err(err) => {
                    player.fail_loading(generation, err);
                }
            }
        });

        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.shutdown {
                guard.op_handles.insert(op_id.clone(), jh);
            }
        }

        Ok(op_id)
    }

    /// Start preview playback for `song`: prefers existing local downloaded file, then bounded
    /// LRU preview disk cache, otherwise fetches over HTTP with automatic URL refresh and
    /// optional silent cross-source fallback.
    pub fn start_preview_play(&self, song: SongInfo) -> Result<String, AppError> {
        self.start_preview_play_from(song, None)
    }

    /// Start preview playback for `song`, optionally seeking to `initial_position_ms`.
    pub fn start_preview_play_from(
        &self,
        mut song: SongInfo,
        initial_position_ms: Option<u64>,
    ) -> Result<String, AppError> {
        if let Some(local_path) = self.find_local_audio_file_for_song(&song) {
            return self.start_preview_file_from(song, local_path, initial_position_ms);
        }

        let cfg = self.config();
        let preview_quality = preview_quality_for_config(&cfg);
        if cfg.preview_cache_max_mb > 0 {
            if let Some(ref cache) = self.preview_cache {
                if let Some(hit) = cache.lookup(&song, preview_quality) {
                    if song
                        .lyric
                        .as_deref()
                        .is_none_or(|l| l.trim().is_empty() || l == "NULL")
                    {
                        if let Some(lrc) = hit.lyric {
                            song.lyric = Some(lrc);
                        }
                    }
                    if song
                        .lyric_translation
                        .as_deref()
                        .is_none_or(|l| l.trim().is_empty() || l == "NULL")
                    {
                        if let Some(trans) = hit.lyric_translation {
                            song.lyric_translation = Some(trans);
                        }
                    }
                    if song.ext.as_deref().is_none_or(|e| e.trim().is_empty()) {
                        song.ext = Some(hit.ext);
                    }
                    if song.duration_s.unwrap_or(0) == 0 {
                        if let Some(dur) = hit.duration_s {
                            song.duration_s = Some(dur);
                        }
                    }
                    return self.start_preview_file_from(song, hit.path, initial_position_ms);
                }
            }
        }

        let op_id = Uuid::new_v4().simple().to_string();
        let cancel_token = CancellationToken::new();

        let generation = {
            let _switch_guard = self
                .preview_switch_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if guard.shutdown {
                    return Err(AppError::cancelled(
                        "ZusicAppService has been shut down.",
                        None,
                    ));
                }
                if let Some(prev_id) = guard.active_preview_op.take() {
                    if let Some(prev_tok) = guard.operations.remove(&prev_id) {
                        prev_tok.cancel();
                    }
                }
                guard.op_handles.retain(|_, h| !h.is_finished());
                guard.operations.insert(op_id.clone(), cancel_token.clone());
                guard.active_preview_op = Some(op_id.clone());
            }
            self.audio_player.begin_loading(song.clone())
        };
        let http_client = Arc::clone(&self.http_client);
        let audio_probe = Arc::clone(&self.audio_probe);
        let registry = Arc::clone(&self.registry);
        let player = Arc::clone(&self.audio_player);
        let preview_cache = self.preview_cache.clone();
        let state = Arc::clone(&self.state);
        let op_id_task = op_id.clone();

        let jh = self.runtime_handle.spawn(async move {
            let orig_song = song.clone();
            let mut outcome = resolve_and_fetch_preview_audio(
                cfg.clone(),
                Arc::clone(&http_client),
                Arc::clone(&audio_probe),
                Arc::clone(&registry),
                song,
                &cancel_token,
            )
            .await;

            if let Err(ref primary_err) = outcome {
                if primary_err.code != ErrorCode::Cancelled
                    && !cancel_token.is_cancelled()
                    && cfg.auto_switch_source_on_fail
                {
                    if let Some((mut sub_song, sub_bytes)) = attempt_silent_cross_source_fallback(
                        &cfg,
                        &http_client,
                        &audio_probe,
                        &registry,
                        &orig_song,
                        &cancel_token,
                    )
                    .await
                    {
                        let fallback_src = sub_song.source.clone().unwrap_or_default();
                        let original_src = orig_song.source.clone().unwrap_or_default();
                        if !sub_song.raw_data.is_object() {
                            sub_song.raw_data = serde_json::json!({});
                        }
                        if let Some(obj) = sub_song.raw_data.as_object_mut() {
                            obj.insert(
                                "zusic_fallback_from".to_string(),
                                serde_json::Value::String(original_src),
                            );
                            obj.insert(
                                "zusic_fallback_to".to_string(),
                                serde_json::Value::String(fallback_src.clone()),
                            );
                        }
                        tracing::info!(
                            "Silent cross-source fallback succeeded for {:?} -> {}",
                            orig_song.song_name.as_deref().unwrap_or(""),
                            fallback_src
                        );
                        outcome = Ok((sub_song, sub_bytes));
                    }
                }
            }

            {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                guard.operations.remove(&op_id_task);
                if guard.active_preview_op.as_deref() == Some(op_id_task.as_str()) {
                    guard.active_preview_op = None;
                }
            }

            if cancel_token.is_cancelled() {
                return;
            }
            match outcome {
                Ok((resolved_song, bytes)) => {
                    let max_cache_bytes = cfg.preview_cache_max_mb.saturating_mul(1024 * 1024);
                    if max_cache_bytes > 0 {
                        if let Some(ref cache) = preview_cache {
                            let cache_c = Arc::clone(cache);
                            let cache_song = resolved_song.clone();
                            let cache_orig = orig_song.clone();
                            let cache_bytes = bytes.clone();
                            let _ = tokio::task::spawn_blocking(move || {
                                let _ = cache_c.put(
                                    &cache_song,
                                    preview_quality,
                                    &cache_bytes,
                                    max_cache_bytes,
                                );
                                // If substituted from another source, also index under the original
                                // song key so replaying the original track hits disk cache immediately.
                                if cache_orig.source != cache_song.source
                                    || cache_orig.identifier != cache_song.identifier
                                {
                                    let mut alias = cache_orig;
                                    if alias.lyric.is_none() {
                                        alias.lyric = cache_song.lyric.clone();
                                    }
                                    if alias.ext.is_none() {
                                        alias.ext = cache_song.ext.clone();
                                    }
                                    let _ = cache_c.put(
                                        &alias,
                                        preview_quality,
                                        &cache_bytes,
                                        max_cache_bytes,
                                    );
                                }
                            })
                            .await;
                        }
                    }
                    if let Err(err) = player.play_bytes_from(
                        generation,
                        resolved_song,
                        bytes,
                        initial_position_ms,
                    ) {
                        player.fail_loading(generation, err);
                    }
                }
                Err(err) => {
                    if err.code != ErrorCode::Cancelled {
                        player.fail_loading(generation, err.message);
                    }
                }
            }
        });

        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.shutdown {
                guard.op_handles.insert(op_id.clone(), jh);
            }
        }

        Ok(op_id)
    }

    pub fn get_logs(&self) -> Vec<LogEntry> {
        match self.log_ring {
            Some(ref ring) => ring.get_records(),
            None => Vec::new(),
        }
    }

    pub fn tools_dir(&self) -> &PathBuf {
        &self.tools_dir
    }

    pub fn check_environment_sync(&self) -> EnvironmentReport {
        let cfg = self.config();
        check_environment_with_verify(
            Path::new(&cfg.work_dir),
            self.config_path.as_deref(),
            Some(self.tools_dir.as_path()),
            self.env_search_exe_dir,
            self.env_search_system_path,
            self.env_verify_exec,
        )
    }

    pub fn start_environment_check(&self) -> Result<String, AppError> {
        let op_id = Uuid::new_v4().simple().to_string();
        let cancel_token = CancellationToken::new();

        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.shutdown {
                return Err(AppError::cancelled(
                    "ZusicAppService has been shut down.",
                    None,
                ));
            }
            guard.op_handles.retain(|_, h| !h.is_finished());
            guard.operations.insert(op_id.clone(), cancel_token.clone());
        }

        self.event_bus.publish(AppEvent::EnvCheckProgress {
            timestamp: now_epoch_seconds(),
            stage: "init".to_string(),
            completed: 1,
            total: 3,
            message: "正在检测原生运行环境与目录...".to_string(),
        });

        let cfg = self.config();
        let work_dir = PathBuf::from(cfg.work_dir);
        let config_path = self.config_path.clone();
        let tools_dir = self.tools_dir.clone();
        let search_exe = self.env_search_exe_dir;
        let search_sys = self.env_search_system_path;
        let verify_exec = self.env_verify_exec;
        let event_bus = Arc::clone(&self.event_bus);
        let state = Arc::clone(&self.state);
        let op_id_task = op_id.clone();

        let jh = self.runtime_handle.spawn(async move {
            if !cancel_token.is_cancelled() {
                event_bus.publish(AppEvent::EnvCheckProgress {
                    timestamp: now_epoch_seconds(),
                    stage: "ffmpeg".to_string(),
                    completed: 2,
                    total: 3,
                    message: "正在检测 FFmpeg 组件...".to_string(),
                });
            }

            let report_res = tokio::task::spawn_blocking(move || {
                check_environment_with_verify(
                    &work_dir,
                    config_path.as_deref(),
                    Some(tools_dir.as_path()),
                    search_exe,
                    search_sys,
                    verify_exec,
                )
            })
            .await;

            {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                guard.operations.remove(&op_id_task);
            }

            if cancel_token.is_cancelled() {
                event_bus.publish(AppEvent::EnvCheckProgress {
                    timestamp: now_epoch_seconds(),
                    stage: "done".to_string(),
                    completed: 3,
                    total: 3,
                    message: "环境检测已取消".to_string(),
                });
                event_bus.publish(AppEvent::EnvCheckCompleted {
                    timestamp: now_epoch_seconds(),
                    report: zusic_core::EnvironmentReport::default(),
                });
                return;
            }
            match report_res {
                Ok(report) => {
                    event_bus.publish(AppEvent::EnvCheckProgress {
                        timestamp: now_epoch_seconds(),
                        stage: "done".to_string(),
                        completed: 3,
                        total: 3,
                        message: "环境检测完成".to_string(),
                    });
                    event_bus.publish(AppEvent::EnvCheckCompleted {
                        timestamp: now_epoch_seconds(),
                        report,
                    });
                }
                Err(join_err) => {
                    tracing::warn!("Environment check task failed: {}", join_err);
                    event_bus.publish(AppEvent::EnvCheckProgress {
                        timestamp: now_epoch_seconds(),
                        stage: "done".to_string(),
                        completed: 3,
                        total: 3,
                        message: "环境检测异常结束".to_string(),
                    });
                    event_bus.publish(AppEvent::EnvCheckCompleted {
                        timestamp: now_epoch_seconds(),
                        report: zusic_core::EnvironmentReport::default(),
                    });
                }
            }
        });

        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.shutdown {
                guard.op_handles.insert(op_id.clone(), jh);
            }
        }

        Ok(op_id)
    }

    pub fn start_install_dependency(&self, dep_id: &str) -> Result<String, AppError> {
        let normalized = dep_id.trim().to_ascii_lowercase();
        if normalized != "ffmpeg" {
            return Err(AppError::new(
                ErrorCode::InvalidInput,
                format!("Unsupported dependency `{dep_id}` for automatic installation."),
            ));
        }

        let op_id = Uuid::new_v4().simple().to_string();
        let cancel_token = CancellationToken::new();

        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.shutdown {
                return Err(AppError::cancelled(
                    "ZusicAppService has been shut down.",
                    None,
                ));
            }
            if guard.ffmpeg_installing {
                return Err(AppError::new(
                    ErrorCode::InvalidInput,
                    "FFmpeg installation is already in progress.",
                ));
            }
            guard.ffmpeg_installing = true;
            guard.op_handles.retain(|_, h| !h.is_finished());
            guard.operations.insert(op_id.clone(), cancel_token.clone());
        }

        let http_client = Arc::clone(&self.http_client);
        let tools_dir = self.tools_dir.clone();
        let urls = self.ffmpeg_download_urls.clone();
        let verify_exec = self.env_verify_exec;
        let search_exe = self.env_search_exe_dir;
        let search_sys = self.env_search_system_path;
        let cfg = self.config();
        let work_dir = PathBuf::from(cfg.work_dir);
        let config_path = self.config_path.clone();
        let event_bus = Arc::clone(&self.event_bus);
        let state = Arc::clone(&self.state);
        let op_id_task = op_id.clone();

        let eb_progress = Arc::clone(&event_bus);
        let progress_cb: EnvProgressCallback = Arc::new(move |stage, downloaded, total, pct| {
            eb_progress.publish(AppEvent::EnvInstallProgress {
                timestamp: now_epoch_seconds(),
                dep_id: "ffmpeg".to_string(),
                stage: stage.to_string(),
                bytes_downloaded: downloaded,
                total_bytes: total,
                progress_pct: pct,
            });
        });

        let jh = self.runtime_handle.spawn(async move {
            let res = install_ffmpeg_with_options(
                http_client,
                tools_dir.clone(),
                &urls,
                cancel_token,
                verify_exec,
                Some(progress_cb),
            )
            .await;

            {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                guard.operations.remove(&op_id_task);
                guard.ffmpeg_installing = false;
            }

            let refreshed_report = tokio::task::spawn_blocking(move || {
                check_environment_with_verify(
                    &work_dir,
                    config_path.as_deref(),
                    Some(tools_dir.as_path()),
                    search_exe,
                    search_sys,
                    verify_exec,
                )
            })
            .await
            .ok();

            match res {
                Ok((path, version)) => {
                    event_bus.publish(AppEvent::EnvInstallCompleted {
                        timestamp: now_epoch_seconds(),
                        dep_id: "ffmpeg".to_string(),
                        success: true,
                        installed_path: Some(path.to_string_lossy().into_owned()),
                        version,
                        error_message: None,
                        report: refreshed_report,
                    });
                }
                Err(err) => {
                    event_bus.publish(AppEvent::EnvInstallCompleted {
                        timestamp: now_epoch_seconds(),
                        dep_id: "ffmpeg".to_string(),
                        success: false,
                        installed_path: None,
                        version: None,
                        error_message: Some(err.to_string()),
                        report: refreshed_report,
                    });
                }
            }
        });

        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.shutdown {
                guard.op_handles.insert(op_id.clone(), jh);
            }
        }

        Ok(op_id)
    }

    pub fn shutdown(&self, cancel_active: bool) {
        let op_handles: Vec<JoinHandle<()>> = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.shutdown = true;
            if cancel_active {
                for tok in guard.operations.values() {
                    tok.cancel();
                }
                guard.operations.clear();
                guard.in_flight_covers.clear();
                guard.active_preview_op = None;
            }
            guard.op_handles.drain().map(|(_, h)| h).collect()
        };

        self.audio_player.shutdown();

        if tokio::runtime::Handle::try_current().is_err() {
            let rt_opt = self
                .runtime
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(rt) = rt_opt {
                let dm = Arc::clone(&self.download_manager);
                rt.block_on(async move {
                    let _ = tokio::time::timeout(Duration::from_secs(2), async {
                        dm.shutdown_and_wait(cancel_active).await;
                        for h in op_handles {
                            let _ = h.await;
                        }
                    })
                    .await;
                });
            } else {
                self.download_manager.shutdown(cancel_active);
            }
        } else {
            self.download_manager.shutdown(cancel_active);
            if cancel_active {
                for h in op_handles {
                    h.abort();
                }
            }
        }

        self.http_client.close();
    }
}

impl Drop for ZusicAppService {
    fn drop(&mut self) {
        let already_shutdown = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.shutdown
        };
        if !already_shutdown {
            self.shutdown(true);
        }
        let rt_opt = self
            .runtime
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(rt) = rt_opt {
            if tokio::runtime::Handle::try_current().is_ok() {
                // Dropping a Tokio Runtime on a Tokio runtime thread panics; offload cleanly.
                let _ = std::thread::spawn(move || {
                    if let Ok(owned) = Arc::try_unwrap(rt) {
                        owned.shutdown_timeout(Duration::from_millis(250));
                    }
                })
                .join();
            } else if let Ok(owned) = Arc::try_unwrap(rt) {
                owned.shutdown_timeout(Duration::from_millis(250));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_search_internal(
    op_id: &str,
    request: &SearchRequest,
    target_sources: &[String],
    cfg: &AppConfig,
    cancel: &CancellationToken,
    event_bus: &Arc<EventBus>,
    http_client: &Arc<HttpClient>,
    audio_probe: &Arc<AudioProbe>,
    registry: &Arc<SourceRegistry>,
    emit_events: bool,
) -> (Vec<SongInfo>, BTreeMap<String, String>) {
    let mut all_results = Vec::new();
    let mut errors = BTreeMap::new();

    let keyword = request.keyword.trim();
    if keyword.is_empty() {
        let err_msg = "Search keyword must not be empty.".to_string();
        errors.insert("_input".to_string(), err_msg.clone());
        if emit_events {
            event_bus.publish(AppEvent::SearchFailed {
                timestamp: now_epoch_seconds(),
                search_id: op_id.to_string(),
                source: String::new(),
                error_message: err_msg,
                error_code: ErrorCode::InvalidInput.as_str().to_string(),
            });
        }
        return (all_results, errors);
    }

    if target_sources.is_empty() || cancel.is_cancelled() {
        return (all_results, errors);
    }

    let timeout_s = if cfg.source_search_timeout_s.is_finite() {
        cfg.source_search_timeout_s.clamp(2.0, 120.0)
    } else {
        15.0
    };
    let max_workers = cfg.default_threads.max(target_sources.len()).clamp(1, 12);
    let sem = Arc::new(Semaphore::new(max_workers));
    type SourceSearchJoinOutcome = (usize, String, Result<Vec<SongInfo>, AppError>, bool, u64);
    let mut join_set: JoinSet<SourceSearchJoinOutcome> = JoinSet::new();

    for (idx, sid) in target_sources.iter().enumerate() {
        let sem_clone = Arc::clone(&sem);
        let sid_owned = sid.clone();
        let kw_owned = keyword.to_string();
        let limit = request.search_size_per_source;
        let rule = request.search_rules.get(sid).cloned().unwrap_or_default();
        let metadata_only = request.metadata_only;
        let cfg_clone = cfg.clone();
        let http_clone = Arc::clone(http_client);
        let probe_clone = Arc::clone(audio_probe);
        let reg_clone = Arc::clone(registry);
        let cancel_clone = cancel.clone();
        let bus_clone = Arc::clone(event_bus);
        let op_id_owned = op_id.to_string();

        join_set.spawn(async move {
            let _permit = match sem_clone.acquire_owned().await {
                Ok(p) => p,
                Err(_) => {
                    return (
                        idx,
                        sid_owned.clone(),
                        Err(AppError::cancelled(
                            "Search semaphore closed",
                            Some(&sid_owned),
                        )),
                        false,
                        0,
                    );
                }
            };
            if cancel_clone.is_cancelled() {
                return (
                    idx,
                    sid_owned.clone(),
                    Err(AppError::cancelled("Search cancelled.", Some(&sid_owned))),
                    false,
                    0,
                );
            }
            let source_started = std::time::Instant::now();
            let adapter = match reg_clone.create(&sid_owned) {
                Ok(a) => a,
                Err(e) => {
                    return (
                        idx,
                        sid_owned,
                        Err(e),
                        false,
                        source_started.elapsed().as_millis() as u64,
                    );
                }
            };
            let ctx = AdapterContext::new(cfg_clone, http_clone, probe_clone);
            let opts = SearchOptions {
                limit,
                rule,
                request_overrides: None,
                metadata_only,
            };
            let on_progress: Option<ProgressCallback> = if emit_events {
                Some(Arc::new(move |src, completed, total| {
                    bus_clone.publish(AppEvent::SearchProgress {
                        timestamp: now_epoch_seconds(),
                        search_id: op_id_owned.clone(),
                        source: src.to_string(),
                        completed,
                        total,
                        message: format!("{src}: {completed}/{total}"),
                    });
                }))
            } else {
                None
            };

            let source_cancel = cancel_clone.child_token();
            let timeout_dur = Duration::from_secs_f64(timeout_s);
            match tokio::time::timeout(
                timeout_dur,
                adapter.search(&ctx, &kw_owned, opts, source_cancel.clone(), on_progress),
            )
            .await
            {
                Ok(res) => (
                    idx,
                    sid_owned,
                    res,
                    false,
                    source_started.elapsed().as_millis() as u64,
                ),
                Err(_) => {
                    source_cancel.cancel();
                    let elapsed_ms = source_started.elapsed().as_millis() as u64;
                    if cancel_clone.is_cancelled() {
                        (
                            idx,
                            sid_owned.clone(),
                            Err(AppError::cancelled("Search cancelled.", Some(&sid_owned))),
                            false,
                            elapsed_ms,
                        )
                    } else {
                        (
                            idx,
                            sid_owned.clone(),
                            Err(AppError::with_source(
                                ErrorCode::NetworkError,
                                format!("请求超时 (>{timeout_s:.0}s)"),
                                Some(&sid_owned),
                            )),
                            true,
                            elapsed_ms,
                        )
                    }
                }
            }
        });
    }

    let total_sources = target_sources.len();
    let mut completed_sources = 0usize;
    let mut per_source_results: Vec<Vec<SongInfo>> = vec![Vec::new(); total_sources];

    loop {
        if cancel.is_cancelled() {
            join_set.abort_all();
            break;
        }
        tokio::select! {
            _ = cancel.cancelled() => {
                join_set.abort_all();
                break;
            }
            joined = join_set.join_next() => {
                match joined {
                    None => break,
                    Some(Ok((idx, sid, Ok(songs), _timed_out, elapsed_ms))) => {
                        if cancel.is_cancelled() {
                            join_set.abort_all();
                            break;
                        }
                        completed_sources += 1;
                        per_source_results[idx] = songs.clone();
                        if emit_events {
                            event_bus.publish(AppEvent::SearchSourceCompleted {
                                timestamp: now_epoch_seconds(),
                                search_id: op_id.to_string(),
                                source: sid,
                                results: songs,
                                error: None,
                                timed_out: false,
                                completed_sources,
                                total_sources,
                                elapsed_ms,
                            });
                            event_bus.publish(AppEvent::SearchProgress {
                                timestamp: now_epoch_seconds(),
                                search_id: op_id.to_string(),
                                source: String::new(),
                                completed: completed_sources,
                                total: total_sources,
                                message: format!("已完成 {completed_sources}/{total_sources} 个音源"),
                            });
                        }
                    }
                    Some(Ok((_idx, sid, Err(err), timed_out, elapsed_ms))) => {
                        if cancel.is_cancelled() {
                            join_set.abort_all();
                            break;
                        }
                        if !timed_out && err.code == ErrorCode::Cancelled {
                            continue;
                        }
                        completed_sources += 1;
                        let msg = if timed_out {
                            format!("请求超时 (>{timeout_s:.0}s)")
                        } else {
                            err.to_string()
                        };
                        errors.insert(sid.clone(), msg.clone());
                        if emit_events {
                            event_bus.publish(AppEvent::SearchFailed {
                                timestamp: now_epoch_seconds(),
                                search_id: op_id.to_string(),
                                source: sid.clone(),
                                error_message: msg.clone(),
                                error_code: err.code.as_str().to_string(),
                            });
                            event_bus.publish(AppEvent::SearchSourceCompleted {
                                timestamp: now_epoch_seconds(),
                                search_id: op_id.to_string(),
                                source: sid,
                                results: Vec::new(),
                                error: Some(msg),
                                timed_out,
                                completed_sources,
                                total_sources,
                                elapsed_ms,
                            });
                            event_bus.publish(AppEvent::SearchProgress {
                                timestamp: now_epoch_seconds(),
                                search_id: op_id.to_string(),
                                source: String::new(),
                                completed: completed_sources,
                                total: total_sources,
                                message: format!("已完成 {completed_sources}/{total_sources} 个音源"),
                            });
                        }
                    }
                    Some(Err(join_err)) => {
                        if join_err.is_cancelled() {
                            continue;
                        }
                        tracing::warn!("Search task panicked: {}", join_err);
                    }
                }
            }
        }
    }

    for list in per_source_results {
        all_results.extend(list);
    }

    (all_results, errors)
}

async fn parse_playlist_internal(
    playlist_url: &str,
    cfg: &AppConfig,
    http_client: &Arc<HttpClient>,
    audio_probe: &Arc<AudioProbe>,
    registry: &Arc<SourceRegistry>,
    cancel: &CancellationToken,
    on_progress: Option<ProgressCallback>,
) -> Result<PlaylistResult, AppError> {
    if cancel.is_cancelled() {
        return Err(AppError::cancelled("Playlist parsing cancelled.", None));
    }

    let normalized = ZusicAppService::normalize_url(playlist_url);
    if normalized.is_empty() {
        return Err(AppError::new(
            ErrorCode::InvalidInput,
            "Playlist URL must not be empty.",
        ));
    }

    let resolved_url = http_client
        .resolve_redirect_url(&normalized, None, RequestPhase::Parse, None, cancel.clone())
        .await?;

    if cancel.is_cancelled() {
        return Err(AppError::cancelled("Playlist parsing cancelled.", None));
    }

    let ctx = AdapterContext::new(
        cfg.clone(),
        Arc::clone(http_client),
        Arc::clone(audio_probe),
    );

    for source_id in registry.available_source_ids() {
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("Playlist parsing cancelled.", None));
        }
        let Ok(adapter) = registry.create(&source_id) else {
            continue;
        };
        let can_handle = match adapter
            .can_handle_playlist_async(&ctx, &resolved_url, cancel.clone())
            .await
        {
            Ok(flag) => flag,
            Err(err) if err.code == ErrorCode::Cancelled => return Err(err),
            Err(_) => false,
        };
        if can_handle {
            return adapter
                .parse_playlist(
                    &ctx,
                    &resolved_url,
                    RequestOverrides::default(),
                    cancel.clone(),
                    on_progress,
                )
                .await;
        }
    }

    Err(AppError::new(
        ErrorCode::UnsupportedUrl,
        format!("No registered source adapter can handle playlist URL: {resolved_url}"),
    ))
}

async fn fetch_cover_with_mime(
    http_client: &HttpClient,
    cover_url: &str,
    song_info: Option<&SongInfo>,
    cancel: &CancellationToken,
) -> Result<(Vec<u8>, String), AppError> {
    if cancel.is_cancelled() {
        return Err(AppError::cancelled("Cover fetch cancelled.", None));
    }
    let url = cover_url.trim();
    if url.is_empty() || !url.starts_with("http") {
        return Err(AppError::new(
            ErrorCode::InvalidInput,
            "Cover URL must be an HTTP/HTTPS URL.",
        ));
    }

    let opts = HttpRequestOptions {
        source_id: song_info.and_then(|s| s.source.clone()),
        phase: RequestPhase::Download,
        base_headers: song_info
            .map(|s| s.default_download_headers.clone())
            .unwrap_or_default(),
        base_cookies: song_info
            .filter(|s| !s.default_download_cookies.is_empty())
            .map(|s| CookieInput::Map(s.default_download_cookies.clone())),
        allow_redirects: true,
        tls_fallback: true,
        ..Default::default()
    };

    let mut resp = http_client.get(url, opts, cancel.clone()).await?;
    if let Some(cl_raw) = resp.header("content-length") {
        if let Ok(cl) = cl_raw.trim().parse::<u64>() {
            if cl > MAX_COVER_BYTES as u64 {
                return Err(AppError::new(
                    ErrorCode::NetworkError,
                    format!(
                        "Cover image Content-Length ({cl} bytes) exceeds limit ({MAX_COVER_BYTES} bytes)."
                    ),
                ));
            }
        }
    }
    let mime = resp
        .header("content-type")
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    let mut bytes = Vec::new();
    loop {
        let next = tokio::select! {
            _ = cancel.cancelled() => {
                return Err(AppError::cancelled("Cover fetch cancelled.", None));
            }
            res = resp.next_chunk() => res?,
        };
        let Some(chunk) = next else {
            break;
        };
        if bytes.len().saturating_add(chunk.len()) > MAX_COVER_BYTES {
            return Err(AppError::new(
                ErrorCode::NetworkError,
                format!("Cover image response exceeds limit ({MAX_COVER_BYTES} bytes)."),
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.is_empty() {
        return Err(AppError::new(
            ErrorCode::NetworkError,
            "Failed to fetch cover image: empty response body.",
        ));
    }
    Ok((bytes, mime))
}

fn is_hls_url_or_ext(url: &str, song: &SongInfo) -> bool {
    let lower_url = url.trim().to_ascii_lowercase();
    lower_url.contains(".m3u8")
        || song
            .ext
            .as_deref()
            .is_some_and(|e| e.trim().eq_ignore_ascii_case("m3u8"))
}

fn looks_like_non_audio_payload(content_type: &str, bytes: &[u8]) -> bool {
    let ct = content_type.trim().to_ascii_lowercase();
    if ct.starts_with("text/html")
        || ct.starts_with("application/json")
        || ct.starts_with("application/xml")
        || ct.contains("mpegurl")
    {
        return true;
    }
    let prefix = bytes
        .iter()
        .copied()
        .skip_while(|b| b.is_ascii_whitespace())
        .take(16)
        .collect::<Vec<u8>>();
    let head = String::from_utf8_lossy(&prefix).to_ascii_lowercase();
    head.starts_with("<!doctype")
        || head.starts_with("<html")
        || head.starts_with("#extm3u")
        || (head.starts_with('{') && bytes.len() < 8192)
}

async fn fetch_preview_audio_bytes(
    http_client: &HttpClient,
    song: &SongInfo,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, AppError> {
    if cancel.is_cancelled() {
        return Err(AppError::cancelled("试听已取消", song.source.as_deref()));
    }
    let url = song
        .download_url
        .as_deref()
        .map(str::trim)
        .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
        .ok_or_else(|| {
            AppError::with_source(
                ErrorCode::ParseFailed,
                "曲目暂无可用试听链接",
                song.source.as_deref(),
            )
        })?;
    if is_hls_url_or_ext(url, song) {
        return Err(AppError::with_source(
            ErrorCode::UnsupportedUrl,
            "该曲目为 HLS (m3u8) 分片流，请先下载后试听",
            song.source.as_deref(),
        ));
    }

    let opts = HttpRequestOptions {
        source_id: song.source.clone(),
        phase: RequestPhase::Download,
        base_headers: song.default_download_headers.clone(),
        base_cookies: (!song.default_download_cookies.is_empty())
            .then(|| CookieInput::Map(song.default_download_cookies.clone())),
        allow_redirects: true,
        tls_fallback: true,
        ..Default::default()
    };

    let mut resp = http_client.get(url, opts, cancel.clone()).await?;
    if resp.status_code >= 400 {
        return Err(AppError::with_source(
            ErrorCode::NetworkError,
            format!("试听音频请求返回 HTTP {}", resp.status_code),
            song.source.as_deref(),
        ));
    }
    let mut expected_cap = 0usize;
    if let Some(cl_raw) = resp.header("content-length") {
        if let Ok(cl) = cl_raw.trim().parse::<u64>() {
            if cl > MAX_PREVIEW_AUDIO_BYTES as u64 {
                return Err(AppError::with_source(
                    ErrorCode::NetworkError,
                    format!(
                        "音频体积 ({:.1} MB) 超过试听上限 (80 MB)，建议直接下载",
                        cl as f64 / (1024.0 * 1024.0)
                    ),
                    song.source.as_deref(),
                ));
            }
            expected_cap = cl as usize;
        }
    }
    let content_type = resp.header("content-type").unwrap_or("").to_string();
    let mut bytes = Vec::with_capacity(expected_cap);
    loop {
        let next = tokio::select! {
            _ = cancel.cancelled() => {
                return Err(AppError::cancelled("试听已取消", song.source.as_deref()));
            }
            res = resp.next_chunk() => res?,
        };
        let Some(chunk) = next else {
            break;
        };
        if bytes.len().saturating_add(chunk.len()) > MAX_PREVIEW_AUDIO_BYTES {
            return Err(AppError::with_source(
                ErrorCode::NetworkError,
                "音频体积超过试听缓存上限 (80 MB)，建议直接下载",
                song.source.as_deref(),
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.is_empty() {
        return Err(AppError::with_source(
            ErrorCode::NetworkError,
            "音频流响应为空",
            song.source.as_deref(),
        ));
    }
    if looks_like_non_audio_payload(&content_type, &bytes) {
        return Err(AppError::with_source(
            ErrorCode::ParseFailed,
            "试听链接返回了非音频内容（可能已过期或受版权限制）",
            song.source.as_deref(),
        ));
    }
    Ok(bytes)
}

async fn resolve_song_for_preview(
    cfg: &AppConfig,
    http_client: &Arc<HttpClient>,
    audio_probe: &Arc<AudioProbe>,
    registry: &Arc<SourceRegistry>,
    song: &SongInfo,
    cancel: &CancellationToken,
) -> Result<SongInfo, AppError> {
    let source_id = song
        .source
        .as_deref()
        .or(song.root_source.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AppError::new(ErrorCode::InvalidInput, "缺少音源标识，无法刷新播放链接"))?;
    let adapter = registry.create(source_id).map_err(|_| {
        AppError::with_source(
            ErrorCode::UnsupportedUrl,
            format!("未找到音源适配器 `{source_id}`"),
            Some(source_id),
        )
    })?;
    let ctx = AdapterContext::new(
        cfg.clone(),
        Arc::clone(http_client),
        Arc::clone(audio_probe),
    );
    let preview_quality = preview_quality_for_config(cfg);
    // Try user-configured declarative custom resolvers first when enabled & matched;
    // any miss or failure falls back transparently to built-in adapters.
    if !cfg.custom_resolvers.is_empty() {
        if let Some(custom_resolved) = resolve_with_custom_resolvers(
            http_client,
            &cfg.custom_resolvers,
            song,
            preview_quality,
            cancel,
        )
        .await
        {
            return Ok(custom_resolved);
        }
    }
    adapter
        .resolve_playable(&ctx, song, preview_quality, None, cancel.clone())
        .await
}

/// Online preview defaults to `Standard` (128 kbps) for instant buffering and minimal bandwidth,
/// independently configurable via `cfg.preview_quality`, while downloads honor the quality chosen
/// in the download dialog (defaulting to `cfg.quality_preference`).
pub fn preview_quality_for_config(cfg: &AppConfig) -> QualityPreference {
    cfg.preview_quality
}

fn song_is_lossless(song: &SongInfo) -> bool {
    match song
        .ext
        .as_deref()
        .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
        .as_deref()
    {
        Some("flac" | "ape" | "alac" | "dsf" | "dff" | "mflac") => true,
        Some("wav") => song.file_size_bytes.is_some_and(|b| b > 10 * 1024 * 1024),
        _ => false,
    }
}

fn url_hints_high_bitrate(song: &SongInfo) -> bool {
    song.download_url.as_deref().is_some_and(|u| {
        let lower = u.to_ascii_lowercase();
        lower.contains("m800")
            || lower.contains("320k")
            || lower.contains("exhigh")
            || lower.contains("lossless")
            || lower.contains(".flac")
    })
}

fn url_hints_standard_bitrate(song: &SongInfo) -> bool {
    song.download_url.as_deref().is_some_and(|u| {
        let lower = u.to_ascii_lowercase();
        lower.contains("m500") || lower.contains("128k") || lower.contains("standard")
    })
}

fn song_exceeds_preview_quality(song: &SongInfo, target: QualityPreference) -> bool {
    const PREVIEW_MAX_320K_BYTES: u64 = 12 * 1024 * 1024;
    const PREVIEW_MAX_STANDARD_BYTES: u64 = 5_500_000;
    match target {
        QualityPreference::LosslessFirst => false,
        QualityPreference::High320k => {
            song_is_lossless(song)
                || song
                    .file_size_bytes
                    .is_some_and(|b| b > PREVIEW_MAX_320K_BYTES)
        }
        QualityPreference::Standard => {
            song_is_lossless(song)
                || song
                    .file_size_bytes
                    .is_some_and(|b| b > PREVIEW_MAX_STANDARD_BYTES)
                || url_hints_high_bitrate(song)
        }
    }
}

fn song_matches_download_quality(song: &SongInfo, target: QualityPreference) -> bool {
    if !song.with_valid_download_url() {
        return false;
    }
    match target {
        QualityPreference::LosslessFirst => true,
        QualityPreference::High320k => {
            !song_exceeds_preview_quality(song, QualityPreference::High320k)
                && !url_hints_standard_bitrate(song)
        }
        QualityPreference::Standard => {
            !song_exceeds_preview_quality(song, QualityPreference::Standard)
        }
    }
}

async fn resolve_and_fetch_preview_audio(
    cfg: AppConfig,
    http_client: Arc<HttpClient>,
    audio_probe: Arc<AudioProbe>,
    registry: Arc<SourceRegistry>,
    song: SongInfo,
    cancel: &CancellationToken,
) -> Result<(SongInfo, Vec<u8>), AppError> {
    if cancel.is_cancelled() {
        return Err(AppError::cancelled("试听已取消", song.source.as_deref()));
    }

    let mut current_song = song;
    let mut fallback_original: Option<SongInfo> = None;
    let mut refreshed = false;

    let has_http_url = current_song
        .download_url
        .as_deref()
        .map(str::trim)
        .is_some_and(|u| u.starts_with("http://") || u.starts_with("https://"));

    let preview_target = preview_quality_for_config(&cfg);
    if !has_http_url {
        current_song = resolve_song_for_preview(
            &cfg,
            &http_client,
            &audio_probe,
            &registry,
            &current_song,
            cancel,
        )
        .await?;
        refreshed = true;
    } else if song_exceeds_preview_quality(&current_song, preview_target) {
        // Proactively downgrade oversized online streams to the configured preview quality
        // (default `Standard` / 128k) for instant buffering; falls back gracefully on error.
        match resolve_song_for_preview(
            &cfg,
            &http_client,
            &audio_probe,
            &registry,
            &current_song,
            cancel,
        )
        .await
        {
            Ok(downgraded)
                if downgraded
                    .download_url
                    .as_deref()
                    .map(str::trim)
                    .is_some_and(|u| u.starts_with("http://") || u.starts_with("https://")) =>
            {
                let is_hls = downgraded
                    .download_url
                    .as_deref()
                    .is_some_and(|u| u.to_ascii_lowercase().contains(".m3u8"));
                if !is_hls {
                    fallback_original = Some(current_song);
                    current_song = downgraded;
                    refreshed = true;
                }
            }
            Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
            _ => {}
        }
    }

    match fetch_preview_audio_bytes(&http_client, &current_song, cancel).await {
        Ok(bytes) => Ok((current_song, bytes)),
        Err(err) if err.code == ErrorCode::Cancelled => Err(err),
        Err(first_err) if fallback_original.is_some() => {
            let orig = fallback_original.unwrap();
            tracing::debug!(
                "Downgraded 320k preview fetch failed ({}), falling back to original track URL",
                first_err
            );
            fetch_preview_audio_bytes(&http_client, &orig, cancel)
                .await
                .map(|bytes| (orig, bytes))
        }
        Err(first_err) if !refreshed => {
            tracing::debug!(
                "Initial preview fetch failed ({}), refreshing playable URL via resolve_playable",
                first_err
            );
            match resolve_song_for_preview(
                &cfg,
                &http_client,
                &audio_probe,
                &registry,
                &current_song,
                cancel,
            )
            .await
            {
                Ok(fresh_song) => {
                    let bytes =
                        fetch_preview_audio_bytes(&http_client, &fresh_song, cancel).await?;
                    Ok((fresh_song, bytes))
                }
                Err(refresh_err) if refresh_err.code == ErrorCode::Cancelled => Err(refresh_err),
                Err(_) => Err(first_err),
            }
        }
        Err(err) => Err(err),
    }
}

async fn attempt_silent_cross_source_fallback(
    cfg: &AppConfig,
    http_client: &Arc<HttpClient>,
    audio_probe: &Arc<AudioProbe>,
    registry: &Arc<SourceRegistry>,
    original_song: &SongInfo,
    cancel: &CancellationToken,
) -> Option<(SongInfo, Vec<u8>)> {
    if cancel.is_cancelled() {
        return None;
    }
    let title = original_song.song_name.as_deref().unwrap_or("").trim();
    if title.is_empty() {
        return None;
    }
    let artist = original_song.singers.as_deref().unwrap_or("").trim();
    let query = if artist.is_empty() || artist == "NULL" {
        title.to_string()
    } else {
        format!("{title} {artist}")
    };

    let orig_src = original_song.source.as_deref().unwrap_or("");
    let mut fallback_sources: Vec<String> = cfg
        .enabled_sources
        .iter()
        .filter(|sid| {
            sid.as_str() != orig_src
                && registry.contains(sid)
                && cfg
                    .get_source_override(Some(sid))
                    .map(|ov| ov.enabled)
                    .unwrap_or(true)
        })
        .cloned()
        .collect();
    if fallback_sources.is_empty() {
        // If user only enabled 1 source, try the default core 3 sources excluding original.
        for sid in zusic_core::default_enabled_sources() {
            if sid != orig_src && registry.contains(&sid) {
                fallback_sources.push(sid);
            }
        }
    }
    if fallback_sources.is_empty() {
        return None;
    }

    let mut join_set: JoinSet<Vec<SongInfo>> = JoinSet::new();
    for sid in fallback_sources {
        let Ok(adapter) = registry.create(&sid) else {
            continue;
        };
        let ctx = AdapterContext::new(
            cfg.clone(),
            Arc::clone(http_client),
            Arc::clone(audio_probe),
        );
        let kw = query.clone();
        let child_cancel = cancel.child_token();
        join_set.spawn(async move {
            let opts = SearchOptions {
                limit: Some(5),
                metadata_only: true,
                ..Default::default()
            };
            match tokio::time::timeout(
                Duration::from_millis(3_500),
                adapter.search(&ctx, &kw, opts, child_cancel.clone(), None),
            )
            .await
            {
                Ok(Ok(list)) => list,
                _ => {
                    child_cancel.cancel();
                    Vec::new()
                }
            }
        });
    }

    let mut candidates = Vec::new();
    while let Some(joined) = join_set.join_next().await {
        if cancel.is_cancelled() {
            join_set.abort_all();
            return None;
        }
        if let Ok(list) = joined {
            candidates.extend(list);
        }
    }
    if candidates.is_empty() {
        return None;
    }

    let ranked = rank_cross_source_candidates(original_song, &candidates);
    for idx in ranked.into_iter().take(2) {
        if cancel.is_cancelled() {
            return None;
        }
        let cand = candidates[idx].clone();
        if let Ok((mut resolved, bytes)) = resolve_and_fetch_preview_audio(
            cfg.clone(),
            Arc::clone(http_client),
            Arc::clone(audio_probe),
            Arc::clone(registry),
            cand,
            cancel,
        )
        .await
        {
            if resolved.cover_url.is_none() {
                resolved.cover_url = original_song.cover_url.clone();
            }
            if resolved
                .album
                .as_deref()
                .is_none_or(|a| a.is_empty() || a == "NULL")
            {
                resolved.album = original_song.album.clone();
            }
            return Some((resolved, bytes));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::time::{Duration, Instant};

    use async_trait::async_trait;
    use tempfile::TempDir;

    use zusic_core::{
        build_logging_subscriber, default_config_path, AudioProbeResult, LoggingConfig,
        ProxyConfig, SourceOverrideConfig, TaskStatus,
    };
    use zusic_net::{MockTransport, TransportResponse};

    struct StubAdapter {
        meta: SourceMetadata,
        songs: Vec<SongInfo>,
        fail: bool,
        delay: Duration,
    }

    impl StubAdapter {
        fn new(
            source_id: &str,
            songs: Vec<SongInfo>,
            fail: bool,
            delay: Duration,
            supports_playlist: bool,
        ) -> Self {
            let mut meta = SourceMetadata::new(source_id, source_id);
            meta.supports_playlist = supports_playlist;
            Self {
                meta,
                songs,
                fail,
                delay,
            }
        }
    }

    #[async_trait]
    impl SourceAdapter for StubAdapter {
        fn metadata(&self) -> &SourceMetadata {
            &self.meta
        }

        async fn search(
            &self,
            _ctx: &AdapterContext,
            _keyword: &str,
            _opts: SearchOptions,
            cancel: CancellationToken,
            on_progress: Option<ProgressCallback>,
        ) -> Result<Vec<SongInfo>, AppError> {
            if let Some(ref cb) = on_progress {
                cb(&self.meta.source_id, 0, 1);
            }
            if !self.delay.is_zero() {
                tokio::select! {
                    _ = cancel.cancelled() => {
                        return Err(AppError::cancelled("Cancelled", Some(&self.meta.source_id)));
                    }
                    _ = tokio::time::sleep(self.delay) => {}
                }
            }
            if cancel.is_cancelled() {
                return Err(AppError::cancelled("Cancelled", Some(&self.meta.source_id)));
            }
            if self.fail {
                return Err(AppError::with_source(
                    ErrorCode::NetworkError,
                    "Simulated search error",
                    Some(&self.meta.source_id),
                ));
            }
            if let Some(ref cb) = on_progress {
                cb(&self.meta.source_id, 1, 1);
            }
            Ok(self.songs.clone())
        }

        fn can_handle_playlist(&self, playlist_url: &str) -> bool {
            self.meta.supports_playlist && playlist_url.contains("stub-playlist.test")
        }

        async fn parse_playlist(
            &self,
            _ctx: &AdapterContext,
            playlist_url: &str,
            _opts: RequestOverrides,
            cancel: CancellationToken,
            on_progress: Option<ProgressCallback>,
        ) -> Result<PlaylistResult, AppError> {
            if cancel.is_cancelled() {
                return Err(AppError::cancelled("Cancelled", Some(&self.meta.source_id)));
            }
            if let Some(ref cb) = on_progress {
                cb(&self.meta.source_id, 1, 1);
            }
            Ok(PlaylistResult {
                source: self.meta.source_id.clone(),
                playlist_id: "pl-123".to_string(),
                playlist_name: "Stub Playlist".to_string(),
                playlist_url: playlist_url.to_string(),
                tracks: self.songs.clone(),
                failed_count: 0,
                warnings: Vec::new(),
            })
        }
    }

    fn wait_until<F>(mut predicate: F, timeout: Duration) -> bool
    where
        F: FnMut() -> bool,
    {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if predicate() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        predicate()
    }

    fn make_valid_song(source: &str, name: &str, id: &str) -> SongInfo {
        SongInfo {
            source: Some(source.to_string()),
            song_name: Some(name.to_string()),
            singers: Some("Singer".to_string()),
            ext: Some("mp3".to_string()),
            identifier: Some(id.to_string()),
            download_url: Some(format!("https://cdn.test/{id}.mp3")),
            download_url_status: Some(AudioProbeResult {
                ok: true,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn test_config_isolation_and_explicit_path_loading() {
        let svc_isolated = ZusicAppService::new(None, None, None, None);
        assert_eq!(svc_isolated.config_path(), None);
        assert_eq!(svc_isolated.config(), AppConfig::default());
        assert_eq!(svc_isolated.list_source_metadata().len(), 8);
        assert_eq!(svc_isolated.available_source_ids().len(), 8);
        assert_eq!(svc_isolated.mainstream_five_ids(), MAINSTREAM_FIVE_IDS);
        svc_isolated.shutdown(true);

        let dir = TempDir::new().unwrap();
        let cfg_path = dir.path().join("custom_config.json");
        let custom_cfg = AppConfig {
            default_threads: 9,
            work_dir: dir.path().to_string_lossy().into_owned(),
            ..Default::default()
        };
        custom_cfg.save(Some(&cfg_path)).unwrap();

        let svc_loaded = ZusicAppService::new(None, Some(cfg_path.clone()), None, None);
        assert_eq!(svc_loaded.config_path(), Some(cfg_path));
        assert_eq!(svc_loaded.config().default_threads, 9);
        assert_ne!(svc_loaded.config_path(), Some(default_config_path()));
        svc_loaded.shutdown(true);
    }

    #[test]
    fn test_app_service_search_partial_failure_and_cancellation() {
        let tmp = TempDir::new().unwrap();
        let registry = Arc::new(SourceRegistry::new(false));
        let good_song = make_valid_song("GoodSource", "Found Song", "g1");

        registry
            .register(make_factory(
                SourceMetadata::new("GoodSource", "Good"),
                move || {
                    Arc::new(StubAdapter::new(
                        "GoodSource",
                        vec![good_song.clone()],
                        false,
                        Duration::ZERO,
                        false,
                    ))
                },
            ))
            .unwrap();
        registry
            .register(make_factory(
                SourceMetadata::new("BadSource", "Bad"),
                || {
                    Arc::new(StubAdapter::new(
                        "BadSource",
                        Vec::new(),
                        true,
                        Duration::ZERO,
                        false,
                    ))
                },
            ))
            .unwrap();
        registry
            .register(make_factory(
                SourceMetadata::new("SlowSource", "Slow"),
                || {
                    Arc::new(StubAdapter::new(
                        "SlowSource",
                        Vec::new(),
                        false,
                        Duration::from_secs(2),
                        false,
                    ))
                },
            ))
            .unwrap();

        let cfg = AppConfig {
            work_dir: tmp.path().to_string_lossy().into_owned(),
            enabled_sources: vec!["GoodSource".to_string(), "BadSource".to_string()],
            ..Default::default()
        };
        let svc = ZusicAppService::builder()
            .config(cfg)
            .registry(registry)
            .transport(Arc::new(MockTransport::new(|req| {
                Ok(TransportResponse::from_bytes(
                    200,
                    &req.url,
                    BTreeMap::new(),
                    Vec::new(),
                ))
            })))
            .build();

        // 1. Partial failure resilience
        let op_id = svc
            .start_search(SearchRequest {
                keyword: "hello".to_string(),
                sources: vec!["GoodSource".to_string(), "BadSource".to_string()],
                ..Default::default()
            })
            .unwrap();

        let bus = svc.event_bus();
        let mut events = Vec::new();
        assert!(wait_until(
            || {
                events.extend(bus.drain(100));
                events.iter().any(|e| {
                    matches!(e, AppEvent::SearchCompleted { search_id, .. } if search_id == &op_id)
                })
            },
            Duration::from_secs(5),
        ));

        let completed = events
            .iter()
            .find_map(|e| match e {
                AppEvent::SearchCompleted {
                    search_id,
                    results,
                    errors,
                    cancelled,
                    ..
                } if search_id == &op_id => Some((results, errors, *cancelled)),
                _ => None,
            })
            .unwrap();

        assert!(!completed.2);
        assert_eq!(completed.0.len(), 1);
        assert_eq!(completed.0[0].song_name.as_deref(), Some("Found Song"));
        assert!(completed.1.contains_key("BadSource"));
        assert!(events.iter().any(
            |e| matches!(e, AppEvent::SearchStarted { search_id, .. } if search_id == &op_id)
        ));
        assert!(events.iter().any(
            |e| matches!(e, AppEvent::SearchProgress { search_id, .. } if search_id == &op_id)
        ));
        assert!(events.iter().any(|e| matches!(
            e,
            AppEvent::SearchFailed { search_id, source, .. }
                if search_id == &op_id && source == "BadSource"
        )));

        // 2. Slow search cancellation
        bus.clear();
        let op2 = svc
            .start_search(SearchRequest {
                keyword: "slow".to_string(),
                sources: vec!["SlowSource".to_string()],
                ..Default::default()
            })
            .unwrap();
        std::thread::sleep(Duration::from_millis(30));
        assert!(svc.cancel_operation(&op2));

        let mut events2 = Vec::new();
        assert!(wait_until(
            || {
                events2.extend(bus.drain(100));
                events2.iter().any(|e| {
                    matches!(e, AppEvent::SearchCompleted { search_id, .. } if search_id == &op2)
                })
            },
            Duration::from_secs(5),
        ));
        let cancelled2 = events2
            .iter()
            .find_map(|e| match e {
                AppEvent::SearchCompleted {
                    search_id,
                    cancelled,
                    ..
                } if search_id == &op2 => Some(*cancelled),
                _ => None,
            })
            .unwrap();
        assert!(cancelled2);

        // 3. Empty keyword validation
        bus.clear();
        let op3 = svc
            .start_search(SearchRequest {
                keyword: "   ".to_string(),
                ..Default::default()
            })
            .unwrap();
        let mut events3 = Vec::new();
        assert!(wait_until(
            || {
                events3.extend(bus.drain(100));
                events3.iter().any(|e| {
                    matches!(e, AppEvent::SearchCompleted { search_id, .. } if search_id == &op3)
                })
            },
            Duration::from_secs(5),
        ));
        assert!(events3.iter().any(|e| matches!(
            e,
            AppEvent::SearchFailed { search_id, error_code, .. }
                if search_id == &op3 && error_code == "invalid_input"
        )));

        svc.shutdown(true);
    }

    #[test]
    fn test_app_service_playlist_redirect_cover_live_config_and_downloads() {
        let tmp = TempDir::new().unwrap();
        let cfg_path = tmp.path().join("config.json");
        let cfg = AppConfig {
            work_dir: tmp.path().join("initial").to_string_lossy().into_owned(),
            auto_supplement_tags: false,
            ..Default::default()
        };

        let transport = Arc::new(MockTransport::new(|req| {
            if req.url.contains("short.test") {
                return Ok(TransportResponse::from_bytes(
                    200,
                    "https://stub-playlist.test/list/123",
                    BTreeMap::new(),
                    Vec::new(),
                ));
            }
            if req.url.contains("cover.test/art.png") {
                let mut headers = BTreeMap::new();
                headers.insert("Content-Type".to_string(), "image/png".to_string());
                return Ok(TransportResponse::from_bytes(
                    200,
                    &req.url,
                    headers,
                    b"\x89PNG\r\n\x1a\nPNGDATA".to_vec(),
                ));
            }
            Ok(TransportResponse::from_bytes(
                404,
                &req.url,
                BTreeMap::new(),
                Vec::new(),
            ))
        }));

        let registry = Arc::new(SourceRegistry::new(false));
        let track = make_valid_song("StubSource", "PL Track", "p1");
        let mut stub_meta = SourceMetadata::new("StubSource", "Stub");
        stub_meta.supports_playlist = true;
        registry
            .register(make_factory(stub_meta, move || {
                Arc::new(StubAdapter::new(
                    "StubSource",
                    vec![track.clone()],
                    false,
                    Duration::ZERO,
                    true,
                ))
            }))
            .unwrap();

        let svc = ZusicAppService::builder()
            .config(cfg)
            .config_path(cfg_path.clone())
            .transport(Arc::clone(&transport) as Arc<dyn HttpTransport>)
            .registry(registry)
            .build();

        // 1. Normalizes missing scheme and resolves redirect once
        let res = svc
            .parse_playlist("  short.test/abc  ", None, None)
            .unwrap();
        assert_eq!(res.source, "StubSource");
        assert_eq!(res.playlist_id, "pl-123");
        assert_eq!(res.tracks.len(), 1);
        let redirect_calls = transport
            .recorded_requests()
            .into_iter()
            .filter(|r| r.url.contains("short.test"))
            .count();
        assert_eq!(redirect_calls, 1);

        // 2. Unsupported URL returns ErrorCode::UnsupportedUrl
        let err = svc
            .parse_playlist("https://unknown-platform.test/list/1", None, None)
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::UnsupportedUrl);

        // 3. Async playlist parse emits events
        let bus = svc.event_bus();
        bus.clear();
        let req_id = svc
            .start_playlist_parse("https://stub-playlist.test/list/123")
            .unwrap();
        let mut pl_events = Vec::new();
        assert!(wait_until(
            || {
                pl_events.extend(bus.drain(100));
                pl_events.iter().any(|e| {
                    matches!(e, AppEvent::PlaylistCompleted { request_id, .. } if request_id == &req_id)
                })
            },
            Duration::from_secs(5),
        ));
        assert!(pl_events.iter().any(
            |e| matches!(e, AppEvent::PlaylistStarted { request_id, .. } if request_id == &req_id)
        ));
        assert!(pl_events.iter().any(
            |e| matches!(e, AppEvent::PlaylistProgress { request_id, .. } if request_id == &req_id)
        ));

        // 4. Cover fetch routes via HttpClient with song headers & async CoverFetched event
        let mut cover_headers = BTreeMap::new();
        cover_headers.insert("X-Cover".to_string(), "yes".to_string());
        let cover_song = SongInfo {
            source: Some("StubSource".to_string()),
            default_download_headers: cover_headers,
            ..Default::default()
        };
        let cover_bytes = svc
            .fetch_cover_bytes("https://cover.test/art.png", Some(&cover_song), None)
            .unwrap();
        assert_eq!(cover_bytes, b"\x89PNG\r\n\x1a\nPNGDATA");
        assert!(transport.recorded_requests().iter().any(|r| {
            r.url.contains("cover.test/art.png")
                && r.headers.get("X-Cover").map(String::as_str) == Some("yes")
        }));

        bus.clear();
        let _cover_op =
            svc.start_cover_fetch("cov1", "https://cover.test/art.png", Some(cover_song));
        let mut cover_events = Vec::new();
        assert!(wait_until(
            || {
                cover_events.extend(bus.drain(100));
                cover_events
                    .iter()
                    .any(|e| matches!(e, AppEvent::CoverFetched { identifier, .. } if identifier == "cov1"))
            },
            Duration::from_secs(5),
        ));
        let fetched = cover_events
            .iter()
            .find_map(|e| match e {
                AppEvent::CoverFetched {
                    identifier,
                    image_bytes,
                    mime_type,
                    error,
                    ..
                } if identifier == "cov1" => Some((image_bytes, mime_type, error)),
                _ => None,
            })
            .unwrap();
        assert_eq!(fetched.0.as_slice(), b"\x89PNG\r\n\x1a\nPNGDATA");
        assert_eq!(fetched.1, "image/png");
        assert!(fetched.2.is_none());

        // 5. Live config update + persistence
        let updated_dir = tmp.path().join("updated_out");
        let mut overrides = BTreeMap::new();
        let mut ov_headers = BTreeMap::new();
        ov_headers.insert("X-New".to_string(), "1".to_string());
        overrides.insert(
            "StubSource".to_string(),
            SourceOverrideConfig {
                headers: ov_headers,
                ..Default::default()
            },
        );
        let updated_cfg = AppConfig {
            work_dir: updated_dir.to_string_lossy().into_owned(),
            default_threads: 7,
            auto_supplement_tags: false,
            proxy: ProxyConfig {
                http: "http://127.0.0.1:8888".to_string(),
                ..Default::default()
            },
            source_overrides: overrides,
            ..Default::default()
        };
        svc.update_config(updated_cfg, true).unwrap();
        assert!(cfg_path.exists());
        let reloaded = AppConfig::load(Some(&cfg_path));
        assert_eq!(reloaded.default_threads, 7);
        assert_eq!(svc.http_client().config().default_threads, 7);
        assert_eq!(
            svc.download_manager().config().work_dir,
            updated_dir.to_string_lossy()
        );

        // 6. Download delegation via ZusicAppService
        let dl_song = SongInfo {
            source: Some("StubSource".to_string()),
            song_name: Some("Preloaded".to_string()),
            ext: Some("mp3".to_string()),
            identifier: Some("pre1".to_string()),
            downloaded_contents: Some(b"PRELOADED_DATA".to_vec()),
            ..Default::default()
        };
        let dl_tasks = svc.enqueue_downloads(&[dl_song], "pl").unwrap();
        assert_eq!(dl_tasks.len(), 1);
        assert!(wait_until(
            || svc.list_download_tasks()[0].status == TaskStatus::Completed,
            Duration::from_secs(5),
        ));
        let out_path = PathBuf::from(svc.list_download_tasks()[0].output_path.as_ref().unwrap());
        assert_eq!(
            out_path
                .parent()
                .and_then(|p| p.parent())
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str()),
            Some("StubSource")
        );
        assert_eq!(svc.clear_completed_downloads(false), 1);

        svc.shutdown(true);
    }

    #[test]
    fn test_logs_and_sync_shutdown_blocks_subsequent_ops() {
        let log_dir = TempDir::new().unwrap();
        let logging_cfg = LoggingConfig {
            log_dir: Some(log_dir.path().to_path_buf()),
            enable_file: false,
            enable_stream: false,
            ..Default::default()
        };
        let (sub, log_handle) = build_logging_subscriber(&logging_cfg, None).unwrap();
        let svc = ZusicAppService::new(None, None, None, Some(log_handle.ring));

        tracing::subscriber::with_default(sub, || {
            tracing::info!("Service initialized test message");
        });

        let logs = svc.get_logs();
        assert!(logs
            .iter()
            .any(|l| l.message.contains("Service initialized test message")));
        let evs = svc.event_bus().drain(50);
        assert!(evs.iter().any(|e| matches!(
            e,
            AppEvent::Log { message, .. } if message.contains("Service initialized test message")
        )));

        svc.shutdown(true);
        let err = svc.start_search(SearchRequest::default()).unwrap_err();
        assert_eq!(err.code, ErrorCode::Cancelled);
        let err2 = svc.start_playlist_parse("https://example.com").unwrap_err();
        assert_eq!(err2.code, ErrorCode::Cancelled);
        let err3 = svc.enqueue_downloads(&[], "").unwrap_err();
        assert_eq!(err3.code, ErrorCode::Cancelled);
    }

    #[tokio::test]
    async fn test_shutdown_and_drop_inside_tokio_runtime_does_not_panic() {
        let svc = ZusicAppService::new(None, None, None, None);
        let res = svc
            .search_async(
                SearchRequest {
                    keyword: "   ".to_string(),
                    ..Default::default()
                },
                CancellationToken::new(),
            )
            .await;
        assert_eq!(res.unwrap_err().code, ErrorCode::InvalidInput);
        svc.shutdown(true);
        drop(svc);
    }

    #[test]
    fn test_additional_service_delegation_and_cancel_all() {
        let tmp = TempDir::new().unwrap();
        let registry = Arc::new(SourceRegistry::new(false));
        let song_a = make_valid_song("SourceA", "Track A", "a1");
        let song_b = make_valid_song("SourceB", "Track B", "b1");

        let cfg = AppConfig {
            work_dir: tmp.path().to_string_lossy().into_owned(),
            enabled_sources: vec!["SourceA".to_string(), "SourceB".to_string()],
            source_overrides: {
                let mut map = BTreeMap::new();
                map.insert(
                    "SourceB".to_string(),
                    SourceOverrideConfig {
                        enabled: false,
                        ..Default::default()
                    },
                );
                map
            },
            auto_supplement_tags: false,
            ..Default::default()
        };

        let svc = ZusicAppService::builder()
            .config(cfg)
            .registry(registry)
            .transport(Arc::new(MockTransport::new(|req| {
                Ok(TransportResponse::from_bytes(
                    500,
                    &req.url,
                    BTreeMap::new(),
                    Vec::new(),
                ))
            })))
            .build();

        svc.register_adapter_fn(SourceMetadata::new("SourceA", "A"), move || {
            Arc::new(StubAdapter::new(
                "SourceA",
                vec![song_a.clone()],
                false,
                Duration::ZERO,
                false,
            ))
        })
        .unwrap();
        svc.register_adapter_fn(SourceMetadata::new("SourceB", "B"), move || {
            Arc::new(StubAdapter::new(
                "SourceB",
                vec![song_b.clone()],
                false,
                Duration::ZERO,
                false,
            ))
        })
        .unwrap();
        svc.register_adapter_fn(SourceMetadata::new("SlowC", "C"), || {
            Arc::new(StubAdapter::new(
                "SlowC",
                Vec::new(),
                false,
                Duration::from_secs(2),
                false,
            ))
        })
        .unwrap();

        // SourceB disabled via source_overrides -> only SourceA searched
        let sync_res = svc
            .search_sync(SearchRequest {
                keyword: "test".to_string(),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(sync_res.len(), 1);
        assert_eq!(sync_res[0].identifier.as_deref(), Some("a1"));

        // cancel_all_operations cancels pending ops
        let op = svc
            .start_search(SearchRequest {
                keyword: "slow".to_string(),
                sources: vec!["SlowC".to_string()],
                ..Default::default()
            })
            .unwrap();
        std::thread::sleep(Duration::from_millis(20));
        assert!(svc.cancel_all_operations() >= 1);
        assert!(!svc.cancel_operation("nonexistent"));

        let bus = svc.event_bus();
        let mut search_evs = Vec::new();
        assert!(wait_until(
            || {
                search_evs.extend(bus.drain(100));
                search_evs.iter().any(|e| matches!(
                    e,
                    AppEvent::SearchCompleted { search_id, cancelled: true, .. } if search_id == &op
                ))
            },
            Duration::from_secs(5),
        ));

        // Cover fetch failure emits CoverFetched with error: Some(...)
        bus.clear();
        let _cov_op = svc.start_cover_fetch("badcov", "https://cover.test/500.png", None);
        let mut cov_evs = Vec::new();
        assert!(wait_until(
            || {
                cov_evs.extend(bus.drain(100));
                cov_evs.iter().any(|e| matches!(
                    e,
                    AppEvent::CoverFetched { identifier, error: Some(_), .. } if identifier == "badcov"
                ))
            },
            Duration::from_secs(5),
        ));

        // Failed download + retry_failed_downloads + get_download_task + cancel_all_downloads
        let failing_song = make_valid_song("SourceA", "FailTrack", "f1");
        let tasks = svc.enqueue_downloads(&[failing_song], "failctx").unwrap();
        assert_eq!(tasks.len(), 1);
        let tid = tasks[0].task_id.clone();
        assert!(svc.get_download_task(&tid).is_some());
        assert!(wait_until(
            || svc
                .get_download_task(&tid)
                .is_some_and(|t| t.status == TaskStatus::Failed),
            Duration::from_secs(5),
        ));
        let retried = svc.retry_failed_downloads();
        assert_eq!(retried.len(), 1);
        let _ = svc.cancel_download(&tid);
        let _ = svc.cancel_all_downloads();

        svc.shutdown(true);
    }

    #[test]
    fn test_env_search_exe_dir_decoupled_from_system_path() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = ZusicAppService::builder()
            .config(AppConfig {
                work_dir: tmp.path().to_string_lossy().into_owned(),
                ..Default::default()
            })
            .tools_dir(tmp.path().join("tools"))
            .env_search_exe_dir(true)
            .env_search_system_path(false)
            .env_verify_exec(false)
            .build();

        assert!(svc.env_search_exe_dir);
        assert!(!svc.env_search_system_path);

        let report = svc.check_environment_sync();
        assert!(!report.items.is_empty());
        svc.shutdown(true);
    }

    #[test]
    fn test_cover_fetch_single_flight_dedup_and_size_limit() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use zusic_net::{TransportRequest, TransportResponse};

        struct SlowCoverTransport {
            hits: Arc<AtomicUsize>,
        }

        #[async_trait::async_trait]
        impl HttpTransport for SlowCoverTransport {
            async fn send(
                &self,
                req: TransportRequest,
                _cancel: CancellationToken,
            ) -> Result<TransportResponse, AppError> {
                self.hits.fetch_add(1, Ordering::SeqCst);
                if req.url.contains("dedup.png") {
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    let mut headers = BTreeMap::new();
                    headers.insert("content-type".to_string(), "image/png".to_string());
                    return Ok(TransportResponse::from_bytes(
                        200,
                        &req.url,
                        headers,
                        vec![0x89, b'P', b'N', b'G', 1, 2, 3, 4],
                    ));
                }
                if req.url.contains("huge-header.png") {
                    let mut headers = BTreeMap::new();
                    headers.insert(
                        "content-length".to_string(),
                        (MAX_COVER_BYTES + 1024).to_string(),
                    );
                    headers.insert("content-type".to_string(), "image/png".to_string());
                    return Ok(TransportResponse::from_bytes(
                        200,
                        &req.url,
                        headers,
                        vec![1, 2, 3],
                    ));
                }
                if req.url.contains("huge-stream.png") {
                    let mut headers = BTreeMap::new();
                    headers.insert("content-type".to_string(), "image/png".to_string());
                    return Ok(TransportResponse::from_bytes(
                        200,
                        &req.url,
                        headers,
                        vec![0xAB; MAX_COVER_BYTES + 64],
                    ));
                }
                Ok(TransportResponse::from_bytes(
                    404,
                    &req.url,
                    BTreeMap::new(),
                    Vec::new(),
                ))
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let transport = Arc::new(SlowCoverTransport {
            hits: Arc::clone(&hits),
        });
        let svc = ZusicAppService::builder()
            .config(AppConfig {
                work_dir: tmp.path().to_string_lossy().into_owned(),
                max_retries: 1,
                ..Default::default()
            })
            .transport(transport)
            .build();

        let bus = svc.event_bus();
        bus.clear();

        // 1. Concurrent cover requests for the same URL coalesce into a single HTTP request
        //    and fan out CoverFetched to both waiting track identifiers.
        let _op1 = svc.start_cover_fetch("track-1", "https://img.test/dedup.png", None);
        let _op2 = svc.start_cover_fetch("track-2", "https://img.test/dedup.png", None);

        let mut evs = Vec::new();
        assert!(wait_until(
            || {
                evs.extend(bus.drain(100));
                let got_1 = evs.iter().any(|e| {
                    matches!(
                        e,
                        AppEvent::CoverFetched { identifier, error: None, image_bytes, .. }
                            if identifier == "track-1" && !image_bytes.is_empty()
                    )
                });
                let got_2 = evs.iter().any(|e| {
                    matches!(
                        e,
                        AppEvent::CoverFetched { identifier, error: None, image_bytes, .. }
                            if identifier == "track-2" && !image_bytes.is_empty()
                    )
                });
                got_1 && got_2
            },
            Duration::from_secs(5),
        ));
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "Single-flight dedup must issue exactly one HTTP request for duplicate cover URLs"
        );

        // 2. Oversized Content-Length header is rejected cleanly.
        let err_hdr = svc
            .fetch_cover_bytes("https://img.test/huge-header.png", None, None)
            .expect_err("Expected Content-Length over MAX_COVER_BYTES to fail");
        assert_eq!(err_hdr.code, ErrorCode::NetworkError);
        assert!(err_hdr.message.contains("exceeds limit"));

        // 3. Oversized streaming body without Content-Length is rejected cleanly.
        let err_stream = svc
            .fetch_cover_bytes("https://img.test/huge-stream.png", None, None)
            .expect_err("Expected streamed body over MAX_COVER_BYTES to fail");
        assert_eq!(err_stream.code, ErrorCode::NetworkError);
        assert!(err_stream.message.contains("exceeds limit"));

        svc.shutdown(true);
    }

    #[test]
    fn test_run_on_service_runtime_reentrancy_guards() {
        let tmp = tempfile::tempdir().unwrap();
        let svc = Arc::new(
            ZusicAppService::builder()
                .config(AppConfig {
                    work_dir: tmp.path().to_string_lossy().into_owned(),
                    max_retries: 1,
                    ..Default::default()
                })
                .transport(Arc::new(MockTransport::new(|req| {
                    let mut headers = BTreeMap::new();
                    headers.insert("content-type".to_string(), "image/png".to_string());
                    Ok(TransportResponse::from_bytes(
                        200,
                        &req.url,
                        headers,
                        vec![1, 2, 3, 4],
                    ))
                })))
                .build(),
        );

        // 1. Multi-thread Tokio runtime uses block_in_place and completes without deadlocking.
        let mt_rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let svc_mt = Arc::clone(&svc);
        let bytes = mt_rt
            .block_on(
                async move { svc_mt.fetch_cover_bytes("https://img.test/mt.png", None, None) },
            )
            .expect("Multi-thread runtime re-entry should succeed via block_in_place");
        assert_eq!(bytes, vec![1, 2, 3, 4]);

        // 2. Current-thread Tokio runtime returns an explicit InvalidInput error instead of deadlocking.
        let ct_rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let svc_ct = Arc::clone(&svc);
        let err = ct_rt
            .block_on(
                async move { svc_ct.fetch_cover_bytes("https://img.test/ct.png", None, None) },
            )
            .expect_err("Current-thread runtime re-entry must fail fast instead of deadlocking");
        assert_eq!(err.code, ErrorCode::InvalidInput);

        svc.shutdown(true);
    }

    #[test]
    fn test_service_download_history_persists_across_restart_and_clear() {
        let tmp = tempfile::tempdir().unwrap();
        let history_path = tmp.path().join("history.json");

        let song = make_valid_song("SourceHist", "Persisted Song", "hist-1");
        let transport = Arc::new(MockTransport::new(|req| {
            let mut headers = BTreeMap::new();
            headers.insert("content-type".to_string(), "audio/mpeg".to_string());
            headers.insert("content-length".to_string(), "12".to_string());
            Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                headers,
                b"ID3MOCKAUDIO".to_vec(),
            ))
        }));

        let svc1 = ZusicAppService::builder()
            .config(AppConfig {
                work_dir: tmp.path().join("out").to_string_lossy().into_owned(),
                auto_supplement_tags: false,
                ..Default::default()
            })
            .history_path(&history_path)
            .transport(transport)
            .build();

        assert!(!svc1.is_song_downloaded(&song));
        let tasks = svc1
            .enqueue_downloads(std::slice::from_ref(&song), "hist")
            .unwrap();
        let tid = tasks[0].task_id.clone();
        assert!(wait_until(
            || svc1
                .get_download_task(&tid)
                .is_some_and(|t| t.status == TaskStatus::Completed),
            Duration::from_secs(5),
        ));
        assert!(svc1.is_song_downloaded(&song));
        assert_eq!(svc1.list_download_history().len(), 1);
        assert!(history_path.exists());
        svc1.shutdown(true);

        // New service instance pointing at the same history.json restores entries on startup.
        let svc2 = ZusicAppService::builder()
            .config(AppConfig {
                work_dir: tmp.path().join("out").to_string_lossy().into_owned(),
                auto_supplement_tags: false,
                ..Default::default()
            })
            .history_path(&history_path)
            .build();
        assert!(svc2.is_song_downloaded(&song));
        assert_eq!(svc2.list_download_history().len(), 1);
        assert_eq!(svc2.list_download_history()[0].song_name, "Persisted Song");

        svc2.clear_download_history().unwrap();
        assert!(!svc2.is_song_downloaded(&song));
        assert!(svc2.list_download_history().is_empty());
        svc2.shutdown(true);

        // Reloading after clear confirms empty state persisted to disk.
        let reloaded = DownloadHistoryStore::load(Some(&history_path));
        assert!(reloaded.is_empty());
    }

    #[test]
    fn test_service_download_history_concurrent_completions_serialize_safely() {
        let tmp = tempfile::tempdir().unwrap();
        let history_path = tmp.path().join("history.json");

        let songs: Vec<SongInfo> = (0..6)
            .map(|idx| {
                make_valid_song(
                    "SourceConc",
                    &format!("Concurrent Song {idx}"),
                    &format!("conc-{idx}"),
                )
            })
            .collect();
        let transport = Arc::new(MockTransport::new(|req| {
            let mut headers = BTreeMap::new();
            headers.insert("content-type".to_string(), "audio/mpeg".to_string());
            headers.insert("content-length".to_string(), "12".to_string());
            Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                headers,
                b"ID3MOCKAUDIO".to_vec(),
            ))
        }));

        let svc = ZusicAppService::builder()
            .config(AppConfig {
                work_dir: tmp.path().join("out").to_string_lossy().into_owned(),
                default_threads: 6,
                auto_supplement_tags: false,
                ..Default::default()
            })
            .history_path(&history_path)
            .transport(transport)
            .build();

        let tasks = svc.enqueue_downloads(&songs, "conc").unwrap();
        let tids: Vec<String> = tasks.into_iter().map(|t| t.task_id).collect();
        assert!(wait_until(
            || tids.iter().all(|tid| svc
                .get_download_task(tid)
                .is_some_and(|t| t.status == TaskStatus::Completed)),
            Duration::from_secs(10),
        ));

        // By the moment every task reports Completed, all 6 entries must already be persisted to disk.
        assert!(history_path.exists());
        let on_disk = DownloadHistoryStore::load(Some(&history_path));
        assert_eq!(on_disk.entries().len(), songs.len());
        for song in &songs {
            assert!(on_disk.contains_song(song));
        }

        svc.shutdown(true);
    }

    #[test]
    fn test_service_resolve_playable_sync_delegates_and_honors_quality_pref() {
        struct PlayableStubAdapter {
            meta: SourceMetadata,
        }

        #[async_trait::async_trait]
        impl SourceAdapter for PlayableStubAdapter {
            fn metadata(&self) -> &SourceMetadata {
                &self.meta
            }

            async fn search(
                &self,
                _ctx: &AdapterContext,
                _keyword: &str,
                _opts: SearchOptions,
                _cancel: CancellationToken,
                _on_progress: Option<ProgressCallback>,
            ) -> Result<Vec<SongInfo>, AppError> {
                Ok(Vec::new())
            }

            async fn resolve_playable(
                &self,
                _ctx: &AdapterContext,
                song: &SongInfo,
                quality: QualityPreference,
                _request_overrides: Option<&RequestOverrides>,
                _cancel: CancellationToken,
            ) -> Result<SongInfo, AppError> {
                let mut out = song.clone();
                out.download_url = Some(format!(
                    "https://cdn.test/{}/{}.mp3",
                    song.identifier.as_deref().unwrap_or("id"),
                    quality.as_str()
                ));
                Ok(out)
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let registry = Arc::new(SourceRegistry::new(false));
        let meta = SourceMetadata::new("PlayStub", "Play Stub");
        registry
            .register(make_factory(meta.clone(), move || {
                Arc::new(PlayableStubAdapter { meta: meta.clone() })
            }))
            .unwrap();

        let svc = ZusicAppService::builder()
            .config(AppConfig {
                work_dir: tmp.path().to_string_lossy().into_owned(),
                quality_preference: QualityPreference::Standard,
                ..Default::default()
            })
            .registry(registry)
            .build();

        let song = SongInfo {
            source: Some("PlayStub".to_string()),
            identifier: Some("s99".to_string()),
            song_name: Some("Demo".to_string()),
            ..Default::default()
        };

        // Uses AppConfig::quality_preference when quality arg is None.
        let r_default = svc.resolve_playable_sync(&song, None, None).unwrap();
        assert_eq!(
            r_default.download_url.as_deref(),
            Some("https://cdn.test/s99/standard.mp3")
        );

        // Explicit quality overrides config default.
        let r_high = svc
            .resolve_playable_sync(&song, Some(QualityPreference::High320k), None)
            .unwrap();
        assert_eq!(
            r_high.download_url.as_deref(),
            Some("https://cdn.test/s99/high_320k.mp3")
        );

        svc.shutdown(true);
    }

    fn make_valid_pcm_wav_bytes(sample_rate: u32, duration_ms: u32) -> Vec<u8> {
        let num_channels: u16 = 1;
        let bits_per_sample: u16 = 16;
        let num_samples = (sample_rate as u64 * duration_ms as u64 / 1000).max(16) as u32;
        let data_size = num_samples * num_channels as u32 * (bits_per_sample as u32 / 8);
        let chunk_size = 36 + data_size;
        let byte_rate = sample_rate * num_channels as u32 * (bits_per_sample as u32 / 8);
        let block_align = num_channels * (bits_per_sample / 8);

        let mut buf = Vec::with_capacity(44 + data_size as usize);
        buf.extend_from_slice(b"RIFF");
        buf.extend_from_slice(&chunk_size.to_le_bytes());
        buf.extend_from_slice(b"WAVE");
        buf.extend_from_slice(b"fmt ");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes()); // PCM
        buf.extend_from_slice(&num_channels.to_le_bytes());
        buf.extend_from_slice(&sample_rate.to_le_bytes());
        buf.extend_from_slice(&byte_rate.to_le_bytes());
        buf.extend_from_slice(&block_align.to_le_bytes());
        buf.extend_from_slice(&bits_per_sample.to_le_bytes());
        buf.extend_from_slice(b"data");
        buf.extend_from_slice(&data_size.to_le_bytes());
        buf.resize(44 + data_size as usize, 0u8);
        buf
    }

    #[test]
    fn test_preview_player_decodes_real_wav_controls_and_refreshes_expired_url() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use zusic_core::PlaybackStatus;
        use zusic_net::{MockTransport, TransportResponse};

        struct RefreshStubAdapter {
            meta: SourceMetadata,
            refresh_calls: Arc<AtomicUsize>,
        }

        #[async_trait::async_trait]
        impl SourceAdapter for RefreshStubAdapter {
            fn metadata(&self) -> &SourceMetadata {
                &self.meta
            }

            async fn search(
                &self,
                _ctx: &AdapterContext,
                _keyword: &str,
                _opts: SearchOptions,
                _cancel: CancellationToken,
                _on_progress: Option<ProgressCallback>,
            ) -> Result<Vec<SongInfo>, AppError> {
                Ok(Vec::new())
            }

            async fn resolve_playable(
                &self,
                _ctx: &AdapterContext,
                song: &SongInfo,
                _quality: QualityPreference,
                _request_overrides: Option<&RequestOverrides>,
                _cancel: CancellationToken,
            ) -> Result<SongInfo, AppError> {
                self.refresh_calls.fetch_add(1, Ordering::SeqCst);
                let mut fresh = song.clone();
                fresh.download_url = Some("https://cdn.test/fresh.wav".to_string());
                fresh.ext = Some("wav".to_string());
                Ok(fresh)
            }
        }

        // Use a 30-second PCM WAV so slow CI VMs never finish playback mid-assertion.
        let wav_bytes = make_valid_pcm_wav_bytes(8000, 30_000);
        let wav_clone = wav_bytes.clone();
        let transport = Arc::new(MockTransport::new(move |req| {
            if req.url.contains("expired.wav") {
                return Ok(TransportResponse::from_bytes(
                    403,
                    &req.url,
                    BTreeMap::new(),
                    b"expired".to_vec(),
                ));
            }
            if req.url.contains("fresh.wav") {
                let mut h = BTreeMap::new();
                h.insert("Content-Type".to_string(), "audio/wav".to_string());
                return Ok(TransportResponse::from_bytes(
                    200,
                    &req.url,
                    h,
                    wav_clone.clone(),
                ));
            }
            Ok(TransportResponse::from_bytes(
                404,
                &req.url,
                BTreeMap::new(),
                Vec::new(),
            ))
        }));

        let refresh_calls = Arc::new(AtomicUsize::new(0));
        let rc_clone = Arc::clone(&refresh_calls);
        let registry = Arc::new(SourceRegistry::new(false));
        let meta = SourceMetadata::new("RefreshStub", "Refresh Stub");
        registry
            .register(make_factory(meta.clone(), move || {
                Arc::new(RefreshStubAdapter {
                    meta: meta.clone(),
                    refresh_calls: Arc::clone(&rc_clone),
                })
            }))
            .unwrap();

        let tmp = tempfile::tempdir().unwrap();
        let svc = ZusicAppService::builder()
            .config(AppConfig {
                work_dir: tmp.path().to_string_lossy().into_owned(),
                ..Default::default()
            })
            .transport(transport)
            .registry(registry)
            .mock_audio_player(true)
            .build();

        let song = SongInfo {
            source: Some("RefreshStub".to_string()),
            identifier: Some("track-1".to_string()),
            song_name: Some("Test Tone".to_string()),
            singers: Some("Synth".to_string()),
            ext: Some("wav".to_string()),
            download_url: Some("https://cdn.test/expired.wav".to_string()),
            ..Default::default()
        };

        svc.start_preview_play(song).unwrap();

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if svc.playback_snapshot().status == PlaybackStatus::Playing {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }

        let playing = svc.playback_snapshot();
        assert_eq!(playing.status, PlaybackStatus::Playing);
        assert_eq!(refresh_calls.load(Ordering::SeqCst), 1);
        assert!(playing.can_seek);
        assert!(playing.duration_ms.unwrap_or(0) >= 29_500);

        let sought = svc.preview_seek(5_000);
        assert_eq!(sought.position_ms, 5_000);

        let paused = svc.preview_pause();
        assert_eq!(paused.status, PlaybackStatus::Paused);
        let resumed = svc.preview_resume();
        assert_eq!(resumed.status, PlaybackStatus::Playing);

        let vol = svc.preview_set_volume(0.5);
        assert!((vol.volume - 0.5).abs() < 1e-4);
        let muted = svc.preview_toggle_mute();
        assert!(muted.muted);

        // Local file preview works directly without network calls.
        let local_wav = tmp.path().join("local_preview.wav");
        std::fs::write(&local_wav, &wav_bytes).unwrap();
        let local_song = SongInfo {
            source: Some("RefreshStub".to_string()),
            identifier: Some("local-1".to_string()),
            song_name: Some("Local Song".to_string()),
            ext: Some("wav".to_string()),
            ..Default::default()
        };
        svc.start_preview_file(local_song, local_wav).unwrap();
        let deadline2 = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline2 {
            let snap = svc.playback_snapshot();
            if snap.status == PlaybackStatus::Playing
                && snap.song.as_ref().and_then(|s| s.identifier.as_deref()) == Some("local-1")
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(svc.playback_snapshot().status, PlaybackStatus::Playing);

        // HLS m3u8 preview fails cleanly with friendly error and non-active state.
        let hls_song = SongInfo {
            source: Some("RefreshStub".to_string()),
            identifier: Some("hls-1".to_string()),
            song_name: Some("HLS Track".to_string()),
            ext: Some("m3u8".to_string()),
            download_url: Some("https://cdn.test/stream.m3u8".to_string()),
            ..Default::default()
        };
        // No refresh adapter returns wav for m3u8 here; stop & close test first
        let closed = svc.preview_close();
        assert_eq!(closed.status, PlaybackStatus::Idle);
        assert!(closed.song.is_none());

        let _ = hls_song;
        svc.shutdown(true);
    }

    #[test]
    fn test_preview_rejects_hls_stream_with_friendly_error() {
        use zusic_core::PlaybackStatus;
        use zusic_net::{MockTransport, TransportResponse};

        let transport = Arc::new(MockTransport::new(|req| {
            Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                BTreeMap::new(),
                b"#EXTM3U\n#EXT-X-VERSION:3\n".to_vec(),
            ))
        }));
        let registry = Arc::new(SourceRegistry::new(false));
        let tmp = tempfile::tempdir().unwrap();
        let svc = ZusicAppService::builder()
            .config(AppConfig {
                work_dir: tmp.path().to_string_lossy().into_owned(),
                ..Default::default()
            })
            .transport(transport)
            .registry(registry)
            .mock_audio_player(true)
            .build();

        let hls_song = SongInfo {
            source: Some("UnknownStub".to_string()),
            identifier: Some("hls-1".to_string()),
            song_name: Some("HLS Stream".to_string()),
            ext: Some("m3u8".to_string()),
            download_url: Some("https://cdn.test/live.m3u8".to_string()),
            ..Default::default()
        };
        svc.start_preview_play(hls_song).unwrap();

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if svc.playback_snapshot().status == PlaybackStatus::Error {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        let snap = svc.playback_snapshot();
        assert_eq!(snap.status, PlaybackStatus::Error);
        assert!(!snap.status.is_active());
        assert!(snap.error.as_deref().unwrap_or("").contains("HLS (m3u8)"));

        svc.shutdown(true);
    }

    #[test]
    fn test_phase_b_local_file_preview_streams_directly_without_ram_limit() {
        use zusic_core::PlaybackStatus;

        let wav = make_valid_pcm_wav_bytes(8_000, 30_000);
        let tmp = tempfile::tempdir().unwrap();
        let wav_path = tmp.path().join("local_stream.wav");
        std::fs::write(&wav_path, &wav).unwrap();

        let svc = ZusicAppService::builder()
            .config(AppConfig {
                work_dir: tmp.path().to_string_lossy().into_owned(),
                ..Default::default()
            })
            .mock_audio_player(true)
            .build();

        let song = SongInfo {
            source: Some("Local".to_string()),
            identifier: Some("local-wav-1".to_string()),
            song_name: Some("Local Streamed Track".to_string()),
            ..Default::default()
        };
        svc.start_preview_file(song, wav_path).unwrap();

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if svc.playback_snapshot().status == PlaybackStatus::Playing {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        let snap = svc.playback_snapshot();
        assert_eq!(snap.status, PlaybackStatus::Playing);
        assert!(
            snap.duration_ms.unwrap_or(0) >= 29_000,
            "expected ~30s probed duration from streamed local WAV, got {:?}",
            snap.duration_ms
        );

        svc.shutdown(true);
    }

    #[test]
    fn test_preview_320k_cap_local_playlists_search_history_and_spectrum() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use zusic_core::PlaybackStatus;

        struct DowngradeSpyAdapter {
            meta: SourceMetadata,
            requested_qualities: Arc<Mutex<Vec<QualityPreference>>>,
            calls: Arc<AtomicUsize>,
        }

        #[async_trait::async_trait]
        impl SourceAdapter for DowngradeSpyAdapter {
            fn metadata(&self) -> &SourceMetadata {
                &self.meta
            }

            async fn search(
                &self,
                _ctx: &AdapterContext,
                _keyword: &str,
                _opts: SearchOptions,
                _cancel: CancellationToken,
                _on_progress: Option<ProgressCallback>,
            ) -> Result<Vec<SongInfo>, AppError> {
                Ok(Vec::new())
            }

            async fn resolve_playable(
                &self,
                _ctx: &AdapterContext,
                song: &SongInfo,
                quality: QualityPreference,
                _request_overrides: Option<&RequestOverrides>,
                _cancel: CancellationToken,
            ) -> Result<SongInfo, AppError> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                self.requested_qualities
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(quality);
                let mut out = song.clone();
                out.download_url = Some("https://cdn.test/preview_320k.wav".to_string());
                out.ext = Some("mp3".to_string());
                out.file_size_bytes = Some(4_200_000);
                Ok(out)
            }
        }

        let wav = make_valid_pcm_wav_bytes(8_000, 30_000);
        let wav_clone = wav.clone();
        let transport = Arc::new(MockTransport::new(move |req| {
            if req.url.contains("preview_320k.wav") {
                return Ok(TransportResponse::from_bytes(
                    200,
                    &req.url,
                    BTreeMap::new(),
                    wav_clone.clone(),
                ));
            }
            Ok(TransportResponse::from_bytes(
                500,
                &req.url,
                BTreeMap::new(),
                Vec::new(),
            ))
        }));

        let requested = Arc::new(Mutex::new(Vec::<QualityPreference>::new()));
        let req_clone = Arc::clone(&requested);
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = Arc::clone(&calls);
        let registry = Arc::new(SourceRegistry::new(false));
        let meta = SourceMetadata::new("SpySource", "Spy Source");
        registry
            .register(make_factory(meta.clone(), move || {
                Arc::new(DowngradeSpyAdapter {
                    meta: meta.clone(),
                    requested_qualities: Arc::clone(&req_clone),
                    calls: Arc::clone(&calls_clone),
                })
            }))
            .unwrap();

        let tmp = tempfile::tempdir().unwrap();
        let cfg_path = tmp.path().join("config.json");
        let svc = ZusicAppService::builder()
            .config_path(&cfg_path)
            .config(AppConfig {
                work_dir: tmp.path().join("out").to_string_lossy().into_owned(),
                quality_preference: QualityPreference::LosslessFirst,
                ..Default::default()
            })
            .transport(transport)
            .registry(registry)
            .mock_audio_player(true)
            .build();

        // 0. Default config uses the 3 core sources (Netease, QQ, Kuwo) and Standard preview quality.
        let def_cfg = AppConfig::default();
        assert_eq!(
            def_cfg.enabled_sources,
            vec![
                "NeteaseMusicClient".to_string(),
                "QQMusicClient".to_string(),
                "KuwoMusicClient".to_string(),
            ]
        );
        assert_eq!(def_cfg.preview_quality, QualityPreference::Standard);

        // 1. Even with LosslessFirst configured for downloads, online preview defaults to Standard!
        let flac_song = SongInfo {
            source: Some("SpySource".to_string()),
            identifier: Some("flac-01".to_string()),
            song_name: Some("Lossless Track".to_string()),
            singers: Some("Studio Band".to_string()),
            ext: Some("flac".to_string()),
            file_size_bytes: Some(42_000_000),
            download_url: Some("https://cdn.test/huge_42mb.flac".to_string()),
            ..Default::default()
        };
        svc.start_preview_play(flac_song.clone()).unwrap();

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if svc.playback_snapshot().status == PlaybackStatus::Playing {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        let playing = svc.playback_snapshot();
        assert_eq!(playing.status, PlaybackStatus::Playing);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            *requested.lock().unwrap(),
            vec![QualityPreference::Standard],
            "online preview must default to Standard quality even when download quality is LosslessFirst"
        );
        // 1b. Download with explicit High320k resolves a mismatched FLAC track at High320k
        let mut flac_valid = flac_song.clone();
        flac_valid.download_url_status = Some(zusic_core::AudioProbeResult {
            ok: true,
            ..Default::default()
        });
        let _ = svc
            .start_resolve_and_enqueue_downloads_with_quality(
                vec![flac_valid],
                "modal_dl".to_string(),
                QualityPreference::High320k,
            )
            .unwrap();
        let dl_deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < dl_deadline {
            if calls.load(Ordering::SeqCst) >= 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(
            *requested.lock().unwrap(),
            vec![QualityPreference::Standard, QualityPreference::High320k],
            "explicit download quality modal selection must resolve at the chosen quality"
        );
        // Live spectrum is active while playing and drops strictly to zero on pause!
        assert!(
            playing.spectrum.iter().any(|&v| v > 0.01),
            "expected non-zero spectrum while playing"
        );
        let paused = svc.preview_pause();
        assert!(
            paused.spectrum.iter().all(|&v| v == 0.0),
            "spectrum must reset to zero when paused"
        );

        // 2. Local playlists (favorites + custom) & search history persist cleanly and stay sanitized
        assert!(svc.toggle_favorite(&flac_song));
        assert!(svc.is_favorite(&flac_song));
        let custom = svc
            .create_local_playlist("深夜歌单")
            .expect("create playlist");
        assert!(svc.add_song_to_local_playlist(&custom.id, &flac_song));
        assert!(svc.rename_local_playlist(&custom.id, "工作专注"));

        svc.record_search_history("周杰伦");
        svc.record_search_history("晴天");
        svc.record_search_history("周杰伦"); // deduplicates to front
        assert_eq!(svc.config().search_history, vec!["周杰伦", "晴天"]);

        let pl_json = std::fs::read_to_string(tmp.path().join("playlists.json")).unwrap();
        assert!(pl_json.contains("工作专注"));
        assert!(
            !pl_json.contains("huge_42mb.flac"),
            "playlists.json must never persist signed download_url"
        );
        svc.shutdown(true);

        // Reload from disk verifies persistence
        let reloaded = ZusicAppService::builder()
            .config_path(&cfg_path)
            .mock_audio_player(true)
            .build();
        assert!(reloaded.is_favorite(&flac_song));
        let lists = reloaded.local_playlists();
        assert_eq!(lists.len(), 2);
        assert_eq!(lists[1].name, "工作专注");
        assert_eq!(lists[1].tracks.len(), 1);
        assert_eq!(reloaded.config().search_history, vec!["周杰伦", "晴天"]);
        reloaded.shutdown(true);
    }

    #[test]
    fn test_v070_preview_cache_lru_and_silent_cross_source_fallback() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        // 1. Direct LRU PreviewAudioCache eviction & lyric sidecar persistence
        let cache_dir = TempDir::new().unwrap();
        let cache = PreviewAudioCache::open(cache_dir.path().to_path_buf());
        let mut s1 = SongInfo {
            source: Some("NeteaseMusicClient".to_string()),
            identifier: Some("id-1".to_string()),
            song_name: Some("Song 1".to_string()),
            ext: Some("wav".to_string()),
            lyric: Some("[00:01.00]Cached Lyric 1".to_string()),
            ..Default::default()
        };
        let s2 = SongInfo {
            source: Some("KuwoMusicClient".to_string()),
            identifier: Some("id-2".to_string()),
            song_name: Some("Song 2".to_string()),
            ext: Some("wav".to_string()),
            ..Default::default()
        };
        let blob_a = vec![1u8; 600];
        let blob_b = vec![2u8; 600];
        assert!(cache
            .put(&s1, QualityPreference::Standard, &blob_a, 1_000)
            .is_some());
        let hit1 = cache
            .lookup(&s1, QualityPreference::Standard)
            .expect("cache hit 1");
        assert_eq!(hit1.lyric.as_deref(), Some("[00:01.00]Cached Lyric 1"));
        assert_eq!(cache.stats().entry_count, 1);

        // Inserting s2 (600B) exceeds 1000B cap -> evicts s1 via LRU
        std::thread::sleep(Duration::from_millis(15));
        assert!(cache
            .put(&s2, QualityPreference::Standard, &blob_b, 1_000)
            .is_some());
        assert!(cache.lookup(&s1, QualityPreference::Standard).is_none());
        assert!(cache.lookup(&s2, QualityPreference::Standard).is_some());
        assert_eq!(cache.stats().entry_count, 1);
        assert!(cache.clear().unwrap() >= 600);
        assert_eq!(cache.stats().entry_count, 0);

        // 2. End-to-end silent cross-source fallback + cache replay (0 HTTP on second play)
        struct BrokenPrimarySource {
            meta: SourceMetadata,
        }
        #[async_trait]
        impl SourceAdapter for BrokenPrimarySource {
            fn metadata(&self) -> &SourceMetadata {
                &self.meta
            }
            async fn search(
                &self,
                _ctx: &AdapterContext,
                _kw: &str,
                _opts: SearchOptions,
                _cancel: CancellationToken,
                _on_progress: Option<ProgressCallback>,
            ) -> Result<Vec<SongInfo>, AppError> {
                Ok(Vec::new())
            }
            async fn resolve_playable(
                &self,
                _ctx: &AdapterContext,
                _song: &SongInfo,
                _quality: QualityPreference,
                _request_overrides: Option<&RequestOverrides>,
                _cancel: CancellationToken,
            ) -> Result<SongInfo, AppError> {
                Err(AppError::new(
                    ErrorCode::ParseFailed,
                    "VIP copyright restricted",
                ))
            }
        }

        struct HealthyFallbackSource {
            meta: SourceMetadata,
            wav_url: String,
        }
        #[async_trait]
        impl SourceAdapter for HealthyFallbackSource {
            fn metadata(&self) -> &SourceMetadata {
                &self.meta
            }
            async fn search(
                &self,
                _ctx: &AdapterContext,
                _kw: &str,
                _opts: SearchOptions,
                _cancel: CancellationToken,
                _on_progress: Option<ProgressCallback>,
            ) -> Result<Vec<SongInfo>, AppError> {
                Ok(vec![
                    SongInfo {
                        source: Some("HealthyBackup".to_string()),
                        identifier: Some("cover-1".to_string()),
                        song_name: Some("晴天 (DJ翻唱版)".to_string()),
                        singers: Some("路人翻唱".to_string()),
                        duration_s: Some(265),
                        ext: Some("mp3".to_string()),
                        ..Default::default()
                    },
                    SongInfo {
                        source: Some("HealthyBackup".to_string()),
                        identifier: Some("orig-1".to_string()),
                        song_name: Some("晴天".to_string()),
                        singers: Some("周杰伦".to_string()),
                        duration_s: Some(269),
                        ext: Some("wav".to_string()),
                        ..Default::default()
                    },
                ])
            }
            async fn resolve_playable(
                &self,
                _ctx: &AdapterContext,
                song: &SongInfo,
                _quality: QualityPreference,
                _request_overrides: Option<&RequestOverrides>,
                _cancel: CancellationToken,
            ) -> Result<SongInfo, AppError> {
                let mut out = song.clone();
                out.download_url = Some(self.wav_url.clone());
                out.lyric = Some("[00:01.00]刮风这天".to_string());
                Ok(out)
            }
        }

        let tmp = TempDir::new().unwrap();
        let wav_bytes = make_valid_pcm_wav_bytes(8_000, 30_000);
        let http_hits = Arc::new(AtomicUsize::new(0));
        let http_hits_c = Arc::clone(&http_hits);
        let wav_clone = wav_bytes.clone();
        let transport = Arc::new(MockTransport::new(move |req| {
            http_hits_c.fetch_add(1, Ordering::SeqCst);
            Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                BTreeMap::from([("content-type".to_string(), "audio/wav".to_string())]),
                wav_clone.clone(),
            ))
        }));

        let reg = SourceRegistry::new(false);
        let broken_meta = SourceMetadata::new("BrokenPrimary", "Broken");
        let backup_meta = SourceMetadata::new("HealthyBackup", "Backup");
        let _ = reg.register(make_factory(broken_meta.clone(), move || {
            Arc::new(BrokenPrimarySource {
                meta: broken_meta.clone(),
            })
        }));
        let _ = reg.register(make_factory(backup_meta.clone(), move || {
            Arc::new(HealthyFallbackSource {
                meta: backup_meta.clone(),
                wav_url: "https://backup.test/qingtian.wav".to_string(),
            })
        }));

        let cfg = AppConfig {
            enabled_sources: vec!["BrokenPrimary".to_string(), "HealthyBackup".to_string()],
            auto_switch_source_on_fail: true,
            preview_cache_max_mb: 64,
            ..Default::default()
        };
        let svc = ZusicAppService::builder()
            .config(cfg)
            .config_path(tmp.path().join("config.json"))
            .transport(transport)
            .registry(Arc::new(reg))
            .mock_audio_player(true)
            .build();

        s1 = SongInfo {
            source: Some("BrokenPrimary".to_string()),
            identifier: Some("broken-1".to_string()),
            song_name: Some("晴天".to_string()),
            singers: Some("周杰伦".to_string()),
            duration_s: Some(269),
            ..Default::default()
        };
        svc.start_preview_play(s1.clone()).unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let snap = svc.playback_snapshot();
            if snap.status == zusic_core::PlaybackStatus::Playing {
                assert_eq!(
                    snap.song.as_ref().and_then(|s| s.identifier.as_deref()),
                    Some("orig-1"),
                    "silent fallback must pick studio original over DJ cover"
                );
                assert_eq!(
                    snap.song
                        .as_ref()
                        .and_then(|s| s.raw_data.get("zusic_fallback_to"))
                        .and_then(|v| v.as_str()),
                    Some("HealthyBackup")
                );
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            svc.playback_snapshot().status,
            zusic_core::PlaybackStatus::Playing
        );
        let hits_after_first = http_hits.load(Ordering::SeqCst);
        assert_eq!(hits_after_first, 1);

        // Second play of the original song hits the local disk preview cache with ZERO HTTP calls!
        svc.preview_stop();
        svc.start_preview_play_from(s1, Some(5_000)).unwrap();
        let deadline2 = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline2 {
            let snap = svc.playback_snapshot();
            if snap.status == zusic_core::PlaybackStatus::Playing {
                assert!(snap.position_ms >= 5_000);
                assert_eq!(
                    snap.song.as_ref().and_then(|s| s.lyric.as_deref()),
                    Some("[00:01.00]刮风这天")
                );
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(http_hits.load(Ordering::SeqCst), hits_after_first);
        assert!(svc.preview_cache_stats().entry_count >= 1);
        svc.shutdown(true);
    }
}
