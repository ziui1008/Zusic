//! Headless-testable `GuiApp` state machine and `eframe::App` implementation.

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::{pos2, vec2, Color32, CornerRadius, Rect, RichText, Sense, Stroke};
use zusic_app::{SourceMetadata, ZusicAppService, MAINSTREAM_FIVE_IDS};
use zusic_core::{
    default_enabled_sources, song_history_key, AccentColor, AppConfig, AppError, AppEvent,
    DownloadTask, EnvironmentReport, LocalPlaylist, PlaybackSnapshot, PlaybackStatus,
    QualityPreference, SearchRequest, SearchSuggestion, SongInfo, ThemeMode,
};

use crate::desktop_lyrics::{DesktopLyricsAction, DesktopLyricsState};
use crate::desktop_shell::{
    CommandInterceptor, DesktopCommand, DesktopShellBridge, DesktopShellConfig, DesktopShellStatus,
};
pub use crate::dialogs::StartupPrepState;
use crate::dialogs::{
    CookieHelpDialog, EnvCheckDialog, EnvCheckDialogAction, EnvInstallViewState,
    EpisodePickerDialog, TrackDetailDialog,
};
use crate::discover_tab::{DiscoverTab, DiscoverTabAction};
use crate::downloads_tab::DownloadsTab;
use crate::icons::{icon_button, paint_icon, Icon};
use crate::local_playlists_tab::{LocalPlaylistTab, LocalPlaylistTabAction};
use crate::motion::{ease_out_cubic, UiMotionState};
use crate::player_bar::{PlayMode, PlayerBar, PlayerBarAction};
use crate::playlist_tab::{PlaylistTab, PlaylistTabAction};
use crate::search_tab::{SearchTab, SearchTabAction};
use crate::settings_tab::{SettingsTab, SettingsTabAction};
use crate::table_utils::detect_supported_playlist_url;
use crate::theme::{
    accent_color_zh, accent_swatch_color, active_theme, apply_theme_with_accent, env_stage_zh,
    paint_liquid_backdrop, quality_preference_zh, set_active_accent_color, set_active_theme_mode,
    source_display_name_zh, theme_mode_zh, thin_progress_bar,
};

pub const MAX_LOG_LINES: usize = 1000;
pub const MAX_EVENTS_PER_PUMP: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveTab {
    Search,
    Discover,
    Playlist,
    Downloads,
    Settings,
}

impl ActiveTab {
    pub fn title(&self) -> &'static str {
        match self {
            Self::Search => "搜索结果",
            Self::Discover => "发现榜单",
            Self::Playlist => "歌单解析",
            Self::Downloads => "下载管理",
            Self::Settings => "设置",
        }
    }

    pub const ALL: [ActiveTab; 5] = [
        ActiveTab::Search,
        ActiveTab::Discover,
        ActiveTab::Playlist,
        ActiveTab::Downloads,
        ActiveTab::Settings,
    ];
}

#[derive(Debug, Clone)]
pub struct PendingDownloadRequest {
    pub songs: Vec<SongInfo>,
    pub context_label: String,
    pub selected_quality: QualityPreference,
    pub clear_search_selection: bool,
    pub clear_playlist_selection: bool,
    opened_this_frame: bool,
}

#[derive(Debug, Clone, Default)]
struct TrayBgState {
    queue: Vec<SongInfo>,
    queue_index: Option<usize>,
    play_mode: PlayMode,
    shuffle_counter: u64,
    auto_skip_on_play_error: bool,
    consecutive_play_errors: u32,
    dirty_for_ui: bool,
    desktop_lyrics_open: bool,
    desktop_lyrics_locked: bool,
}

impl TrayBgState {
    fn next_song(&mut self, manual: bool) -> Option<SongInfo> {
        if self.queue.is_empty() {
            return None;
        }
        let len = self.queue.len();
        let cur = self.queue_index.unwrap_or(0).min(len - 1);
        let next_idx = match self.play_mode {
            PlayMode::SingleLoop if !manual => cur,
            PlayMode::Shuffle if len > 1 => {
                self.shuffle_counter = self
                    .shuffle_counter
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                let mut candidate = (self.shuffle_counter as usize) % len;
                if candidate == cur {
                    candidate = (cur + 1) % len;
                }
                candidate
            }
            _ => (cur + 1) % len,
        };
        self.queue_index = Some(next_idx);
        self.dirty_for_ui = true;
        self.queue.get(next_idx).cloned()
    }

    fn prev_song(&mut self) -> Option<SongInfo> {
        if self.queue.is_empty() {
            return None;
        }
        let len = self.queue.len();
        let cur = self.queue_index.unwrap_or(0).min(len - 1);
        let prev_idx = if cur == 0 { len - 1 } else { cur - 1 };
        self.queue_index = Some(prev_idx);
        self.dirty_for_ui = true;
        self.queue.get(prev_idx).cloned()
    }
}

fn build_shell_status_from_snapshot(
    snap: &PlaybackSnapshot,
    desktop_lyrics_open: bool,
    desktop_lyrics_locked: bool,
) -> DesktopShellStatus {
    let (title, artist, album, cover_url, fallback_dur_ms) = match snap.song.as_ref() {
        Some(song) => (
            song.song_name.clone().unwrap_or_default(),
            song.singers.clone().unwrap_or_default(),
            song.album.clone().unwrap_or_default(),
            song.cover_url
                .as_deref()
                .map(str::trim)
                .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
                .map(str::to_string),
            song.duration_s.filter(|&d| d > 0).map(|d| d * 1000),
        ),
        None => (String::new(), String::new(), String::new(), None, None),
    };
    let duration_ms = snap.duration_ms.or(fallback_dur_ms);
    let rounded_pos_ms = (snap.position_ms / 1000) * 1000;
    DesktopShellStatus {
        title,
        artist,
        album,
        cover_url,
        duration_ms,
        position_ms: rounded_pos_ms,
        is_playing: snap.status == PlaybackStatus::Playing,
        is_paused: snap.status == PlaybackStatus::Paused,
        desktop_lyrics_open,
        desktop_lyrics_locked,
    }
}

pub struct GuiApp {
    pub service: Arc<ZusicAppService>,
    pub withdraw_mode: bool,
    withdraw_frames_rendered: u8,
    pub shutdown_called: bool,

    // Native Windows desktop shell integration (Tray + SMTC + Global Hotkeys)
    desktop_shell: DesktopShellBridge,
    pub hidden_to_tray: Arc<AtomicBool>,
    pub force_quit_requested: bool,
    tray_bg_state: Arc<Mutex<TrayBgState>>,
    last_shell_status: Option<DesktopShellStatus>,
    last_shell_config: Option<DesktopShellConfig>,
    last_fallback_notice_key: Option<String>,
    last_session_save_at: Option<Instant>,
    last_saved_session_pos_s: u64,

    // Top bar & theme state
    pub keyword: String,
    pub quality_preference: QualityPreference,
    pub theme_mode: ThemeMode,
    pub accent_color: AccentColor,
    applied_theme_key: Option<(ThemeMode, AccentColor)>,
    pub detected_playlist_url: Option<String>,
    dismissed_playlist_url: Option<String>,
    focus_keyword_next_frame: bool,
    pub(crate) source_picker_open: bool,
    source_picker_trigger_rect: Option<Rect>,
    source_picker_opened_this_frame: bool,
    pub source_metadata: Vec<SourceMetadata>,
    pub source_checks: BTreeMap<String, bool>,
    pub active_search_id: Option<String>,
    superseded_search_ids: VecDeque<String>,

    // Audio preview player bar, smooth motion engine & desktop floating lyrics
    pub player_bar: PlayerBar,
    pub motion: UiMotionState,
    pub desktop_lyrics: DesktopLyricsState,

    // LX Music "我的列表" local playlists & search history caches
    pub active_local_playlist_id: Option<String>,
    pub local_playlists_cache: Vec<LocalPlaylist>,
    pub favorite_keys_cache: HashSet<String>,
    pub search_history_cache: Vec<String>,
    pub local_playlist_tab: LocalPlaylistTab,
    pub new_playlist_dialog_open: bool,
    new_playlist_opened_this_frame: bool,
    pub new_playlist_name: String,

    // Tabs
    pub active_tab: ActiveTab,
    pub search_tab: SearchTab,
    pub discover_tab: DiscoverTab,
    pub playlist_tab: PlaylistTab,
    pub downloads_tab: DownloadsTab,
    pub settings_tab: SettingsTab,

    // Live search suggestions (debounced 260ms)
    pub search_suggestions: Vec<SearchSuggestion>,
    pub suggest_popup_open: bool,
    suggest_anchor_rect: Option<Rect>,
    suggest_pending_query: Option<String>,
    suggest_debounce_deadline: Option<Instant>,
    suggest_rx: Option<std::sync::mpsc::Receiver<(String, Vec<SearchSuggestion>)>>,

    // Non-blocking playlist import/export native file dialogs
    playlist_import_rx: Option<std::sync::mpsc::Receiver<Option<std::path::PathBuf>>>,
    playlist_export_rx: Option<std::sync::mpsc::Receiver<(String, Option<std::path::PathBuf>)>>,

    // Modal dialogs
    pub pending_download: Option<PendingDownloadRequest>,
    pub episode_picker: Option<EpisodePickerDialog>,
    pub track_detail: Option<TrackDetailDialog>,
    pub cookie_help_open: bool,

    // Startup environment check & dependency installer
    pub env_report: Option<EnvironmentReport>,
    pub env_dialog_open: bool,
    pub env_check_triggered_by_startup: bool,
    pub active_env_install_op: Option<String>,
    pub env_install_state: EnvInstallViewState,
    pub startup_prep: StartupPrepState,

    // Log drawer & status bar
    pub logs_visible: bool,
    pub log_lines: VecDeque<String>,
    pub status_text: String,
    pub is_busy: bool,
}

impl GuiApp {
    /// Construct `GuiApp` for interactive `eframe` or `--withdraw` smoke runs.
    pub fn new(service: Arc<ZusicAppService>, withdraw_mode: bool) -> Self {
        let cfg = service.config();
        let source_metadata = service.list_source_metadata();
        let enabled_set: BTreeSet<&str> = cfg.enabled_sources.iter().map(String::as_str).collect();

        let mut source_checks = BTreeMap::new();
        for meta in &source_metadata {
            let ov_enabled = cfg
                .get_source_override(Some(&meta.source_id))
                .map(|ov| ov.enabled)
                .unwrap_or(true);
            let checked = (enabled_set.is_empty() || enabled_set.contains(meta.source_id.as_str()))
                && ov_enabled;
            source_checks.insert(meta.source_id.clone(), checked);
        }

        let mut app = Self {
            settings_tab: SettingsTab::new(&service),
            service,
            withdraw_mode,
            withdraw_frames_rendered: 0,
            shutdown_called: false,
            desktop_shell: DesktopShellBridge::disabled(),
            hidden_to_tray: Arc::new(AtomicBool::new(false)),
            force_quit_requested: false,
            tray_bg_state: Arc::new(Mutex::new(TrayBgState::default())),
            last_shell_status: None,
            last_shell_config: None,
            last_fallback_notice_key: None,
            last_session_save_at: None,
            last_saved_session_pos_s: 0,
            keyword: String::new(),
            quality_preference: cfg.quality_preference,
            theme_mode: cfg.theme_mode,
            accent_color: cfg.accent_color,
            applied_theme_key: None,
            detected_playlist_url: None,
            dismissed_playlist_url: None,
            focus_keyword_next_frame: false,
            source_picker_open: false,
            source_picker_trigger_rect: None,
            source_picker_opened_this_frame: false,
            source_metadata,
            source_checks,
            active_search_id: None,
            superseded_search_ids: VecDeque::new(),
            player_bar: PlayerBar::new(),
            motion: UiMotionState::new(),
            desktop_lyrics: DesktopLyricsState::default(),
            active_local_playlist_id: None,
            local_playlists_cache: Vec::new(),
            favorite_keys_cache: HashSet::new(),
            search_history_cache: cfg.search_history.clone(),
            local_playlist_tab: LocalPlaylistTab::new(),
            new_playlist_dialog_open: false,
            new_playlist_opened_this_frame: false,
            new_playlist_name: String::new(),
            active_tab: ActiveTab::Search,
            search_tab: SearchTab::new(),
            discover_tab: DiscoverTab::new(),
            playlist_tab: PlaylistTab::new(),
            downloads_tab: DownloadsTab::new(),
            search_suggestions: Vec::new(),
            suggest_popup_open: false,
            suggest_anchor_rect: None,
            suggest_pending_query: None,
            suggest_debounce_deadline: None,
            suggest_rx: None,
            playlist_import_rx: None,
            playlist_export_rx: None,
            pending_download: None,
            episode_picker: None,
            track_detail: None,
            cookie_help_open: false,
            env_report: None,
            env_dialog_open: false,
            env_check_triggered_by_startup: false,
            active_env_install_op: None,
            env_install_state: EnvInstallViewState::default(),
            startup_prep: StartupPrepState::default(),
            logs_visible: false,
            log_lines: VecDeque::new(),
            status_text: "就绪".to_string(),
            is_busy: false,
        };
        app.load_initial_logs();
        app.refresh_download_history_cache();
        app.refresh_local_playlists_cache();
        let saved_session = app.service.load_session();
        app.player_bar.show_bilingual_lyrics = cfg.show_bilingual_lyrics;
        app.player_bar
            .restore_from_session(&saved_session, &app.service);
        app.desktop_lyrics = DesktopLyricsState::from_session(&saved_session.desktop_lyrics);
        if withdraw_mode {
            app.desktop_lyrics.open = false;
            app.desktop_lyrics.locked = false;
        }
        app.push_state_to_tray_bg();
        set_active_theme_mode(app.theme_mode);
        set_active_accent_color(app.accent_color);
        app
    }

    pub fn refresh_local_playlists_cache(&mut self) {
        self.local_playlists_cache = self.service.local_playlists();
        self.favorite_keys_cache = self.service.favorite_song_keys();
        if let Some(ref cur_id) = self.active_local_playlist_id {
            if !self.local_playlists_cache.iter().any(|p| p.id == *cur_id) {
                self.active_local_playlist_id = None;
            }
        }
    }

    pub fn refresh_search_history_cache(&mut self) {
        self.search_history_cache = self.service.config().search_history;
    }

    pub fn toggle_favorite_song(&mut self, song: &SongInfo) -> bool {
        let fav = self.service.toggle_favorite(song);
        self.refresh_local_playlists_cache();
        let title = song.song_name.as_deref().unwrap_or("曲目");
        self.status_text = if fav {
            format!("已收藏到「我喜欢的音乐」：{title}")
        } else {
            format!("已取消喜欢：{title}")
        };
        fav
    }

    pub fn enqueue_play_next(&mut self, song: SongInfo) {
        let title = song
            .song_name
            .clone()
            .unwrap_or_else(|| "未知歌曲".to_string());
        if self.player_bar.queue.is_empty() && self.player_bar.snapshot.song.is_none() {
            self.start_preview_song(song);
            return;
        }
        self.player_bar.insert_play_next(song);
        self.status_text = format!("已加入下一首播放：{title}");
    }

    pub fn trigger_cross_source_search(&mut self, query: String) {
        let q = query.trim().to_string();
        if q.is_empty() {
            return;
        }
        self.keyword = q;
        self.active_local_playlist_id = None;
        self.player_bar.lyrics_panel_open = false;
        self.active_tab = ActiveTab::Search;
        self.motion.trigger_tab_fade();
        self.trigger_search();
    }

    pub fn refresh_download_history_cache(&mut self) {
        let keys = self.service.downloaded_history_keys();
        let count = self.service.list_download_history().len();
        self.search_tab.downloaded_keys = keys.clone();
        self.playlist_tab.downloaded_keys = keys;
        self.downloads_tab.history_count = count;
        self.downloads_tab.history_dirty = false;
    }

    /// Construct a headless `GuiApp` for automated tests without an `egui::Context` or HWND.
    pub fn new_headless(service: Arc<ZusicAppService>) -> Self {
        Self::new(service, false)
    }

