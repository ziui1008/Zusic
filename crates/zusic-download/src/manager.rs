//! Concurrent download queue manager with dynamic `Semaphore`, path reservation, cancellation, and post-download tagging.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, Notify, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use zusic_core::{
    default_work_dir, lexical_absolute, normalize_ext, now_epoch_seconds,
    sanitize_filename_windows, sanitize_filepath_windows, valid_audio_exts, AppConfig, AppError,
    AppEvent, CookieInput, DownloadTask, ErrorCode, EventBus, FilenameConflictPolicy,
    RequestOverrides, RequestPhase, SongInfo, TaskStatus,
};
use zusic_net::{HttpClient, HttpRequestOptions};

use crate::hls::{HlsDownloader, HlsProgressCallback};
use crate::tagger::TagWriter;

const PROGRESS_INTERVAL: Duration = Duration::from_millis(100); // 10 Hz max per task

pub type DownloadCompletedCallback = Arc<dyn Fn(&DownloadTask) + Send + Sync>;

#[derive(Debug, Clone, Default)]
struct ResumeMeta {
    etag: Option<String>,
    last_modified: Option<String>,
}

struct ConcurrencyController {
    semaphore: Arc<Semaphore>,
    allocated: usize,
    desired: usize,
}

impl ConcurrencyController {
    fn new(initial: usize) -> Self {
        let count = initial.max(1);
        Self {
            semaphore: Arc::new(Semaphore::new(count)),
            allocated: count,
            desired: count,
        }
    }

    fn resize(&mut self, new_threads: usize) {
        let target = new_threads.max(1);
        self.desired = target;
        if self.desired > self.allocated {
            let add = self.desired - self.allocated;
            self.semaphore.add_permits(add);
            self.allocated = self.desired;
        } else if self.desired < self.allocated {
            let mut excess = self.allocated - self.desired;
            while excess > 0 {
                if let Ok(permit) = self.semaphore.try_acquire() {
                    permit.forget();
                    self.allocated -= 1;
                    excess -= 1;
                } else {
                    break;
                }
            }
        }
    }

    fn release_permit(&mut self, permit: OwnedSemaphorePermit) {
        if self.allocated > self.desired {
            self.allocated -= 1;
            permit.forget();
        } else {
            drop(permit);
        }
    }
}

struct ManagerState {
    config: AppConfig,
    tasks: HashMap<String, DownloadTask>,
    task_order: Vec<String>,
    cancel_tokens: HashMap<String, CancellationToken>,
    paused_tasks: HashSet<String>,
    resume_meta: HashMap<String, ResumeMeta>,
    handles: HashMap<String, JoinHandle<()>>,
    reserved_paths: HashMap<String, String>,
    task_contexts: HashMap<String, String>,
    queue_rx: Option<mpsc::UnboundedReceiver<String>>,
    dispatch_handle: Option<JoinHandle<()>>,
    shutdown: bool,
}

pub struct DownloadManager {
    state: Arc<Mutex<ManagerState>>,
    concurrency: Arc<Mutex<ConcurrencyController>>,
    event_bus: Arc<EventBus>,
    http_client: Arc<HttpClient>,
    hls_downloader: Option<Arc<HlsDownloader>>,
    tag_writer: Arc<TagWriter>,
    tools_dir: Option<PathBuf>,
    on_completed: Option<DownloadCompletedCallback>,
    queue_tx: mpsc::UnboundedSender<String>,
    shutdown_notify: Arc<Notify>,
    runtime_handle: Option<tokio::runtime::Handle>,
    fallback_runtime: OnceLock<tokio::runtime::Runtime>,
}

fn event_song_snapshot(song: &SongInfo) -> Option<Box<SongInfo>> {
    let mut snap = song.clone();
    snap.downloaded_contents = None;
    Some(Box::new(snap))
}

enum PathReservation {
    Invalid,
    Reserved(String),
    SkippedExisting(String),
}

impl PathReservation {
    fn into_reserved_path(self) -> Option<String> {
        match self {
            Self::Reserved(p) | Self::SkippedExisting(p) => Some(p),
            Self::Invalid => None,
        }
    }
}

fn render_template_components(template: &str, song: &SongInfo) -> (Vec<String>, String) {
    let raw_name = song.song_name.as_deref().unwrap_or("").trim();
    let safe_title = SongInfo::sanitize_component(Some(raw_name), "untitled");
    let safe_artist = SongInfo::sanitize_component(
        song.singers
            .as_deref()
            .filter(|s| !s.trim().is_empty() && !s.eq_ignore_ascii_case("null")),
        "",
    );
    let safe_album = SongInfo::sanitize_component(
        song.album
            .as_deref()
            .filter(|s| !s.trim().is_empty() && !s.eq_ignore_ascii_case("null")),
        "",
    );
    let safe_source = SongInfo::sanitize_component(song.source.as_deref(), "");
    let safe_id = SongInfo::sanitize_component(song.identifier.as_deref(), "");

    let tmpl = if template.trim().is_empty() {
        "{title} - {artist}"
    } else {
        template.trim()
    };

    let render_seg = |seg: &str| -> String {
        let mut s = seg.to_string();
        s = s.replace("{title}", &safe_title);
        s = s.replace("{song_name}", &safe_title);
        s = s.replace("{artist}", &safe_artist);
        s = s.replace("{singers}", &safe_artist);
        s = s.replace("{album}", &safe_album);
        s = s.replace("{source}", &safe_source);
        s = s.replace("{id}", &safe_id);
        s = s.replace("{identifier}", &safe_id);
        // Collapse dangling separators when an optional placeholder (e.g. artist/album) was empty.
        loop {
            let trimmed = s.trim();
            let stripped = trimmed
                .strip_prefix('-')
                .or_else(|| trimmed.strip_suffix('-'))
                .or_else(|| trimmed.strip_prefix('_'))
                .or_else(|| trimmed.strip_suffix('_'));
            if let Some(next) = stripped {
                s = next.trim().to_string();
            } else {
                s = trimmed.to_string();
                break;
            }
        }
        let cleaned = sanitize_filename_windows(&s, "_", None);
        cleaned.trim_matches(|c| c == ' ' || c == '.').to_string()
    };

    let parts: Vec<&str> = tmpl
        .split(['/', '\\'])
        .filter(|p| !p.trim().is_empty())
        .collect();
    if parts.len() <= 1 {
        let stem = render_seg(tmpl);
        return (Vec::new(), if stem.is_empty() { safe_title } else { stem });
    }
    let mut subdirs = Vec::new();
    for dir_part in &parts[..parts.len() - 1] {
        let rendered = render_seg(dir_part);
        let safe_dir = SongInfo::sanitize_component(Some(&rendered), "");
        if !safe_dir.is_empty() && safe_dir != "." && safe_dir != ".." {
            subdirs.push(safe_dir);
        }
    }
    let stem = render_seg(parts[parts.len() - 1]);
    (subdirs, if stem.is_empty() { safe_title } else { stem })
}

impl DownloadManager {
    pub fn new(config: AppConfig, event_bus: Arc<EventBus>, http_client: Arc<HttpClient>) -> Self {
        let initial_threads = config.default_threads.max(1);
        let tag_writer = Arc::new(TagWriter::new(Arc::clone(&http_client)));
        let (queue_tx, queue_rx) = mpsc::unbounded_channel();
        Self {
            state: Arc::new(Mutex::new(ManagerState {
                config,
                tasks: HashMap::new(),
                task_order: Vec::new(),
                cancel_tokens: HashMap::new(),
                paused_tasks: HashSet::new(),
                resume_meta: HashMap::new(),
                handles: HashMap::new(),
                reserved_paths: HashMap::new(),
                task_contexts: HashMap::new(),
                queue_rx: Some(queue_rx),
                dispatch_handle: None,
                shutdown: false,
            })),
            concurrency: Arc::new(Mutex::new(ConcurrencyController::new(initial_threads))),
            event_bus,
            http_client,
            hls_downloader: None,
            tag_writer,
            tools_dir: None,
            on_completed: None,
            queue_tx,
            shutdown_notify: Arc::new(Notify::new()),
            runtime_handle: tokio::runtime::Handle::try_current().ok(),
            fallback_runtime: OnceLock::new(),
        }
    }

    pub fn with_hls_downloader(mut self, hls_downloader: Arc<HlsDownloader>) -> Self {
        self.hls_downloader = Some(hls_downloader);
        self
    }

    pub fn with_tag_writer(mut self, tag_writer: Arc<TagWriter>) -> Self {
        self.tag_writer = tag_writer;
        self
    }

    pub fn with_tools_dir(mut self, tools_dir: PathBuf) -> Self {
        self.tools_dir = Some(tools_dir);
        self
    }

