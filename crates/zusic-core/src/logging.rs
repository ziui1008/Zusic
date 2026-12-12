//! File and GUI ring-buffer logging utilities (`windows_subsystem = "windows"` null-stderr safe).

use std::collections::VecDeque;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::Local;
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::Layer;

use crate::config::default_log_dir;
use crate::events::{now_epoch_seconds, AppEvent, EventBus};
use crate::models::{AppError, ErrorCode};

#[derive(Debug, Clone, PartialEq)]
pub struct LogEntry {
    pub timestamp: f64,
    pub level: String,
    pub logger_name: String,
    pub message: String,
    pub formatted: String,
}

struct RingBufferInner {
    records: Mutex<VecDeque<LogEntry>>,
    max_records: usize,
    event_bus: Mutex<Option<Arc<EventBus>>>,
}

#[derive(Clone)]
pub struct RingBufferHandle {
    inner: Arc<RingBufferInner>,
}

impl RingBufferHandle {
    pub fn new(max_records: usize, event_bus: Option<Arc<EventBus>>) -> Self {
        Self {
            inner: Arc::new(RingBufferInner {
                records: Mutex::new(VecDeque::new()),
                max_records: max_records.max(1),
                event_bus: Mutex::new(event_bus),
            }),
        }
    }

    pub fn set_event_bus(&self, event_bus: Option<Arc<EventBus>>) {
        let mut guard = self
            .inner
            .event_bus
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *guard = event_bus;
    }

    pub fn push_entry(&self, entry: LogEntry) {
        {
            let mut records = self.inner.records.lock().unwrap_or_else(|e| e.into_inner());
            while records.len() >= self.inner.max_records {
                records.pop_front();
            }
            records.push_back(entry.clone());
        }

        let bus = {
            let guard = self
                .inner
                .event_bus
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            guard.clone()
        };
        if let Some(bus) = bus {
            bus.publish(AppEvent::Log {
                timestamp: entry.timestamp,
                level: entry.level,
                logger_name: entry.logger_name,
                message: entry.formatted,
            });
        }
    }

    pub fn get_records(&self) -> Vec<LogEntry> {
        let records = self.inner.records.lock().unwrap_or_else(|e| e.into_inner());
        records.iter().cloned().collect()
    }

    pub fn clear(&self) {
        let mut records = self.inner.records.lock().unwrap_or_else(|e| e.into_inner());
        records.clear();
    }
}

#[derive(Default)]
struct MessageVisitor {
    message: Option<String>,
    extras: Vec<(String, String)>,
}

impl Visit for MessageVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = Some(value.to_string());
        } else {
            self.extras
                .push((field.name().to_string(), value.to_string()));
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            self.message = Some(format!("{value:?}"));
        } else {
            self.extras
                .push((field.name().to_string(), format!("{value:?}")));
        }
    }
}

pub struct RingBufferLayer {
    handle: RingBufferHandle,
    level_filter: LevelFilter,
}

impl RingBufferLayer {
    pub fn new(handle: RingBufferHandle, level_filter: LevelFilter) -> Self {
        Self {
            handle,
            level_filter,
        }
    }
}

impl<S> Layer<S> for RingBufferLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();
        if *meta.level() > self.level_filter {
            return;
        }
        let mut visitor = MessageVisitor::default();
        event.record(&mut visitor);

        let mut msg = visitor.message.unwrap_or_default();
        if !visitor.extras.is_empty() {
            let extra_str: Vec<String> = visitor
                .extras
                .into_iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect();
            if msg.is_empty() {
                msg = extra_str.join(" ");
            } else {
                msg = format!("{msg} {}", extra_str.join(" "));
            }
        }

        let level = meta.level().to_string();
        let logger_name = meta.target().to_string();
        let ts_str = Local::now().format("%Y-%m-%d %H:%M:%S,%3f").to_string();
        let formatted = format!("{ts_str} [{level}] {logger_name}: {msg}");

        self.handle.push_entry(LogEntry {
            timestamp: now_epoch_seconds(),
            level,
            logger_name,
            message: msg,
            formatted,
        });
    }
}

const MAX_LOG_FILE_BYTES: u64 = 10 * 1024 * 1024;

/// Immediate-flush synchronous file writer wrapped in a `Mutex` with simple size-based rotation.
#[derive(Clone)]
pub struct SyncFileMakeWriter {
    inner: Arc<Mutex<RotatingLogFile>>,
}

struct RotatingLogFile {
    path: PathBuf,
    file: fs::File,
    bytes_written: u64,
}