    /// Register `EventBus` wakeup callback to trigger immediate `egui` repaints from worker threads.
    pub fn attach_egui_wakeup(&self, ctx: &egui::Context) {
        let ctx_clone = ctx.clone();
        self.service
            .event_bus()
            .set_wakeup_callback(Some(Arc::new(move || {
                ctx_clone.request_repaint();
            })));
    }

    /// Start the unified Windows desktop shell integration (Tray + SMTC + Global Hotkeys)
    /// and register the hidden-to-tray background playback listener.
    pub fn attach_desktop_shell(&mut self, ctx: &egui::Context) {
        if self.withdraw_mode || self.desktop_shell.is_active() {
            return;
        }
        let cfg = self.service.config();
        let shell_cfg = DesktopShellConfig {
            enable_tray: true,
            enable_hotkeys: cfg.enable_global_hotkeys,
            enable_smtc: cfg.enable_smtc,
        };
        self.push_state_to_tray_bg();

        let hidden_flag = Arc::clone(&self.hidden_to_tray);
        let bg_state = Arc::clone(&self.tray_bg_state);
        let svc_ic = Arc::clone(&self.service);
        let interceptor: CommandInterceptor = Arc::new(move |cmd: DesktopCommand| {
            if !hidden_flag.load(Ordering::Acquire) {
                return false;
            }
            match cmd {
                DesktopCommand::TogglePlayPause => {
                    let cur = svc_ic.playback_snapshot();
                    match cur.status {
                        PlaybackStatus::Playing | PlaybackStatus::Paused => {
                            let _ = svc_ic.preview_toggle_pause();
                        }
                        PlaybackStatus::Idle | PlaybackStatus::Error => {
                            let song = {
                                let g = bg_state.lock().unwrap_or_else(|e| e.into_inner());
                                g.queue_index
                                    .and_then(|idx| g.queue.get(idx))
                                    .cloned()
                                    .or_else(|| cur.song.clone())
                            };
                            if let Some(s) = song {
                                let _ = svc_ic.start_preview_play(s);
                            }
                        }
                        PlaybackStatus::Loading => {}
                    }
                    true
                }
                DesktopCommand::Play => {
                    let cur = svc_ic.playback_snapshot();
                    match cur.status {
                        PlaybackStatus::Paused => {
                            let _ = svc_ic.preview_resume();
                        }
                        PlaybackStatus::Idle | PlaybackStatus::Error => {
                            let song = {
                                let g = bg_state.lock().unwrap_or_else(|e| e.into_inner());
                                g.queue_index
                                    .and_then(|idx| g.queue.get(idx))
                                    .cloned()
                                    .or_else(|| cur.song.clone())
                            };
                            if let Some(s) = song {
                                let _ = svc_ic.start_preview_play(s);
                            }
                        }
                        _ => {}
                    }
                    true
                }
                DesktopCommand::Pause => {
                    let _ = svc_ic.preview_pause();
                    true
                }
                DesktopCommand::Stop => {
                    let _ = svc_ic.preview_stop();
                    true
                }
                DesktopCommand::Prev => {
                    let song = {
                        let mut g = bg_state.lock().unwrap_or_else(|e| e.into_inner());
                        g.consecutive_play_errors = 0;
                        g.prev_song()
                    };
                    if let Some(s) = song {
                        let _ = svc_ic.start_preview_play(s);
                    }
                    true
                }
                DesktopCommand::Next => {
                    let song = {
                        let mut g = bg_state.lock().unwrap_or_else(|e| e.into_inner());
                        g.consecutive_play_errors = 0;
                        g.next_song(true)
                    };
                    if let Some(s) = song {
                        let _ = svc_ic.start_preview_play(s);
                    }
                    true
                }
                DesktopCommand::SeekToMs(ms) => {
                    let _ = svc_ic.preview_seek(ms);
                    true
                }
                DesktopCommand::ToggleFavorite => {
                    if let Some(song) = svc_ic.playback_snapshot().song {
                        let _ = svc_ic.toggle_favorite(&song);
                        let mut g = bg_state.lock().unwrap_or_else(|e| e.into_inner());
                        g.dirty_for_ui = true;
                    }
                    true
                }
                DesktopCommand::ShowMainWindow
                | DesktopCommand::ToggleDesktopLyrics
                | DesktopCommand::ToggleDesktopLyricsLock
                | DesktopCommand::QuitApp => false,
            }
        });

        self.desktop_shell =
            DesktopShellBridge::start(ctx.clone(), shell_cfg, None, Some(interceptor));
        self.last_shell_config = Some(shell_cfg);

        // Register background EventBus listener so natural track EOF & auto-skip work reliably
        // even while the main window is hidden to the system tray (when `egui` pauses WM_PAINT).
        let status_updater = self.desktop_shell.status_updater();
        let hidden_ev = Arc::clone(&self.hidden_to_tray);
        let bg_ev = Arc::clone(&self.tray_bg_state);
        let svc_ev = Arc::clone(&self.service);
        self.service
            .event_bus()
            .add_listener(Arc::new(move |event: &AppEvent| {
                let AppEvent::PlaybackStateChanged { snapshot, .. } = event else {
                    return;
                };
                if !hidden_ev.load(Ordering::Acquire) {
                    return;
                }
                let (lrc_open, lrc_locked) = {
                    let g = bg_ev.lock().unwrap_or_else(|e| e.into_inner());
                    (g.desktop_lyrics_open, g.desktop_lyrics_locked)
                };
                if let Some(ref updater) = status_updater {
                    updater(build_shell_status_from_snapshot(
                        snapshot, lrc_open, lrc_locked,
                    ));
                }

                if snapshot.status == PlaybackStatus::Playing {
                    let mut g = bg_ev.lock().unwrap_or_else(|e| e.into_inner());
                    g.consecutive_play_errors = 0;
                    return;
                }

                if snapshot.ended_naturally
                    && snapshot.status == PlaybackStatus::Idle
                    && snapshot.song.is_some()
                {
                    let next = {
                        let mut g = bg_ev.lock().unwrap_or_else(|e| e.into_inner());
                        g.next_song(false)
                    };
                    if let Some(song) = next {
                        let _ = svc_ev.start_preview_play(song);
                    }
                    return;
                }

                if snapshot.status == PlaybackStatus::Error {
                    let next = {
                        let mut g = bg_ev.lock().unwrap_or_else(|e| e.into_inner());
                        if !g.auto_skip_on_play_error || g.queue.len() <= 1 {
                            None
                        } else {
                            g.consecutive_play_errors = g.consecutive_play_errors.saturating_add(1);
                            let cap = (g.queue.len().min(3)) as u32;
                            if g.consecutive_play_errors <= cap {
                                g.next_song(true)
                            } else {
                                None
                            }
                        }
                    };
                    if let Some(song) = next {
                        let _ = svc_ev.start_preview_play(song);
                    }
                }
            }));

        self.sync_desktop_shell_status();
    }

    fn push_state_to_tray_bg(&self) {
        let mut g = self.tray_bg_state.lock().unwrap_or_else(|e| e.into_inner());
        g.queue = self.player_bar.queue.clone();
        g.queue_index = self.player_bar.queue_index;
        g.play_mode = self.player_bar.play_mode;
        g.shuffle_counter = self.player_bar.shuffle_counter;
        g.auto_skip_on_play_error = self.service.config().auto_skip_on_play_error;
        g.consecutive_play_errors = self.player_bar.consecutive_play_errors;
        g.desktop_lyrics_open = self.desktop_lyrics.open;
        g.desktop_lyrics_locked = self.desktop_lyrics.locked;
    }

    fn reconcile_tray_bg_state(&mut self) {
        let updated = {
            let mut g = self.tray_bg_state.lock().unwrap_or_else(|e| e.into_inner());
            if !g.dirty_for_ui {
                None
            } else {
                g.dirty_for_ui = false;
                Some((g.queue_index, g.shuffle_counter, g.consecutive_play_errors))
            }
        };
        if let Some((idx, counter, errs)) = updated {
            self.player_bar.queue_index = idx;
            self.player_bar.shuffle_counter = counter;
            self.player_bar.consecutive_play_errors = errs;
            self.player_bar
                .sync_snapshot(self.service.playback_snapshot());
            self.refresh_local_playlists_cache();
        }
    }

    pub fn save_playback_session(&mut self) {
        if self.withdraw_mode {
            return;
        }
        let session = self.player_bar.export_session(&self.desktop_lyrics);
        if let Err(err) = self.service.save_session(&session) {
            tracing::debug!("Failed to persist playback session: {}", err);
        } else {
            self.last_session_save_at = Some(Instant::now());
            self.last_saved_session_pos_s = session.position_ms / 1000;
        }
    }

    fn sync_desktop_shell_status(&mut self) {
        if !self.desktop_shell.is_active() {
            return;
        }
        let status = build_shell_status_from_snapshot(
            &self.player_bar.snapshot,
            self.desktop_lyrics.open,
            self.desktop_lyrics.locked,
        );
        if self.last_shell_status.as_ref() != Some(&status) {
            self.desktop_shell.sync_status(status.clone());
            self.last_shell_status = Some(status);
        }
    }

    fn sync_desktop_shell_config(&mut self, cfg: &AppConfig) {
        if !self.desktop_shell.is_active() {
            return;
        }
        let shell_cfg = DesktopShellConfig {
            enable_tray: true,
            enable_hotkeys: cfg.enable_global_hotkeys,
            enable_smtc: cfg.enable_smtc,
        };
        if self.last_shell_config != Some(shell_cfg) {
            self.desktop_shell.update_config(shell_cfg);
            self.last_shell_config = Some(shell_cfg);
        }
    }

    fn maybe_notify_cross_source_fallback(&mut self) {
        let Some(ref song) = self.player_bar.snapshot.song else {
            return;
        };
        if self.player_bar.snapshot.status != PlaybackStatus::Playing {
            return;
        }
        let Some(to_src) = song
            .raw_data
            .get("zusic_fallback_to")
            .and_then(|v| v.as_str())
        else {
            return;
        };
        let from_src = song
            .raw_data
            .get("zusic_fallback_from")
            .and_then(|v| v.as_str())
            .unwrap_or("原音源");
        let notice_key = format!(
            "{}|{}|{}|{}",
            song.source.as_deref().unwrap_or(""),
            song.identifier.as_deref().unwrap_or(""),
            from_src,
            to_src
        );
        if self.last_fallback_notice_key.as_deref() == Some(notice_key.as_str()) {
            return;
        }
        self.last_fallback_notice_key = Some(notice_key);
        let from_zh = source_display_name_zh(from_src, from_src);
        let to_zh = source_display_name_zh(to_src, to_src);
        self.status_text = format!("原音源（{from_zh}）暂不可播，已自动切换至「{to_zh}」继续播放");
    }

    /// Handle OS window close request: minimize to tray when `close_to_tray` is active
    /// unless an explicit quit was requested (e.g. tray menu "退出 Zusic").
    /// Returns `true` if close was intercepted and hidden to tray.
    pub fn handle_close_requested(&mut self, ctx: &egui::Context) -> bool {
        if self.withdraw_mode || self.force_quit_requested || !self.service.config().close_to_tray {
            return false;
        }
        self.save_playback_session();
        self.push_state_to_tray_bg();
        self.hidden_to_tray.store(true, Ordering::Release);
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        self.status_text = "已最小化到系统托盘，音乐将在后台继续播放。".to_string();
        true
    }

