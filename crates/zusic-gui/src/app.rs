//! Headless-testable `GuiApp` state machine and `eframe::App` implementation.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use zusic_app::{SourceMetadata, ZusicAppService, MAINSTREAM_FIVE_IDS};
use zusic_core::{
    AppConfig, AppError, AppEvent, DownloadTask, EnvironmentReport, PlaybackStatus,
    QualityPreference, SearchRequest, SongInfo, ThemeMode,
};

pub use crate::dialogs::StartupPrepState;
use crate::dialogs::{
    CookieHelpDialog, EnvCheckDialog, EnvCheckDialogAction, EnvInstallViewState,
    EpisodePickerDialog, TrackDetailDialog,
};
use crate::downloads_tab::DownloadsTab;
use crate::player_bar::PlayerBar;
use crate::playlist_tab::{PlaylistTab, PlaylistTabAction};
use crate::search_tab::{SearchTab, SearchTabAction};
use crate::settings_tab::{SettingsTab, SettingsTabAction};
use crate::table_utils::detect_supported_playlist_url;
use crate::theme::{
    active_theme, apply_theme_mode, env_stage_zh, glass_progress_bar, paint_liquid_backdrop,
    quality_preference_zh, set_active_theme_mode, source_display_name_zh, theme_mode_zh,
};

pub const MAX_LOG_LINES: usize = 1000;
pub const MAX_EVENTS_PER_PUMP: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveTab {
    Search,
    Playlist,
    Downloads,
    Settings,
}

impl ActiveTab {
    pub fn title(&self) -> &'static str {
        match self {
            Self::Search => "搜索结果",
            Self::Playlist => "歌单解析",
            Self::Downloads => "下载管理",
            Self::Settings => "设置",
        }
    }

    pub const ALL: [ActiveTab; 4] = [
        ActiveTab::Search,
        ActiveTab::Playlist,
        ActiveTab::Downloads,
        ActiveTab::Settings,
    ];
}

pub struct GuiApp {
    pub service: Arc<ZusicAppService>,
    pub withdraw_mode: bool,
    withdraw_frames_rendered: u8,
    pub shutdown_called: bool,

    // Top bar state
    pub keyword: String,
    pub quality_preference: QualityPreference,
    pub theme_mode: ThemeMode,
    applied_theme_mode: Option<ThemeMode>,
    pub detected_playlist_url: Option<String>,
    dismissed_playlist_url: Option<String>,
    focus_keyword_next_frame: bool,
    pub source_metadata: Vec<SourceMetadata>,
    pub source_checks: BTreeMap<String, bool>,
    pub active_search_id: Option<String>,
    superseded_search_ids: VecDeque<String>,

    // Audio preview player bar
    pub player_bar: PlayerBar,

    // Tabs
    pub active_tab: ActiveTab,
    pub search_tab: SearchTab,
    pub playlist_tab: PlaylistTab,
    pub downloads_tab: DownloadsTab,
    pub settings_tab: SettingsTab,