    pub fn with_on_completed(mut self, callback: DownloadCompletedCallback) -> Self {
        self.on_completed = Some(callback);
        self
    }

    pub fn with_runtime_handle(mut self, handle: tokio::runtime::Handle) -> Self {
        self.runtime_handle = Some(handle);
        self
    }

    pub fn event_bus(&self) -> &Arc<EventBus> {
        &self.event_bus
    }

    pub fn config(&self) -> AppConfig {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .config
            .clone()
    }

    pub fn semaphore_limits(&self) -> (usize, usize) {
        let ctrl = self.concurrency.lock().unwrap_or_else(|e| e.into_inner());
        (ctrl.allocated, ctrl.desired)
    }

    pub fn update_config(&self, config: AppConfig) {
        self.http_client.update_config(config.clone());
        let new_threads = config.default_threads.max(1);
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.config = config;
        }
        {
            let mut ctrl = self.concurrency.lock().unwrap_or_else(|e| e.into_inner());
            ctrl.resize(new_threads);
        }
    }

    fn resolve_runtime_handle(&self) -> tokio::runtime::Handle {
        if let Ok(h) = tokio::runtime::Handle::try_current() {
            return h;
        }
        if let Some(ref h) = self.runtime_handle {
            return h.clone();
        }
        self.fallback_runtime
            .get_or_init(|| {
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .expect("failed to build DownloadManager fallback Tokio runtime")
            })
            .handle()
            .clone()
    }

    pub fn expand_songs(song_infos: &[SongInfo]) -> Vec<SongInfo> {
        let mut expanded = Vec::new();
        for song in song_infos {
            if let Some(ref episodes) = song.episodes {
                if !episodes.is_empty() {
                    let raw_label = format!(
                        "{} - {}",
                        song.song_name.as_deref().unwrap_or("Album"),
                        song.singers.as_deref().unwrap_or("Unknown")
                    );
                    let parent_label = SongInfo::sanitize_component(Some(&raw_label), "episodes");
                    for ep in episodes {
                        let mut ep_copy = ep.clone();
                        if ep_copy
                            .parent_folder
                            .as_deref()
                            .is_none_or(|p| p.trim().is_empty())
                        {
                            ep_copy.parent_folder = Some(parent_label.clone());
                        }
                        if ep_copy.source.is_none() && song.source.is_some() {
                            ep_copy.source = song.source.clone();
                        }
                        expanded.push(ep_copy);
                    }
                    continue;
                }
            }
            expanded.push(song.clone());
        }
        expanded
    }

    pub fn compute_target_dir(cfg: &AppConfig, song: &SongInfo, context_label: &str) -> String {
        let base_root = {
            let trimmed = cfg.work_dir.trim();
            if trimmed.is_empty() {
                default_work_dir()
            } else {
                trimmed.to_string()
            }
        };

        let mut target_dir = if cfg.organize_by_source_and_query {
            let source_part = SongInfo::sanitize_component(
                song.source.as_deref().filter(|s| !s.trim().is_empty()),
                "UnknownSource",
            );
            if !context_label.trim().is_empty() {
                let label_part = SongInfo::sanitize_component(Some(context_label), "downloads");
                PathBuf::from(&base_root).join(source_part).join(label_part)
            } else {
                PathBuf::from(&base_root).join(source_part)
            }
        } else {
            PathBuf::from(&base_root)
        };

        if let Some(ref pf) = song.parent_folder {
            if !pf.trim().is_empty() {
                let safe_parent = SongInfo::sanitize_component(Some(pf), "");
                if !safe_parent.is_empty()
                    && target_dir.file_name().and_then(|n| n.to_str()) != Some(safe_parent.as_str())
                {
                    target_dir = target_dir.join(safe_parent);
                }
            }
        }

        sanitize_filepath_windows(&target_dir)
            .to_string_lossy()
            .into_owned()
    }

    fn normalize_reservation_key(path: &str) -> String {
        lexical_absolute(Path::new(path))
            .to_string_lossy()
            .to_lowercase()
    }

    fn reserve_unique_path_locked(
        state: &mut ManagerState,
        task_id: &str,
        song: &mut SongInfo,
        context_label: &str,
    ) -> PathReservation {
        let Some(norm_ext) = normalize_ext(song.ext.as_deref()) else {
            return PathReservation::Invalid;
        };
        if !valid_audio_exts().contains(norm_ext.as_str()) {
            return PathReservation::Invalid;
        }
        let Some(raw_name) = song.song_name.as_deref().map(str::trim) else {
            return PathReservation::Invalid;
        };
        if raw_name.is_empty()
            || raw_name.eq_ignore_ascii_case("null")
            || raw_name.eq_ignore_ascii_case("none")
        {
            return PathReservation::Invalid;
        }

        let mut sanitized_dir =
            PathBuf::from(Self::compute_target_dir(&state.config, song, context_label));
        let (tmpl_subdirs, stem) =
            render_template_components(&state.config.download_filename_template, song);
        for sub in tmpl_subdirs {
            sanitized_dir = sanitized_dir.join(sub);
        }
        sanitized_dir = sanitize_filepath_windows(&sanitized_dir);

        let policy = state.config.filename_conflict_policy;

        // Check base path first for Skip / Overwrite conflict policies.
        let base_raw = sanitize_filepath_windows(&sanitized_dir.join(format!("{stem}.{norm_ext}")));
        let base_raw_str = base_raw.to_string_lossy().into_owned();
        if let Some(base_legal) = SongInfo::legalize_path_length(&base_raw_str, 240, true, false) {
            let norm_final = Self::normalize_reservation_key(&base_legal);
            let part_path = format!("{base_legal}.part");
            let norm_part = Self::normalize_reservation_key(&part_path);
            let in_flight = state.reserved_paths.contains_key(&norm_final)
                || state.reserved_paths.contains_key(&norm_part);

            if !in_flight {
                match policy {
                    FilenameConflictPolicy::Skip => {
                        if Path::new(&base_legal)
                            .metadata()
                            .is_ok_and(|m| m.is_file() && m.len() > 0)
                        {
                            if let Some(parent) = Path::new(&base_legal).parent() {
                                song.work_dir = parent.to_string_lossy().into_owned();
                            }
                            song.save_path_override = Some(base_legal.clone());
                            return PathReservation::SkippedExisting(base_legal);
                        }
                    }
                    FilenameConflictPolicy::Overwrite => {
                        state.reserved_paths.insert(norm_final, task_id.to_string());
                        state.reserved_paths.insert(norm_part, task_id.to_string());
                        if let Some(parent) = Path::new(&base_legal).parent() {
                            song.work_dir = parent.to_string_lossy().into_owned();
                        }
                        song.save_path_override = Some(base_legal.clone());
                        return PathReservation::Reserved(base_legal);
                    }
                    FilenameConflictPolicy::Rename => {}
                }
            }
        }

        let mut idx = 0usize;
        let mut prev_legalized: Option<String> = None;

        loop {
            let cur_stem = if idx == 0 {
                stem.clone()
            } else {
                format!("{stem} ({idx})")
            };
            let raw_candidate =
                sanitize_filepath_windows(&sanitized_dir.join(format!("{cur_stem}.{norm_ext}")));
            let raw_candidate_str = raw_candidate.to_string_lossy().into_owned();

            let Some(mut legalized) =
                SongInfo::legalize_path_length(&raw_candidate_str, 240, true, false)
            else {
                return PathReservation::Invalid;
            };
            if prev_legalized.as_deref() == Some(legalized.as_str()) {
                let Some(alt) = SongInfo::legalize_path_length(&raw_candidate_str, 240, true, true)
                else {
                    return PathReservation::Invalid;
                };
                legalized = alt;
            }
            prev_legalized = Some(legalized.clone());

            let norm_final = Self::normalize_reservation_key(&legalized);
            let part_path = format!("{legalized}.part");
            let norm_part = Self::normalize_reservation_key(&part_path);

            if !state.reserved_paths.contains_key(&norm_final)
                && !state.reserved_paths.contains_key(&norm_part)
                && !Path::new(&legalized).exists()
                && !Path::new(&part_path).exists()
            {
                state.reserved_paths.insert(norm_final, task_id.to_string());
                state.reserved_paths.insert(norm_part, task_id.to_string());
                if let Some(parent) = Path::new(&legalized).parent() {
                    song.work_dir = parent.to_string_lossy().into_owned();
                }
                song.save_path_override = Some(legalized.clone());
                return PathReservation::Reserved(legalized);
            }

            idx += 1;
            if idx > 10_000 {
                let uuid_short = &Uuid::new_v4().simple().to_string()[..12];
                let fallback = sanitized_dir
                    .join(format!("{uuid_short}.{norm_ext}"))
                    .to_string_lossy()
                    .into_owned();
                let norm_final = Self::normalize_reservation_key(&fallback);
                let norm_part = Self::normalize_reservation_key(&format!("{fallback}.part"));
                state.reserved_paths.insert(norm_final, task_id.to_string());
                state.reserved_paths.insert(norm_part, task_id.to_string());
                if let Some(parent) = Path::new(&fallback).parent() {
                    song.work_dir = parent.to_string_lossy().into_owned();
                }
                song.save_path_override = Some(fallback.clone());
                return PathReservation::Reserved(fallback);
            }
        }
    }

    fn release_reserved_path_locked(
        state: &mut ManagerState,
        output_path: Option<&str>,
        task_id: Option<&str>,
    ) {
        let Some(path) = output_path else {
            return;
        };
        let norm_final = Self::normalize_reservation_key(path);
        let norm_part = Self::normalize_reservation_key(&format!("{path}.part"));
        for key in [norm_final, norm_part] {
            let should_remove = match task_id {
                None => true,
                Some(tid) => state
                    .reserved_paths
                    .get(&key)
                    .is_some_and(|owner| owner == tid),
            };
            if should_remove {
                state.reserved_paths.remove(&key);
            }
        }
    }

    fn has_valid_payload(song: &SongInfo) -> bool {
        let has_bytes = song
            .downloaded_contents
            .as_ref()
            .is_some_and(|b| !b.is_empty());
        let has_url = song
            .download_url
            .as_deref()
            .is_some_and(|u| u.starts_with("http"));
        has_bytes || has_url
    }

    pub fn enqueue(
        &self,
        song_infos: &[SongInfo],
        context_label: &str,
    ) -> Result<Vec<DownloadTask>, AppError> {
        let expanded = Self::expand_songs(song_infos);
        let handle = self.resolve_runtime_handle();
        let mut created_tasks = Vec::with_capacity(expanded.len());
        let mut events_to_emit = Vec::with_capacity(expanded.len());
        let mut to_spawn: Vec<(String, CancellationToken)> = Vec::new();

        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.shutdown {
                return Err(AppError::cancelled(
                    "DownloadManager has been shut down.",
                    None,
                ));
            }
            // Prune finished handles
            state.handles.retain(|_, h| !h.is_finished());

            for mut song in expanded {
                let task_id = Uuid::new_v4().simple().to_string();
                let reservation = Self::reserve_unique_path_locked(
                    &mut state,
                    &task_id,
                    &mut song,
                    context_label,
                );
                let reserved_path = match reservation {
                    PathReservation::SkippedExisting(existing_path) => {
                        let existing_size = std::fs::metadata(&existing_path)
                            .map(|m| m.len())
                            .unwrap_or(0);
                        let mut task = DownloadTask::new(&task_id, song.clone());
                        task.status = TaskStatus::Completed;
                        task.bytes_downloaded = existing_size;
                        task.total_bytes = existing_size;
                        task.progress_pct = 100.0;
                        task.output_path = Some(existing_path.clone());
                        task.warning_message =
                            Some("目标文件已存在，已按冲突策略跳过。".to_string());
                        state.tasks.insert(task_id.clone(), task.clone());
                        state.task_order.push(task_id.clone());
                        state
                            .task_contexts
                            .insert(task_id.clone(), context_label.to_string());
                        created_tasks.push(task);
                        events_to_emit.push(AppEvent::DownloadStateChanged {
                            timestamp: now_epoch_seconds(),
                            task_id,
                            status: TaskStatus::Completed,
                            output_path: Some(existing_path),
                            error_message: None,
                            warning_message: Some("目标文件已存在，已按冲突策略跳过。".to_string()),
                            song_info: event_song_snapshot(&song),
                        });
                        continue;
                    }
                    PathReservation::Reserved(p) => Some(p),
                    PathReservation::Invalid => None,
                };
                let has_payload = Self::has_valid_payload(&song);

                if reserved_path.is_none() || !has_payload {
                    let reason = if reserved_path.is_none() {
                        "Invalid song metadata (missing song_name or valid audio ext)."
                    } else {
                        "Missing valid download URL or pre-downloaded contents."
                    };
                    if let Some(ref p) = reserved_path {
                        Self::release_reserved_path_locked(&mut state, Some(p), Some(&task_id));
                    }
                    let mut task = DownloadTask::new(&task_id, song.clone());
                    task.status = TaskStatus::Failed;
                    task.output_path = reserved_path.clone();
                    task.error_message = Some(reason.to_string());
                    state.tasks.insert(task_id.clone(), task.clone());
                    state.task_order.push(task_id.clone());
                    state
                        .task_contexts
                        .insert(task_id.clone(), context_label.to_string());
                    created_tasks.push(task);
                    events_to_emit.push(AppEvent::DownloadStateChanged {
                        timestamp: now_epoch_seconds(),
                        task_id,
                        status: TaskStatus::Failed,
                        output_path: reserved_path,
                        error_message: Some(reason.to_string()),
                        warning_message: None,
                        song_info: event_song_snapshot(&song),
                    });
                    continue;
                }

                let cancel_token = CancellationToken::new();
                let mut task = DownloadTask::new(&task_id, song.clone());
                task.status = TaskStatus::Queued;
                task.total_bytes = song.file_size_bytes.unwrap_or(0);
                task.output_path = reserved_path.clone();

                state.tasks.insert(task_id.clone(), task.clone());
                state.task_order.push(task_id.clone());
                state
                    .cancel_tokens
                    .insert(task_id.clone(), cancel_token.clone());
                state
                    .task_contexts
                    .insert(task_id.clone(), context_label.to_string());
                created_tasks.push(task);
                events_to_emit.push(AppEvent::DownloadStateChanged {
                    timestamp: now_epoch_seconds(),
                    task_id: task_id.clone(),
                    status: TaskStatus::Queued,
                    output_path: reserved_path,
                    error_message: None,
                    warning_message: None,
                    song_info: event_song_snapshot(&song),
                });
                to_spawn.push((task_id, cancel_token));
            }

            self.ensure_dispatcher_locked(&mut state, &handle);
            for (tid, _tok) in to_spawn {
                let _ = self.queue_tx.send(tid);
            }
        }

        for ev in events_to_emit {
            self.event_bus.publish(ev);
        }

        Ok(created_tasks)
    }

    fn ensure_dispatcher_locked(&self, state: &mut ManagerState, handle: &tokio::runtime::Handle) {
        let Some(rx) = state.queue_rx.take() else {
            return;
        };
        let shared_state = Arc::clone(&self.state);
        let concurrency = Arc::clone(&self.concurrency);
        let event_bus = Arc::clone(&self.event_bus);
        let http_client = Arc::clone(&self.http_client);
        let hls_downloader = self.hls_downloader.clone();
        let tag_writer = Arc::clone(&self.tag_writer);
        let tools_dir = self.tools_dir.clone();
        let on_completed = self.on_completed.clone();
        let shutdown_notify = Arc::clone(&self.shutdown_notify);
        let spawn_handle = handle.clone();

        let jh = handle.spawn(async move {
            dispatch_loop(
                rx,
                shutdown_notify,
                spawn_handle,
                shared_state,
                concurrency,
                event_bus,
                http_client,
                hls_downloader,
                tag_writer,
                tools_dir,
                on_completed,
            )
            .await;
        });
        state.dispatch_handle = Some(jh);
    }

    pub fn pause_task(&self, task_id: &str) -> bool {
        let mut emit_event: Option<AppEvent> = None;
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(status) = state.tasks.get(task_id).map(|t| t.status) else {
                return false;
            };
            if !matches!(status, TaskStatus::Queued | TaskStatus::Downloading) {
                return false;
            }
            state.paused_tasks.insert(task_id.to_string());
            if let Some(tok) = state.cancel_tokens.get(task_id) {
                tok.cancel();
            }
            if status == TaskStatus::Queued {
                let (out_path, song_info) = {
                    let task = state.tasks.get_mut(task_id).unwrap();
                    task.status = TaskStatus::Paused;
                    task.speed_bps = 0.0;
                    task.error_message = None;
                    task.updated_at = now_epoch_seconds();
                    (task.output_path.clone(), task.song_info.clone())
                };
                emit_event = Some(AppEvent::DownloadStateChanged {
                    timestamp: now_epoch_seconds(),
                    task_id: task_id.to_string(),
                    status: TaskStatus::Paused,
                    output_path: out_path,
                    error_message: None,
                    warning_message: None,
                    song_info: event_song_snapshot(&song_info),
                });
            }
        }
        if let Some(ev) = emit_event {
            self.event_bus.publish(ev);
        }
        true
    }

    pub fn pause_all(&self) -> usize {
        let target_ids: Vec<String> = {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state
                .task_order
                .iter()
                .filter(|tid| {
                    state.tasks.get(*tid).is_some_and(|t| {
                        matches!(t.status, TaskStatus::Queued | TaskStatus::Downloading)
                    })
                })
                .cloned()
                .collect()
        };
        let mut count = 0usize;
        for tid in target_ids {
            if self.pause_task(&tid) {
                count += 1;
            }
        }
        count
    }

    pub fn resume_task(&self, task_id: &str) -> Option<DownloadTask> {
        let handle = self.resolve_runtime_handle();

        let (snapshot, emit_event) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.shutdown {
                return None;
            }
            let existing = state.tasks.get(task_id)?;
            if existing.status != TaskStatus::Paused {
                return None;
            }
            let mut song = existing.song_info.clone();
            if !Self::has_valid_payload(&song) {
                return None;
            }
            let existing_out = existing.output_path.clone();
            let reserved_path = if let Some(path) = existing_out.filter(|p| !p.is_empty()) {
                let norm = Self::normalize_reservation_key(&path);
                let norm_part = Self::normalize_reservation_key(&format!("{path}.part"));
                state
                    .reserved_paths
                    .entry(norm)
                    .or_insert_with(|| task_id.to_string());
                state
                    .reserved_paths
                    .entry(norm_part)
                    .or_insert_with(|| task_id.to_string());
                path
            } else {
                let context_label = state
                    .task_contexts
                    .get(task_id)
                    .cloned()
                    .unwrap_or_default();
                Self::reserve_unique_path_locked(&mut state, task_id, &mut song, &context_label)
                    .into_reserved_path()?
            };

            state.paused_tasks.remove(task_id);
            state.handles.retain(|_, h| !h.is_finished());

            let cancel_token = CancellationToken::new();
            let task = state.tasks.get_mut(task_id).unwrap();
            task.status = TaskStatus::Queued;
            task.song_info = song.clone();
            task.output_path = Some(reserved_path.clone());
            task.speed_bps = 0.0;
            task.error_message = None;
            task.updated_at = now_epoch_seconds();
            let snap = task.clone();

            state
                .cancel_tokens
                .insert(task_id.to_string(), cancel_token);
            self.ensure_dispatcher_locked(&mut state, &handle);
            let _ = self.queue_tx.send(task_id.to_string());

            let ev = AppEvent::DownloadStateChanged {
                timestamp: now_epoch_seconds(),
                task_id: task_id.to_string(),
                status: TaskStatus::Queued,
                output_path: Some(reserved_path),
                error_message: None,
                warning_message: None,
                song_info: event_song_snapshot(&song),
            };
            (snap, ev)
        };

        self.event_bus.publish(emit_event);
        Some(snapshot)
    }

    pub fn cancel_task(&self, task_id: &str) -> bool {
        let mut emit_event: Option<AppEvent> = None;
        let mut part_to_cleanup: Option<String> = None;
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(status) = state.tasks.get(task_id).map(|t| t.status) else {
                return false;
            };
            if status.is_terminal() {
                return false;
            }
            state.paused_tasks.remove(task_id);
            if let Some(tok) = state.cancel_tokens.get(task_id) {
                tok.cancel();
            }
            if matches!(status, TaskStatus::Queued | TaskStatus::Paused) {
                let (out_path, song_info) = {
                    let task = state.tasks.get_mut(task_id).unwrap();
                    task.status = TaskStatus::Cancelled;
                    task.error_message = Some("Cancelled".to_string());
                    task.speed_bps = 0.0;
                    task.updated_at = now_epoch_seconds();
                    (task.output_path.clone(), task.song_info.clone())
                };
                if let Some(ref path) = out_path {
                    if !path.is_empty() {
                        part_to_cleanup = Some(format!("{path}.part"));
                    }
                }
                state.resume_meta.remove(task_id);
                Self::release_reserved_path_locked(&mut state, out_path.as_deref(), Some(task_id));
                emit_event = Some(AppEvent::DownloadStateChanged {
                    timestamp: now_epoch_seconds(),
                    task_id: task_id.to_string(),
                    status: TaskStatus::Cancelled,
                    output_path: out_path,
                    error_message: Some("Cancelled".to_string()),
                    warning_message: None,
                    song_info: event_song_snapshot(&song_info),
                });
            }
        }
        if let Some(part_path) = part_to_cleanup {
            let _ = std::fs::remove_file(part_path);
        }
        if let Some(ev) = emit_event {
            self.event_bus.publish(ev);
        }
        true
    }

    pub fn cancel_all(&self) -> usize {
        let target_ids: Vec<String> = {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state
                .task_order
                .iter()
                .filter(|tid| {
                    state
                        .tasks
                        .get(*tid)
                        .is_some_and(|t| !t.status.is_terminal())
                })
                .cloned()
                .collect()
        };
        let mut count = 0usize;
        for tid in target_ids {
            if self.cancel_task(&tid) {
                count += 1;
            }
        }
        count
    }

    pub fn retry_failed(&self) -> Vec<DownloadTask> {
        let handle = self.resolve_runtime_handle();
        let mut retried = Vec::new();
        let mut events_to_emit = Vec::new();

        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.shutdown {
                return Vec::new();
            }
            state.handles.retain(|_, h| !h.is_finished());

            let order = state.task_order.clone();
            for tid in order {
                let Some(existing) = state.tasks.get(&tid) else {
                    continue;
                };
                if existing.status != TaskStatus::Failed {
                    continue;
                }
                let mut song = existing.song_info.clone();
                if !Self::has_valid_payload(&song) {
                    continue;
                }
                let context_label = state.task_contexts.get(&tid).cloned().unwrap_or_default();
                let Some(reserved_path) =
                    Self::reserve_unique_path_locked(&mut state, &tid, &mut song, &context_label)
                        .into_reserved_path()
                else {
                    continue;
                };

                let cancel_token = CancellationToken::new();
                let task = state.tasks.get_mut(&tid).unwrap();
                task.status = TaskStatus::Queued;
                task.song_info = song.clone();
                task.bytes_downloaded = 0;
                task.total_bytes = song.file_size_bytes.unwrap_or(0);
                task.speed_bps = 0.0;
                task.progress_pct = 0.0;
                task.output_path = Some(reserved_path.clone());
                task.error_message = None;
                task.warning_message = None;
                task.updated_at = now_epoch_seconds();
                let snapshot = task.clone();

                state.cancel_tokens.insert(tid.clone(), cancel_token);
                self.ensure_dispatcher_locked(&mut state, &handle);
                let _ = self.queue_tx.send(tid.clone());

                retried.push(snapshot);
                events_to_emit.push(AppEvent::DownloadStateChanged {
                    timestamp: now_epoch_seconds(),
                    task_id: tid,
                    status: TaskStatus::Queued,
                    output_path: Some(reserved_path),
                    error_message: None,
                    warning_message: None,
                    song_info: event_song_snapshot(&song),
                });
            }
        }

        for ev in events_to_emit {
            self.event_bus.publish(ev);
        }
        retried
    }

    pub fn clear_completed(&self, include_cancelled: bool) -> usize {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut removed = 0usize;
        let mut kept_order = Vec::with_capacity(state.task_order.len());
        let old_order = std::mem::take(&mut state.task_order);
        for tid in old_order {
            let should_remove = state.tasks.get(&tid).is_some_and(|t| {
                t.status == TaskStatus::Completed
                    || (include_cancelled && t.status == TaskStatus::Cancelled)
            });
            if should_remove {
                state.tasks.remove(&tid);
                state.cancel_tokens.remove(&tid);
                state.paused_tasks.remove(&tid);
                state.resume_meta.remove(&tid);
                state.handles.remove(&tid);
                state.task_contexts.remove(&tid);
                removed += 1;
            } else {
                kept_order.push(tid);
            }
        }
        state.task_order = kept_order;
        removed
    }

    pub fn list_tasks(&self) -> Vec<DownloadTask> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .task_order
            .iter()
            .filter_map(|tid| state.tasks.get(tid).cloned())
            .collect()
    }

    pub fn get_task(&self, task_id: &str) -> Option<DownloadTask> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.tasks.get(task_id).cloned()
    }

    pub fn shutdown(&self, cancel_active: bool) {
        let mut queued_events = Vec::new();
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.shutdown = true;
            if !cancel_active {
                let queued_ids: Vec<String> = state
                    .task_order
                    .iter()
                    .filter(|tid| {
                        state
                            .tasks
                            .get(*tid)
                            .is_some_and(|t| t.status == TaskStatus::Queued)
                    })
                    .cloned()
                    .collect();
                for tid in queued_ids {
                    if let Some(tok) = state.cancel_tokens.get(&tid) {
                        tok.cancel();
                    }
                    let (out_path, song_snap) = {
                        let Some(task) = state.tasks.get_mut(&tid) else {
                            continue;
                        };
                        task.status = TaskStatus::Cancelled;
                        task.error_message = Some("Cancelled".to_string());
                        task.updated_at = now_epoch_seconds();
                        (
                            task.output_path.clone(),
                            event_song_snapshot(&task.song_info),
                        )
                    };
                    Self::release_reserved_path_locked(&mut state, out_path.as_deref(), Some(&tid));
                    queued_events.push(AppEvent::DownloadStateChanged {
                        timestamp: now_epoch_seconds(),
                        task_id: tid,
                        status: TaskStatus::Cancelled,
                        output_path: out_path,
                        error_message: Some("Cancelled".to_string()),
                        warning_message: None,
                        song_info: song_snap,
                    });
                }
            }
        }
        self.shutdown_notify.notify_waiters();
        for ev in queued_events {
            self.event_bus.publish(ev);
        }
        if cancel_active {
            self.cancel_all();
        }
    }

    pub async fn shutdown_and_wait(&self, cancel_active: bool) {
        self.shutdown(cancel_active);
        let (dispatch_handle, handles) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let dh = state.dispatch_handle.take();
            let hs: Vec<JoinHandle<()>> = state.handles.drain().map(|(_, h)| h).collect();
            (dh, hs)
        };
        if let Some(dh) = dispatch_handle {
            let _ = dh.await;
        }
        for h in handles {
            let _ = h.await;
        }
    }
}