    pub fn request_force_quit(&mut self, ctx: &egui::Context) {
        self.force_quit_requested = true;
        self.hidden_to_tray.store(false, Ordering::Release);
        self.save_playback_session();
        self.desktop_shell.restore_main_window();
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    pub fn handle_desktop_command(&mut self, cmd: DesktopCommand, ctx: &egui::Context) {
        match cmd {
            DesktopCommand::ShowMainWindow => {
                self.hidden_to_tray.store(false, Ordering::Release);
                self.reconcile_tray_bg_state();
                self.desktop_shell.restore_main_window();
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
            DesktopCommand::TogglePlayPause => {
                self.toggle_preview_pause();
            }
            DesktopCommand::Play => match self.player_bar.snapshot.status {
                PlaybackStatus::Paused => {
                    let snap = self.service.preview_resume();
                    self.player_bar.sync_snapshot(snap);
                }
                PlaybackStatus::Idle | PlaybackStatus::Error => {
                    if let Some(song) = self.player_bar.snapshot.song.clone().or_else(|| {
                        self.player_bar
                            .queue_index
                            .and_then(|i| self.player_bar.queue.get(i))
                            .cloned()
                    }) {
                        self.start_preview_song(song);
                    }
                }
                _ => {}
            },
            DesktopCommand::Pause => {
                let snap = self.service.preview_pause();
                self.player_bar.sync_snapshot(snap);
            }
            DesktopCommand::Stop => {
                self.stop_preview();
            }
            DesktopCommand::Prev => {
                self.player_bar.reset_consecutive_play_errors();
                if let Some(prev) = self.player_bar.prev_song() {
                    self.start_preview_song(prev);
                }
            }
            DesktopCommand::Next => {
                self.player_bar.reset_consecutive_play_errors();
                if let Some(next) = self.player_bar.next_song(true) {
                    self.start_preview_song(next);
                }
            }
            DesktopCommand::SeekToMs(ms) => {
                self.seek_preview(ms);
            }
            DesktopCommand::ToggleFavorite => {
                if let Some(song) = self.player_bar.snapshot.song.clone() {
                    self.toggle_favorite_song(&song);
                }
            }
            DesktopCommand::ToggleDesktopLyrics => {
                if self.desktop_lyrics.open && self.desktop_lyrics.locked {
                    self.desktop_lyrics.locked = false;
                    self.status_text = "已解锁桌面悬浮歌词".to_string();
                } else {
                    self.desktop_lyrics.open = !self.desktop_lyrics.open;
                    if !self.desktop_lyrics.open {
                        self.desktop_lyrics.locked = false;
                    }
                    self.status_text = if self.desktop_lyrics.open {
                        "已打开桌面悬浮歌词".to_string()
                    } else {
                        "已关闭桌面悬浮歌词".to_string()
                    };
                }
                self.push_state_to_tray_bg();
            }
            DesktopCommand::ToggleDesktopLyricsLock => {
                if !self.desktop_lyrics.open {
                    self.desktop_lyrics.open = true;
                    self.desktop_lyrics.locked = false;
                    self.status_text = "已打开桌面悬浮歌词".to_string();
                } else {
                    self.desktop_lyrics.locked = !self.desktop_lyrics.locked;
                    self.status_text = if self.desktop_lyrics.locked {
                        "桌面歌词已锁定穿透（可在托盘或按 Ctrl+Alt+L 解锁）".to_string()
                    } else {
                        "桌面歌词已解锁".to_string()
                    };
                }
                self.push_state_to_tray_bg();
            }
            DesktopCommand::QuitApp => {
                self.request_force_quit(ctx);
            }
        }
    }

    /// Handle pending playback-error auto-skip with consecutive-failure circuit breaker.
    pub fn process_pending_error_skip(&mut self) -> bool {
        let cfg = self.service.config();
        let max_cap = self.player_bar.queue.len().clamp(1, 3) as u32;
        let Some(should_skip) = self.player_bar.take_pending_error_skip(max_cap) else {
            return false;
        };
        if !cfg.auto_skip_on_play_error {
            return false;
        }
        if should_skip {
            if let Some(next) = self.player_bar.next_song(true) {
                let next_title = next
                    .song_name
                    .clone()
                    .unwrap_or_else(|| "下一首".to_string());
                self.start_preview_song_internal(next, false);
                self.status_text = format!("当前曲目暂不可播，已自动跳至：{next_title}");
                return true;
            }
        } else if self.player_bar.queue.len() > 1 {
            self.status_text =
                "连续多首曲目暂不可播，已自动停止跳播（请检查网络、代理或音源配置）。".to_string();
        }
        false
    }

    fn load_initial_logs(&mut self) {
        for entry in self.service.get_logs() {
            self.append_log_line(&entry.formatted);
        }
    }

    fn append_log_line(&mut self, line: &str) {
        let cleaned = line.trim_end_matches(&['\r', '\n'][..]).to_string();
        while self.log_lines.len() >= MAX_LOG_LINES {
            self.log_lines.pop_front();
        }
        self.log_lines.push_back(cleaned);
    }

    pub fn toggle_logs(&mut self) {
        self.logs_visible = !self.logs_visible;
    }

    pub fn selected_sources(&self) -> Vec<String> {
        self.source_metadata
            .iter()
            .filter_map(|m| {
                if self
                    .source_checks
                    .get(&m.source_id)
                    .copied()
                    .unwrap_or(false)
                {
                    Some(m.source_id.clone())
                } else {
                    None
                }
            })
            .collect()
    }

    pub fn set_source_checked(&mut self, source_id: &str, checked: bool) {
        if let Some(entry) = self.source_checks.get_mut(source_id) {
            *entry = checked;
            self.sync_enabled_sources_to_config();
        }
    }

    pub fn select_all_sources(&mut self) {
        for val in self.source_checks.values_mut() {
            *val = true;
        }
        self.sync_enabled_sources_to_config();
    }

    pub fn select_default_three(&mut self) {
        let three: Vec<String> = default_enabled_sources();
        let set: BTreeSet<&str> = three.iter().map(String::as_str).collect();
        for (sid, val) in &mut self.source_checks {
            *val = set.contains(sid.as_str());
        }
        self.sync_enabled_sources_to_config();
    }

    pub fn select_mainstream_five(&mut self) {
        let five: BTreeSet<&str> = MAINSTREAM_FIVE_IDS.iter().copied().collect();
        for (sid, val) in &mut self.source_checks {
            *val = five.contains(sid.as_str());
        }
        self.sync_enabled_sources_to_config();
    }

    pub fn sync_enabled_sources_to_config(&mut self) {
        let selected = self.selected_sources();
        let selected_set: BTreeSet<&str> = selected.iter().map(String::as_str).collect();
        let mut cfg = self.service.config();
        cfg.enabled_sources = selected.clone();
        for (sid, ov) in &mut cfg.source_overrides {
            ov.enabled = selected_set.contains(sid.as_str());
        }
        if let Ok(updated) = self.service.update_config(cfg, true) {
            self.settings_tab.sync_enabled_sources(&updated);
        }
    }

    pub fn sync_source_checks_from_config(&mut self, cfg: &AppConfig) {
        let enabled_set: BTreeSet<&str> = cfg.enabled_sources.iter().map(String::as_str).collect();
        for (sid, val) in &mut self.source_checks {
            let ov_enabled = cfg
                .get_source_override(Some(sid))
                .map(|ov| ov.enabled)
                .unwrap_or(true);
            *val = enabled_set.contains(sid.as_str()) && ov_enabled;
        }
    }

    fn mark_search_superseded(&mut self, op_id: &str) {
        if self.superseded_search_ids.iter().any(|id| id == op_id) {
            return;
        }
        while self.superseded_search_ids.len() >= 32 {
            self.superseded_search_ids.pop_front();
        }
        self.superseded_search_ids.push_back(op_id.to_string());
    }

    fn is_search_superseded(&self, search_id: &str) -> bool {
        self.superseded_search_ids.iter().any(|id| id == search_id)
    }

    pub fn trigger_search(&mut self) -> Option<String> {
        let kw = self.keyword.trim().to_string();
        if kw.is_empty() {
            self.status_text = "请输入搜索关键词。".to_string();
            return None;
        }

        let cfg = self.service.config();
        let sources: Vec<String> = self
            .selected_sources()
            .into_iter()
            .filter(|sid| {
                cfg.get_source_override(Some(sid))
                    .map(|ov| ov.enabled)
                    .unwrap_or(true)
            })
            .collect();

        if sources.is_empty() {
            self.status_text = "请至少选择一个启用的音源。".to_string();
            return None;
        }

        if let Some(active) = self.active_search_id.take() {
            self.service.cancel_operation(&active);
            self.mark_search_superseded(&active);
            self.is_busy = false;
            self.search_tab.progress.finish(true);
        }

        let req = SearchRequest {
            keyword: kw.clone(),
            sources: sources.clone(),
            search_size_per_source: None,
            search_rules: BTreeMap::new(),
            metadata_only: true,
        };
        match self.service.start_search(req) {
            Ok(op_id) => {
                self.service.record_search_history(&kw);
                self.refresh_search_history_cache();
                self.active_search_id = Some(op_id.clone());
                self.is_busy = true;
                self.active_local_playlist_id = None;
                self.search_tab.begin_new_search(&op_id, &kw, &sources);
                self.status_text = format!("正在 {} 个音源中搜索“{kw}”...", sources.len());
                self.active_tab = ActiveTab::Search;
                Some(op_id)
            }
            Err(err) => {
                self.status_text = format!("启动搜索失败: {err}");
                None
            }
        }
    }

    pub fn cancel_search(&mut self) -> bool {
        if let Some(ref op_id) = self.active_search_id {
            let ok = self.service.cancel_operation(op_id);
            self.status_text = "正在取消搜索...".to_string();
            ok
        } else {
            false
        }
    }

    pub fn trigger_parse_playlist(&mut self) -> Option<String> {
        self.playlist_tab.trigger_parse(&self.service)
    }

    pub fn cancel_playlist_parse(&mut self) -> bool {
        self.playlist_tab.cancel_parse(&self.service)
    }

    pub fn enqueue_selected_search_tracks(&mut self) -> Result<Vec<DownloadTask>, AppError> {
        let tasks = self.search_tab.enqueue_selected(&self.service)?;
        self.on_tasks_enqueued(&tasks);
        Ok(tasks)
    }

    pub fn enqueue_selected_playlist_tracks(&mut self) -> Result<Vec<DownloadTask>, AppError> {
        let tasks = self.playlist_tab.download_selected(&self.service)?;
        self.on_tasks_enqueued(&tasks);
        Ok(tasks)
    }

    pub fn enqueue_all_playlist_tracks(&mut self) -> Result<Vec<DownloadTask>, AppError> {
        let tasks = self.playlist_tab.download_all(&self.service)?;
        self.on_tasks_enqueued(&tasks);
        Ok(tasks)
    }

    pub fn open_episode_picker(&mut self) -> bool {
        let Some(song) = self.search_tab.focused_song().cloned() else {
            return false;
        };
        if song.episodes.as_ref().is_none_or(|e| e.is_empty()) {
            return false;
        }
        self.episode_picker = Some(EpisodePickerDialog::new(song));
        true
    }

    pub fn confirm_episode_picker(&mut self) -> Result<Vec<DownloadTask>, AppError> {
        let Some(picker) = self.episode_picker.take() else {
            return Ok(Vec::new());
        };
        let chosen = picker.build_prepared_episodes();
        if chosen.is_empty() {
            return Ok(Vec::new());
        }
        let tasks = if chosen.iter().all(SongInfo::with_valid_download_url) {
            self.service
                .enqueue_downloads(&chosen, &self.search_tab.current_keyword)?
        } else {
            self.service
                .start_resolve_and_enqueue_downloads_with_quality(
                    chosen,
                    self.search_tab.current_keyword.clone(),
                    self.quality_preference,
                )?
        };
        self.on_tasks_enqueued(&tasks);
        Ok(tasks)
    }

    pub fn open_track_detail(&mut self, song: SongInfo) {
        self.track_detail = Some(TrackDetailDialog::new(song));
    }

    pub fn open_focused_track_detail(&mut self) -> bool {
        if let Some(song) = self.search_tab.focused_song().cloned() {
            self.track_detail = Some(TrackDetailDialog::new(song));
            true
        } else {
            false
        }
    }

    pub fn open_cookie_help(&mut self) {
        self.cookie_help_open = true;
    }

    pub fn request_download_with_quality_dialog(
        &mut self,
        songs: Vec<SongInfo>,
        context_label: String,
        clear_search_selection: bool,
        clear_playlist_selection: bool,
    ) {
        if songs.is_empty() {
            return;
        }
        self.source_picker_open = false;
        self.player_bar.queue_popup_open = false;
        self.pending_download = Some(PendingDownloadRequest {
            songs,
            context_label,
            selected_quality: self.quality_preference,
            clear_search_selection,
            clear_playlist_selection,
            opened_this_frame: true,
        });
    }

    pub fn cancel_pending_download(&mut self) {
        self.pending_download = None;
    }

    pub fn confirm_pending_download(&mut self) {
        let Some(req) = self.pending_download.take() else {
            return;
        };
        let count = req.songs.len();
        let quality = req.selected_quality;
        self.set_quality_preference(quality);
        if req.clear_search_selection {
            self.search_tab.clear_selection();
        }
        if req.clear_playlist_selection {
            self.playlist_tab.clear_selection();
        }
        match self
            .service
            .start_resolve_and_enqueue_downloads_with_quality(req.songs, req.context_label, quality)
        {
            Ok(tasks) if !tasks.is_empty() => {
                let immediate_cnt = tasks.len();
                self.on_tasks_enqueued(&tasks);
                if immediate_cnt < count {
                    let pending = count - immediate_cnt;
                    self.status_text = format!(
                        "已加入 {immediate_cnt} 个任务，另 {pending} 首正在按「{}」解析直链...",
                        quality_preference_zh(quality)
                    );
                }
            }
            Ok(_) => {
                self.status_text = format!(
                    "正在按「{}」解析 {count} 首歌曲直链并加入下载队列...",
                    quality_preference_zh(quality)
                );
            }
            Err(err) => {
                self.status_text = format!("加入下载队列失败: {err}");
            }
        }
    }

    pub fn close_dialogs(&mut self) {
        self.pending_download = None;
        self.episode_picker = None;
        self.track_detail = None;
        self.cookie_help_open = false;
        self.env_dialog_open = false;
    }

    pub fn trigger_startup_env_check(&mut self) {
        if !self.service.config().auto_check_env_on_startup {
            return;
        }
        self.env_check_triggered_by_startup = true;
        self.trigger_env_check(false);
    }

    pub fn trigger_env_check(&mut self, open_dialog: bool) {
        if open_dialog {
            self.env_dialog_open = true;
        }
        match self.service.start_environment_check() {
            Ok(_op_id) => {
                self.startup_prep.checking = true;
                self.startup_prep.stage = "init".to_string();
                self.startup_prep.completed = 0;
                self.startup_prep.total = 3;
                self.startup_prep.message = "正在检测原生运行环境与目录...".to_string();
            }
            Err(err) => {
                self.startup_prep.checking = false;
                self.status_text = format!("启动环境检测失败: {err}");
            }
        }
    }

    pub fn trigger_install_ffmpeg(&mut self) {
        if self.active_env_install_op.is_some() {
            return;
        }
        self.env_dialog_open = true;
        self.env_install_state = EnvInstallViewState {
            installing: true,
            stage: "downloading".to_string(),
            progress_pct: 0.0,
            bytes_downloaded: 0,
            total_bytes: 0,
            error: None,
            success_message: None,
        };
        match self.service.start_install_dependency("ffmpeg") {
            Ok(op_id) => {
                self.active_env_install_op = Some(op_id);
                self.status_text = "正在从国内镜像下载 FFmpeg 依赖...".to_string();
            }
            Err(err) => {
                self.env_install_state.installing = false;
                self.env_install_state.error = Some(err.to_string());
                self.status_text = format!("启动 FFmpeg 安装失败: {err}");
            }
        }
    }

    pub fn cancel_env_install(&mut self) {
        if let Some(ref op_id) = self.active_env_install_op {
            self.service.cancel_operation(op_id);
            self.status_text = "正在取消 FFmpeg 下载...".to_string();
        }
    }

    pub fn apply_settings_override(&mut self) -> bool {
        self.settings_tab.apply_current_override()
    }

    pub fn save_settings(&mut self) -> Result<AppConfig, String> {
        let saved = self.settings_tab.save_settings(&self.service)?;
        self.on_config_saved(None, &saved);
        Ok(saved)
    }

    pub fn reset_settings_defaults(&mut self) -> Result<AppConfig, String> {
        let saved = self.settings_tab.reset_defaults(&self.service)?;
        self.on_config_saved(None, &saved);
        Ok(saved)
    }

    fn on_tasks_enqueued(&mut self, tasks: &[DownloadTask]) {
        if !tasks.is_empty() {
            self.downloads_tab.add_tasks(tasks.to_vec());
            self.status_text = format!("已加入 {} 个下载任务。", tasks.len());
        }
    }

    pub fn set_quality_preference(&mut self, quality: QualityPreference) {
        if self.quality_preference == quality {
            return;
        }
        self.quality_preference = quality;
        self.settings_tab.quality_preference = quality;
        self.settings_tab.working_config.quality_preference = quality;
        match self.service.set_quality_preference(quality, true) {
            Ok(_) => {
                self.status_text = format!("已切换音质偏好：{}", quality_preference_zh(quality));
            }
            Err(err) => {
                self.status_text = format!("保存音质偏好失败: {err}");
            }
        }
    }

    pub fn set_theme_mode(&mut self, mode: ThemeMode, ctx: Option<&egui::Context>) {
        self.theme_mode = mode;
        self.settings_tab.theme_mode = mode;
        self.settings_tab.working_config.theme_mode = mode;
        set_active_theme_mode(mode);
        if let Some(egui_ctx) = ctx {
            apply_theme_with_accent(egui_ctx, mode, self.accent_color);
            self.applied_theme_key = Some((mode, self.accent_color));
        } else {
            self.applied_theme_key = None;
        }
        match self.service.set_theme_mode(mode, true) {
            Ok(_) => {
                self.status_text = format!("已切换界面主题：{}", theme_mode_zh(mode));
            }
            Err(err) => {
                self.status_text = format!("保存界面主题失败: {err}");
            }
        }
    }

    pub fn set_accent_color(&mut self, accent: AccentColor, ctx: Option<&egui::Context>) {
        self.accent_color = accent;
        self.settings_tab.accent_color = accent;
        self.settings_tab.working_config.accent_color = accent;
        set_active_accent_color(accent);
        if let Some(egui_ctx) = ctx {
            apply_theme_with_accent(egui_ctx, self.theme_mode, accent);
            self.applied_theme_key = Some((self.theme_mode, accent));
        } else {
            self.applied_theme_key = None;
        }
        match self.service.set_accent_color(accent, true) {
            Ok(_) => {
                self.status_text = format!("已切换主题强调色：{}", accent_color_zh(accent));
            }
            Err(err) => {
                self.status_text = format!("保存主题强调色失败: {err}");
            }
        }
    }

    pub fn toggle_theme_mode(&mut self, ctx: Option<&egui::Context>) {
        self.set_theme_mode(self.theme_mode.toggled(), ctx);
    }

    /// Inspect pasted or typed text for a supported playlist URL without polling the system clipboard.
    pub fn inspect_pasted_text(&mut self, raw: &str) -> Option<String> {
        let detected = detect_supported_playlist_url(raw, &self.service)?;
        if self.dismissed_playlist_url.as_deref() == Some(detected.as_str()) {
            return None;
        }
        self.detected_playlist_url = Some(detected.clone());
        Some(detected)
    }

    /// Switch to the Playlist tab and parse the currently detected playlist URL.
    pub fn accept_detected_playlist_url(&mut self) -> bool {
        let Some(url) = self.detected_playlist_url.take() else {
            return false;
        };
        self.dismissed_playlist_url = None;
        if detect_supported_playlist_url(&self.keyword, &self.service).as_deref()
            == Some(url.as_str())
        {
            self.keyword.clear();
        }
        self.active_tab = ActiveTab::Playlist;
        self.playlist_tab.url_input = url;
        let _ = self.playlist_tab.trigger_parse(&self.service);
        self.status_text = "已切换到歌单页并开始解析链接...".to_string();
        true
    }

    pub fn dismiss_detected_playlist_url(&mut self) {
        if let Some(url) = self.detected_playlist_url.take() {
            self.dismissed_playlist_url = Some(url);
        }
    }

    /// Handle global keyboard shortcuts (`Ctrl+F`, `Ctrl+A`, `Space`, `Esc`) and clipboard paste
    /// events without hijacking active text inputs.
    pub fn handle_global_shortcuts(&mut self, ctx: &egui::Context) {
        let wants_text = ctx.wants_keyboard_input();

        let (ctrl_f, ctrl_a, space, esc, pasted_texts) = ctx.input(|i| {
            let cmd = i.modifiers.command || i.modifiers.ctrl;
            let cf = cmd && i.key_pressed(egui::Key::F);
            let ca = cmd && i.key_pressed(egui::Key::A);
            let sp = i.key_pressed(egui::Key::Space);
            let es = i.key_pressed(egui::Key::Escape);
            let mut pastes = Vec::new();
            for ev in &i.events {
                if let egui::Event::Paste(text) = ev {
                    pastes.push(text.clone());
                }
            }
            (cf, ca, sp, es, pastes)
        });

        if !wants_text {
            for pasted in pasted_texts {
                if let Some(url) = self.inspect_pasted_text(&pasted) {
                    self.status_text = format!("检测到剪贴板歌单链接：{url}");
                }
            }
        }

        let has_modal = self.pending_download.is_some()
            || self.episode_picker.is_some()
            || self.track_detail.is_some()
            || self.cookie_help_open
            || self.env_dialog_open
            || self.new_playlist_dialog_open;

        if ctrl_f && !has_modal {
            self.focus_keyword_next_frame = true;
        }

        if ctrl_a && !wants_text && !has_modal && !self.player_bar.lyrics_panel_open {
            match self.active_tab {
                ActiveTab::Search => self.search_tab.select_all(),
                ActiveTab::Discover => {}
                ActiveTab::Playlist => self.playlist_tab.select_all(),
                ActiveTab::Downloads => self.downloads_tab.select_all(),
                ActiveTab::Settings => {}
            }
        }

        let any_widget_focused = ctx.memory(|m| m.focused().is_some());
        if space
            && !wants_text
            && !has_modal
            && !any_widget_focused
            && (matches!(
                self.player_bar.snapshot.status,
                PlaybackStatus::Playing | PlaybackStatus::Paused
            ) || self.player_bar.snapshot.song.is_some())
        {
            self.toggle_preview_pause();
        }

        if esc && !wants_text {
            if has_modal {
                self.close_dialogs();
                self.env_dialog_open = false;
                self.new_playlist_dialog_open = false;
            } else if self.player_bar.queue_popup_open {
                self.player_bar.queue_popup_open = false;
            } else if self.source_picker_open {
                self.source_picker_open = false;
            } else if self.suggest_popup_open {
                self.suggest_popup_open = false;
            } else if self.player_bar.lyrics_panel_open {
                self.player_bar.lyrics_panel_open = false;
            } else if self.active_search_id.is_some() {
                self.cancel_search();
            } else if self.playlist_tab.active_request_id.is_some() {
                self.cancel_playlist_parse();
            } else if self.active_tab == ActiveTab::Search
                && !self.search_tab.filter_text.is_empty()
            {
                self.search_tab.filter_text.clear();
            } else if self.active_tab == ActiveTab::Playlist
                && !self.playlist_tab.filter_text.is_empty()
            {
                self.playlist_tab.filter_text.clear();
            } else if self.detected_playlist_url.is_some() {
                self.dismiss_detected_playlist_url();
            }
        }
    }

    pub fn start_preview_song(&mut self, song: SongInfo) {
        self.start_preview_song_internal(song, true);
    }

    fn start_preview_song_internal(&mut self, song: SongInfo, reset_errors: bool) {
        if reset_errors {
            self.player_bar.reset_consecutive_play_errors();
        }
        let title = song
            .song_name
            .clone()
            .unwrap_or_else(|| "未知歌曲".to_string());
        let resume_ms = self.player_bar.take_pending_resume_position_ms(&song);
        self.player_bar.ensure_song_in_queue(&song);
        match self.service.start_preview_play_from(song, resume_ms) {
            Ok(_) => {
                self.player_bar
                    .sync_snapshot(self.service.playback_snapshot());
                self.push_state_to_tray_bg();
                self.status_text = if resume_ms.is_some() {
                    format!("正在恢复上次进度试听：{title}...")
                } else {
                    format!("正在加载试听：{title}...")
                };
            }
            Err(err) => {
                self.status_text = format!("启动试听失败: {err}");
            }
        }
    }

    fn start_preview_from_queue(&mut self, songs: Vec<SongInfo>, song: SongInfo) {
        self.player_bar.pending_resume_position_ms = None;
        if !songs.is_empty() {
            let start_idx = songs
                .iter()
                .position(|s| {
                    s.source == song.source
                        && s.identifier == song.identifier
                        && s.song_name == song.song_name
                })
                .unwrap_or(0);
            self.player_bar.set_queue(songs, start_idx);
        }
        self.start_preview_song(song);
    }

    pub fn start_preview_file(&mut self, song: SongInfo, file_path: std::path::PathBuf) {
        self.player_bar.reset_consecutive_play_errors();
        let title = song
            .song_name
            .clone()
            .unwrap_or_else(|| "未知歌曲".to_string());
        let resume_ms = self.player_bar.take_pending_resume_position_ms(&song);
        self.player_bar.ensure_song_in_queue(&song);
        match self
            .service
            .start_preview_file_from(song, file_path, resume_ms)
        {
            Ok(_) => {
                self.player_bar
                    .sync_snapshot(self.service.playback_snapshot());
                self.push_state_to_tray_bg();
                self.status_text = format!("正在试听本地文件：{title}");
            }
            Err(err) => {
                self.status_text = format!("本地试听失败: {err}");
            }
        }
    }

    pub fn toggle_preview_pause(&mut self) {
        match self.player_bar.snapshot.status {
            PlaybackStatus::Playing | PlaybackStatus::Paused => {
                let snap = self.service.preview_toggle_pause();
                self.player_bar.sync_snapshot(snap);
            }
            PlaybackStatus::Idle | PlaybackStatus::Error => {
                if let Some(song) = self.player_bar.snapshot.song.clone().or_else(|| {
                    self.player_bar
                        .queue_index
                        .and_then(|i| self.player_bar.queue.get(i))
                        .cloned()
                }) {
                    self.start_preview_song(song);
                }
            }
            PlaybackStatus::Loading => {}
        }
    }

    pub fn stop_preview(&mut self) {
        self.player_bar.mark_user_stopped();
        let snap = self.service.preview_stop();
        self.player_bar.sync_snapshot(snap);
    }

    pub fn seek_preview(&mut self, position_ms: u64) {
        let snap = self.service.preview_seek(position_ms);
        self.player_bar.sync_snapshot(snap);
    }

    fn on_config_saved(&mut self, ctx: Option<&egui::Context>, new_cfg: &AppConfig) {
        self.quality_preference = new_cfg.quality_preference;
        self.player_bar.show_bilingual_lyrics = new_cfg.show_bilingual_lyrics;
        if self.theme_mode != new_cfg.theme_mode || self.accent_color != new_cfg.accent_color {
            self.theme_mode = new_cfg.theme_mode;
            self.accent_color = new_cfg.accent_color;
            set_active_theme_mode(new_cfg.theme_mode);
            set_active_accent_color(new_cfg.accent_color);
            if let Some(egui_ctx) = ctx {
                crate::theme::apply_theme_with_accent(egui_ctx, self.theme_mode, self.accent_color);
                self.applied_theme_key = Some((self.theme_mode, self.accent_color));
                egui_ctx.request_repaint();
            } else {
                self.applied_theme_key = None;
            }
        }
        self.sync_source_checks_from_config(new_cfg);
        self.sync_desktop_shell_config(new_cfg);
        self.push_state_to_tray_bg();
        self.settings_tab.refresh_preview_cache_stats(&self.service);
        self.status_text = format!(
            "设置已保存（输出目录: {}，并发线程: {}，音质: {}，外观: {} · {}）。",
            new_cfg.work_dir,
            new_cfg.default_threads,
            quality_preference_zh(new_cfg.quality_preference),
            theme_mode_zh(new_cfg.theme_mode),
            accent_color_zh(new_cfg.accent_color)
        );
    }

    /// Drain up to 100 `AppEvent`s from `EventBus` and update state machine.
    pub fn pump_events(&mut self) -> usize {
        let events = self.service.event_bus().drain(MAX_EVENTS_PER_PUMP);
        let count = events.len();
        for ev in events {
            self.handle_event(ev);
        }
        count
    }

    pub fn handle_event(&mut self, event: AppEvent) {
        match event {
            AppEvent::SearchStarted {
                search_id,
                keyword,
                sources,
                ..
            } => {
                if self.is_search_superseded(&search_id) {
                    return;
                }
                if self.active_search_id.is_none() {
                    self.active_search_id = Some(search_id.clone());
                }
                if self.active_search_id.as_deref() == Some(search_id.as_str()) {
                    self.is_busy = true;
                    if self.search_tab.progress.search_id.as_deref() != Some(search_id.as_str()) {
                        self.search_tab
                            .begin_new_search(&search_id, &keyword, &sources);
                    }
                    self.status_text = format!("正在 {} 个音源中搜索“{keyword}”...", sources.len());
                }
            }
            AppEvent::SearchProgress {
                search_id,
                source,
                completed,
                total,
                message,
                ..
            } => {
                if self.is_search_superseded(&search_id) {
                    return;
                }
                if self.active_search_id.as_deref() == Some(search_id.as_str()) {
                    self.search_tab
                        .progress
                        .update_source_progress(&source, completed, total);
                    let src_zh = source_display_name_zh(&source, &source);
                    self.status_text = if message.is_empty() {
                        format!("正在搜索 {src_zh}...")
                    } else {
                        message
                    };
                }
            }
            AppEvent::SearchSourceCompleted {
                search_id,
                source,
                results,
                error,
                timed_out,
                completed_sources,
                total_sources,
                elapsed_ms,
                ..
            } => {
                if self.is_search_superseded(&search_id) {
                    return;
                }
                if self.active_search_id.as_deref() == Some(search_id.as_str()) {
                    self.search_tab.progress.had_streaming_results = true;
                    self.search_tab.progress.mark_source_completed(
                        &source,
                        results.len(),
                        error.as_deref(),
                        timed_out,
                        completed_sources,
                        total_sources,
                        elapsed_ms,
                    );
                    if !results.is_empty() {
                        self.search_tab.append_source_results(results);
                    }
                    let src_zh = source_display_name_zh(&source, &source);
                    self.status_text = format!(
                        "正在搜索 ({completed_sources}/{total_sources} 音源完成 · {src_zh})"
                    );
                }
            }
            AppEvent::SearchFailed {
                search_id,
                source,
                error_message,
                ..
            } => {
                if self.is_search_superseded(&search_id) {
                    return;
                }
                if self.active_search_id.as_deref() == Some(search_id.as_str()) {
                    tracing::warn!("Search error ({}): {}", source, error_message);
                    let src_zh = source_display_name_zh(&source, &source);
                    self.status_text = format!("搜索警告 ({src_zh}): {error_message}");
                }
            }
            AppEvent::SearchCompleted {
                search_id,
                keyword,
                results,
                errors,
                cancelled,
                ..
            } => {
                if self.is_search_superseded(&search_id) {
                    return;
                }
                if self
                    .active_search_id
                    .as_deref()
                    .is_some_and(|id| id != search_id.as_str())
                {
                    return;
                }
                self.active_search_id = None;
                self.is_busy = false;
                self.search_tab.progress.finish(cancelled);
                if cancelled {
                    self.status_text = "搜索已取消。".to_string();
                } else {
                    let total = results.len();
                    if self.search_tab.progress.search_id.as_deref() == Some(search_id.as_str())
                        && self.search_tab.progress.had_streaming_results
                    {
                        self.search_tab.reconcile_results(results, keyword);
                    } else {
                        self.search_tab.set_results(results, keyword);
                    }
                    let err_suffix = if errors.is_empty() {
                        String::new()
                    } else {
                        format!("（{} 个音源返回错误）", errors.len())
                    };
                    self.status_text = format!("搜索完成：共 {total} 条结果{err_suffix}。");
                }
            }
            ref ev @ (AppEvent::PlaylistStarted { .. }
            | AppEvent::PlaylistProgress { .. }
            | AppEvent::PlaylistCompleted { .. }
            | AppEvent::PlaylistFailed { .. }) => {
                if let Some(status) = self.playlist_tab.handle_event(ev, &self.service) {
                    self.status_text = status;
                }
            }
            ref
            ev @ (AppEvent::DownloadProgress { .. } | AppEvent::DownloadStateChanged { .. }) => {
                if let Some(status) = self.downloads_tab.handle_event(ev, &self.service) {
                    self.status_text = status;
                }
                if matches!(
                    ev,
                    AppEvent::DownloadStateChanged {
                        status: zusic_core::TaskStatus::Completed,
                        ..
                    }
                ) {
                    self.refresh_download_history_cache();
                }
            }
            AppEvent::CoverFetched {
                identifier,
                cover_url,
                image_bytes,
                error,
                ..
            } => {
                self.search_tab.handle_cover_fetched(
                    &identifier,
                    &cover_url,
                    &image_bytes,
                    error.as_deref(),
                );
            }
            AppEvent::Log { message, .. } => {
                self.append_log_line(&message);
            }
            AppEvent::EnvCheckProgress {
                stage,
                completed,
                total,
                message,
                ..
            } => {
                self.startup_prep.checking = true;
                self.startup_prep.stage = stage;
                self.startup_prep.completed = completed;
                self.startup_prep.total = total;
                self.startup_prep.message = message.clone();
                if !message.trim().is_empty() {
                    self.status_text = message;
                }
            }
            AppEvent::EnvCheckCompleted { report, .. } => {
                self.startup_prep.checking = false;
                self.startup_prep.stage = "done".to_string();
                self.startup_prep.completed = self.startup_prep.total.max(3);
                self.startup_prep.message = "环境检测完成".to_string();
                let missing_ffmpeg = report
                    .missing_installable_ids
                    .iter()
                    .any(|id| id == "ffmpeg");
                let startup_auto = self.env_check_triggered_by_startup;
                self.env_check_triggered_by_startup = false;
                self.env_report = Some(report.clone());
                if missing_ffmpeg {
                    tracing::info!(
                        "Startup environment check: FFmpeg missing (auto_install={})",
                        self.service.config().auto_install_missing_deps
                    );
                    self.status_text =
                        "环境检测：缺少 FFmpeg（常规下载可正常使用，HLS 无损混流需安装）。"
                            .to_string();
                    if startup_auto {
                        self.env_dialog_open = true;
                        if self.service.config().auto_install_missing_deps
                            && self.active_env_install_op.is_none()
                        {
                            self.trigger_install_ffmpeg();
                        }
                    }
                } else {
                    tracing::info!(
                        "Environment check passed (ffmpeg_path={:?}, ffmpeg_version={:?})",
                        report.ffmpeg_path,
                        report.ffmpeg_version
                    );
                    if self.status_text == "就绪" || self.status_text == "Ready" || startup_auto {
                        self.status_text = "环境检测通过（FFmpeg 已就绪）。".to_string();
                    }
                }
            }
            AppEvent::EnvInstallProgress {
                dep_id,
                stage,
                bytes_downloaded,
                total_bytes,
                progress_pct,
                ..
            } => {
                if dep_id == "ffmpeg" {
                    self.env_install_state.installing = true;
                    self.env_install_state.stage = stage.clone();
                    self.env_install_state.bytes_downloaded = bytes_downloaded;
                    self.env_install_state.total_bytes = total_bytes;
                    self.env_install_state.progress_pct = progress_pct as f32;
                    let stage_zh = env_stage_zh(&stage);
                    self.status_text = if total_bytes > 0 {
                        format!("FFmpeg {stage_zh}: {progress_pct:.1}%")
                    } else {
                        format!("FFmpeg {stage_zh}...")
                    };
                }
            }
            AppEvent::EnvInstallCompleted {
                dep_id,
                success,
                installed_path,
                version,
                error_message,
                report,
                ..
            } => {
                if dep_id == "ffmpeg" {
                    self.startup_prep.checking = false;
                    self.active_env_install_op = None;
                    self.env_install_state.installing = false;
                    if let Some(rep) = report {
                        self.env_report = Some(rep);
                    }
                    if success {
                        self.env_install_state.progress_pct = 100.0;
                        self.env_install_state.error = None;
                        let ver_txt = version
                            .as_deref()
                            .map(|v| format!(" {v}"))
                            .unwrap_or_default();
                        let path_txt = installed_path.as_deref().unwrap_or("本地工具目录");
                        let msg = format!("FFmpeg{ver_txt} 已安装至 {path_txt}");
                        tracing::info!("{}", msg);
                        self.env_install_state.success_message = Some(msg.clone());
                        self.status_text = msg;
                    } else {
                        let err = error_message.unwrap_or_else(|| "未知错误".to_string());
                        tracing::warn!("FFmpeg install failed: {}", err);
                        self.env_install_state.error = Some(err.clone());
                        self.status_text = format!("FFmpeg 安装失败: {err}");
                    }
                }
            }
            AppEvent::PlaybackStateChanged { snapshot, .. } => {
                let err_msg = if snapshot.status == PlaybackStatus::Error {
                    snapshot.error.clone()
                } else {
                    None
                };
                self.player_bar.sync_snapshot(*snapshot);
                if let Some(msg) = err_msg {
                    self.status_text = format!("试听失败: {msg}");
                }
            }
        }
    }

    pub fn has_active_async_work(&self) -> bool {
        self.active_search_id.is_some()
            || self.playlist_tab.active_request_id.is_some()
            || self.downloads_tab.has_active_tasks()
            || self.env_install_state.installing
            || self.startup_prep.checking
            || self.search_tab.has_pending_cover_decode()
            || self.player_bar.is_active()
    }

    pub fn is_animating_ui(&self) -> bool {
        self.motion.is_animating() || self.player_bar.is_lyrics_scroll_animating()
    }

    pub fn next_repaint_hint(&self) -> Option<std::time::Duration> {
        let has_fast_work = self.active_search_id.is_some()
            || self.playlist_tab.active_request_id.is_some()
            || self.downloads_tab.has_active_tasks()
            || self.env_install_state.installing
            || self.startup_prep.checking
            || self.search_tab.has_pending_cover_decode()
            || self.player_bar.is_loading();

        if self.service.event_bus().qsize() > 0 {
            Some(std::time::Duration::ZERO)
        } else if self.is_animating_ui() {
            // Silky 60 FPS only during brief active UI transitions (~250ms), auto-settling to 0 Hz.
            Some(std::time::Duration::from_millis(16))
        } else if has_fast_work {
            Some(std::time::Duration::from_millis(100))
        } else if self.player_bar.is_playing() {
            // Smooth 30 FPS for live 16-band spectrum, dancing equalizer, and synced lyrics;
            // drops immediately to 0 Hz on Pause / Stop / Idle.
            Some(std::time::Duration::from_millis(33))
        } else {
            None
        }
    }

    pub fn shutdown(&mut self) {
        if self.shutdown_called {
            return;
        }
        self.shutdown_called = true;
        self.startup_prep.checking = false;
        self.env_install_state.installing = false;
        if let Some(op_id) = self.active_search_id.take() {
            self.service.cancel_operation(&op_id);
            self.mark_search_superseded(&op_id);
        }
        if let Some(ref op_id) = self.active_env_install_op {
            self.service.cancel_operation(op_id);
        }
        self.active_env_install_op = None;
        self.playlist_tab.cancel_active(&self.service);
        self.search_tab.release_resources();
        self.player_bar.lyrics_panel_open = false;
        self.save_playback_session();
        self.desktop_shell.shutdown();
        let _ = self.service.preview_close();
        self.service.event_bus().clear_listeners();
        self.service.event_bus().set_wakeup_callback(None);
        self.service.shutdown(true);
    }
}

impl eframe::App for GuiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.desktop_shell.is_active() {
            self.desktop_shell.capture_main_hwnd();
        }
        self.reconcile_tray_bg_state();
        for cmd in self.desktop_shell.drain_commands() {
            self.handle_desktop_command(cmd, ctx);
        }

        if ctx.input(|i| i.viewport().close_requested()) && self.handle_close_requested(ctx) {
            return;
        }

        self.pump_events();
        if self.player_bar.is_active() {
            self.player_bar
                .sync_snapshot(self.service.playback_snapshot());
        }
        if self.player_bar.take_pending_auto_advance() {
            if let Some(next) = self.player_bar.next_song(false) {
                self.start_preview_song_internal(next, false);
            }
        }
        self.process_pending_error_skip();
        self.maybe_notify_cross_source_fallback();
        self.sync_desktop_shell_status();

        // Throttled playback session checkpoint (at most every 15s while playing, zero writes when idle)
        if !self.withdraw_mode && self.player_bar.is_playing() {
            let cur_sec = self.player_bar.snapshot.position_ms / 1000;
            let due = self
                .last_session_save_at
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(15));
            if due && cur_sec != self.last_saved_session_pos_s {
                self.save_playback_session();
            }
        }