    // Modal dialogs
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
            keyword: String::new(),
            quality_preference: cfg.quality_preference,
            theme_mode: cfg.theme_mode,
            applied_theme_mode: None,
            detected_playlist_url: None,
            dismissed_playlist_url: None,
            focus_keyword_next_frame: false,
            source_metadata,
            source_checks,
            active_search_id: None,
            superseded_search_ids: VecDeque::new(),
            player_bar: PlayerBar::new(),
            active_tab: ActiveTab::Search,
            search_tab: SearchTab::new(),
            playlist_tab: PlaylistTab::new(),
            downloads_tab: DownloadsTab::new(),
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
        set_active_theme_mode(app.theme_mode);
        app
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
        };
        match self.service.start_search(req) {
            Ok(op_id) => {
                self.active_search_id = Some(op_id.clone());
                self.is_busy = true;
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
        let tasks = self
            .service
            .enqueue_downloads(&chosen, &self.search_tab.current_keyword)?;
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

    pub fn close_dialogs(&mut self) {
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
        self.on_config_saved(&saved);
        Ok(saved)
    }

    pub fn reset_settings_defaults(&mut self) -> Result<AppConfig, String> {
        let saved = self.settings_tab.reset_defaults(&self.service)?;
        self.on_config_saved(&saved);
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
            apply_theme_mode(egui_ctx, mode);
            self.applied_theme_mode = Some(mode);
        } else {
            self.applied_theme_mode = None;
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

        if ctrl_f {
            self.focus_keyword_next_frame = true;
        }

        if ctrl_a && !wants_text {
            match self.active_tab {
                ActiveTab::Search => self.search_tab.select_all(),
                ActiveTab::Playlist => self.playlist_tab.select_all(),
                ActiveTab::Downloads => self.downloads_tab.select_all(),
                ActiveTab::Settings => {}
            }
        }

        if space
            && !wants_text
            && matches!(
                self.player_bar.snapshot.status,
                PlaybackStatus::Playing | PlaybackStatus::Paused
            )
        {
            self.toggle_preview_pause();
        }

        if esc {
            if self.episode_picker.is_some()
                || self.track_detail.is_some()
                || self.cookie_help_open
                || self.env_dialog_open
            {
                self.close_dialogs();
                self.env_dialog_open = false;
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
        let title = song
            .song_name
            .clone()
            .unwrap_or_else(|| "未知歌曲".to_string());
        match self.service.start_preview_play(song) {
            Ok(_) => {
                self.player_bar
                    .sync_snapshot(self.service.playback_snapshot());
                self.status_text = format!("正在加载试听：{title}...");
            }
            Err(err) => {
                self.status_text = format!("启动试听失败: {err}");
            }
        }
    }

    pub fn start_preview_file(&mut self, song: SongInfo, file_path: std::path::PathBuf) {
        let title = song
            .song_name
            .clone()
            .unwrap_or_else(|| "未知歌曲".to_string());
        match self.service.start_preview_file(song, file_path) {
            Ok(_) => {
                self.player_bar
                    .sync_snapshot(self.service.playback_snapshot());
                self.status_text = format!("正在试听本地文件：{title}");
            }
            Err(err) => {
                self.status_text = format!("本地试听失败: {err}");
            }
        }
    }

    pub fn toggle_preview_pause(&mut self) {
        let snap = self.service.preview_toggle_pause();
        self.player_bar.sync_snapshot(snap);
    }

    pub fn stop_preview(&mut self) {
        let snap = self.service.preview_stop();
        self.player_bar.sync_snapshot(snap);
    }

    pub fn seek_preview(&mut self, position_ms: u64) {
        let snap = self.service.preview_seek(position_ms);
        self.player_bar.sync_snapshot(snap);
    }

    fn on_config_saved(&mut self, new_cfg: &AppConfig) {
        self.quality_preference = new_cfg.quality_preference;
        if self.theme_mode != new_cfg.theme_mode {
            self.theme_mode = new_cfg.theme_mode;
            self.applied_theme_mode = None;
            set_active_theme_mode(new_cfg.theme_mode);
        }
        self.sync_source_checks_from_config(new_cfg);
        self.status_text = format!(
            "设置已保存（输出目录: {}，并发线程: {}，音质: {}，外观: {}）。",
            new_cfg.work_dir,
            new_cfg.default_threads,
            quality_preference_zh(new_cfg.quality_preference),
            theme_mode_zh(new_cfg.theme_mode)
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
        } else if has_fast_work {
            Some(std::time::Duration::from_millis(100))
        } else if self.player_bar.is_playing() {
            Some(std::time::Duration::from_millis(150))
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
        let _ = self.service.preview_close();
        self.service.event_bus().set_wakeup_callback(None);
        self.service.shutdown(true);
    }
}

impl eframe::App for GuiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.pump_events();
        if self.player_bar.is_active() {
            self.player_bar
                .sync_snapshot(self.service.playback_snapshot());
        }
        self.search_tab.poll_decoded_covers(ctx);
        self.settings_tab.poll_folder_picker();

        if self.withdraw_mode {
            self.withdraw_frames_rendered = self.withdraw_frames_rendered.saturating_add(1);
            if self.withdraw_frames_rendered >= 1 {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            return;
        }

        if self.applied_theme_mode != Some(self.theme_mode) {
            apply_theme_mode(ctx, self.theme_mode);
            self.applied_theme_mode = Some(self.theme_mode);
        }
        self.handle_global_shortcuts(ctx);

        let t = active_theme();

        // Paint static frosted Liquid Glass backdrop FIRST behind all translucent panels
        paint_liquid_backdrop(ctx);

        // Top Search & Source Bar
        egui::TopBottomPanel::top("top_search_panel")
            .frame(
                egui::Frame::NONE
                    .fill(t.glass_panel)
                    .stroke(egui::Stroke::new(1.0_f32, t.glass_border))
                    .inner_margin(egui::Margin::symmetric(12, 8)),
            )
            .show(ctx, |ui| {
                // Row 1: Keyword + Search + Cancel
                ui.horizontal(|ui| {
                    ui.label("关键词：");
                    let edit_w = (ui.available_width() - 160.0).max(160.0);
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.keyword)
                            .id(egui::Id::new("top_keyword_search_input"))
                            .hint_text("搜索歌曲、歌手、专辑，或粘贴歌单链接 (Ctrl+F)...")
                            .desired_width(edit_w),
                    );
                    if self.focus_keyword_next_frame {
                        resp.request_focus();
                        self.focus_keyword_next_frame = false;
                    }
                    if resp.changed() {
                        let typed = self.keyword.clone();
                        if detect_supported_playlist_url(&typed, &self.service).is_some() {
                            let _ = self.inspect_pasted_text(&typed);
                        }
                    }
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        self.trigger_search();
                    }

                    let searching = self.active_search_id.is_some();
                    let search_btn =
                        egui::Button::new(egui::RichText::new("搜索").color(t.accent_text))
                            .fill(t.accent);
                    if ui.add(search_btn).clicked() {
                        self.trigger_search();
                    }

                    if ui
                        .add_enabled(searching, egui::Button::new("取消"))
                        .clicked()
                    {
                        self.cancel_search();
                    }
                });

                if let Some(detected_url) = self.detected_playlist_url.clone() {
                    ui.add_space(5.0);
                    egui::Frame::NONE
                        .fill(t.accent_soft)
                        .stroke(egui::Stroke::new(1.0_f32, t.accent))
                        .corner_radius(egui::CornerRadius::same(8))
                        .inner_margin(egui::Margin::symmetric(10, 5))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if ui.small_button("忽略").clicked() {
                                            self.dismiss_detected_playlist_url();
                                        }
                                        let parse_btn = egui::Button::new(
                                            egui::RichText::new("一键解析歌单")
                                                .color(t.accent_text),
                                        )
                                        .fill(t.accent);
                                        if ui.add(parse_btn).clicked() {
                                            self.accept_detected_playlist_url();
                                        }
                                        ui.with_layout(
                                            egui::Layout::left_to_right(egui::Align::Center),
                                            |ui| {
                                                ui.add(
                                                    egui::Label::new(
                                                        egui::RichText::new(format!(
                                                            "检测到歌单链接：{detected_url}"
                                                        ))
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

                ui.add_space(6.0);

                // Row 2: Source checkboxes + Quality preference + Theme toggle + All + Mainstream 5
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let theme_btn_label = match self.theme_mode {
                            ThemeMode::Light => "深色",
                            ThemeMode::Dark => "浅色",
                        };
                        if ui
                            .button(theme_btn_label)
                            .on_hover_text("切换浅色玻璃 / 深色曜石主题")
                            .clicked()
                        {
                            self.toggle_theme_mode(Some(ctx));
                        }

                        let mut selected_quality = self.quality_preference;
                        egui::ComboBox::from_id_salt("top_quality_preference")
                            .width(96.0)
                            .selected_text(quality_preference_zh(selected_quality))
                            .show_ui(ui, |ui| {
                                for pref in QualityPreference::ALL {
                                    ui.selectable_value(
                                        &mut selected_quality,
                                        pref,
                                        quality_preference_zh(pref),
                                    );
                                }
                            });
                        if selected_quality != self.quality_preference {
                            self.set_quality_preference(selected_quality);
                        }
                        ui.colored_label(t.text_secondary, "音质：");

                        if ui.button("主流 5 源").clicked() {
                            self.select_mainstream_five();
                        }
                        if ui.button("全选").clicked() {
                            self.select_all_sources();
                        }
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.colored_label(t.text_secondary, "音源：");
                                let mut changed_id: Option<(String, bool)> = None;
                                for meta in &self.source_metadata {
                                    let mut val = self
                                        .source_checks
                                        .get(&meta.source_id)
                                        .copied()
                                        .unwrap_or(false);
                                    let label =
                                        source_display_name_zh(&meta.source_id, &meta.display_name);
                                    if ui.checkbox(&mut val, label).changed() {
                                        changed_id = Some((meta.source_id.clone(), val));
                                    }
                                }
                                if let Some((sid, val)) = changed_id {
                                    self.set_source_checked(&sid, val);
                                }
                            });
                        });
                    });
                });

                ui.add_space(6.0);

                // Row 3: Segmented Liquid Glass tab pills
                egui::Frame::NONE
                    .fill(t.glass_subtle)
                    .stroke(egui::Stroke::new(1.0_f32, t.glass_border))
                    .corner_radius(egui::CornerRadius::same(10))
                    .inner_margin(egui::Margin::same(3))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            for tab in ActiveTab::ALL {
                                let selected = self.active_tab == tab;
                                let label = if tab == ActiveTab::Downloads
                                    && !self.downloads_tab.tasks.is_empty()
                                {
                                    let (active, total, _) = self.downloads_tab.summary();
                                    format!("{} ({}/{})", tab.title(), active, total)
                                } else {
                                    tab.title().to_string()
                                };
                                let btn = if selected {
                                    egui::Button::new(
                                        egui::RichText::new(label).strong().color(t.accent_text),
                                    )
                                    .fill(t.accent)
                                    .stroke(egui::Stroke::NONE)
                                    .corner_radius(egui::CornerRadius::same(8))
                                } else {
                                    egui::Button::new(
                                        egui::RichText::new(label).color(t.text_primary),
                                    )
                                    .fill(egui::Color32::TRANSPARENT)
                                    .stroke(egui::Stroke::NONE)
                                    .corner_radius(egui::CornerRadius::same(8))
                                };
                                if ui.add(btn).clicked() {
                                    self.active_tab = tab;
                                }
                            }
                        });
                    });
            });

        // Bottom Status Bar + Collapsible Log Drawer
        egui::TopBottomPanel::bottom("bottom_status_and_logs")
            .frame(
                egui::Frame::NONE
                    .fill(t.glass_panel)
                    .stroke(egui::Stroke::new(1.0_f32, t.glass_border))
                    .inner_margin(egui::Margin::symmetric(12, 6)),
            )
            .show(ctx, |ui| {
                if self.logs_visible {
                    egui::Frame::NONE
                        .fill(t.glass_log_bg)
                        .stroke(egui::Stroke::new(1.0_f32, t.glass_border))
                        .inner_margin(8.0)
                        .corner_radius(8.0)
                        .show(ui, |ui| {
                            ui.colored_label(t.log_fg, "应用运行日志");
                            ui.add_space(2.0);
                            let row_h = 16.0_f32;
                            egui::ScrollArea::vertical()
                                .id_salt("app_log_drawer_scroll")
                                .max_height(140.0)
                                .stick_to_bottom(true)
                                .show_rows(ui, row_h, self.log_lines.len(), |ui, row_range| {
                                    ui.set_width(ui.available_width());
                                    for idx in row_range {
                                        if let Some(line) = self.log_lines.get(idx) {
                                            ui.add(
                                                egui::Label::new(
                                                    egui::RichText::new(line)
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
                    ui.add_space(6.0);
                }

                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let toggle_text = if self.logs_visible {
                            "收起日志"
                        } else {
                            "查看日志"
                        };
                        if ui.button(toggle_text).clicked() {
                            self.toggle_logs();
                        }

                        let env_label = if self.env_install_state.installing {
                            "环境：安装中..."
                        } else if self
                            .env_report
                            .as_ref()
                            .is_some_and(|r| !r.missing_installable_ids.is_empty())
                        {
                            "环境：缺少 FFmpeg"
                        } else if self.env_report.is_some() {
                            "环境：正常"
                        } else {
                            "运行环境"
                        };
                        if ui.button(env_label).clicked() {
                            if self.env_install_state.installing {
                                self.env_dialog_open = true;
                            } else {
                                self.trigger_env_check(true);
                            }
                        }

                        if self.startup_prep.checking || self.env_install_state.installing {
                            ui.add_space(6.0);
                            let (frac, bar_label) = if self.env_install_state.installing {
                                let f =
                                    (self.env_install_state.progress_pct / 100.0).clamp(0.0, 1.0);
                                let stage_zh = env_stage_zh(&self.env_install_state.stage);
                                let txt = if self.env_install_state.total_bytes > 0 {
                                    format!(
                                        "FFmpeg {stage_zh}: {:.1}%",
                                        self.env_install_state.progress_pct
                                    )
                                } else {
                                    format!("FFmpeg {stage_zh}...")
                                };
                                (f, txt)
                            } else {
                                let f = if self.startup_prep.total > 0 {
                                    (self.startup_prep.completed as f32
                                        / self.startup_prep.total as f32)
                                        .clamp(0.0, 1.0)
                                } else {
                                    let t = ui.input(|i| i.time) as f32;
                                    0.25 + 0.15 * (t * 4.0).sin()
                                };
                                let msg = if self.startup_prep.message.trim().is_empty() {
                                    "正在检测环境..."
                                } else {
                                    self.startup_prep.message.as_str()
                                };
                                (f, format!("启动准备: {msg}"))
                            };
                            glass_progress_bar(ui, frac, &bar_label, 190.0, 16.0);
                        }

                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&self.status_text).color(t.text_secondary),
                                )
                                .truncate(),
                            );
                        });
                    });
                });
            });

        // Floating Mini Liquid Glass Audio Preview Player Bar (only visible when a track is loaded)
        self.player_bar.show_bottom_bar(ctx, &self.service);

        // Central Tab Area (TRANSPARENT so Liquid Glass atmospheric backdrop shows through)
        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(egui::Color32::TRANSPARENT)
                    .inner_margin(egui::Margin::symmetric(12, 8)),
            )
            .show(ctx, |ui| match self.active_tab {
                ActiveTab::Search => {
                    match self
                        .search_tab
                        .ui_with_player(ui, &self.service, Some(&self.player_bar))
                    {
                        SearchTabAction::None => {}
                        SearchTabAction::OpenEpisodePicker(song) => {
                            self.episode_picker = Some(EpisodePickerDialog::new(song));
                        }
                        SearchTabAction::OpenTrackDetail(song) => {
                            self.track_detail = Some(TrackDetailDialog::new(song));
                        }
                        SearchTabAction::PreviewPlay(song) => {
                            self.start_preview_song(song);
                        }
                        SearchTabAction::PreviewTogglePause => {
                            self.toggle_preview_pause();
                        }
                        SearchTabAction::PreviewSeek(ms) => {
                            self.seek_preview(ms);
                        }
                        SearchTabAction::TasksEnqueued(tasks) => {
                            self.on_tasks_enqueued(&tasks);
                        }
                        SearchTabAction::Status(msg) => {
                            self.status_text = msg;
                        }
                    }
                }
                ActiveTab::Playlist => {
                    match self.playlist_tab.ui_with_player(
                        ui,
                        &self.service,
                        Some(&self.player_bar),
                    ) {
                        PlaylistTabAction::None => {}
                        PlaylistTabAction::OpenTrackDetail(song) => {
                            self.track_detail = Some(TrackDetailDialog::new(*song));
                        }
                        PlaylistTabAction::PreviewPlay(song) => {
                            self.start_preview_song(*song);
                        }
                        PlaylistTabAction::PreviewTogglePause => {
                            self.toggle_preview_pause();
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
                    self.downloads_tab.ui(ui, &self.service);
                    if let Some((song, path)) = self.downloads_tab.take_pending_preview() {
                        self.start_preview_file(song, path);
                    }
                    if self.downloads_tab.history_dirty {
                        self.refresh_download_history_cache();
                    }
                }
                ActiveTab::Settings => match self.settings_tab.ui(ui, &self.service) {
                    SettingsTabAction::None => {}
                    SettingsTabAction::OpenCookieHelp => {
                        self.cookie_help_open = true;
                    }
                    SettingsTabAction::OpenEnvDialog => {
                        self.trigger_env_check(true);
                    }
                    SettingsTabAction::ConfigSaved => {
                        let cfg = self.service.config();
                        self.on_config_saved(&cfg);
                    }
                },
            });

        // Floating Synchronized LRC Lyrics Window
        self.player_bar.show_lyrics_window(ctx, &self.service);

        // Modal Dialogs
        if let Some(mut picker) = self.episode_picker.take() {
            match picker.show(ctx) {
                None => {
                    self.episode_picker = Some(picker);
                }
                Some(true) => {
                    let chosen = picker.build_prepared_episodes();
                    if !chosen.is_empty() {
                        match self
                            .service
                            .enqueue_downloads(&chosen, &self.search_tab.current_keyword)
                        {
                            Ok(tasks) => self.on_tasks_enqueued(&tasks),
                            Err(err) => {
                                self.status_text = format!("剧集下载加入队列失败: {err}");
                            }
                        }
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
