//! Native Windows desktop GUI library modules (exposed for headless acceptance tests).

pub mod app;
pub mod cli;
pub mod desktop_lyrics;
pub mod desktop_shell;
pub mod dialogs;
pub mod discover_tab;
pub mod downloads_tab;
pub mod icons;
pub mod local_playlists_tab;
pub mod motion;
pub mod player_bar;
pub mod playlist_tab;
pub mod search_tab;
pub mod settings_tab;
pub mod table_utils;
pub mod theme;

pub use app::{ActiveTab, GuiApp, MAX_EVENTS_PER_PUMP, MAX_LOG_LINES};
pub use cli::{
    attach_console_if_needed_for_help, is_help_or_version_requested, parse_cli_args, CliArgs,
};
pub use desktop_shell::{DesktopCommand, DesktopShellBridge, DesktopShellStatus};
pub use dialogs::{
    CookieHelpDialog, EnvCheckDialog, EnvCheckDialogAction, EnvInstallViewState,
    EpisodePickerDialog, TrackDetailDialog,
};
pub use downloads_tab::DownloadsTab;
pub use player_bar::{PlayMode, PlayerBar, PlayerBarAction};
pub use playlist_tab::{BannerKind, PlaylistTab};
pub use search_tab::{CoverDisplayState, CoverLruCache, SearchTab, MAX_COVER_CACHE};
pub use settings_tab::{SettingsTab, ValidationKind, GLOBAL_OVERRIDE_KEY};
pub use table_utils::{
    compute_smart_ranked_indices, compute_visible_track_indices, detect_supported_playlist_url,
    format_song_copy_text, smart_rank_score, SortOrder, TableSortState, TrackSortColumn,
};

#[cfg(test)]
mod tests;