        self.search_tab.poll_decoded_covers(ctx);
        self.settings_tab.poll_folder_picker();
        self.discover_tab.poll_pending();
        self.poll_search_suggestions(ctx);
        self.poll_playlist_file_dialogs();

        if self.withdraw_mode {
            self.withdraw_frames_rendered = self.withdraw_frames_rendered.saturating_add(1);
            if self.withdraw_frames_rendered >= 1 {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            return;
        }

        let desired_theme = (self.theme_mode, self.accent_color);
        if self.applied_theme_key != Some(desired_theme) {
            apply_theme_with_accent(ctx, self.theme_mode, self.accent_color);
            self.applied_theme_key = Some(desired_theme);
        }
        self.handle_global_shortcuts(ctx);

        let now_s = ctx.input(|i| i.time);
        let dt_s = self.motion.advance(now_s);

        // Auto-load album cover art for the currently playing track (feeds both bottom player & lyrics stage)
        if let Some(playing_song) = self.player_bar.snapshot.song.clone() {
            let _ = self
                .search_tab
                .ensure_cover_for_song(ctx, &self.service, &playing_song);
        }
        let playing_cover_tex = self
            .player_bar
            .snapshot
            .song
            .as_ref()
            .and_then(|s| self.search_tab.cover_texture_for_song(s))
            .cloned();

        let t = active_theme();
        let (amb_p, amb_s) = self
            .player_bar
            .snapshot
            .song
            .as_ref()
            .and_then(|s| self.search_tab.cover_palette_for_song(s))
            .unwrap_or((t.accent, t.accent_hover));
        self.motion.set_ambient_targets(amb_p, amb_s);

        let is_cur_fav = self
            .player_bar
            .snapshot
            .song
            .as_ref()
            .and_then(song_history_key)
            .is_some_and(|k| self.favorite_keys_cache.contains(&k));

        paint_liquid_backdrop(ctx);

        // ====================================================================
        // 1. PERSISTENT FULL-WIDTH UNIFIED BOTTOM PLAYER BAR (LX / Apple style)
        // ====================================================================
        let player_bar_action = self.player_bar.show_unified_bar_with_state(
            ctx,
            &self.service,
            playing_cover_tex.as_ref(),
            &mut self.motion,
            is_cur_fav,
            self.desktop_lyrics.open,
            self.desktop_lyrics.locked,
        );
        self.handle_player_bar_action(player_bar_action);

        // Optional sleek collapsible log drawer anchored right above the bottom player bar
        if self.logs_visible {
            egui::TopBottomPanel::bottom("bottom_status_and_logs")
                .frame(
                    egui::Frame::NONE
                        .fill(t.glass_log_bg)
                        .stroke(Stroke::new(1.0_f32, t.divider))
                        .inner_margin(egui::Margin::symmetric(14, 8)),
                )
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("应用运行日志")
                                .size(12.0)
                                .strong()
                                .color(t.log_fg),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if icon_button(ui, Icon::Close, 22.0, 11.0, false, "收起日志").clicked()
                            {
                                self.toggle_logs();
                            }
                        });
                    });
                    ui.add_space(4.0);
                    let row_h = 16.0_f32;
                    egui::ScrollArea::vertical()
                        .id_salt("app_log_drawer_scroll")
                        .max_height(132.0)
                        .stick_to_bottom(true)
                        .show_rows(ui, row_h, self.log_lines.len(), |ui, row_range| {
                            ui.set_width(ui.available_width());
                            for idx in row_range {
                                if let Some(line) = self.log_lines.get(idx) {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(line)
                                                .monospace()
                                                .size(11.5)
                                                .color(t.log_fg),
                                        )
                                        .truncate(),
                                    );
                                }
                            }
                        });
                });
        }

        // ====================================================================
        // 2. LEFT NAVIGATION SIDEBAR (LX Music / Spotify clean 184px rail)
        // ====================================================================
        egui::SidePanel::left("left_navigation_sidebar")
            .exact_width(184.0)
            .resizable(false)
            .frame(
                egui::Frame::NONE
                    .fill(t.sidebar_bg)
                    .inner_margin(egui::Margin::symmetric(12, 14)),
            )
            .show(ctx, |ui| {
                // Paint crisp 1px hairline right divider
                let panel_rect = ui.max_rect();
                ui.painter().line_segment(
                    [
                        pos2(panel_rect.right() + 12.0, panel_rect.top() - 14.0),
                        pos2(panel_rect.right() + 12.0, panel_rect.bottom() + 14.0),
                    ],
                    Stroke::new(1.0_f32, t.divider),
                );

                // Brand mark header
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let (logo_rect, _) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover());
                    ui.painter()
                        .rect_filled(logo_rect, CornerRadius::same(8), t.accent);
                    paint_icon(
                        ui.painter(),
                        Rect::from_center_size(logo_rect.center(), vec2(17.0, 17.0)),
                        Icon::BrandLogo,
                        t.accent_text,
                    );
                    ui.label(
                        RichText::new("Zusic")
                            .size(17.5)
                            .strong()
                            .color(t.text_primary),
                    );
                    ui.label(
                        RichText::new(concat!("v", env!("CARGO_PKG_VERSION")))
                            .size(10.5)
                            .color(t.text_muted),
                    );
                });

                ui.add_space(20.0);

                // Primary navigation items + smooth gliding accent indicator pill
                let sidebar_left = ui.cursor().left();
                let mut active_pill_center_y: Option<f32> = None;
                ui.spacing_mut().item_spacing.y = 4.0;
                for tab in ActiveTab::ALL {
                    let selected = !self.player_bar.lyrics_panel_open
                        && self.active_local_playlist_id.is_none()
                        && self.active_tab == tab;
                    let icon = match tab {
                        ActiveTab::Search => Icon::Search,
                        ActiveTab::Discover => Icon::MusicNote,
                        ActiveTab::Playlist => Icon::Playlist,
                        ActiveTab::Downloads => Icon::Download,
                        ActiveTab::Settings => Icon::Settings,
                    };
                    let badge =
                        if tab == ActiveTab::Downloads && !self.downloads_tab.tasks.is_empty() {
                            let (active, total, _) = self.downloads_tab.summary();
                            if active > 0 {
                                Some(format!("{active}/{total}"))
                            } else {
                                Some(format!("{total}"))
                            }
                        } else {
                            None
                        };
                    let nav_resp =
                        render_sidebar_nav_item(ui, icon, tab.title(), badge.as_deref(), selected);
                    if selected {
                        active_pill_center_y = Some(nav_resp.rect.center().y);
                    }
                    if nav_resp.clicked() {
                        let changed = self.active_tab != tab
                            || self.active_local_playlist_id.is_some()
                            || self.player_bar.lyrics_panel_open;
                        self.player_bar.lyrics_panel_open = false;
                        self.active_local_playlist_id = None;
                        self.active_tab = tab;
                        if tab == ActiveTab::Settings {
                            self.settings_tab.refresh_diagnostics(&self.service);
                        } else if tab == ActiveTab::Discover {
                            self.discover_tab.trigger_load(ctx, &self.service, false);
                        }
                        if changed {
                            self.motion.trigger_tab_fade();
                        }
                    }
                }

                // LX Music "我的列表" section (Favorites + Custom Local Playlists)
                ui.add_space(10.0);
                let (pl_div, _) = ui.allocate_exact_size(vec2(160.0, 1.0), Sense::hover());
                ui.painter()
                    .rect_filled(pl_div, CornerRadius::ZERO, t.divider);
                ui.add_space(8.0);

                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("我的列表")
                            .size(11.0)
                            .strong()
                            .color(t.text_muted),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icon_button(ui, Icon::Plus, 20.0, 11.0, false, "新建本地歌单").clicked()
                        {
                            self.new_playlist_dialog_open = true;
                            self.new_playlist_opened_this_frame = true;
                            self.new_playlist_name.clear();
                        }
                        if icon_button(
                            ui,
                            Icon::Folder,
                            20.0,
                            11.0,
                            false,
                            "导入本地歌单 (JSON / M3U / .lxmc)",
                        )
                        .clicked()
                        {
                            self.open_import_playlist_dialog(ctx);
                        }
                    });
                });
                ui.add_space(4.0);

                let playlists_snapshot = self.local_playlists_cache.clone();
                let mut select_pl_id: Option<String> = None;
                let pl_area_max_h = (ui.available_height() - 150.0).clamp(64.0, 260.0);
                egui::ScrollArea::vertical()
                    .id_salt("sidebar_local_playlists_scroll")
                    .max_height(pl_area_max_h)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 3.0;
                        for pl in &playlists_snapshot {
                            let selected = !self.player_bar.lyrics_panel_open
                                && self.active_local_playlist_id.as_deref() == Some(pl.id.as_str());
                            let icon = if pl.is_favorites() {
                                Icon::HeartFilled
                            } else {
                                Icon::Playlist
                            };
                            let cnt_badge = if pl.tracks.is_empty() {
                                None
                            } else {
                                Some(pl.tracks.len().to_string())
                            };
                            let resp = render_sidebar_nav_item(
                                ui,
                                icon,
                                &pl.name,
                                cnt_badge.as_deref(),
                                selected,
                            );
                            if selected {
                                active_pill_center_y = Some(resp.rect.center().y);
                            }
                            if resp.clicked() {
                                select_pl_id = Some(pl.id.clone());
                            }
                        }
                    });

                if let Some(pid) = select_pl_id {
                    let changed = self.active_local_playlist_id.as_deref() != Some(pid.as_str())
                        || self.player_bar.lyrics_panel_open;
                    self.player_bar.lyrics_panel_open = false;
                    self.active_local_playlist_id = Some(pid);
                    self.local_playlist_tab.clear_transient_state();
                    if changed {
                        self.motion.trigger_tab_fade();
                    }
                }

                // Paint the single smoothly gliding vertical accent pill
                if let Some(target_y) = active_pill_center_y {
                    self.motion.set_sidebar_pill_target(target_y);
                    let pill_y = self.motion.sidebar_pill_y.value();
                    let pill_h = 20.0_f32;
                    let pill = Rect::from_min_size(
                        pos2(sidebar_left + 2.0, pill_y - pill_h * 0.5),
                        vec2(3.0, pill_h),
                    );
                    ui.painter()
                        .rect_filled(pill, CornerRadius::same(2), t.accent);
                }

                // Bottom anchored utility controls (Theme Mode, 5 Accent Swatches, Logs, Env Status)
                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    ui.spacing_mut().item_spacing.y = 8.0;

                    // Compact status caption
                    ui.add(
                        egui::Label::new(
                            RichText::new(&self.status_text)
                                .size(11.0)
                                .color(t.text_muted),
                        )
                        .truncate(),
                    );

                    // Startup / FFmpeg progress indicator only while active
                    if self.startup_prep.checking || self.env_install_state.installing {
                        let (frac, label) = if self.env_install_state.installing {
                            let f = (self.env_install_state.progress_pct / 100.0).clamp(0.0, 1.0);
                            let st = env_stage_zh(&self.env_install_state.stage);
                            (
                                f,
                                format!("FFmpeg {st} {:.0}%", self.env_install_state.progress_pct),
                            )
                        } else {
                            let f = if self.startup_prep.total > 0 {
                                (self.startup_prep.completed as f32
                                    / self.startup_prep.total as f32)
                                    .clamp(0.0, 1.0)
                            } else {
                                0.35
                            };
                            (f, "正在检测环境...".to_string())
                        };
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 3.0;
                            ui.label(RichText::new(label).size(10.5).color(t.accent));
                            thin_progress_bar(ui, frac, 156.0, 3.5, t.accent);
                        });
                    }

                    // 5 Accent Color quick-switch dots
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 7.0;
                        let mut chosen_accent: Option<AccentColor> = None;
                        for accent in AccentColor::ALL {
                            let swatch = accent_swatch_color(accent, self.theme_mode);
                            let is_cur = self.accent_color == accent;
                            let (rect, resp) =
                                ui.allocate_exact_size(vec2(18.0, 18.0), Sense::click());
                            if ui.is_rect_visible(rect) {
                                ui.painter().circle_filled(rect.center(), 6.5, swatch);
                                if is_cur {
                                    ui.painter().circle_stroke(
                                        rect.center(),
                                        8.5,
                                        Stroke::new(1.5_f32, swatch),
                                    );
                                }
                            }
                            if resp
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text(format!("强调色：{}", accent_color_zh(accent)))
                                .clicked()
                            {
                                chosen_accent = Some(accent);
                            }
                        }
                        if let Some(accent) = chosen_accent {
                            self.set_accent_color(accent, Some(ctx));
                        }
                    });

                    // Utility icon row: Light/Dark · Logs · Environment Health
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let mode_icon = match self.theme_mode {
                            ThemeMode::Light => Icon::Moon,
                            ThemeMode::Dark => Icon::Sun,
                        };
                        let mode_tip = match self.theme_mode {
                            ThemeMode::Light => "切换到深邃暗黑模式",
                            ThemeMode::Dark => "切换到纯净浅色模式",
                        };
                        if icon_button(ui, mode_icon, 28.0, 15.0, false, mode_tip).clicked() {
                            self.toggle_theme_mode(Some(ctx));
                        }

                        if icon_button(
                            ui,
                            Icon::Terminal,
                            28.0,
                            15.0,
                            self.logs_visible,
                            if self.logs_visible {
                                "收起运行日志"
                            } else {
                                "查看运行日志"
                            },
                        )
                        .clicked()
                        {
                            self.toggle_logs();
                        }

                        // Compact environment status pill
                        let (env_dot, env_text) = if self.env_install_state.installing {
                            (t.accent, "安装中")
                        } else if self
                            .env_report
                            .as_ref()
                            .is_some_and(|r| !r.missing_installable_ids.is_empty())
                        {
                            (t.warning, "缺FFmpeg")
                        } else if self.env_report.is_some() {
                            (t.success, "环境正常")
                        } else {
                            (t.text_muted, "环境")
                        };
                        let (env_rect, env_resp) =
                            ui.allocate_exact_size(vec2(82.0, 28.0), Sense::click());
                        if ui.is_rect_visible(env_rect) {
                            let bg = if env_resp.hovered() {
                                t.row_hover
                            } else {
                                Color32::TRANSPARENT
                            };
                            ui.painter()
                                .rect_filled(env_rect, CornerRadius::same(8), bg);
                            ui.painter().circle_filled(
                                pos2(env_rect.left() + 10.0, env_rect.center().y),
                                3.5,
                                env_dot,
                            );
                            ui.painter().text(
                                pos2(env_rect.left() + 20.0, env_rect.center().y),
                                egui::Align2::LEFT_CENTER,
                                env_text,
                                egui::FontId::proportional(11.5),
                                t.text_secondary,
                            );
                        }
                        if env_resp
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text("检查运行环境与 FFmpeg 状态")
                            .clicked()
                        {
                            if self.env_install_state.installing {
                                self.env_dialog_open = true;
                            } else {
                                self.trigger_env_check(true);
                            }
                        }
                    });

                    // Subtle hairline separator above bottom utilities
                    let (div_rect, _) = ui.allocate_exact_size(vec2(160.0, 1.0), Sense::hover());
                    ui.painter()
                        .rect_filled(div_rect, CornerRadius::ZERO, t.divider);
                });
            });

        // ====================================================================
        // 3. TOP MINIMAL SINGLE-ROW HEADER (Pill Search + Source Popover + Quality)
        // ====================================================================
        egui::TopBottomPanel::top("top_search_panel")
            .frame(egui::Frame::NONE.fill(t.bg).inner_margin(egui::Margin {
                left: 18,
                right: 18,
                top: 10,
                bottom: 8,
            }))
            .show(ctx, |ui| {
                let searching = self.active_search_id.is_some();
                let checked_sources_cnt = self.selected_sources().len();
                let total_sources_cnt = self.source_metadata.len();

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;

                    // Sleek rounded capsule search bar
                    let search_w = (ui.available_width() - 256.0).clamp(220.0, 480.0);
                    egui::Frame::NONE
                        .fill(t.input_bg)
                        .corner_radius(CornerRadius::same(18))
                        .inner_margin(egui::Margin::symmetric(12, 6))
                        .show(ui, |ui| {
                            ui.set_width(search_w);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                let (ic_rect, _) =
                                    ui.allocate_exact_size(vec2(15.0, 15.0), Sense::hover());
                                paint_icon(ui.painter(), ic_rect, Icon::Search, t.text_muted);

                                let edit_w = (search_w - 64.0).max(120.0);
                                let resp = ui.add(
                                    egui::TextEdit::singleline(&mut self.keyword)
                                        .id(egui::Id::new("top_keyword_search_input"))
                                        .frame(false)
                                        .hint_text("搜索歌曲、歌手、专辑，或粘贴歌单链接 (Ctrl+F)")
                                        .desired_width(edit_w),
                                );
                                self.suggest_anchor_rect = Some(resp.rect);
                                if self.focus_keyword_next_frame {
                                    resp.request_focus();
                                    self.focus_keyword_next_frame = false;
                                }
                                if resp.changed() {
                                    let typed = self.keyword.clone();
                                    if detect_supported_playlist_url(&typed, &self.service)
                                        .is_some()
                                    {
                                        let _ = self.inspect_pasted_text(&typed);
                                        self.suggest_popup_open = false;
                                        self.suggest_pending_query = None;
                                    } else {
                                        self.schedule_search_suggestions(&typed);
                                    }
                                }
                                if resp.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter))
                                {
                                    self.suggest_popup_open = false;
                                    self.player_bar.lyrics_panel_open = false;
                                    self.trigger_search();
                                }

                                if searching {
                                    if icon_button(
                                        ui,
                                        Icon::Close,
                                        20.0,
                                        11.0,
                                        true,
                                        "取消当前搜索",
                                    )
                                    .clicked()
                                    {
                                        self.cancel_search();
                                    }
                                } else if !self.keyword.is_empty()
                                    && icon_button(ui, Icon::Close, 20.0, 11.0, false, "清空关键词")
                                        .clicked()
                                {
                                    self.keyword.clear();
                                }
                            });
                        });

                    // Compact accent Search button
                    let search_btn = egui::Button::new(
                        RichText::new("搜索")
                            .size(12.5)
                            .strong()
                            .color(t.accent_text),
                    )
                    .fill(t.accent)
                    .corner_radius(CornerRadius::same(16))
                    .min_size(vec2(58.0, 32.0));
                    if ui
                        .add(search_btn)
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        self.player_bar.lyrics_panel_open = false;
                        self.trigger_search();
                    }

                    // Right side: Clean Source Selector Popover (download quality is chosen per-download in modal)
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;

                        // Source Picker Popover Trigger
                        let src_btn_text =
                            format!("音源 {checked_sources_cnt}/{total_sources_cnt} ▾");
                        let src_btn =
                            egui::Button::new(RichText::new(src_btn_text).size(12.0).color(
                                if self.source_picker_open {
                                    t.accent
                                } else {
                                    t.text_primary
                                },
                            ))
                            .fill(if self.source_picker_open {
                                t.accent_soft
                            } else {
                                t.input_bg
                            })
                            .corner_radius(CornerRadius::same(14))
                            .min_size(vec2(96.0, 28.0));
                        let src_resp = ui
                            .add(src_btn)
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(
                                "选择参与并发搜索的音乐平台（默认：网易云 / QQ / 酷我）",
                            );
                        self.source_picker_trigger_rect = Some(src_resp.rect);
                        self.source_picker_opened_this_frame = false;
                        if src_resp.clicked() {
                            self.source_picker_open = !self.source_picker_open;
                            if self.source_picker_open {
                                self.source_picker_opened_this_frame = true;
                            }
                        }
                    });
                });

                // Conditional Playlist URL Auto-Detect Strip (zero clutter when absent)
                if let Some(detected_url) = self.detected_playlist_url.clone() {
                    ui.add_space(8.0);
                    egui::Frame::NONE
                        .fill(t.accent_soft)
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(egui::Margin::symmetric(12, 6))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if icon_button(ui, Icon::Close, 22.0, 11.0, false, "忽略")
                                            .clicked()
                                        {
                                            self.dismiss_detected_playlist_url();
                                        }
                                        let parse_btn = egui::Button::new(
                                            RichText::new("一键解析歌单")
                                                .size(12.0)
                                                .color(t.accent_text),
                                        )
                                        .fill(t.accent)
                                        .corner_radius(CornerRadius::same(12));
                                        if ui
                                            .add(parse_btn)
                                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                                            .clicked()
                                        {
                                            self.player_bar.lyrics_panel_open = false;
                                            self.accept_detected_playlist_url();
                                        }
                                        ui.with_layout(
                                            egui::Layout::left_to_right(egui::Align::Center),
                                            |ui| {
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(format!(
                                                            "识别到歌单链接：{detected_url}"
                                                        ))
                                                        .size(12.0)
                                                        .color(t.accent),
                                                    )
                                                    .truncate(),
                                                );
                                            },
                                        );
                                    },
                                );
                            });
                        });
                }

                // Bottom hairline divider under top header
                ui.add_space(6.0);
                let (hr, _) =
                    ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
                ui.painter().rect_filled(hr, CornerRadius::ZERO, t.divider);
            });

        // Clean Source Picker Popover Window (clicks anywhere outside immediately dismiss it)
        self.show_source_picker_popover(ctx);

        // ====================================================================
        // 4. CENTRAL CONTENT STAGE (Animated Immersive Lyrics Stage OR Active View)
        // ====================================================================
        let immersive_target =
            if self.player_bar.lyrics_panel_open && self.player_bar.snapshot.song.is_some() {
                1.0
            } else {
                0.0
            };
        self.motion.immersive.set_target(immersive_target);
        let immersive_p = ease_out_cubic(self.motion.immersive.value());
        let tab_opacity = ease_out_cubic(self.motion.tab_fade.value()).clamp(0.15, 1.0);
        let ambient_colors = self.motion.ambient_colors();

        let mut immersive_action = PlayerBarAction::None;
        let mut local_pl_action = LocalPlaylistTabAction::None;
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(t.bg))
            .show(ctx, |ui| {
                // Render underlying list/settings view whenever immersive stage is not fully opaque
                if immersive_p < 0.99 {
                    let content_rect = ui.max_rect().shrink2(vec2(20.0, 12.0));
                    let mut content_ui = ui.new_child(
                        egui::UiBuilder::new()
                            .id_salt("central_main_view")
                            .max_rect(content_rect)
                            .layout(egui::Layout::top_down(egui::Align::LEFT)),
                    );
                    content_ui.multiply_opacity(tab_opacity * (1.0 - immersive_p * 0.65));

                    if let Some(active_pl) = self
                        .active_local_playlist_id
                        .as_deref()
                        .and_then(|id| self.local_playlists_cache.iter().find(|p| p.id == id))
                        .cloned()
                    {
                        local_pl_action = self.local_playlist_tab.ui(
                            &mut content_ui,
                            &active_pl,
                            &self.local_playlists_cache,
                            &self.favorite_keys_cache,
                            &self.search_tab.downloaded_keys,
                            Some(&self.player_bar),
                        );
                    } else {
                        match self.active_tab {
                            ActiveTab::Search => {
                                match self.search_tab.ui_full(
                                    &mut content_ui,
                                    &self.service,
                                    Some(&self.player_bar),
                                    &self.favorite_keys_cache,
                                    &self.local_playlists_cache,
                                    &self.search_history_cache,
                                ) {
                                    SearchTabAction::None => {}
                                    SearchTabAction::OpenEpisodePicker(song) => {
                                        self.episode_picker = Some(EpisodePickerDialog::new(song));
                                    }
                                    SearchTabAction::OpenTrackDetail(song) => {
                                        self.track_detail = Some(TrackDetailDialog::new(song));
                                    }
                                    SearchTabAction::PreviewPlay(song) => {
                                        let queue = self.search_tab.visible_songs();
                                        self.start_preview_from_queue(queue, song);
                                    }
                                    SearchTabAction::PreviewTogglePause => {
                                        self.toggle_preview_pause();
                                    }
                                    SearchTabAction::PreviewSeek(ms) => {
                                        self.seek_preview(ms);
                                    }
                                    SearchTabAction::PlayNext(song) => {
                                        self.enqueue_play_next(song);
                                    }
                                    SearchTabAction::ToggleFavorite(song) => {
                                        self.toggle_favorite_song(&song);
                                    }
                                    SearchTabAction::AddToLocalPlaylist { playlist_id, song } => {
                                        if self
                                            .service
                                            .add_song_to_local_playlist(&playlist_id, &song)
                                        {
                                            self.refresh_local_playlists_cache();
                                            let title = song.song_name.as_deref().unwrap_or("曲目");
                                            self.status_text = format!("已添加到歌单：{title}");
                                        }
                                    }
                                    SearchTabAction::CrossSourceSearch(q) => {
                                        self.trigger_cross_source_search(q);
                                    }
                                    SearchTabAction::SearchHistoryClick(term) => {
                                        self.trigger_cross_source_search(term);
                                    }
                                    SearchTabAction::RemoveSearchHistory(term) => {
                                        self.service.remove_search_history(&term);
                                        self.refresh_search_history_cache();
                                    }
                                    SearchTabAction::ClearSearchHistory => {
                                        self.service.clear_search_history();
                                        self.refresh_search_history_cache();
                                    }
                                    SearchTabAction::RequestDownload {
                                        songs,
                                        clear_selection,
                                    } => {
                                        let label = self.search_tab.current_keyword.clone();
                                        self.request_download_with_quality_dialog(
                                            songs,
                                            label,
                                            clear_selection,
                                            false,
                                        );
                                    }
                                    SearchTabAction::TasksEnqueued(tasks) => {
                                        self.on_tasks_enqueued(&tasks);
                                    }
                                    SearchTabAction::Status(msg) => {
                                        self.status_text = msg;
                                    }
                                }
                            }
                            ActiveTab::Discover => {
                                let act = self.discover_tab.ui(
                                    &mut content_ui,
                                    &self.service,
                                    &self.favorite_keys_cache,
                                    &self.search_tab.downloaded_keys,
                                    Some(&self.player_bar),
                                );
                                self.handle_discover_tab_action(act);
                            }
                            ActiveTab::Playlist => {
                                match self.playlist_tab.ui_full(
                                    &mut content_ui,
                                    &self.service,
                                    Some(&self.player_bar),
                                    &self.favorite_keys_cache,
                                    &self.local_playlists_cache,
                                ) {
                                    PlaylistTabAction::None => {}
                                    PlaylistTabAction::OpenTrackDetail(song) => {
                                        self.track_detail = Some(TrackDetailDialog::new(*song));
                                    }
                                    PlaylistTabAction::PreviewPlay(song) => {
                                        let queue = self.playlist_tab.visible_songs();
                                        self.start_preview_from_queue(queue, *song);
                                    }
                                    PlaylistTabAction::PreviewTogglePause => {
                                        self.toggle_preview_pause();
                                    }
                                    PlaylistTabAction::PlayNext(song) => {
                                        self.enqueue_play_next(*song);
                                    }
                                    PlaylistTabAction::ToggleFavorite(song) => {
                                        self.toggle_favorite_song(&song);
                                    }
                                    PlaylistTabAction::AddToLocalPlaylist { playlist_id, song } => {
                                        if self
                                            .service
                                            .add_song_to_local_playlist(&playlist_id, &song)
                                        {
                                            self.refresh_local_playlists_cache();
                                            let title = song.song_name.as_deref().unwrap_or("曲目");
                                            self.status_text = format!("已添加到歌单：{title}");
                                        }
                                    }
                                    PlaylistTabAction::CrossSourceSearch(q) => {
                                        self.trigger_cross_source_search(q);
                                    }
                                    PlaylistTabAction::RequestDownload {
                                        songs,
                                        clear_selection,
                                    } => {
                                        let label =
                                            if self.playlist_tab.playlist_name.trim().is_empty() {
                                                "playlist".to_string()
                                            } else {
                                                self.playlist_tab.playlist_name.clone()
                                            };
                                        self.request_download_with_quality_dialog(
                                            songs,
                                            label,
                                            false,
                                            clear_selection,
                                        );
                                    }
                                    PlaylistTabAction::SaveAsLocalPlaylist { name, songs } => {
                                        if let Some(created) = self
                                            .service
                                            .save_tracks_as_local_playlist(&name, &songs)
                                        {
                                            self.refresh_local_playlists_cache();
                                            self.status_text = format!(
                                                "已收藏歌单「{}」（{} 首）到我的列表",
                                                created.name,
                                                created.tracks.len()
                                            );
                                        } else {
                                            self.status_text =
                                                "保存为本地歌单失败（名称无效或已达歌单上限）"
                                                    .to_string();
                                        }
                                    }
                                    PlaylistTabAction::TasksEnqueued(tasks) => {
                                        self.on_tasks_enqueued(&tasks);
                                    }
                                    PlaylistTabAction::Status(msg) => {
                                        self.status_text = msg;
                                    }
                                }
                            }
                            ActiveTab::Downloads => {
                                self.downloads_tab.ui(&mut content_ui, &self.service);
                                if let Some((song, path)) =
                                    self.downloads_tab.take_pending_preview()
                                {
                                    self.start_preview_file(song, path);
                                }
                                if self.downloads_tab.history_dirty {
                                    self.refresh_download_history_cache();
                                }
                            }
                            ActiveTab::Settings => {
                                match self.settings_tab.ui(&mut content_ui, &self.service) {
                                    SettingsTabAction::None => {}
                                    SettingsTabAction::OpenCookieHelp => {
                                        self.cookie_help_open = true;
                                    }
                                    SettingsTabAction::OpenEnvDialog => {
                                        self.trigger_env_check(true);
                                    }
                                    SettingsTabAction::ConfigSaved => {
                                        let cfg = self.service.config();
                                        self.on_config_saved(Some(ctx), &cfg);
                                    }
                                    SettingsTabAction::RequestQuitForUpgrade => {
                                        self.request_force_quit(ctx);
                                    }
                                }
                            }
                        }
                    }
                }

                // Animated Slide-Up Immersive Now Playing Stage Overlay
                if immersive_p > 0.01 && self.player_bar.snapshot.song.is_some() {
                    immersive_action = self.player_bar.show_immersive_view_animated(
                        ui,
                        &self.service,
                        playing_cover_tex.as_ref(),
                        ambient_colors,
                        immersive_p,
                        dt_s,
                        is_cur_fav,
                        self.desktop_lyrics.open,
                    );
                }
            });
        self.handle_player_bar_action(immersive_action);
        self.handle_local_playlist_action(local_pl_action, ctx);
        self.show_search_suggestions_popover(ctx);

        // Download Quality Selection Modal Dialog (opened per download; click outside to dismiss)
        self.show_download_quality_dialog(ctx);

        // New Local Playlist Modal Dialog (click outside to dismiss)
        if self.new_playlist_dialog_open {
            let mut open = self.new_playlist_dialog_open;
            let mut create_now = false;
            let mut cancel_now = false;
            let win_resp = egui::Window::new("新建本地歌单")
                .id(egui::Id::new("zusic_new_playlist_modal"))
                .order(egui::Order::Foreground)
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
                .fixed_size(vec2(320.0, 120.0))
                .frame(crate::theme::glass_elevated_frame())
                .show(ctx, |ui| {
                    ui.label(
                        RichText::new("为新歌单起一个名字：")
                            .size(12.5)
                            .color(t.text_secondary),
                    );
                    ui.add_space(6.0);
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.new_playlist_name)
                            .hint_text("例如：深夜工作、运动歌单...")
                            .desired_width(f32::INFINITY),
                    );
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        create_now = true;
                    }
                    ui.add_space(10.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let ok_btn =
                            egui::Button::new(RichText::new("创建").strong().color(t.accent_text))
                                .fill(t.accent)
                                .corner_radius(CornerRadius::same(8));
                        if ui.add(ok_btn).clicked() {
                            create_now = true;
                        }
                        if ui.button("取消").clicked() {
                            cancel_now = true;
                        }
                    });
                });
            if open && !self.new_playlist_opened_this_frame {
                if let Some(ref inner) = win_resp {
                    let modal_rect = inner.response.rect;
                    let clicked_outside = ctx.input(|i| {
                        if !i.pointer.any_pressed() {
                            return false;
                        }
                        let pos = i
                            .pointer
                            .press_origin()
                            .or_else(|| i.pointer.interact_pos());
                        pos.is_some_and(|p| !modal_rect.contains(p))
                    });
                    if clicked_outside {
                        cancel_now = true;
                    }
                }
            }
            self.new_playlist_opened_this_frame = false;
            if cancel_now {
                open = false;
            }
            if create_now {
                let name = self.new_playlist_name.trim().to_string();
                if let Some(created) = self.service.create_local_playlist(&name) {
                    self.refresh_local_playlists_cache();
                    self.active_local_playlist_id = Some(created.id);
                    self.player_bar.lyrics_panel_open = false;
                    self.motion.trigger_tab_fade();
                    self.status_text = format!("已新建歌单：{}", created.name);
                }
                open = false;
                self.new_playlist_name.clear();
            }
            self.new_playlist_dialog_open = open;
        }

        // Native Transparent Always-On-Top Desktop Floating Lyrics Viewport
        match self.desktop_lyrics.show(ctx, &self.player_bar) {
            DesktopLyricsAction::None => {}
            DesktopLyricsAction::Prev => {
                if let Some(prev) = self.player_bar.prev_song() {
                    self.start_preview_song(prev);
                }
            }
            DesktopLyricsAction::TogglePause => {
                self.toggle_preview_pause();
            }
            DesktopLyricsAction::Next => {
                if let Some(next) = self.player_bar.next_song(true) {
                    self.start_preview_song(next);
                }
            }
            DesktopLyricsAction::Close => {
                self.status_text = "已关闭桌面悬浮歌词".to_string();
            }
            DesktopLyricsAction::ToggleLock => {
                self.status_text = if self.desktop_lyrics.locked {
                    "桌面歌词已锁定穿透（可在底栏点击解锁）".to_string()
                } else {
                    "桌面歌词已解锁".to_string()
                };
            }
        }

        // Modal Dialogs
        if let Some(mut picker) = self.episode_picker.take() {
            match picker.show(ctx) {
                None => {
                    self.episode_picker = Some(picker);
                }
                Some(true) => {
                    let chosen = picker.build_prepared_episodes();
                    if !chosen.is_empty() {
                        let label = self.search_tab.current_keyword.clone();
                        self.request_download_with_quality_dialog(chosen, label, false, false);
                    }
                }
                Some(false) => {}
            }
        }

        if let Some(ref detail) = self.track_detail {
            if detail.show(ctx) {
                self.track_detail = None;
            }
        }

        if self.cookie_help_open {
            let dlg = CookieHelpDialog;
            if dlg.show(ctx) {
                self.cookie_help_open = false;
            }
        }

        if self.env_dialog_open {
            match EnvCheckDialog::show_with_prep(
                ctx,
                self.env_report.as_ref(),
                &self.env_install_state,
                &self.startup_prep,
            ) {
                EnvCheckDialogAction::None => {}
                EnvCheckDialogAction::Close => {
                    self.env_dialog_open = false;
                }
                EnvCheckDialogAction::Recheck => {
                    self.trigger_env_check(true);
                }
                EnvCheckDialogAction::InstallFfmpeg => {
                    self.trigger_install_ffmpeg();
                }
                EnvCheckDialogAction::CancelInstall => {
                    self.cancel_env_install();
                }
            }
        }

        // Strict idle/active repaint control: 0 Hz when idle, 10 Hz max while active
        match self.next_repaint_hint() {
            Some(d) if d.is_zero() => ctx.request_repaint(),
            Some(d) => ctx.request_repaint_after(d),
            None => {}
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.shutdown();
    }
}

