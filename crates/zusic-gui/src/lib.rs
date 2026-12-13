//! Native Windows desktop GUI library modules (exposed for headless acceptance tests).

pub mod app;
pub mod cli;
pub mod dialogs;
pub mod downloads_tab;
pub mod player_bar;
pub mod playlist_tab;
pub mod search_tab;
pub mod settings_tab;
pub mod theme;

pub use app::{ActiveTab, GuiApp, MAX_EVENTS_PER_PUMP, MAX_LOG_LINES};
pub use cli::{
    attach_console_if_needed_for_help, is_help_or_version_requested, parse_cli_args, CliArgs,
};
pub use dialogs::{
    CookieHelpDialog, EnvCheckDialog, EnvCheckDialogAction, EnvInstallViewState,
    EpisodePickerDialog, TrackDetailDialog,
};
pub use downloads_tab::DownloadsTab;
pub use player_bar::PlayerBar;
pub use playlist_tab::{BannerKind, PlaylistTab};
pub use search_tab::{CoverDisplayState, CoverLruCache, SearchTab, MAX_COVER_CACHE};
pub use settings_tab::{SettingsTab, ValidationKind, GLOBAL_OVERRIDE_KEY};

#[cfg(test)]
mod tests;
