//! Thread-safe EventBus and typed worker -> GUI events.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::env::EnvironmentReport;
use crate::models::{PlaybackSnapshot, SongInfo, TaskStatus};

pub fn now_epoch_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[derive(Debug, Clone)]
pub enum AppEvent {
    SearchStarted {
        timestamp: f64,
        search_id: String,
        keyword: String,
        sources: Vec<String>,
    },
    SearchProgress {
        timestamp: f64,
        search_id: String,
        source: String,
        completed: usize,
        total: usize,
        message: String,
    },
    SearchCompleted {
        timestamp: f64,
        search_id: String,
        keyword: String,
        results: Vec<SongInfo>,
        errors: BTreeMap<String, String>,
        cancelled: bool,
    },
    SearchFailed {
        timestamp: f64,
        search_id: String,
        source: String,
        error_message: String,
        error_code: String,
    },
    /// Emitted immediately as each source finishes during multi-source search.
    SearchSourceCompleted {
        timestamp: f64,
        search_id: String,
        source: String,
        results: Vec<SongInfo>,
        error: Option<String>,
        timed_out: bool,
        completed_sources: usize,
        total_sources: usize,
        elapsed_ms: u64,
    },
    PlaylistStarted {
        timestamp: f64,
        request_id: String,
        playlist_url: String,
    },
    PlaylistProgress {
        timestamp: f64,
        request_id: String,
        source: String,
        completed: usize,
        total: usize,
        message: String,
    },
    PlaylistCompleted {
        timestamp: f64,
        request_id: String,
        source: String,
        playlist_id: String,
        playlist_name: String,
        playlist_url: String,
        tracks: Vec<SongInfo>,
        failed_count: usize,
        warnings: Vec<String>,
        cancelled: bool,
    },
    PlaylistFailed {
        timestamp: f64,
        request_id: String,
        playlist_url: String,
        error_message: String,
        error_code: String,
    },
    DownloadProgress {
        timestamp: f64,
        task_id: String,
        bytes_downloaded: u64,
        total_bytes: u64,
        speed_bps: f64,
        progress_pct: f64,
    },
    DownloadStateChanged {
        timestamp: f64,
        task_id: String,
        status: TaskStatus,
        output_path: Option<String>,
        error_message: Option<String>,
        warning_message: Option<String>,
        song_info: Option<Box<SongInfo>>,
    },
    CoverFetched {
        timestamp: f64,
        identifier: String,
        cover_url: String,
        image_bytes: Vec<u8>,
        mime_type: String,
        error: Option<String>,
    },
    Log {
        timestamp: f64,
        level: String,
        logger_name: String,
        message: String,
    },
    EnvCheckCompleted {
        timestamp: f64,
        report: EnvironmentReport,
    },
    /// Emitted during startup environment & dependency preparation before EnvCheckCompleted.
    EnvCheckProgress {
        timestamp: f64,
        stage: String,
        completed: usize,
        total: usize,
        message: String,
    },
    EnvInstallProgress {
        timestamp: f64,
        dep_id: String,
        stage: String,
        bytes_downloaded: u64,
        total_bytes: u64,
        progress_pct: f64,
    },
    EnvInstallCompleted {
        timestamp: f64,
        dep_id: String,
        success: bool,
        installed_path: Option<String>,
        version: Option<String>,
        error_message: Option<String>,
        report: Option<EnvironmentReport>,
    },
    PlaybackStateChanged {
        timestamp: f64,
        snapshot: Box<PlaybackSnapshot>,
    },
}