impl GuiApp {
    fn handle_player_bar_action(&mut self, action: PlayerBarAction) {
        match action {
            PlayerBarAction::None => {}
            PlayerBarAction::PlaySong(song) => {
                self.start_preview_song(song);
            }
            PlayerBarAction::DownloadSong(song) => {
                let query = if !self.search_tab.current_keyword.trim().is_empty() {
                    self.search_tab.current_keyword.clone()
                } else {
                    "preview".to_string()
                };
                self.request_download_with_quality_dialog(vec![song], query, false, false);
            }
            PlayerBarAction::OpenTrackDetail(song) => {
                self.track_detail = Some(TrackDetailDialog::new(song));
            }
            PlayerBarAction::ToggleFavorite(song) => {
                self.toggle_favorite_song(&song);
            }
            PlayerBarAction::ToggleDesktopLyrics => {
                self.desktop_lyrics.open = !self.desktop_lyrics.open;
                if !self.desktop_lyrics.open {
                    self.desktop_lyrics.locked = false;
                }
                self.status_text = if self.desktop_lyrics.open {
                    "已打开桌面悬浮歌词（透明置顶，悬停可拖动或锁定穿透）".to_string()
                } else {
                    "已关闭桌面悬浮歌词".to_string()
                };
            }
            PlayerBarAction::UnlockDesktopLyrics => {
                self.desktop_lyrics.locked = false;
                self.status_text = "已解锁桌面悬浮歌词".to_string();
            }
            PlayerBarAction::Status(msg) => {
                self.status_text = msg;
            }
        }
    }