struct ReservationGuard {
    state: Arc<Mutex<ManagerState>>,
    reserved_path: String,
    task_id: String,
    keep_reservation: bool,
}

impl Drop for ReservationGuard {
    fn drop(&mut self) {
        if self.keep_reservation {
            return;
        }
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        DownloadManager::release_reserved_path_locked(
            &mut guard,
            Some(&self.reserved_path),
            Some(&self.task_id),
        );
    }
}

struct PermitGuard {
    controller: Arc<Mutex<ConcurrencyController>>,
    permit: Option<OwnedSemaphorePermit>,
}

impl Drop for PermitGuard {
    fn drop(&mut self) {
        if let Some(p) = self.permit.take() {
            let mut ctrl = self.controller.lock().unwrap_or_else(|e| e.into_inner());
            ctrl.release_permit(p);
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_loop(
    mut rx: mpsc::UnboundedReceiver<String>,
    shutdown_notify: Arc<Notify>,
    spawn_handle: tokio::runtime::Handle,
    state: Arc<Mutex<ManagerState>>,
    concurrency: Arc<Mutex<ConcurrencyController>>,
    event_bus: Arc<EventBus>,
    http_client: Arc<HttpClient>,
    hls_downloader: Option<Arc<HlsDownloader>>,
    tag_writer: Arc<TagWriter>,
    tools_dir: Option<PathBuf>,
    on_completed: Option<DownloadCompletedCallback>,
) {
    loop {
        let task_id = tokio::select! {
            _ = shutdown_notify.notified() => break,
            msg = rx.recv() => match msg {
                Some(id) => id,
                None => break,
            }
        };

        let cancel_token = {
            let guard = state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.shutdown {
                break;
            }
            match (guard.tasks.get(&task_id), guard.cancel_tokens.get(&task_id)) {
                (Some(t), Some(tok)) if t.status == TaskStatus::Queued => tok.clone(),
                _ => continue,
            }
        };

        let sem = {
            let ctrl = concurrency.lock().unwrap_or_else(|e| e.into_inner());
            Arc::clone(&ctrl.semaphore)
        };

        let permit = tokio::select! {
            _ = shutdown_notify.notified() => break,
            _ = cancel_token.cancelled() => continue,
            res = sem.acquire_owned() => match res {
                Ok(p) => p,
                Err(_) => break,
            }
        };

        let mut early_shutdown = false;
        let mut skip_task = false;
        {
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.shutdown {
                early_shutdown = true;
            } else if guard
                .tasks
                .get(&task_id)
                .is_none_or(|t| t.status != TaskStatus::Queued)
                || cancel_token.is_cancelled()
            {
                skip_task = true;
            } else {
                // Atomically transition Queued -> Downloading under the state lock before
                // spawning so duplicate queue_rx entries (e.g. from Queued -> pause -> resume)
                // can never spawn a second concurrent worker for the same task_id.
                if let Some(t) = guard.tasks.get_mut(&task_id) {
                    t.status = TaskStatus::Downloading;
                    t.updated_at = now_epoch_seconds();
                }
                guard.handles.retain(|_, h| !h.is_finished());
                let st = Arc::clone(&state);
                let cc = Arc::clone(&concurrency);
                let eb = Arc::clone(&event_bus);
                let hc = Arc::clone(&http_client);
                let hls = hls_downloader.clone();
                let tw = Arc::clone(&tag_writer);
                let td = tools_dir.clone();
                let oc = on_completed.clone();
                let tid = task_id.clone();
                let tok = cancel_token.clone();
                let jh = spawn_handle.spawn(async move {
                    run_download_task(tid, tok, permit, st, cc, eb, hc, hls, tw, td, oc).await;
                });
                guard.handles.insert(task_id, jh);
                continue;
            }
        }

        if early_shutdown || skip_task {
            let mut ctrl = concurrency.lock().unwrap_or_else(|e| e.into_inner());
            ctrl.release_permit(permit);
            if early_shutdown {
                break;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_download_task(
    task_id: String,
    cancel_token: CancellationToken,
    permit: OwnedSemaphorePermit,
    state: Arc<Mutex<ManagerState>>,
    concurrency: Arc<Mutex<ConcurrencyController>>,
    event_bus: Arc<EventBus>,
    http_client: Arc<HttpClient>,
    hls_downloader: Option<Arc<HlsDownloader>>,
    tag_writer: Arc<TagWriter>,
    tools_dir: Option<PathBuf>,
    on_completed: Option<DownloadCompletedCallback>,
) {
    let _permit_guard = PermitGuard {
        controller: Arc::clone(&concurrency),
        permit: Some(permit),
    };

    // 2. Transition to Downloading under lock
    let (mut song, mut reserved_path, cfg, early_event) = {
        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
        let cfg = guard.config.clone();
        let Some(task) = guard.tasks.get(&task_id) else {
            return;
        };
        if task.status != TaskStatus::Downloading {
            return;
        }
        let out_path = task.output_path.clone();
        if cancel_token.is_cancelled() {
            let is_paused = guard.paused_tasks.contains(&task_id);
            let song = task.song_info.clone();
            let (status, err_msg) = if is_paused {
                (TaskStatus::Paused, None)
            } else {
                (TaskStatus::Cancelled, Some("Cancelled".to_string()))
            };
            let t = guard.tasks.get_mut(&task_id).unwrap();
            t.status = status;
            t.error_message = err_msg.clone();
            t.speed_bps = 0.0;
            t.updated_at = now_epoch_seconds();
            if !is_paused {
                guard.resume_meta.remove(&task_id);
                DownloadManager::release_reserved_path_locked(
                    &mut guard,
                    out_path.as_deref(),
                    Some(&task_id),
                );
            }
            (
                song.clone(),
                out_path.clone().unwrap_or_default(),
                cfg,
                Some(AppEvent::DownloadStateChanged {
                    timestamp: now_epoch_seconds(),
                    task_id: task_id.clone(),
                    status,
                    output_path: out_path,
                    error_message: err_msg,
                    warning_message: None,
                    song_info: event_song_snapshot(&song),
                }),
            )
        } else if out_path.as_deref().is_none_or(str::is_empty) {
            let song = task.song_info.clone();
            let t = guard.tasks.get_mut(&task_id).unwrap();
            t.status = TaskStatus::Failed;
            t.error_message = Some("No output path reserved.".to_string());
            t.updated_at = now_epoch_seconds();
            (
                song.clone(),
                String::new(),
                cfg,
                Some(AppEvent::DownloadStateChanged {
                    timestamp: now_epoch_seconds(),
                    task_id: task_id.clone(),
                    status: TaskStatus::Failed,
                    output_path: None,
                    error_message: Some("No output path reserved.".to_string()),
                    warning_message: None,
                    song_info: event_song_snapshot(&song),
                }),
            )
        } else {
            let t = guard.tasks.get_mut(&task_id).unwrap();
            t.status = TaskStatus::Downloading;
            t.updated_at = now_epoch_seconds();
            (t.song_info.clone(), out_path.unwrap(), cfg, None)
        }
    };

    if let Some(ev) = early_event {
        event_bus.publish(ev);
        return;
    }

    let mut reservation_guard = ReservationGuard {
        state: Arc::clone(&state),
        reserved_path: reserved_path.clone(),
        task_id: task_id.clone(),
        keep_reservation: false,
    };

    event_bus.publish(AppEvent::DownloadStateChanged {
        timestamp: now_epoch_seconds(),
        task_id: task_id.clone(),
        status: TaskStatus::Downloading,
        output_path: Some(reserved_path.clone()),
        error_message: None,
        warning_message: None,
        song_info: event_song_snapshot(&song),
    });

    let part_path = format!("{reserved_path}.part");
    let last_progress_emit = Arc::new(Mutex::new(None::<Instant>));

    let emit_progress_core = {
        let state = Arc::clone(&state);
        let event_bus = Arc::clone(&event_bus);
        let task_id = task_id.clone();
        let last_emit = Arc::clone(&last_progress_emit);
        move |downloaded: u64,
              total: u64,
              speed_bps: f64,
              explicit_pct: Option<f64>,
              force: bool| {
            let now = Instant::now();
            let pct = explicit_pct
                .unwrap_or_else(|| {
                    if total > 0 {
                        ((downloaded as f64) / (total as f64) * 100.0).min(100.0)
                    } else {
                        0.0
                    }
                })
                .clamp(0.0, 100.0);
            let effective_total = {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(t) = guard.tasks.get_mut(&task_id) {
                    t.bytes_downloaded = downloaded;
                    if total > 0 {
                        t.total_bytes = total;
                    }
                    t.speed_bps = speed_bps;
                    t.progress_pct = pct;
                    t.updated_at = now_epoch_seconds();
                    t.total_bytes
                } else {
                    total
                }
            };
            let should_emit = {
                let mut last = last_emit.lock().unwrap_or_else(|e| e.into_inner());
                if force || last.is_none_or(|prev| now.duration_since(prev) >= PROGRESS_INTERVAL) {
                    *last = Some(now);
                    true
                } else {
                    false
                }
            };
            if should_emit {
                event_bus.publish(AppEvent::DownloadProgress {
                    timestamp: now_epoch_seconds(),
                    task_id: task_id.clone(),
                    bytes_downloaded: downloaded,
                    total_bytes: if total > 0 { total } else { effective_total },
                    speed_bps,
                    progress_pct: pct,
                });
            }
        }
    };
    let emit_progress = {
        let core = emit_progress_core.clone();
        move |downloaded: u64, total: u64, speed_bps: f64, force: bool| {
            core(downloaded, total, speed_bps, None, force);
        }
    };

    let download_res: Result<(), AppError> = async {
        if cancel_token.is_cancelled() {
            return Err(AppError::cancelled("Cancelled", song.source.as_deref()));
        }

        // Lazy directory creation ONLY when actually downloading
        if let Some(parent) = Path::new(&reserved_path).parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent).await.map_err(|e| {
                    AppError::with_cause(
                        ErrorCode::DownloadFailed,
                        format!("Failed creating output directory {}: {e}", parent.display()),
                        song.source.as_deref(),
                        e,
                    )
                })?;
            }
        }

        let protocol = song.protocol.trim().to_ascii_uppercase();
        if protocol == "HLS" {
            let hls = match hls_downloader {
                Some(ref existing) => existing.as_ref().clone(),
                None => {
                    let parent = Path::new(&part_path)
                        .parent()
                        .unwrap_or_else(|| Path::new("."));
                    let mut created = HlsDownloader::new(Arc::clone(&http_client), parent)
                        .with_source_id(song.source.clone())
                        .with_headers(song.default_download_headers.clone())
                        .with_cookies(song.default_download_cookies.clone())
                        .with_concurrency(cfg.default_threads.clamp(1, 8));
                    if let Some(ref td) = tools_dir {
                        created = created.with_ffmpeg_path(
                            crate::env_manager::resolve_ffmpeg_path(Some(td.as_path())),
                        );
                    }
                    created
                }
            };

            let start_ts = Instant::now();
            let emit_clone = emit_progress_core.clone();
            let hls_prog: HlsProgressCallback =
                Arc::new(move |done_segs, total_segs, bytes_so_far| {
                    let elapsed = start_ts.elapsed().as_secs_f64().max(1e-6);
                    let speed = bytes_so_far as f64 / elapsed;
                    let synthetic_total = if done_segs > 0 && total_segs > 0 {
                        ((bytes_so_far as f64) * (total_segs as f64 / done_segs as f64)) as u64
                    } else {
                        0
                    };
                    let seg_pct = if total_segs > 0 {
                        Some((done_segs as f64 / total_segs as f64 * 100.0).clamp(0.0, 100.0))
                    } else {
                        None
                    };
                    emit_clone(
                        bytes_so_far,
                        synthetic_total,
                        speed,
                        seg_pct,
                        done_segs == total_segs,
                    );
                });

            let url = song.download_url.as_deref().unwrap_or("");
            let report = hls
                .download(
                    url,
                    Some(Path::new(&part_path)),
                    "best",
                    false,
                    true,
                    "auto",
                    &cancel_token,
                    Some(hls_prog),
                )
                .await?;
            // Fix HLS fallback extension mismatch: when FFmpeg remux is unavailable/failed and the
            // reserved path still ended in `.m3u8`, rewrite the final extension to the actual merged
            // stream extension (e.g. `.ts` or `.aac`) so players can decode it cleanly.
            let real_ext = report
                .final_extension
                .trim_start_matches('.')
                .to_ascii_lowercase();
            let cur_ext = Path::new(&reserved_path)
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
                .unwrap_or_default();
            if !real_ext.is_empty() && cur_ext == "m3u8" && real_ext != "m3u8" {
                let adjusted = Path::new(&reserved_path)
                    .with_extension(&real_ext)
                    .to_string_lossy()
                    .into_owned();
                reserved_path = adjusted.clone();
                song.ext = Some(real_ext);
                song.save_path_override = Some(adjusted.clone());
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(t) = guard.tasks.get_mut(&task_id) {
                    t.output_path = Some(adjusted);
                    t.song_info.ext = song.ext.clone();
                }
            }
        } else if song
            .downloaded_contents
            .as_ref()
            .is_some_and(|b| !b.is_empty())
        {
            download_preloaded_bytes(&song, Path::new(&part_path), &cancel_token, &emit_progress)
                .await?;
            song.downloaded_contents = None;
            {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(t) = guard.tasks.get_mut(&task_id) {
                    t.song_info.downloaded_contents = None;
                }
            }
        } else {
            let initial_resume_meta = {
                let guard = state.lock().unwrap_or_else(|e| e.into_inner());
                guard.resume_meta.get(&task_id).cloned().unwrap_or_default()
            };
            let mut updated_resume_meta = initial_resume_meta;
            let res = download_http_stream(
                &http_client,
                &song,
                Path::new(&part_path),
                &cancel_token,
                cfg.max_retries,
                &mut updated_resume_meta,
                &emit_progress,
            )
            .await;
            {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                guard
                    .resume_meta
                    .insert(task_id.clone(), updated_resume_meta);
            }
            res?;
        }

        if cancel_token.is_cancelled() {
            return Err(AppError::cancelled("Cancelled", song.source.as_deref()));
        }

        tokio::fs::rename(&part_path, &reserved_path)
            .await
            .map_err(|e| {
                AppError::with_cause(
                    ErrorCode::DownloadFailed,
                    format!("Failed renaming .part file to {}: {e}", reserved_path),
                    song.source.as_deref(),
                    e,
                )
            })?;

        Ok(())
    }
    .await;

    if let Err(err) = download_res {
        let is_paused = {
            let guard = state.lock().unwrap_or_else(|e| e.into_inner());
            guard.paused_tasks.contains(&task_id)
        };
        let is_cancelled = err.code == ErrorCode::Cancelled || cancel_token.is_cancelled();
        if is_paused && is_cancelled {
            reservation_guard.keep_reservation = true;
            let part_bytes = tokio::fs::metadata(&part_path)
                .await
                .map(|m| m.len())
                .unwrap_or(0);
            {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(t) = guard.tasks.get_mut(&task_id) {
                    t.status = TaskStatus::Paused;
                    if part_bytes > 0 {
                        t.bytes_downloaded = part_bytes;
                        if t.total_bytes > 0 {
                            t.progress_pct = ((part_bytes as f64) / (t.total_bytes as f64) * 100.0)
                                .clamp(0.0, 100.0);
                        }
                    }
                    t.error_message = None;
                    t.speed_bps = 0.0;
                    t.updated_at = now_epoch_seconds();
                }
            }
            event_bus.publish(AppEvent::DownloadStateChanged {
                timestamp: now_epoch_seconds(),
                task_id,
                status: TaskStatus::Paused,
                output_path: Some(reserved_path),
                error_message: None,
                warning_message: None,
                song_info: event_song_snapshot(&song),
            });
            return;
        }

        let _ = tokio::fs::remove_file(&part_path).await;
        let (status, err_msg) = if is_cancelled {
            (TaskStatus::Cancelled, "Cancelled".to_string())
        } else {
            (TaskStatus::Failed, err.to_string())
        };
        {
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            guard.paused_tasks.remove(&task_id);
            guard.resume_meta.remove(&task_id);
            if let Some(t) = guard.tasks.get_mut(&task_id) {
                t.status = status;
                t.error_message = Some(err_msg.clone());
                t.speed_bps = 0.0;
                t.updated_at = now_epoch_seconds();
            }
        }
        event_bus.publish(AppEvent::DownloadStateChanged {
            timestamp: now_epoch_seconds(),
            task_id,
            status,
            output_path: Some(reserved_path),
            error_message: Some(err_msg),
            warning_message: None,
            song_info: event_song_snapshot(&song),
        });
        return;
    }

    // 3. Tagging phase (cancellable, otherwise non-fatal)
    {
        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(t) = guard.tasks.get_mut(&task_id) {
            t.status = TaskStatus::Tagging;
            t.updated_at = now_epoch_seconds();
        }
    }
    event_bus.publish(AppEvent::DownloadStateChanged {
        timestamp: now_epoch_seconds(),
        task_id: task_id.clone(),
        status: TaskStatus::Tagging,
        output_path: Some(reserved_path.clone()),
        error_message: None,
        warning_message: None,
        song_info: event_song_snapshot(&song),
    });

    let tag_res = tag_writer
        .process(
            &mut song,
            Path::new(&reserved_path),
            cfg.auto_supplement_tags,
            cfg.overwrite_tags,
            &cancel_token,
        )
        .await;

    if cancel_token.is_cancelled() {
        {
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            guard.paused_tasks.remove(&task_id);
            guard.resume_meta.remove(&task_id);
            if let Some(t) = guard.tasks.get_mut(&task_id) {
                t.status = TaskStatus::Cancelled;
                t.error_message = Some("Cancelled".to_string());
                t.speed_bps = 0.0;
                t.updated_at = now_epoch_seconds();
            }
        }
        event_bus.publish(AppEvent::DownloadStateChanged {
            timestamp: now_epoch_seconds(),
            task_id,
            status: TaskStatus::Cancelled,
            output_path: Some(reserved_path),
            error_message: Some("Cancelled".to_string()),
            warning_message: None,
            song_info: event_song_snapshot(&song),
        });
        return;
    }

    let warning_message = tag_res.warning_message();

    let final_size = tokio::fs::metadata(&reserved_path)
        .await
        .map(|m| m.len())
        .unwrap_or_else(|_| {
            state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .tasks
                .get(&task_id)
                .map(|t| t.bytes_downloaded)
                .unwrap_or(0)
        });

    song.downloaded_contents = None;
    let completed_at = now_epoch_seconds();
    let completed_snapshot = {
        let guard = state.lock().unwrap_or_else(|e| e.into_inner());
        guard.tasks.get(&task_id).cloned().map(|mut t| {
            t.status = TaskStatus::Completed;
            t.song_info = song.clone();
            t.bytes_downloaded = final_size;
            if t.total_bytes == 0 {
                t.total_bytes = final_size;
            }
            t.progress_pct = 100.0;
            t.speed_bps = 0.0;
            t.output_path = Some(reserved_path.clone());
            t.warning_message = warning_message.clone();
            t.updated_at = completed_at;
            t
        })
    };

    if let (Some(cb), Some(completed_task)) = (on_completed.as_ref().cloned(), completed_snapshot) {
        // Run blocking history serialization/disk I/O on Tokio's blocking pool so it never
        // stalls async worker threads, while still finishing before `TaskStatus::Completed` is published.
        let _ = tokio::task::spawn_blocking(move || cb(&completed_task)).await;
    }

    let snap_total = {
        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
        guard.paused_tasks.remove(&task_id);
        guard.resume_meta.remove(&task_id);
        if let Some(t) = guard.tasks.get_mut(&task_id) {
            t.status = TaskStatus::Completed;
            t.song_info = song.clone();
            t.bytes_downloaded = final_size;
            if t.total_bytes == 0 {
                t.total_bytes = final_size;
            }
            t.progress_pct = 100.0;
            t.speed_bps = 0.0;
            t.output_path = Some(reserved_path.clone());
            t.warning_message = warning_message.clone();
            t.updated_at = completed_at;
            t.total_bytes
        } else {
            final_size
        }
    };

    event_bus.publish(AppEvent::DownloadProgress {
        timestamp: now_epoch_seconds(),
        task_id: task_id.clone(),
        bytes_downloaded: final_size,
        total_bytes: snap_total,
        speed_bps: 0.0,
        progress_pct: 100.0,
    });
    event_bus.publish(AppEvent::DownloadStateChanged {
        timestamp: now_epoch_seconds(),
        task_id,
        status: TaskStatus::Completed,
        output_path: Some(reserved_path),
        error_message: None,
        warning_message,
        song_info: event_song_snapshot(&song),
    });
}

async fn download_preloaded_bytes<F>(
    song: &SongInfo,
    part_path: &Path,
    cancel: &CancellationToken,
    on_progress: &F,
) -> Result<(), AppError>
where
    F: Fn(u64, u64, f64, bool),
{
    let data = song.downloaded_contents.as_deref().unwrap_or(&[]);
    let total = data.len() as u64;
    let chunk_size = song.chunk_size.max(4096);
    let mut file = tokio::fs::File::create(part_path).await.map_err(|e| {
        AppError::with_cause(
            ErrorCode::DownloadFailed,
            format!("Failed creating .part file {}: {e}", part_path.display()),
            song.source.as_deref(),
            e,
        )
    })?;

    let mut downloaded = 0u64;
    let start_ts = Instant::now();
    for chunk in data.chunks(chunk_size) {
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("Cancelled", song.source.as_deref()));
        }
        file.write_all(chunk).await.map_err(|e| {
            AppError::with_cause(
                ErrorCode::DownloadFailed,
                format!("Failed writing .part file: {e}"),
                song.source.as_deref(),
                e,
            )
        })?;
        downloaded += chunk.len() as u64;
        let elapsed = start_ts.elapsed().as_secs_f64().max(1e-6);
        on_progress(
            downloaded,
            total,
            downloaded as f64 / elapsed,
            downloaded >= total,
        );
    }
    file.flush().await.map_err(|e| {
        AppError::with_cause(
            ErrorCode::DownloadFailed,
            format!("Failed flushing .part file: {e}"),
            song.source.as_deref(),
            e,
        )
    })?;
    Ok(())
}

/// Parse an HTTP `Content-Range` header into `(range_start, total_size)`.
///
/// Examples:
/// - `bytes 1024-2047/4096` -> `Some((Some(1024), Some(4096)))`
/// - `bytes 1024-2047/*` -> `Some((Some(1024), None))`
/// - `bytes */4096` -> `Some((None, Some(4096)))`
fn parse_content_range(header: &str) -> Option<(Option<u64>, Option<u64>)> {
    let trimmed = header.trim();
    let rest = trimmed
        .strip_prefix("bytes ")
        .or_else(|| trimmed.strip_prefix("BYTES "))
        .or_else(|| {
            trimmed
                .split_once(' ')
                .and_then(|(unit, r)| unit.eq_ignore_ascii_case("bytes").then_some(r))
        })?
        .trim();
    let (range_part, total_part) = rest.split_once('/')?;
    let total = if total_part.trim() == "*" {
        None
    } else {
        Some(total_part.trim().parse::<u64>().ok()?)
    };
    let start = if range_part.trim() == "*" {
        None
    } else {
        let (s, _e) = range_part.trim().split_once('-')?;
        Some(s.trim().parse::<u64>().ok()?)
    };
    Some((start, total))
}

async fn download_http_stream<F>(
    http_client: &HttpClient,
    song: &SongInfo,
    part_path: &Path,
    cancel: &CancellationToken,
    max_retries: usize,
    resume_meta: &mut ResumeMeta,
    on_progress: &F,
) -> Result<(), AppError>
where
    F: Fn(u64, u64, f64, bool),
{
    let url = song.download_url.as_deref().unwrap_or("");
    let max_stream_retries = max_retries.saturating_sub(1).min(4);
    let mut attempt = 0usize;
    let mut force_restart_from_zero = false;

    loop {
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("Cancelled", song.source.as_deref()));
        }

        let existing_len = if force_restart_from_zero {
            force_restart_from_zero = false;
            0
        } else {
            tokio::fs::metadata(part_path)
                .await
                .map(|m| m.len())
                .unwrap_or(0)
        };

        let mut base_headers = song.default_download_headers.clone();
        if existing_len > 0 {
            base_headers.insert("Range".to_string(), format!("bytes={existing_len}-"));
            // RFC 9110 §13.1.5: If-Range requires a strong ETag (never `W/"..."`) or HTTP-date.
            let strong_etag = resume_meta
                .etag
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty() && !v.starts_with("W/") && !v.starts_with("w/"));
            if let Some(validator) = strong_etag.or_else(|| {
                resume_meta
                    .last_modified
                    .as_deref()
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
            }) {
                base_headers.insert("If-Range".to_string(), validator.to_string());
            }
        }