impl AppEvent {
    pub fn event_type(&self) -> &'static str {
        match self {
            Self::SearchStarted { .. } => "SearchStartedEvent",
            Self::SearchProgress { .. } => "SearchProgressEvent",
            Self::SearchCompleted { .. } => "SearchCompletedEvent",
            Self::SearchFailed { .. } => "SearchFailedEvent",
            Self::SearchSourceCompleted { .. } => "SearchSourceCompletedEvent",
            Self::PlaylistStarted { .. } => "PlaylistStartedEvent",
            Self::PlaylistProgress { .. } => "PlaylistProgressEvent",
            Self::PlaylistCompleted { .. } => "PlaylistCompletedEvent",
            Self::PlaylistFailed { .. } => "PlaylistFailedEvent",
            Self::DownloadProgress { .. } => "DownloadProgressEvent",
            Self::DownloadStateChanged { .. } => "DownloadStateChangedEvent",
            Self::CoverFetched { .. } => "CoverFetchedEvent",
            Self::Log { .. } => "LogEvent",
            Self::EnvCheckCompleted { .. } => "EnvCheckCompletedEvent",
            Self::EnvCheckProgress { .. } => "EnvCheckProgressEvent",
            Self::EnvInstallProgress { .. } => "EnvInstallProgressEvent",
            Self::EnvInstallCompleted { .. } => "EnvInstallCompletedEvent",
            Self::PlaybackStateChanged { .. } => "PlaybackStateChangedEvent",
        }
    }

    pub fn timestamp(&self) -> f64 {
        match self {
            Self::SearchStarted { timestamp, .. }
            | Self::SearchProgress { timestamp, .. }
            | Self::SearchCompleted { timestamp, .. }
            | Self::SearchFailed { timestamp, .. }
            | Self::SearchSourceCompleted { timestamp, .. }
            | Self::PlaylistStarted { timestamp, .. }
            | Self::PlaylistProgress { timestamp, .. }
            | Self::PlaylistCompleted { timestamp, .. }
            | Self::PlaylistFailed { timestamp, .. }
            | Self::DownloadProgress { timestamp, .. }
            | Self::DownloadStateChanged { timestamp, .. }
            | Self::CoverFetched { timestamp, .. }
            | Self::Log { timestamp, .. }
            | Self::EnvCheckCompleted { timestamp, .. }
            | Self::EnvCheckProgress { timestamp, .. }
            | Self::EnvInstallProgress { timestamp, .. }
            | Self::EnvInstallCompleted { timestamp, .. }
            | Self::PlaybackStateChanged { timestamp, .. } => *timestamp,
        }
    }
}

pub type EventListener = Arc<dyn Fn(&AppEvent) + Send + Sync>;
pub type WakeupCallback = Arc<dyn Fn() + Send + Sync>;

pub const DEFAULT_EVENT_BUS_MAX_SIZE: usize = 4096;

pub struct EventBus {
    queue: Mutex<VecDeque<AppEvent>>,
    maxsize: usize,
    listeners: Mutex<Vec<EventListener>>,
    wakeup: Mutex<Option<WakeupCallback>>,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::with_max_size(DEFAULT_EVENT_BUS_MAX_SIZE)
    }
}

impl EventBus {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_max_size(maxsize: usize) -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
            maxsize,
            listeners: Mutex::new(Vec::new()),
            wakeup: Mutex::new(None),
        }
    }

    pub fn publish(&self, event: AppEvent) {
        {
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            if let AppEvent::DownloadProgress { ref task_id, .. } = event {
                if let Some(pos) = q.iter().rposition(|existing| {
                    matches!(
                        existing,
                        AppEvent::DownloadProgress { task_id: ref tid, .. } if tid == task_id
                    )
                }) {
                    q.remove(pos);
                }
            }
            if self.maxsize > 0 && q.len() >= self.maxsize {
                if let Some(pos) = q.iter().position(|existing| {
                    matches!(
                        existing,
                        AppEvent::DownloadProgress { .. } | AppEvent::Log { .. }
                    )
                }) {
                    q.remove(pos);
                } else {
                    q.pop_front();
                }
            }
            q.push_back(event.clone());
        }

        let listeners: Vec<EventListener> = {
            let guard = self.listeners.lock().unwrap_or_else(|e| e.into_inner());
            guard.clone()
        };
        for listener in listeners {
            listener(&event);
        }

        let wakeup_cb = {
            let guard = self.wakeup.lock().unwrap_or_else(|e| e.into_inner());
            guard.clone()
        };
        if let Some(cb) = wakeup_cb {
            cb();
        }
    }

    pub fn add_listener(&self, callback: EventListener) {
        let mut guard = self.listeners.lock().unwrap_or_else(|e| e.into_inner());
        guard.push(callback);
    }

    pub fn clear_listeners(&self) {
        let mut guard = self.listeners.lock().unwrap_or_else(|e| e.into_inner());
        guard.clear();
    }

    pub fn set_wakeup_callback(&self, wakeup: Option<WakeupCallback>) {
        let mut guard = self.wakeup.lock().unwrap_or_else(|e| e.into_inner());
        *guard = wakeup;
    }

    pub fn get_nowait(&self) -> Option<AppEvent> {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.pop_front()
    }

    pub fn drain(&self, max_items: usize) -> Vec<AppEvent> {
        let limit = max_items.max(1);
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let count = limit.min(q.len());
        let mut items = Vec::with_capacity(count);
        for _ in 0..count {
            if let Some(ev) = q.pop_front() {
                items.push(ev);
            }
        }
        items
    }

    pub fn clear(&self) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.clear();
    }

    pub fn qsize(&self) -> usize {
        let q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.len()
    }
}