    fn handle_local_playlist_action(
        &mut self,
        action: LocalPlaylistTabAction,
        ctx: &egui::Context,
    ) {
        match action {
            LocalPlaylistTabAction::None => {}
            LocalPlaylistTabAction::PlayFromQueue { queue, song } => {
                self.start_preview_from_queue(queue, song);
            }
            LocalPlaylistTabAction::PreviewTogglePause => {
                self.toggle_preview_pause();
            }
            LocalPlaylistTabAction::PlayNext(song) => {
                self.enqueue_play_next(song);
            }
            LocalPlaylistTabAction::DownloadSongs { songs, label } => {
                self.request_download_with_quality_dialog(songs, label, false, false);
            }
            LocalPlaylistTabAction::CrossSourceSearch(q) => {
                self.trigger_cross_source_search(q);
            }
            LocalPlaylistTabAction::ToggleFavorite(song) => {
                self.toggle_favorite_song(&song);
            }
            LocalPlaylistTabAction::AddSongToPlaylist { playlist_id, song } => {
                if self.service.add_song_to_local_playlist(&playlist_id, &song) {
                    self.refresh_local_playlists_cache();
                    let title = song.song_name.as_deref().unwrap_or("曲目");
                    self.status_text = format!("已添加到歌单：{title}");
                }
            }
            LocalPlaylistTabAction::RemoveTrack {
                playlist_id,
                track_key,
            } => {
                if self
                    .service
                    .remove_song_from_local_playlist(&playlist_id, &track_key)
                {
                    self.refresh_local_playlists_cache();
                    self.status_text = "已从歌单移除曲目".to_string();
                }
            }
            LocalPlaylistTabAction::RenamePlaylist {
                playlist_id,
                new_name,
            } => {
                if self.service.rename_local_playlist(&playlist_id, &new_name) {
                    self.refresh_local_playlists_cache();
                    self.status_text = format!("已重命名歌单为：{new_name}");
                }
            }
            LocalPlaylistTabAction::DeletePlaylist(playlist_id) => {
                if self.service.delete_local_playlist(&playlist_id) {
                    if self.active_local_playlist_id.as_deref() == Some(playlist_id.as_str()) {
                        self.active_local_playlist_id = None;
                    }
                    self.refresh_local_playlists_cache();
                    self.status_text = "已删除本地歌单".to_string();
                }
            }
            LocalPlaylistTabAction::ImportPlaylist => {
                self.open_import_playlist_dialog(ctx);
            }
            LocalPlaylistTabAction::ExportPlaylist {
                playlist_id,
                playlist_name,
            } => {
                self.open_export_playlist_dialog(ctx, playlist_id, playlist_name);
            }
            LocalPlaylistTabAction::Status(msg) => {
                self.status_text = msg;
            }
        }
    }