        let opts = HttpRequestOptions {
            source_id: song.source.clone(),
            phase: RequestPhase::Download,
            base_headers,
            base_cookies: if song.default_download_cookies.is_empty() {
                None
            } else {
                Some(CookieInput::Map(song.default_download_cookies.clone()))
            },
            raise_for_status: existing_len == 0,
            tls_fallback: true,
            ..Default::default()
        };

        let mut resp = http_client.get_stream(url, opts, cancel.clone()).await?;

        if existing_len > 0 && resp.status_code == 416 {
            let range_total = resp
                .header("content-range")
                .and_then(parse_content_range)
                .and_then(|(_, total)| total);
            if range_total.is_some_and(|total| total > 0 && existing_len == total) {
                on_progress(existing_len, existing_len, 0.0, true);
                return Ok(());
            }
            // Stale or oversized .part file: discard and restart from byte 0 once.
            let _ = tokio::fs::remove_file(part_path).await;
            *resume_meta = ResumeMeta::default();
            force_restart_from_zero = true;
            continue;
        }

        if resp.status_code >= 400 {
            let retryable_http = matches!(resp.status_code, 408 | 429 | 500..=599);
            if existing_len > 0 && retryable_http && attempt < max_stream_retries {
                attempt += 1;
                tokio::select! {
                    _ = cancel.cancelled() => {
                        return Err(AppError::cancelled("Cancelled", song.source.as_deref()));
                    }
                    _ = tokio::time::sleep(Duration::from_millis(250 * attempt as u64)) => {}
                }
                continue;
            }
            return Err(AppError::with_source(
                ErrorCode::NetworkError,
                format!("HTTP {} for {}", resp.status_code, resp.url),
                song.source.as_deref(),
            ));
        }

