//! Leaf domain models, configuration, error types, event bus, logging, and path legalization.

pub mod config;
pub mod env;
pub mod events;
pub mod history;
pub mod logging;
pub mod lrc;
pub mod models;
pub mod playlists;
pub mod session;

pub use config::{
    default_config_path, default_enabled_sources, default_history_path, default_log_dir,
    default_playlists_path, default_preview_cache_dir, default_preview_cache_max_mb,
    default_preview_quality, default_session_path, default_source_search_timeout_s,
    default_tools_dir, default_work_dir, merge_request_overrides, parse_cookies_str_to_map,
    AppConfig, CookieInput, ProxyConfig, RequestOverrides, RequestPhase, ResolvedRequestOptions,
    SourceOverrideConfig,
};
pub use env::{DependencyItem, DependencyStatus, EnvironmentReport};
pub use events::{now_epoch_seconds, AppEvent, EventBus, EventListener, WakeupCallback};
pub use history::{
    song_history_key, DownloadHistoryEntry, DownloadHistoryStore, MAX_HISTORY_ENTRIES,
};
pub use logging::{
    build_logging_subscriber, has_valid_stderr_handle, setup_logging, LogEntry, LogSystemHandle,
    LoggingConfig, RingBufferHandle, RingBufferLayer,
};
pub use lrc::{active_lrc_index, format_duration_ms, parse_lrc, LrcLine};
pub use models::{
    is_valid_audio_ext, lexical_absolute, map_ext_alias, normalize_ext, sanitize_filename_windows,
    sanitize_filepath_windows, valid_audio_exts, AccentColor, AppError, AudioProbeResult,
    DownloadTask, ErrorCode, PlaybackSnapshot, PlaybackStatus, PlaylistResult, QualityPreference,
    SearchRequest, SongInfo, TaskStatus, ThemeMode, VALID_AUDIO_EXTS_LIST,
};
pub use playlists::{
    LocalPlaylist, LocalPlaylistStore, LocalTrackEntry, FAVORITES_PLAYLIST_ID,
    FAVORITES_PLAYLIST_NAME, MAX_LOCAL_PLAYLISTS, MAX_TRACKS_PER_PLAYLIST,
};
pub use session::{DesktopLyricsSession, PlaybackSession, MAX_SESSION_QUEUE_TRACKS};

pub fn crate_name() -> &'static str {
    "zusic-core"
}

#[cfg(test)]
mod tests;