    fn handle_discover_tab_action(&mut self, action: DiscoverTabAction) {
        match action {
            DiscoverTabAction::None => {}
            DiscoverTabAction::PlayFromQueue { queue, song } => {
                self.start_preview_from_queue(queue, song);
            }
            DiscoverTabAction::PreviewTogglePause => {
                self.toggle_preview_pause();
            }
            DiscoverTabAction::PlayNext(song) => {
                self.enqueue_play_next(song);
            }
            DiscoverTabAction::DownloadSongs { songs, label } => {
                self.request_download_with_quality_dialog(songs, label, false, false);
            }
            DiscoverTabAction::ToggleFavorite(song) => {
                self.toggle_favorite_song(&song);
            }
            DiscoverTabAction::SaveAsLocalPlaylist { name, songs } => {
                if let Some(created) = self.service.save_tracks_as_local_playlist(&name, &songs) {
                    self.refresh_local_playlists_cache();
                    self.status_text = format!(
                        "已将榜单「{}」（{} 首）收藏为本地歌单",
                        created.name,
                        created.tracks.len()
                    );
                }
            }
            DiscoverTabAction::Status(msg) => {
                self.status_text = msg;
            }
        }
    }

    fn schedule_search_suggestions(&mut self, raw: &str) {
        let q = raw.trim().to_string();
        if q.is_empty() {
            self.suggest_pending_query = None;
            self.suggest_debounce_deadline = None;
            self.search_suggestions.clear();
            self.suggest_popup_open = false;
            return;
        }
        self.suggest_pending_query = Some(q);
        self.suggest_debounce_deadline = Some(Instant::now() + Duration::from_millis(260));
    }