        if resp.status_code == 200 {
            // Clear stale validators when server restarts with a fresh full 200 OK representation.
            *resume_meta = ResumeMeta::default();
        }
        if let Some(etag) = resp
            .header("etag")
            .map(str::trim)
            .filter(|v| !v.is_empty() && !v.starts_with("W/") && !v.starts_with("w/"))
        {
            resume_meta.etag = Some(etag.to_string());
        }
        if let Some(lm) = resp
            .header("last-modified")
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            resume_meta.last_modified = Some(lm.to_string());
        }

        let header_content_length = resp
            .header("content-length")
            .and_then(|v| v.trim().parse::<u64>().ok());

        let (append_mode, initial_offset, expected_total_bytes) =
            if existing_len > 0 && resp.status_code == 206 {
                let parsed_cr = resp.header("content-range").and_then(parse_content_range);
                match parsed_cr {
                    Some((Some(start), total_opt)) if start == existing_len => {
                        let expected_total = total_opt.or_else(|| {
                            header_content_length.map(|cl| existing_len.saturating_add(cl))
                        });
                        (true, existing_len, expected_total)
                    }
                    _ => {
                        // Server returned a mismatched 206 Content-Range; restart cleanly from 0.
                        let _ = tokio::fs::remove_file(part_path).await;
                        *resume_meta = ResumeMeta::default();
                        force_restart_from_zero = true;
                        continue;
                    }
                }
            } else {
                (false, 0u64, header_content_length)
            };

        let total_bytes = expected_total_bytes.unwrap_or_else(|| song.file_size_bytes.unwrap_or(0));

        let mut file = if append_mode {
            tokio::fs::OpenOptions::new()
                .write(true)
                .append(true)
                .open(part_path)
                .await
                .map_err(|e| {
                    AppError::with_cause(
                        ErrorCode::DownloadFailed,
                        format!(
                            "Failed opening .part file for resume {}: {e}",
                            part_path.display()
                        ),
                        song.source.as_deref(),
                        e,
                    )
                })?
        } else {
            tokio::fs::File::create(part_path).await.map_err(|e| {
                AppError::with_cause(
                    ErrorCode::DownloadFailed,
                    format!("Failed creating .part file {}: {e}", part_path.display()),
                    song.source.as_deref(),
                    e,
                )
            })?
        };

        let mut downloaded = initial_offset;
        let mut session_bytes = 0u64;
        let start_ts = Instant::now();
        if initial_offset > 0 {
            on_progress(downloaded, total_bytes, 0.0, true);
        }

        let mut stream_err: Option<AppError> = None;
        loop {
            if cancel.is_cancelled() {
                let _ = file.flush().await;
                return Err(AppError::cancelled("Cancelled", song.source.as_deref()));
            }
            let chunk = tokio::select! {
                _ = cancel.cancelled() => {
                    let _ = file.flush().await;
                    return Err(AppError::cancelled("Cancelled", song.source.as_deref()));
                }
                res = resp.next_chunk() => {
                    match res {
                        Ok(opt) => opt,
                        Err(e) => {
                            if cancel.is_cancelled() || e.code == ErrorCode::Cancelled {
                                let _ = file.flush().await;
                                return Err(AppError::cancelled("Cancelled", song.source.as_deref()));
                            }
                            stream_err = Some(e);
                            break;
                        }
                    }
                }
            };
            let Some(bytes) = chunk else {
                break;
            };
            if bytes.is_empty() {
                continue;
            }
            file.write_all(&bytes).await.map_err(|e| {
                AppError::with_cause(
                    ErrorCode::DownloadFailed,
                    format!("Failed writing .part file: {e}"),
                    song.source.as_deref(),
                    e,
                )
            })?;
            let n = bytes.len() as u64;
            downloaded = downloaded.saturating_add(n);
            session_bytes = session_bytes.saturating_add(n);
            let elapsed = start_ts.elapsed().as_secs_f64().max(1e-6);
            on_progress(
                downloaded,
                total_bytes,
                session_bytes as f64 / elapsed,
                false,
            );
        }

        if cancel.is_cancelled() {
            let _ = file.flush().await;
            return Err(AppError::cancelled("Cancelled", song.source.as_deref()));
        }

        file.flush().await.map_err(|e| {
            AppError::with_cause(
                ErrorCode::DownloadFailed,
                format!("Failed flushing .part file: {e}"),
                song.source.as_deref(),
                e,
            )
        })?;
        drop(file);

        if let Some(err) = stream_err {
            if attempt < max_stream_retries {
                attempt += 1;
                let backoff_ms = 300u64.saturating_mul(1u64 << (attempt - 1).min(4));
                tracing::debug!(
                    "Mid-stream download error (attempt {}/{}), resuming from {} bytes after {}ms: {}",
                    attempt,
                    max_stream_retries,
                    downloaded,
                    backoff_ms,
                    err
                );
                tokio::select! {
                    _ = cancel.cancelled() => {
                        return Err(AppError::cancelled("Cancelled", song.source.as_deref()));
                    }
                    _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {}
                }
                continue;
            }
            return Err(err);
        }

        if let Some(expected_len) = expected_total_bytes {
            if expected_len > 0 && downloaded != expected_len {
                if downloaded < expected_len && attempt < max_stream_retries {
                    attempt += 1;
                    let backoff_ms = 300u64.saturating_mul(1u64 << (attempt - 1).min(4));
                    tracing::debug!(
                        "Truncated stream ({}/{} bytes), resuming attempt {}/{} after {}ms",
                        downloaded,
                        expected_len,
                        attempt,
                        max_stream_retries,
                        backoff_ms
                    );
                    tokio::select! {
                        _ = cancel.cancelled() => {
                            return Err(AppError::cancelled("Cancelled", song.source.as_deref()));
                        }
                        _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {}
                    }
                    continue;
                }
                return Err(AppError::with_source(
                    ErrorCode::DownloadFailed,
                    format!(
                        "Download truncated: expected {expected_len} bytes, received {downloaded} bytes."
                    ),
                    song.source.as_deref(),
                ));
            }
        }

        let elapsed = start_ts.elapsed().as_secs_f64().max(1e-6);
        let final_total = if total_bytes > 0 {
            total_bytes
        } else {
            downloaded
        };
        on_progress(
            downloaded,
            final_total,
            session_bytes as f64 / elapsed,
            true,
        );
        return Ok(());
    }
}

// Re-export unused types check helper if needed
#[allow(dead_code)]
fn _unused_types_anchor(_: BTreeMap<String, String>, _: RequestOverrides) {}
