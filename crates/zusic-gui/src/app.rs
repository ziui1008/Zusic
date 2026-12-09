//! Headless-testable `GuiApp` state machine and `eframe::App` implementation.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use zusic_app::{ZusicAppService, SourceMetadata, MAINSTREAM_FIVE_IDS};
use zusic_core::{AppConfig, AppError, AppEvent, DownloadTask, SearchRequest, SongInfo};

use crate::dialogs::{CookieHelpDialog, EpisodePickerDialog, TrackDetailDialog};
use crate::downloads_tab::DownloadsTab;
use crate::playlist_tab::{PlaylistTab, PlaylistTabAction};
use crate::search_tab::{SearchTab, SearchTabAction};
use crate::settings_tab::{SettingsTab, SettingsTabAction};
use crate::theme::Palette;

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
            Self::Search => "Search Results",
            Self::Playlist => "Playlist Parser",
            Self::Downloads => "Downloads",
            Self::Settings => "Settings",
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
    pub source_metadata: Vec<SourceMetadata>,
    pub source_checks: BTreeMap<String, bool>,
    pub active_search_id: Option<String>,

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
        let enabled_set: BTreeSet<&str> =
            cfg.enabled_sources.iter().map(String::as_str).collect();

        let mut source_checks = BTreeMap::new();
        for meta in &source_metadata {
            let ov_enabled = cfg
                .get_source_override(Some(&meta.source_id))
                .map(|ov| ov.enabled)
                .unwrap_or(true);
            let checked =
                (enabled_set.is_empty() || enabled_set.contains(meta.source_id.as_str()))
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
            source_metadata,
            source_checks,
            active_search_id: None,
            active_tab: ActiveTab::Search,
            search_tab: SearchTab::new(),
            playlist_tab: PlaylistTab::new(),
            downloads_tab: DownloadsTab::new(),
            episode_picker: None,
            track_detail: None,
            cookie_help_open: false,
            logs_visible: false,
            log_lines: VecDeque::new(),
            status_text: "Ready".to_string(),
            is_busy: false,
        };
        app.load_initial_logs();
        app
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
                if self.source_checks.get(&m.source_id).copied().unwrap_or(false) {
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
        if let Ok(updated) = self.service.update_config(cfg, false) {
            self.settings_tab.sync_enabled_sources(&updated);
        }
    }

    pub fn sync_source_checks_from_config(&mut self, cfg: &AppConfig) {
        let enabled_set: BTreeSet<&str> =
            cfg.enabled_sources.iter().map(String::as_str).collect();
        for (sid, val) in &mut self.source_checks {
            let ov_enabled = cfg
                .get_source_override(Some(sid))
                .map(|ov| ov.enabled)
                .unwrap_or(true);
            *val = enabled_set.contains(sid.as_str()) && ov_enabled;
        }
    }

    pub fn trigger_search(&mut self) -> Option<String> {
        let kw = self.keyword.trim().to_string();
        if kw.is_empty() {
            self.status_text = "Please enter a search keyword.".to_string();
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
            self.status_text = "Please select at least one enabled source.".to_string();
            return None;
        }

        if let Some(ref active) = self.active_search_id {
            self.service.cancel_operation(active);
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
                self.status_text = format!(
                    "Searching '{kw}' across {} source(s)...",
                    sources.len()
                );
                self.active_tab = ActiveTab::Search;
                Some(op_id)
            }
            Err(err) => {
                self.status_text = format!("Search failed to start: {err}");
                None
            }
        }
    }

    pub fn cancel_search(&mut self) -> bool {
        if let Some(ref op_id) = self.active_search_id {
            let ok = self.service.cancel_operation(op_id);
            self.status_text = "Cancelling search...".to_string();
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
            self.status_text = format!("Enqueued {} download task(s).", tasks.len());
        }
    }

    fn on_config_saved(&mut self, new_cfg: &AppConfig) {
        self.sync_source_checks_from_config(new_cfg);
        self.status_text = format!(
            "Settings saved (output: {}, threads: {}).",
            new_cfg.work_dir, new_cfg.default_threads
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
                if self.active_search_id.is_none() {
                    self.active_search_id = Some(search_id.clone());
                }
                if self.active_search_id.as_deref() == Some(search_id.as_str()) {
                    self.is_busy = true;
                    self.status_text = format!(
                        "Searching '{keyword}' across {} source(s)...",
                        sources.len()
                    );
                }
            }
            AppEvent::SearchProgress {
                search_id,
                source,
                message,
                ..
            } => {
                if self.active_search_id.as_deref() == Some(search_id.as_str()) {
                    self.status_text = if message.is_empty() {
                        format!("Searching {source}...")
                    } else {
                        message
                    };
                }
            }
            AppEvent::SearchFailed {
                search_id,
                source,
                error_message,
                ..
            } => {
                if self.active_search_id.as_deref() == Some(search_id.as_str()) {
                    tracing::warn!("Search error ({}): {}", source, error_message);
                    self.status_text = format!("Search warning ({source}): {error_message}");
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
                if self
                    .active_search_id
                    .as_deref()
                    .is_some_and(|id| id != search_id.as_str())
                {
                    return;
                }
                self.active_search_id = None;
                self.is_busy = false;
                if cancelled {
                    self.status_text = "Search cancelled.".to_string();
                } else {
                    let total = results.len();
                    self.search_tab.set_results(results, keyword);
                    let err_suffix = if errors.is_empty() {
                        String::new()
                    } else {
                        format!(" ({} source error(s))", errors.len())
                    };
                    self.status_text = format!("Search complete: {total} result(s){err_suffix}.");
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
            ref ev @ (AppEvent::DownloadProgress { .. }
            | AppEvent::DownloadStateChanged { .. }) => {
                if let Some(status) = self.downloads_tab.handle_event(ev, &self.service) {
                    self.status_text = status;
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
        }
    }

    pub fn shutdown(&mut self) {
        if self.shutdown_called {
            return;
        }
        self.shutdown_called = true;
        if let Some(ref op_id) = self.active_search_id {
            self.service.cancel_operation(op_id);
        }
        self.active_search_id = None;
        self.playlist_tab.cancel_active(&self.service);
        self.search_tab.release_resources();
        self.service.event_bus().set_wakeup_callback(None);
        self.service.shutdown(true);
    }
}

impl eframe::App for GuiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.pump_events();
        if self.service.event_bus().qsize() > 0 {
            ctx.request_repaint();
        }

        if self.withdraw_mode {
            self.withdraw_frames_rendered = self.withdraw_frames_rendered.saturating_add(1);
            if self.withdraw_frames_rendered >= 1 {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            return;
        }

        // Top Search & Source Bar
        egui::TopBottomPanel::top("top_search_panel")
            .frame(
                egui::Frame::NONE
                    .fill(Palette::BG)
                    .inner_margin(egui::Margin::symmetric(10, 8)),
            )
            .show(ctx, |ui| {
                // Row 1: Keyword + Search + Cancel
                ui.horizontal(|ui| {
                    ui.label("Keyword:");
                    let edit_w = (ui.available_width() - 160.0).max(160.0);
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.keyword)
                            .hint_text("Search song, artist, album, or podcast...")
                            .desired_width(edit_w),
                    );
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        self.trigger_search();
                    }

                    let searching = self.active_search_id.is_some();
                    let search_btn = egui::Button::new(
                        egui::RichText::new("Search").color(Palette::ACCENT_TEXT),
                    )
                    .fill(Palette::ACCENT);
                    if ui.add(search_btn).clicked() {
                        self.trigger_search();
                    }

                    if ui
                        .add_enabled(searching, egui::Button::new("Cancel"))
                        .clicked()
                    {
                        self.cancel_search();
                    }
                });

                ui.add_space(6.0);

                // Row 2: Source checkboxes + All + Mainstream 5
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(Palette::TEXT_SECONDARY, "Sources:");
                    let mut changed_id: Option<(String, bool)> = None;
                    for meta in &self.source_metadata {
                        let mut val = self
                            .source_checks
                            .get(&meta.source_id)
                            .copied()
                            .unwrap_or(false);
                        if ui.checkbox(&mut val, &meta.display_name).changed() {
                            changed_id = Some((meta.source_id.clone(), val));
                        }
                    }
                    if let Some((sid, val)) = changed_id {
                        self.set_source_checked(&sid, val);
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Mainstream 5").clicked() {
                            self.select_mainstream_five();
                        }
                        if ui.button("All").clicked() {
                            self.select_all_sources();
                        }
                    });
                });

                ui.add_space(4.0);

                // Tab bar
                ui.horizontal(|ui| {
                    for tab in ActiveTab::ALL {
                        let selected = self.active_tab == tab;
                        let label = if tab == ActiveTab::Downloads && !self.downloads_tab.tasks.is_empty()
                        {
                            let (active, total, _) = self.downloads_tab.summary();
                            format!("{} ({}/{})", tab.title(), active, total)
                        } else {
                            tab.title().to_string()
                        };
                        if ui.selectable_label(selected, label).clicked() {
                            self.active_tab = tab;
                        }
                    }
                });
            });

        // Bottom Status Bar + Collapsible Log Drawer
        egui::TopBottomPanel::bottom("bottom_status_and_logs")
            .frame(
                egui::Frame::NONE
                    .fill(Palette::SURFACE_ALT)
                    .inner_margin(egui::Margin::symmetric(10, 6)),
            )
            .show(ctx, |ui| {
                if self.logs_visible {
                    egui::Frame::NONE
                        .fill(Palette::LOG_BG)
                        .inner_margin(6.0)
                        .corner_radius(4.0)
                        .show(ui, |ui| {
                            ui.colored_label(Palette::LOG_FG, "Application Logs");
                            ui.add_space(2.0);
                            egui::ScrollArea::vertical()
                                .id_salt("app_log_drawer_scroll")
                                .max_height(140.0)
                                .stick_to_bottom(true)
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    for line in &self.log_lines {
                                        ui.label(
                                            egui::RichText::new(line)
                                                .monospace()
                                                .size(11.5)
                                                .color(Palette::LOG_FG),
                                        );
                                    }
                                });
                        });
                    ui.add_space(6.0);
                }

                ui.horizontal(|ui| {
                    ui.colored_label(Palette::TEXT_SECONDARY, &self.status_text);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let toggle_text = if self.logs_visible {
                            "Hide Logs"
                        } else {
                            "Show Logs"
                        };
                        if ui.button(toggle_text).clicked() {
                            self.toggle_logs();
                        }

                        if self.is_busy || self.playlist_tab.active_request_id.is_some() {
                            ui.spinner();
                        }
                    });
                });
            });

        // Central Tab Area
        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(Palette::BG)
                    .inner_margin(egui::Margin::symmetric(10, 6)),
            )
            .show(ctx, |ui| match self.active_tab {
                ActiveTab::Search => {
                    match self.search_tab.ui(ui, &self.service) {
                        SearchTabAction::None => {}
                        SearchTabAction::OpenEpisodePicker(song) => {
                            self.episode_picker = Some(EpisodePickerDialog::new(song));
                        }
                        SearchTabAction::OpenTrackDetail(song) => {
                            self.track_detail = Some(TrackDetailDialog::new(song));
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
                    match self.playlist_tab.ui(ui, &self.service) {
                        PlaylistTabAction::None => {}
                        PlaylistTabAction::OpenTrackDetail(song) => {
                            self.track_detail = Some(TrackDetailDialog::new(song));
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
                }
                ActiveTab::Settings => {
                    match self.settings_tab.ui(ui, &self.service) {
                        SettingsTabAction::None => {}
                        SettingsTabAction::OpenCookieHelp => {
                            self.cookie_help_open = true;
                        }
                        SettingsTabAction::ConfigSaved => {
                            let cfg = self.service.config();
                            self.on_config_saved(&cfg);
                        }
                    }
                }
            });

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
                                self.status_text = format!("Episode download failed: {err}");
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
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.shutdown();
    }
}