    fn poll_search_suggestions(&mut self, ctx: &egui::Context) {
        if let Some(deadline) = self.suggest_debounce_deadline {
            if Instant::now() >= deadline {
                self.suggest_debounce_deadline = None;
                if let Some(q) = self.suggest_pending_query.take() {
                    let ctx_c = ctx.clone();
                    self.suggest_rx = Some(self.service.start_fetch_suggestions(
                        q,
                        Some(Arc::new(move || ctx_c.request_repaint())),
                    ));
                }
            } else {
                let wait = deadline.saturating_duration_since(Instant::now());
                ctx.request_repaint_after(wait);
            }
        }
        if let Some(ref rx) = self.suggest_rx {
            match rx.try_recv() {
                Ok((q, list)) => {
                    if self.keyword.trim() == q.as_str() {
                        self.search_suggestions = list;
                        self.suggest_popup_open = !self.search_suggestions.is_empty();
                    }
                    self.suggest_rx = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.suggest_rx = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    fn show_search_suggestions_popover(&mut self, ctx: &egui::Context) {
        if !self.suggest_popup_open || self.search_suggestions.is_empty() {
            return;
        }
        let Some(anchor) = self.suggest_anchor_rect else {
            return;
        };
        let t = active_theme();
        let items = self.search_suggestions.clone();
        let mut chosen_query: Option<String> = None;
        let pop_pos = pos2(anchor.left() - 24.0, anchor.bottom() + 10.0);
        let pop_w = (anchor.width() + 56.0).clamp(240.0, 480.0);

        let area_resp = egui::Area::new(egui::Id::new("live_search_suggestions_popover"))
            .order(egui::Order::Foreground)
            .fixed_pos(pop_pos)
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(t.surface)
                    .stroke(Stroke::new(1.0_f32, t.divider))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(egui::Margin::symmetric(8, 6))
                    .show(ui, |ui| {
                        ui.set_width(pop_w);
                        ui.label(RichText::new("实时搜索建议").size(11.0).color(t.text_muted));
                        ui.add_space(4.0);
                        for sug in &items {
                            let src_zh = source_display_name_zh(&sug.source, &sug.source);
                            let btn = egui::Button::new(
                                RichText::new(format!("{}   ·   {src_zh}", sug.text))
                                    .size(12.5)
                                    .color(t.text_primary),
                            )
                            .fill(Color32::TRANSPARENT)
                            .min_size(vec2(pop_w - 16.0, 26.0));
                            if ui
                                .add(btn)
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                            {
                                chosen_query = Some(sug.text.clone());
                            }
                        }
                    });
            });

        if let Some(q) = chosen_query {
            self.suggest_popup_open = false;
            self.keyword = q;
            self.player_bar.lyrics_panel_open = false;
            self.trigger_search();
            return;
        }

        let clicked_outside = ctx.input(|i| {
            if !i.pointer.any_pressed() {
                return false;
            }
            let pos = i
                .pointer
                .press_origin()
                .or_else(|| i.pointer.interact_pos());
            pos.is_some_and(|p| {
                !area_resp.response.rect.contains(p) && !anchor.expand(24.0).contains(p)
            })
        });
        if clicked_outside {
            self.suggest_popup_open = false;
        }
    }

    pub fn open_import_playlist_dialog(&mut self, ctx: &egui::Context) {
        if self.playlist_import_rx.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx_c = ctx.clone();
        self.playlist_import_rx = Some(rx);
        std::thread::spawn(move || {
            let chosen = rfd::FileDialog::new()
                .set_title("导入歌单 (JSON / M3U / LX Music .lxmc)")
                .add_filter("歌单文件", &["json", "m3u", "m3u8", "lxmc"])
                .pick_file();
            let _ = tx.send(chosen);
            ctx_c.request_repaint();
        });
    }

    pub fn open_export_playlist_dialog(
        &mut self,
        ctx: &egui::Context,
        playlist_id: String,
        playlist_name: String,
    ) {
        if self.playlist_export_rx.is_some() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx_c = ctx.clone();
        self.playlist_export_rx = Some(rx);
        std::thread::spawn(move || {
            let default_file = format!(
                "{}.json",
                zusic_core::sanitize_filename_windows(&playlist_name, "_", None)
            );
            let chosen = rfd::FileDialog::new()
                .set_title("导出歌单 (按扩展名自动选择 JSON / M3U / .lxmc)")
                .set_file_name(&default_file)
                .add_filter("Zusic 歌单 JSON", &["json"])
                .add_filter("M3U8 歌单", &["m3u8", "m3u"])
                .add_filter("LX Music 歌单 (.lxmc)", &["lxmc"])
                .save_file();
            let _ = tx.send((playlist_id, chosen));
            ctx_c.request_repaint();
        });
    }

    fn poll_playlist_file_dialogs(&mut self) {
        if let Some(ref rx) = self.playlist_import_rx {
            match rx.try_recv() {
                Ok(Some(path)) => {
                    self.playlist_import_rx = None;
                    match self.service.import_local_playlist_from_path(&path) {
                        Ok(pl) => {
                            self.refresh_local_playlists_cache();
                            self.active_local_playlist_id = Some(pl.id.clone());
                            self.player_bar.lyrics_panel_open = false;
                            self.status_text =
                                format!("已导入歌单「{}」（{} 首）", pl.name, pl.tracks.len());
                        }
                        Err(err) => {
                            self.status_text = format!("导入歌单失败：{err}");
                        }
                    }
                }
                Ok(None) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.playlist_import_rx = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(ref rx) = self.playlist_export_rx {
            match rx.try_recv() {
                Ok((pid, Some(path))) => {
                    self.playlist_export_rx = None;
                    match self.service.export_local_playlist_to_path(&pid, &path) {
                        Ok(cnt) => {
                            self.status_text = format!("已导出 {cnt} 首曲目至 {}", path.display());
                        }
                        Err(err) => {
                            self.status_text = format!("导出歌单失败：{err}");
                        }
                    }
                }
                Ok((_, None)) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.playlist_export_rx = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    pub(crate) fn show_source_picker_popover(&mut self, ctx: &egui::Context) {
        if !self.source_picker_open {
            return;
        }
        let t = active_theme();
        let mut open = self.source_picker_open;
        let screen = ctx.screen_rect();
        let pop_pos = pos2((screen.right() - 376.0).max(200.0), 54.0);
        let win_resp = egui::Window::new("聚合搜索音源")
            .id(egui::Id::new("zusic_source_picker_popover"))
            .order(egui::Order::Foreground)
            .open(&mut open)
            .fixed_pos(pop_pos)
            .fixed_size(vec2(356.0, 214.0))
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .frame(crate::theme::glass_elevated_frame())
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("并发搜索音源")
                            .size(13.5)
                            .strong()
                            .color(t.text_primary),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icon_button(ui, Icon::Close, 22.0, 11.0, false, "关闭").clicked() {
                            self.source_picker_open = false;
                        }
                        if ui.small_button("全选").clicked() {
                            self.select_all_sources();
                        }
                        if ui.small_button("主流 5 源").clicked() {
                            self.select_mainstream_five();
                        }
                        if ui.small_button("默认三源").clicked() {
                            self.select_default_three();
                        }
                    });
                });
                ui.add_space(8.0);
                ui.separator();
                ui.add_space(8.0);
                let mut changed_id: Option<(String, bool)> = None;
                egui::Grid::new("source_picker_grid")
                    .num_columns(2)
                    .spacing([18.0, 8.0])
                    .show(ui, |ui| {
                        for (i, meta) in self.source_metadata.iter().enumerate() {
                            let mut val = self
                                .source_checks
                                .get(&meta.source_id)
                                .copied()
                                .unwrap_or(false);
                            let label = source_display_name_zh(&meta.source_id, &meta.display_name);
                            if ui.checkbox(&mut val, label).changed() {
                                changed_id = Some((meta.source_id.clone(), val));
                            }
                            if i % 2 == 1 {
                                ui.end_row();
                            }
                        }
                    });
                if let Some((sid, val)) = changed_id {
                    self.set_source_checked(&sid, val);
                }
            });
        let mut dismiss_outside = false;
        if open && self.source_picker_open && !self.source_picker_opened_this_frame {
            if let Some(ref inner) = win_resp {
                let pop_rect = inner.response.rect;
                dismiss_outside = ctx.input(|i| {
                    if !i.pointer.any_pressed() {
                        return false;
                    }
                    let pos = i
                        .pointer
                        .press_origin()
                        .or_else(|| i.pointer.interact_pos());
                    pos.is_some_and(|p| {
                        !pop_rect.contains(p)
                            && !self
                                .source_picker_trigger_rect
                                .is_some_and(|tr| tr.contains(p))
                    })
                });
            }
        }
        self.source_picker_opened_this_frame = false;
        self.source_picker_open = open && self.source_picker_open && !dismiss_outside;
    }

    pub(crate) fn show_download_quality_dialog(&mut self, ctx: &egui::Context) {
        let Some(ref mut req) = self.pending_download else {
            return;
        };
        let t = active_theme();
        let count = req.songs.len();
        let summary = if count == 1 {
            let s = &req.songs[0];
            let title = s.song_name.as_deref().unwrap_or("未知歌曲");
            let artist = s.singers.as_deref().unwrap_or("");
            if artist.trim().is_empty() {
                title.to_string()
            } else {
                format!("{title} - {artist}")
            }
        } else {
            format!("共 {count} 首曲目将按所选音质并发解析并加入下载")
        };

        let mut selected = req.selected_quality;
        let mut confirm_now = false;
        let mut cancel_now = false;
        let opened_this_frame = req.opened_this_frame;
        req.opened_this_frame = false;

        let win_resp = egui::Window::new("选择下载音质")
            .id(egui::Id::new("zusic_download_quality_modal"))
            .order(egui::Order::Foreground)
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .fixed_size(vec2(368.0, 276.0))
            .frame(crate::theme::glass_elevated_frame())
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("选择下载音质")
                            .size(15.0)
                            .strong()
                            .color(t.text_primary),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icon_button(ui, Icon::Close, 24.0, 12.0, false, "关闭").clicked() {
                            cancel_now = true;
                        }
                    });
                });
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(RichText::new(&summary).size(12.0).color(t.text_secondary))
                        .truncate(),
                );
                ui.add_space(10.0);

                let options = [
                    (
                        QualityPreference::LosslessFirst,
                        "无损优先",
                        "FLAC",
                        "优先下载无损原盘，缺失时自动回退高品",
                    ),
                    (
                        QualityPreference::High320k,
                        "高品质 320k",
                        "320k",
                        "高码率 MP3，兼顾细节听感与存储体积",
                    ),
                    (
                        QualityPreference::Standard,
                        "标准 128k",
                        "128k",
                        "体积小巧，极速下载最省空间",
                    ),
                ];

                for (pref, title, badge, desc) in options {
                    let is_sel = selected == pref;
                    let (card_rect, resp) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 52.0), Sense::click());
                    if ui.is_rect_visible(card_rect) {
                        let bg = if is_sel {
                            t.accent_soft
                        } else if resp.hovered() {
                            t.row_hover
                        } else {
                            t.input_bg
                        };
                        let border = if is_sel {
                            Stroke::new(1.5_f32, t.accent)
                        } else {
                            Stroke::new(1.0_f32, t.divider)
                        };
                        ui.painter().rect(
                            card_rect,
                            CornerRadius::same(10),
                            bg,
                            border,
                            egui::StrokeKind::Inside,
                        );

                        // Radio indicator circle
                        let dot_c = pos2(card_rect.left() + 18.0, card_rect.center().y);
                        ui.painter().circle_stroke(
                            dot_c,
                            7.0,
                            Stroke::new(1.5_f32, if is_sel { t.accent } else { t.text_muted }),
                        );
                        if is_sel {
                            ui.painter().circle_filled(dot_c, 3.8, t.accent);
                        }

                        // Title + badge + subtitle
                        let title_pos = pos2(card_rect.left() + 36.0, card_rect.top() + 15.0);
                        let title_galley = ui.painter().layout_no_wrap(
                            title.to_string(),
                            egui::FontId::proportional(13.5),
                            if is_sel { t.accent } else { t.text_primary },
                        );
                        let title_w = title_galley.size().x;
                        ui.painter().galley(
                            pos2(title_pos.x, title_pos.y - title_galley.size().y * 0.5),
                            title_galley,
                            if is_sel { t.accent } else { t.text_primary },
                        );

                        // Quality badge pill
                        let badge_galley = ui.painter().layout_no_wrap(
                            badge.to_string(),
                            egui::FontId::proportional(10.0),
                            if is_sel { t.accent_text } else { t.accent },
                        );
                        let bw = badge_galley.size().x + 10.0;
                        let bh = 16.0;
                        let br = Rect::from_min_size(
                            pos2(title_pos.x + title_w + 8.0, title_pos.y - bh * 0.5),
                            vec2(bw, bh),
                        );
                        ui.painter().rect_filled(
                            br,
                            CornerRadius::same(8),
                            if is_sel { t.accent } else { t.accent_soft },
                        );
                        ui.painter().galley(
                            pos2(
                                br.center().x - badge_galley.size().x * 0.5,
                                br.center().y - badge_galley.size().y * 0.5,
                            ),
                            badge_galley,
                            if is_sel { t.accent_text } else { t.accent },
                        );

                        ui.painter().text(
                            pos2(card_rect.left() + 36.0, card_rect.bottom() - 14.0),
                            egui::Align2::LEFT_CENTER,
                            desc,
                            egui::FontId::proportional(11.0),
                            t.text_secondary,
                        );
                    }
                    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                    if resp.clicked() {
                        selected = pref;
                    }
                    if resp.double_clicked() {
                        selected = pref;
                        confirm_now = true;
                    }
                    ui.add_space(6.0);
                }

                ui.add_space(6.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let confirm_text = if count > 1 {
                        format!("开始下载 ({count} 首)")
                    } else {
                        "开始下载".to_string()
                    };
                    let ok_btn = egui::Button::new(
                        RichText::new(confirm_text)
                            .size(12.5)
                            .strong()
                            .color(t.accent_text),
                    )
                    .fill(t.accent)
                    .corner_radius(CornerRadius::same(10))
                    .min_size(vec2(96.0, 30.0));
                    if ui
                        .add(ok_btn)
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        confirm_now = true;
                    }
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("取消").size(12.5).color(t.text_secondary),
                            )
                            .fill(t.input_bg)
                            .corner_radius(CornerRadius::same(10))
                            .min_size(vec2(66.0, 30.0)),
                        )
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        cancel_now = true;
                    }
                });
            });

        if !opened_this_frame {
            if ctx.input(|i| i.key_pressed(egui::Key::Enter)) {
                confirm_now = true;
            } else if let Some(ref inner) = win_resp {
                let modal_rect = inner.response.rect;
                let clicked_outside = ctx.input(|i| {
                    if !i.pointer.any_pressed() {
                        return false;
                    }
                    let pos = i
                        .pointer
                        .press_origin()
                        .or_else(|| i.pointer.interact_pos());
                    pos.is_some_and(|p| !modal_rect.contains(p))
                });
                if clicked_outside {
                    cancel_now = true;
                }
            }
        }

        if let Some(ref mut pending) = self.pending_download {
            pending.selected_quality = selected;
        }
        if cancel_now {
            self.cancel_pending_download();
        } else if confirm_now {
            self.confirm_pending_download();
        }
    }
}

fn render_sidebar_nav_item(
    ui: &mut egui::Ui,
    icon: Icon,
    label: &str,
    badge: Option<&str>,
    selected: bool,
) -> egui::Response {
    let t = active_theme();
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let bg = if selected {
            t.accent_soft
        } else if resp.hovered() {
            t.row_hover
        } else {
            Color32::TRANSPARENT
        };
        if bg != Color32::TRANSPARENT {
            ui.painter().rect_filled(rect, CornerRadius::same(9), bg);
        }

        let fg = if selected {
            t.accent
        } else if resp.hovered() {
            t.text_primary
        } else {
            t.text_secondary
        };
        let icon_rect =
            Rect::from_center_size(pos2(rect.left() + 20.0, rect.center().y), vec2(16.0, 16.0));
        paint_icon(ui.painter(), icon_rect, icon, fg);

        let font_id = egui::FontId::proportional(13.5);
        ui.painter().text(
            pos2(rect.left() + 38.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            font_id,
            fg,
        );

        if let Some(b) = badge {
            let b_font = egui::FontId::proportional(10.5);
            let galley = ui.painter().layout_no_wrap(b.to_string(), b_font, t.accent);
            let bw = galley.size().x + 10.0;
            let bh = 18.0;
            let br = Rect::from_min_size(
                pos2(rect.right() - bw - 8.0, rect.center().y - bh * 0.5),
                vec2(bw, bh),
            );
            ui.painter()
                .rect_filled(br, CornerRadius::same(9), t.accent_soft);
            ui.painter().galley(
                pos2(
                    br.center().x - galley.size().x * 0.5,
                    br.center().y - galley.size().y * 0.5,
                ),
                galley,
                t.accent,
            );
        }
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}