impl SyncFileMakeWriter {
    pub fn open(path: &Path) -> std::io::Result<Self> {
        let f = OpenOptions::new().create(true).append(true).open(path)?;
        let initial_len = f.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Self {
            inner: Arc::new(Mutex::new(RotatingLogFile {
                path: path.to_path_buf(),
                file: f,
                bytes_written: initial_len,
            })),
        })
    }
}

pub struct SyncFileWriterGuard {
    inner: Arc<Mutex<RotatingLogFile>>,
}

impl Write for SyncFileWriterGuard {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.bytes_written.saturating_add(buf.len() as u64) > MAX_LOG_FILE_BYTES {
            let _ = guard.file.flush();
            let rotated = guard.path.with_file_name(format!(
                "{}.1",
                guard
                    .path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("zusic.log")
            ));
            let _ = fs::remove_file(&rotated);
            if fs::rename(&guard.path, &rotated).is_ok() {
                if let Ok(fresh) = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&guard.path)
                {
                    guard.file = fresh;
                    guard.bytes_written = 0;
                }
            }
        }
        let n = guard.file.write(buf)?;
        guard.bytes_written = guard.bytes_written.saturating_add(n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.file.flush()
    }
}

impl<'a> MakeWriter<'a> for SyncFileMakeWriter {
    type Writer = SyncFileWriterGuard;

    fn make_writer(&'a self) -> Self::Writer {
        SyncFileWriterGuard {
            inner: Arc::clone(&self.inner),
        }
    }
}

/// Returns `true` when `STD_ERROR_HANDLE` is valid and non-null on Windows (`#![windows_subsystem = "windows"]` safe).
#[cfg(windows)]
pub fn has_valid_stderr_handle() -> bool {
    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE};
    let handle: HANDLE = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
    !handle.is_null() && handle != INVALID_HANDLE_VALUE
}

#[cfg(not(windows))]
pub fn has_valid_stderr_handle() -> bool {
    true
}

#[derive(Debug, Clone)]
pub struct LoggingConfig {
    pub level: LevelFilter,
    pub log_dir: Option<PathBuf>,
    pub log_filename: String,
    pub max_records: usize,
    pub enable_file: bool,
    pub enable_stream: bool,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            level: LevelFilter::INFO,
            log_dir: None,
            log_filename: "zusic.log".to_string(),
            max_records: 1000,
            enable_file: true,
            enable_stream: true,
        }
    }
}

pub struct LogSystemHandle {
    pub ring: RingBufferHandle,
    pub log_file: Option<PathBuf>,
}

/// Build a scoped subscriber + ring-buffer handle (useful in tests with `tracing::subscriber::with_default`).
pub fn build_logging_subscriber(
    cfg: &LoggingConfig,
    event_bus: Option<Arc<EventBus>>,
) -> Result<(Box<dyn Subscriber + Send + Sync>, LogSystemHandle), AppError> {
    let ring_handle = RingBufferHandle::new(cfg.max_records, event_bus);
    let ring_layer = RingBufferLayer::new(ring_handle.clone(), cfg.level);

    let mut log_file_path = None;
    let file_layer = if cfg.enable_file {
        let dir = cfg.log_dir.clone().unwrap_or_else(default_log_dir);
        fs::create_dir_all(&dir).map_err(|e| {
            AppError::with_cause(
                ErrorCode::InvalidInput,
                format!("Failed to create log directory {}", dir.display()),
                None,
                e,
            )
        })?;
        let path = dir.join(&cfg.log_filename);
        let maker = SyncFileMakeWriter::open(&path).map_err(|e| {
            AppError::with_cause(
                ErrorCode::InvalidInput,
                format!("Failed to open log file {}", path.display()),
                None,
                e,
            )
        })?;
        log_file_path = Some(path);
        Some(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(maker)
                .with_filter(cfg.level),
        )
    } else {
        None
    };

    let stream_layer = if cfg.enable_stream && has_valid_stderr_handle() {
        Some(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(std::io::stderr)
                .with_filter(cfg.level),
        )
    } else {
        None
    };

    let subscriber = tracing_subscriber::registry()
        .with(ring_layer)
        .with(file_layer)
        .with(stream_layer);

    Ok((
        Box::new(subscriber),
        LogSystemHandle {
            ring: ring_handle,
            log_file: log_file_path,
        },
    ))
}

/// Install the global tracing subscriber once for the process.
pub fn setup_logging(
    cfg: &LoggingConfig,
    event_bus: Option<Arc<EventBus>>,
) -> Result<LogSystemHandle, AppError> {
    let (subscriber, handle) = build_logging_subscriber(cfg, event_bus)?;
    let _ = subscriber.try_init();
    Ok(handle)
}
