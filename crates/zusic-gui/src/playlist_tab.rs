//! Playlist Parser tab for URL resolution, track inspection, and batch downloading.

use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};

use egui::{vec2, Color32, CornerRadius, RichText, Sense};
use zusic_app::ZusicAppService;
use zusic_core::{
    song_history_key, AppError, AppEvent, DownloadTask, LocalPlaylist, PlaybackStatus, SongInfo,
};

use crate::icons::{icon_button, icon_button_colored, paint_icon, Icon};
use crate::motion::paint_dancing_eq_bars;
use crate::player_bar::PlayerBar;
use crate::search_tab::{paint_modern_checkbox, source_display_name};
use crate::table_utils::{
    clean_album_display, compute_visible_track_indices, fixed_column_cell, format_song_copy_text,
    songs_fingerprint, TableSortState, TrackSortColumn,
};
use crate::theme::{
    active_theme, glass_elevated_frame, micro_badge, section_card_frame, source_short_name_zh,
    thin_progress_bar,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BannerKind {
    Muted,
    Success,
    Error,
}

#[derive(Debug, Clone)]
pub enum PlaylistTabAction {
    None,
    OpenTrackDetail(Box<SongInfo>),
    PreviewPlay(Box<SongInfo>),
    PreviewTogglePause,
    PlayNext(Box<SongInfo>),
    ToggleFavorite(Box<SongInfo>),
    AddToLocalPlaylist {
        playlist_id: String,
        song: Box<SongInfo>,
    },
    CrossSourceSearch(String),
    RequestDownload {
        songs: Vec<SongInfo>,
        clear_selection: bool,
    },
    SaveAsLocalPlaylist {
        name: String,
        songs: Vec<SongInfo>,
    },
    TasksEnqueued(Vec<DownloadTask>),
    Status(String),
}

#[derive(Debug, Default)]
struct PlaylistVisibleCache {
    tracks_fp: u64,
    filter_text: String,
    sort: TableSortState,
    indices: Vec<usize>,
    initialized: bool,
}

pub struct PlaylistTab {
    pub url_input: String,
    pub active_request_id: Option<String>,
    pub tracks: Vec<SongInfo>,
    pub checked: Vec<bool>,
    pub focused_index: Option<usize>,
    pub playlist_name: String,
    pub status_text: String,
    pub status_kind: BannerKind,
    pub progress_completed: usize,
    pub progress_total: usize,
    pub progress_source: String,
    pub progress_message: String,
    pub downloaded_keys: HashSet<String>,
    pub filter_text: String,
    pub sort: TableSortState,
    superseded_request_ids: VecDeque<String>,
    visible_cache: RefCell<PlaylistVisibleCache>,
}

impl Default for PlaylistTab {
    fn default() -> Self {
        Self::new()
    }
}

impl PlaylistTab {
    pub fn new() -> Self {
        Self {
            url_input: String::new(),
            active_request_id: None,
            tracks: Vec::new(),
            checked: Vec::new(),
            focused_index: None,
            playlist_name: String::new(),
            status_text: "请输入歌单链接后点击「解析歌单」。".to_string(),
            status_kind: BannerKind::Muted,
            progress_completed: 0,
            progress_total: 0,
            progress_source: String::new(),
            progress_message: String::new(),
            downloaded_keys: HashSet::new(),
            filter_text: String::new(),
            sort: TableSortState::default(),
            superseded_request_ids: VecDeque::new(),
            visible_cache: RefCell::new(PlaylistVisibleCache::default()),
        }
    }

    fn mark_request_superseded(&mut self, req_id: &str) {
        if self.superseded_request_ids.iter().any(|id| id == req_id) {
            return;
        }
        while self.superseded_request_ids.len() >= 32 {
            self.superseded_request_ids.pop_front();
        }
        self.superseded_request_ids.push_back(req_id.to_string());
    }

    fn is_request_superseded(&self, req_id: &str) -> bool {
        self.superseded_request_ids.iter().any(|id| id == req_id)
    }

    pub fn trigger_parse(&mut self, service: &ZusicAppService) -> Option<String> {
        let url = self.url_input.trim().to_string();
        if url.is_empty() {
            self.status_text = "请输入歌单链接。".to_string();
            self.status_kind = BannerKind::Error;
            return None;
        }
        if let Some(active) = self.active_request_id.take() {
            service.cancel_operation(&active);
            self.mark_request_superseded(&active);
            self.progress_completed = 0;
            self.progress_total = 0;
            self.progress_source.clear();
            self.progress_message.clear();
        }
        match service.start_playlist_parse(&url) {
            Ok(req_id) => {
                self.active_request_id = Some(req_id.clone());
                self.progress_completed = 0;
                self.progress_total = 0;
                self.progress_source.clear();
                self.progress_message = "正在连接并识别歌单...".to_string();
                self.status_text = "正在解析歌单链接...".to_string();
                self.status_kind = BannerKind::Muted;
                Some(req_id)
            }
            Err(err) => {
                self.status_text = format!("启动歌单解析失败: {err}");
                self.status_kind = BannerKind::Error;
                None
            }
        }
    }

    pub fn cancel_parse(&mut self, service: &ZusicAppService) -> bool {
        if let Some(ref req_id) = self.active_request_id {
            let ok = service.cancel_operation(req_id);
            self.status_text = "正在取消歌单解析...".to_string();
            self.status_kind = BannerKind::Muted;
            ok
        } else {
            false
        }
    }

    pub fn cancel_active(&self, service: &ZusicAppService) {
        if let Some(ref req_id) = self.active_request_id {
            service.cancel_operation(req_id);
        }
    }

    pub fn handle_event(&mut self, event: &AppEvent, service: &ZusicAppService) -> Option<String> {
        match event {
            AppEvent::PlaylistStarted {
                request_id,
                playlist_url,
                ..
            } => {
                if self.is_request_superseded(request_id) {
                    return None;
                }
                if self.active_request_id.is_none() {
                    self.active_request_id = Some(request_id.clone());
                }
                if self.active_request_id.as_deref() == Some(request_id.as_str()) {
                    self.progress_completed = 0;
                    self.progress_total = 0;
                    self.progress_source.clear();
                    self.progress_message = "正在连接并识别歌单...".to_string();
                    self.status_text = format!("正在解析 {playlist_url}...");
                    self.status_kind = BannerKind::Muted;
                }
                None
            }
            AppEvent::PlaylistProgress {
                request_id,
                source,
                completed,
                total,
                message,
                ..
            } => {
                if self.is_request_superseded(request_id) {
                    return None;
                }
                if self.active_request_id.as_deref() == Some(request_id.as_str()) {
                    self.progress_completed = *completed;
                    self.progress_total = *total;
                    self.progress_source = source.clone();
                    self.progress_message = message.clone();
                    let src_disp = source_display_name(service, Some(source.as_str()));
                    if *total > 0 {
                        self.status_text = format!("正在解析 ({src_disp}): {completed}/{total}");
                    } else if !message.trim().is_empty() {
                        self.status_text = message.clone();
                    }
                    self.status_kind = BannerKind::Muted;
                }
                None
            }
            AppEvent::PlaylistCompleted {
                request_id,
                source,
                playlist_name,
                tracks,
                failed_count,
                cancelled,
                ..
            } => {
                if self.is_request_superseded(request_id) {
                    return None;
                }
                if self
                    .active_request_id
                    .as_deref()
                    .is_some_and(|id| id != request_id.as_str())
                {
                    return None;
                }
                self.active_request_id = None;
                self.progress_source = source.clone();
                if *cancelled {
                    self.progress_completed = 0;
                    self.progress_total = 0;
                    self.progress_message.clear();
                    self.status_text = "歌单解析已取消。".to_string();
                    self.status_kind = BannerKind::Muted;
                    return Some("歌单解析已取消。".to_string());
                }
                self.progress_completed = tracks.len();
                self.progress_total = tracks.len();
                self.progress_message.clear();
                self.playlist_name = if playlist_name.trim().is_empty() {
                    "歌单".to_string()
                } else {
                    playlist_name.clone()
                };
                self.set_tracks(tracks.clone());
                let src_disp = source_display_name(service, Some(source.as_str()));
                let mut summary = format!(
                    "[{src_disp}] {} — 共加载 {} 首曲目",
                    self.playlist_name,
                    tracks.len()
                );
                if *failed_count > 0 {
                    summary.push_str(&format!("（{failed_count} 首解析失败）"));
                }
                self.status_text = summary;
                self.status_kind = BannerKind::Success;
                Some(format!(
                    "歌单“{}”：共 {} 首曲目。",
                    self.playlist_name,
                    tracks.len()
                ))
            }
            AppEvent::PlaylistFailed {
                request_id,
                error_message,
                ..
            } => {
                if self.is_request_superseded(request_id) {
                    return None;
                }
                if self
                    .active_request_id
                    .as_deref()
                    .is_some_and(|id| id != request_id.as_str())
                {
                    return None;
                }
                self.active_request_id = None;
                self.progress_completed = 0;
                self.progress_total = 0;
                self.progress_source.clear();
                self.progress_message.clear();
                let msg = format!("歌单解析失败: {error_message}");
                self.status_text = msg.clone();
                self.status_kind = BannerKind::Error;
                Some(msg)
            }
            _ => None,
        }
    }

    pub fn set_tracks(&mut self, tracks: Vec<SongInfo>) {
        self.tracks = tracks;
        // All tracks checked by default when a playlist loads
        self.checked = vec![true; self.tracks.len()];
        self.focused_index = None;
    }

    pub fn visible_indices(&self) -> Vec<usize> {
        let tracks_fp = songs_fingerprint(&self.tracks);
        {
            let cache = self.visible_cache.borrow();
            if cache.initialized
                && cache.tracks_fp == tracks_fp
                && cache.filter_text == self.filter_text
                && cache.sort == self.sort
            {
                return cache.indices.clone();
            }
        }
        let computed = compute_visible_track_indices(&self.tracks, &self.filter_text, self.sort);
        let mut cache = self.visible_cache.borrow_mut();
        cache.tracks_fp = tracks_fp;
        cache.filter_text.clone_from(&self.filter_text);
        cache.sort = self.sort;
        cache.indices = computed.clone();
        cache.initialized = true;
        computed
    }

    pub fn visible_songs(&self) -> Vec<SongInfo> {
        self.visible_indices()
            .into_iter()
            .filter_map(|idx| self.tracks.get(idx).cloned())
            .collect()
    }

    pub fn select_all(&mut self) {
        if self.filter_text.trim().is_empty() {
            self.checked.fill(true);
        } else {
            for idx in self.visible_indices() {
                if let Some(flag) = self.checked.get_mut(idx) {
                    *flag = true;
                }
            }
        }
    }

    pub fn invert_selection(&mut self) {
        if self.filter_text.trim().is_empty() {
            for flag in &mut self.checked {
                *flag = !*flag;
            }
        } else {
            for idx in self.visible_indices() {
                if let Some(flag) = self.checked.get_mut(idx) {
                    *flag = !*flag;
                }
            }
        }
    }

    pub fn clear_selection(&mut self) {
        self.checked.fill(false);
    }

    pub fn set_checked_indices(&mut self, indices: &[usize]) {
        for (idx, flag) in self.checked.iter_mut().enumerate() {
            *flag = indices.contains(&idx);
        }
    }

    pub fn selected_count(&self) -> usize {
        self.checked.iter().filter(|&&c| c).count()
    }

    fn enqueue(
        &self,
        songs: &[SongInfo],
        service: &ZusicAppService,
    ) -> Result<Vec<DownloadTask>, AppError> {
        if songs.is_empty() {
            return Ok(Vec::new());
        }
        let ctx_label = if self.playlist_name.trim().is_empty() {
            "playlist"
        } else {
            self.playlist_name.as_str()
        };
        service.enqueue_downloads(songs, ctx_label)
    }

    pub fn selected_tracks(&self) -> Vec<SongInfo> {
        self.tracks
            .iter()
            .enumerate()
            .filter_map(|(idx, s)| {
                if self.checked.get(idx).copied().unwrap_or(false) {
                    Some(s.clone())
                } else {
                    None
                }
            })
            .collect()
    }

    pub fn download_selected(
        &self,
        service: &ZusicAppService,
    ) -> Result<Vec<DownloadTask>, AppError> {
        let chosen = self.selected_tracks();
        self.enqueue(&chosen, service)
    }

    pub fn download_all(&self, service: &ZusicAppService) -> Result<Vec<DownloadTask>, AppError> {
        self.enqueue(&self.tracks, service)
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, service: &ZusicAppService) -> PlaylistTabAction {
        self.ui_with_player(ui, service, None)
    }

    pub fn ui_with_player(
        &mut self,
        ui: &mut egui::Ui,
        service: &ZusicAppService,
        player: Option<&PlayerBar>,
    ) -> PlaylistTabAction {
        let empty_favs = HashSet::new();
        self.ui_full(ui, service, player, &empty_favs, &[])
    }

    pub fn ui_full(
        &mut self,
        ui: &mut egui::Ui,
        service: &ZusicAppService,
        player: Option<&PlayerBar>,
        favorite_keys: &HashSet<String>,
        local_playlists: &[LocalPlaylist],
    ) -> PlaylistTabAction {
        let mut action = PlaylistTabAction::None;
        let t = active_theme();
        let is_parsing = self.active_request_id.is_some();

        // 1. Clean Hero Playlist URL Input Card
        section_card_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("导入歌单")
                        .size(14.5)
                        .strong()
                        .color(t.text_primary),
                );
                ui.add_space(6.0);
                ui.label(
                    RichText::new("支持网易云 / QQ / 酷狗 / 酷我 / 咪咕 / 千千音乐链接")
                        .size(12.0)
                        .color(t.text_muted),
                );
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let input_w =
                    (ui.available_width() - if is_parsing { 188.0 } else { 112.0 }).max(180.0);
                egui::Frame::NONE
                    .fill(t.bg)
                    .stroke(egui::Stroke::new(1.0_f32, t.divider))
                    .corner_radius(CornerRadius::same(18))
                    .inner_margin(egui::Margin::symmetric(14, 7))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut self.url_input)
                                    .frame(false)
                                    .hint_text("粘贴歌单分享链接后按回车...")
                                    .desired_width((input_w - 38.0).max(120.0)),
                            );
                            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                self.trigger_parse(service);
                            }
                            if !self.url_input.is_empty()
                                && icon_button(ui, Icon::Close, 18.0, 10.0, false, "清空链接")
                                    .clicked()
                            {
                                self.url_input.clear();
                            }
                        });
                    });

                let parse_btn =
                    egui::Button::new(RichText::new("解析歌单").strong().color(t.accent_text))
                        .fill(t.accent)
                        .corner_radius(CornerRadius::same(18))
                        .min_size(vec2(88.0, 34.0));
                if ui
                    .add_enabled(!is_parsing, parse_btn)
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    self.trigger_parse(service);
                }

                if is_parsing
                    && ui
                        .add(
                            egui::Button::new("取消")
                                .corner_radius(CornerRadius::same(18))
                                .min_size(vec2(64.0, 34.0)),
                        )
                        .clicked()
                {
                    self.cancel_parse(service);
                }
            });

            if is_parsing {
                ui.add_space(10.0);
                let (frac, msg) = if self.progress_total > 0 {
                    let f = (self.progress_completed as f32 / self.progress_total as f32)
                        .clamp(0.0, 1.0);
                    let src_disp = if self.progress_source.trim().is_empty() {
                        "歌单".to_string()
                    } else {
                        source_display_name(service, Some(self.progress_source.as_str()))
                    };
                    (
                        f,
                        format!(
                            "正在解析 {src_disp}：{}/{} 首 ({:.0}%)",
                            self.progress_completed,
                            self.progress_total,
                            f * 100.0
                        ),
                    )
                } else {
                    let time = ui.input(|i| i.time) as f32;
                    let pulse = 0.25 + 0.15 * (time * 4.0).sin();
                    let text = if self.progress_message.trim().is_empty() {
                        "正在识别歌单信息...".to_string()
                    } else {
                        self.progress_message.clone()
                    };
                    (pulse, text)
                };
                ui.horizontal(|ui| {
                    ui.label(RichText::new(msg).size(12.0).color(t.accent));
                    ui.add_space(10.0);
                    thin_progress_bar(ui, frac, ui.available_width().max(120.0), 4.0, t.accent);
                });
            } else if !self.status_text.trim().is_empty() {
                ui.add_space(6.0);
                let banner_color = match self.status_kind {
                    BannerKind::Muted => t.text_secondary,
                    BannerKind::Success => t.success,
                    BannerKind::Error => t.danger,
                };
                ui.add(
                    egui::Label::new(
                        RichText::new(&self.status_text)
                            .size(12.0)
                            .color(banner_color),
                    )
                    .truncate(),
                );
            }
        });

        ui.add_space(10.0);

        if self.tracks.is_empty() && !is_parsing {
            let avail_h = ui.available_height().max(180.0);
            ui.vertical_centered(|ui| {
                ui.add_space((avail_h * 0.24).max(24.0));
                let (icon_rect, _) = ui.allocate_exact_size(vec2(48.0, 48.0), Sense::hover());
                ui.painter()
                    .rect_filled(icon_rect, CornerRadius::same(14), t.accent_soft);
                paint_icon(
                    ui.painter(),
                    egui::Rect::from_center_size(icon_rect.center(), vec2(24.0, 24.0)),
                    Icon::Playlist,
                    t.accent,
                );
                ui.add_space(12.0);
                ui.label(
                    RichText::new("粘贴链接即可整单解析与下载")
                        .size(16.0)
                        .strong()
                        .color(t.text_primary),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new("也可直接在顶部搜索框粘贴歌单链接，系统会自动识别并一键跳转")
                        .size(12.0)
                        .color(t.text_muted),
                );
            });
            return action;
        }

        let visible_indices = self.visible_indices();

        // 2. Clean Playlist Summary & Quick Action Strip
        ui.horizontal(|ui| {
            let title_str = if self.playlist_name.trim().is_empty() {
                format!("歌单曲目 ({})", self.tracks.len())
            } else {
                format!("{} ({})", self.playlist_name, self.tracks.len())
            };
            ui.label(
                RichText::new(title_str)
                    .size(14.5)
                    .strong()
                    .color(t.text_primary),
            );
            ui.add_space(10.0);

            if !self.tracks.is_empty()
                && ui
                    .add(
                        egui::Button::new(
                            RichText::new("收藏为本地歌单")
                                .size(12.0)
                                .color(t.text_primary),
                        )
                        .fill(t.input_bg)
                        .corner_radius(CornerRadius::same(14)),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text("将当前解析结果保存为本地歌单，支持导出 JSON/M3U/.lxmc")
                    .clicked()
            {
                let pl_name = if self.playlist_name.trim().is_empty() {
                    "解析歌单".to_string()
                } else {
                    self.playlist_name.clone()
                };
                action = PlaylistTabAction::SaveAsLocalPlaylist {
                    name: pl_name,
                    songs: self.tracks.clone(),
                };
            }

            if !visible_indices.is_empty()
                && ui
                    .add(
                        egui::Button::new(
                            RichText::new("播放全部").size(12.0).color(t.accent_text),
                        )
                        .fill(t.accent)
                        .corner_radius(CornerRadius::same(14)),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
            {
                if let Some(&first_idx) = visible_indices.first() {
                    if let Some(song) = self.tracks.get(first_idx).cloned() {
                        action = PlaylistTabAction::PreviewPlay(Box::new(song));
                    }
                }
            }

            if !self.tracks.is_empty()
                && ui
                    .add(
                        egui::Button::new(
                            RichText::new("全部下载").size(12.0).color(t.text_primary),
                        )
                        .fill(t.input_bg)
                        .corner_radius(CornerRadius::same(14)),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
            {
                let all_songs: Vec<SongInfo> = self.tracks.clone();
                if all_songs.is_empty() {
                    action = PlaylistTabAction::Status("当前没有可下载的歌单曲目。".to_string());
                } else {
                    action = PlaylistTabAction::RequestDownload {
                        songs: all_songs,
                        clear_selection: false,
                    };
                }
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                egui::Frame::NONE
                    .fill(t.input_bg)
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(egui::Margin::symmetric(10, 4))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            ui.add(
                                egui::TextEdit::singleline(&mut self.filter_text)
                                    .frame(false)
                                    .hint_text("筛选歌单曲目...")
                                    .desired_width(132.0),
                            );
                            if !self.filter_text.is_empty()
                                && icon_button(ui, Icon::Close, 18.0, 10.0, false, "清除筛选")
                                    .clicked()
                            {
                                self.filter_text.clear();
                            }
                        });
                    });
            });
        });

        ui.add_space(6.0);

        // 3. Full-Width Borderless Playlist Track List (44px breathable rows)
        let selected_count = self.selected_count();
        let batch_reserve = if selected_count > 0 { 52.0 } else { 0.0 };
        let list_h = (ui.available_height() - batch_reserve).max(140.0);
        let total_w = ui.available_width().max(520.0);
        let col_idx_w = 46.0_f32;
        let col_artist_w = (total_w * 0.20).clamp(110.0, 210.0);
        let col_album_w = (total_w * 0.20).clamp(110.0, 220.0);
        let col_right_w = 136.0_f32;
        let col_title_w =
            (total_w - col_idx_w - col_artist_w - col_album_w - col_right_w - 24.0).max(180.0);

        // Minimal clickable header row (exact fixed-width aligned columns)
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            fixed_column_cell(
                ui,
                col_idx_w,
                24.0,
                egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
                |ui| {
                    ui.label(RichText::new("#").size(11.5).color(t.text_muted));
                },
            );
            for (col, title, w) in [
                (TrackSortColumn::Title, "歌曲", col_title_w),
                (TrackSortColumn::Artist, "歌手", col_artist_w),
                (TrackSortColumn::Album, "专辑", col_album_w),
                (TrackSortColumn::Duration, "时长", col_right_w),
            ] {
                let label = self.sort.header_label(col, title);
                let active = self.sort.column == col;
                let layout = if col == TrackSortColumn::Duration {
                    egui::Layout::right_to_left(egui::Align::Center)
                } else {
                    egui::Layout::left_to_right(egui::Align::Center)
                };
                fixed_column_cell(ui, w, 24.0, layout, |ui| {
                    if col == TrackSortColumn::Duration {
                        ui.add_space(8.0);
                    } else {
                        ui.add_space(6.0);
                    }
                    if ui
                        .add(
                            egui::Label::new(RichText::new(label).size(11.5).color(if active {
                                t.accent
                            } else {
                                t.text_muted
                            }))
                            .sense(Sense::click()),
                        )
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        self.sort.toggle(col);
                    }
                });
            }
        });
        let (sep_rect, _) = ui.allocate_exact_size(vec2(total_w, 1.0), Sense::hover());
        ui.painter()
            .rect_filled(sep_rect, CornerRadius::ZERO, t.divider);
        ui.add_space(4.0);

        let mut double_clicked_row: Option<usize> = None;
        let mut ctx_preview_song: Option<SongInfo> = None;
        let mut ctx_toggle_pause = false;
        let mut ctx_play_next_song: Option<SongInfo> = None;
        let mut ctx_toggle_fav_song: Option<SongInfo> = None;
        let mut ctx_add_to_playlist: Option<(String, SongInfo)> = None;
        let mut ctx_cross_source_query: Option<String> = None;
        let mut ctx_download_song: Option<SongInfo> = None;
        let mut ctx_detail_song: Option<SongInfo> = None;
        let mut ctx_copied_label: Option<String> = None;

        let row_h = 44.0_f32;
        let spectrum = player.map(|p| p.snapshot.spectrum).unwrap_or([0.0; 16]);
        egui::ScrollArea::vertical()
            .id_salt("modern_playlist_track_list")
            .max_height((list_h - 32.0).max(100.0))
            .show_rows(ui, row_h, visible_indices.len(), |ui, range| {
                ui.set_width(ui.available_width());
                for visible_pos in range {
                    let idx = visible_indices[visible_pos];
                    let song = &self.tracks[idx];
                    let is_focused = self.focused_index == Some(idx);
                    let is_checked = self.checked.get(idx).copied().unwrap_or(false);
                    let is_same_playing = player.is_some_and(|p| p.is_same_song(song));
                    let is_playing_now = player.is_some_and(|p| p.is_song_playing(song));
                    let is_paused_now = is_same_playing
                        && player.is_some_and(|p| p.snapshot.status == PlaybackStatus::Paused);
                    let song_key = song_history_key(song);
                    let is_dl = song_key
                        .as_deref()
                        .is_some_and(|k| self.downloaded_keys.contains(k));
                    let is_fav = song_key
                        .as_deref()
                        .is_some_and(|k| favorite_keys.contains(k));

                    ui.push_id(("playlist_row", idx), |ui| {
                        let (row_rect, row_resp) = ui
                            .allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
                        let hovered = ui.rect_contains_pointer(row_rect);
                        let show_actions = hovered || is_focused || is_same_playing;

                        if ui.is_rect_visible(row_rect) {
                            let bg = if is_same_playing {
                                t.accent_soft
                            } else if is_checked {
                                t.selected_bg
                            } else if hovered || is_focused {
                                t.row_hover
                            } else {
                                Color32::TRANSPARENT
                            };
                            if bg != Color32::TRANSPARENT {
                                ui.painter()
                                    .rect_filled(row_rect, CornerRadius::same(8), bg);
                            }

                            let mut rui = ui.new_child(
                                egui::UiBuilder::new()
                                    .id_salt(("playlist_row_inner", idx))
                                    .max_rect(row_rect)
                                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
                            );
                            rui.spacing_mut().item_spacing.x = 0.0;

                            fixed_column_cell(
                                &mut rui,
                                col_idx_w,
                                row_h,
                                egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
                                |ui| {
                                    if is_checked || hovered || selected_count > 0 {
                                        if let Some(flag) = self.checked.get_mut(idx) {
                                            if paint_modern_checkbox(ui, *flag).clicked() {
                                                *flag = !*flag;
                                            }
                                        }
                                    } else if is_same_playing {
                                        let (r, _) = ui
                                            .allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                                        paint_dancing_eq_bars(
                                            ui.painter(),
                                            r,
                                            &spectrum,
                                            t.accent,
                                            is_playing_now,
                                        );
                                    } else {
                                        ui.label(
                                            RichText::new(format!("{:02}", visible_pos + 1))
                                                .monospace()
                                                .size(11.5)
                                                .color(t.text_muted),
                                        );
                                    }
                                },
                            );

                            fixed_column_cell(
                                &mut rui,
                                col_title_w,
                                row_h,
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.add_space(6.0);
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    let title_color = if is_same_playing {
                                        t.accent
                                    } else {
                                        t.text_primary
                                    };
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(
                                                song.song_name.as_deref().unwrap_or("未知"),
                                            )
                                            .size(13.5)
                                            .strong()
                                            .color(title_color),
                                        )
                                        .truncate(),
                                    );
                                    if let Some(ext) =
                                        song.ext.as_deref().filter(|e| !e.trim().is_empty())
                                    {
                                        let upper = ext.to_ascii_uppercase();
                                        let (fg, bg) = if upper == "FLAC" || upper == "WAV" {
                                            (t.accent, t.accent_soft)
                                        } else {
                                            (t.text_muted, t.input_bg)
                                        };
                                        micro_badge(ui, &upper, fg, bg);
                                    }
                                    if is_dl {
                                        micro_badge(ui, "已下载", t.success, t.success_soft);
                                    }
                                    if let Some(sid) = song.source.as_deref() {
                                        micro_badge(
                                            ui,
                                            source_short_name_zh(sid, sid),
                                            t.text_secondary,
                                            t.input_bg,
                                        );
                                    }
                                },
                            );

                            fixed_column_cell(
                                &mut rui,
                                col_artist_w,
                                row_h,
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.add_space(6.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(song.singers.as_deref().unwrap_or("—"))
                                                .size(12.5)
                                                .color(t.text_secondary),
                                        )
                                        .truncate(),
                                    );
                                },
                            );

                            fixed_column_cell(
                                &mut rui,
                                col_album_w,
                                row_h,
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.add_space(6.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(clean_album_display(
                                                song.album.as_deref(),
                                            ))
                                            .size(12.0)
                                            .color(t.text_muted),
                                        )
                                        .truncate(),
                                    );
                                },
                            );

                            fixed_column_cell(
                                &mut rui,
                                col_right_w,
                                row_h,
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.add_space(8.0);
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    if show_actions {
                                        if icon_button(
                                            ui,
                                            Icon::MoreDots,
                                            28.0,
                                            14.0,
                                            false,
                                            "查看详情",
                                        )
                                        .clicked()
                                        {
                                            ctx_detail_song = Some(song.clone());
                                        }
                                        if icon_button(
                                            ui,
                                            Icon::Download,
                                            26.0,
                                            13.5,
                                            false,
                                            "下载此曲",
                                        )
                                        .clicked()
                                        {
                                            ctx_download_song = Some(song.clone());
                                        }
                                        if icon_button_colored(
                                            ui,
                                            if is_fav {
                                                Icon::HeartFilled
                                            } else {
                                                Icon::HeartOutline
                                            },
                                            26.0,
                                            13.5,
                                            if is_fav {
                                                Some(Color32::from_rgb(244, 63, 94))
                                            } else {
                                                None
                                            },
                                            false,
                                            if is_fav {
                                                "取消喜欢"
                                            } else {
                                                "喜欢此曲"
                                            },
                                        )
                                        .clicked()
                                        {
                                            ctx_toggle_fav_song = Some(song.clone());
                                        }
                                        if icon_button(
                                            ui,
                                            if is_playing_now {
                                                Icon::Pause
                                            } else {
                                                Icon::Play
                                            },
                                            26.0,
                                            13.0,
                                            is_playing_now,
                                            if is_playing_now {
                                                "暂停试听"
                                            } else if is_paused_now {
                                                "继续试听"
                                            } else {
                                                "试听此曲"
                                            },
                                        )
                                        .clicked()
                                        {
                                            if is_playing_now || is_paused_now {
                                                ctx_toggle_pause = true;
                                            } else {
                                                ctx_preview_song = Some(song.clone());
                                            }
                                        }
                                    } else {
                                        if is_fav {
                                            let _ = icon_button_colored(
                                                ui,
                                                Icon::HeartFilled,
                                                22.0,
                                                12.0,
                                                Some(Color32::from_rgb(244, 63, 94)),
                                                false,
                                                "已收藏",
                                            );
                                        }
                                        ui.label(
                                            RichText::new(
                                                song.duration.as_deref().unwrap_or("--:--"),
                                            )
                                            .monospace()
                                            .size(11.5)
                                            .color(t.text_muted),
                                        );
                                    }
                                },
                            );
                        }

                        if row_resp.clicked() {
                            self.focused_index = Some(idx);
                        }
                        if row_resp.double_clicked() {
                            self.focused_index = Some(idx);
                            double_clicked_row = Some(idx);
                        }

                        let row_song = song.clone();
                        row_resp.context_menu(|ui| {
                            if is_playing_now {
                                if ui.button("暂停试听").clicked() {
                                    ctx_toggle_pause = true;
                                    ui.close_menu();
                                }
                            } else if is_paused_now {
                                if ui.button("继续试听").clicked() {
                                    ctx_toggle_pause = true;
                                    ui.close_menu();
                                }
                            } else if ui.button("试听此曲").clicked() {
                                ctx_preview_song = Some(row_song.clone());
                                ui.close_menu();
                            }
                            if ui.button("下一首播放（稍后播放）").clicked() {
                                ctx_play_next_song = Some(row_song.clone());
                                ui.close_menu();
                            }
                            if ui
                                .button(if is_fav {
                                    "取消喜欢"
                                } else {
                                    "收藏到我喜欢的音乐"
                                })
                                .clicked()
                            {
                                ctx_toggle_fav_song = Some(row_song.clone());
                                ui.close_menu();
                            }
                            if !local_playlists.is_empty() {
                                ui.menu_button("添加到歌单", |ui| {
                                    for pl in local_playlists {
                                        if ui.button(&pl.name).clicked() {
                                            ctx_add_to_playlist =
                                                Some((pl.id.clone(), row_song.clone()));
                                            ui.close_menu();
                                        }
                                    }
                                });
                            }
                            ui.separator();
                            if ui.button("跨源换源搜索").clicked() {
                                ctx_cross_source_query = Some(format_song_copy_text(&row_song));
                                ui.close_menu();
                            }
                            if ui.button("下载此曲").clicked() {
                                ctx_download_song = Some(row_song.clone());
                                ui.close_menu();
                            }
                            if ui.button("复制歌名与歌手").clicked() {
                                let txt = format_song_copy_text(&row_song);
                                ui.ctx().copy_text(txt.clone());
                                ctx_copied_label = Some(txt);
                                ui.close_menu();
                            }
                            ui.separator();
                            if ui.button("查看详情...").clicked() {
                                ctx_detail_song = Some(row_song.clone());
                                ui.close_menu();
                            }
                        });
                    });
                }
            });

        // 4. Floating Batch Action Pill when tracks are selected
        if selected_count > 0 {
            ui.add_space(6.0);
            glass_elevated_frame()
                .inner_margin(egui::Margin::symmetric(14, 8))
                .corner_radius(CornerRadius::same(12))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("已选择 {selected_count} 首曲目"))
                                .size(13.0)
                                .strong()
                                .color(t.text_primary),
                        );
                        ui.add_space(8.0);
                        if ui.button("全选").clicked() {
                            self.select_all();
                        }
                        if ui.button("反选").clicked() {
                            self.invert_selection();
                        }
                        if ui.button("取消选择").clicked() {
                            self.clear_selection();
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(format!("批量下载 ({selected_count})"))
                                            .strong()
                                            .color(t.accent_text),
                                    )
                                    .fill(t.accent)
                                    .corner_radius(CornerRadius::same(8)),
                                )
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                            {
                                let chosen = self.selected_tracks();
                                if !chosen.is_empty() {
                                    action = PlaylistTabAction::RequestDownload {
                                        songs: chosen,
                                        clear_selection: true,
                                    };
                                }
                            }
                        });
                    });
                });
        }

        if let Some(idx) = double_clicked_row {
            if let Some(song) = self.tracks.get(idx).cloned() {
                if player.is_some_and(|p| {
                    p.is_same_song(&song)
                        && matches!(
                            p.snapshot.status,
                            PlaybackStatus::Playing | PlaybackStatus::Paused
                        )
                }) {
                    action = PlaylistTabAction::PreviewTogglePause;
                } else {
                    action = PlaylistTabAction::PreviewPlay(Box::new(song));
                }
            }
        }
        if ctx_toggle_pause {
            action = PlaylistTabAction::PreviewTogglePause;
        } else if let Some(song) = ctx_preview_song {
            action = PlaylistTabAction::PreviewPlay(Box::new(song));
        } else if let Some(song) = ctx_play_next_song {
            action = PlaylistTabAction::PlayNext(Box::new(song));
        } else if let Some(song) = ctx_toggle_fav_song {
            action = PlaylistTabAction::ToggleFavorite(Box::new(song));
        } else if let Some((playlist_id, song)) = ctx_add_to_playlist {
            action = PlaylistTabAction::AddToLocalPlaylist {
                playlist_id,
                song: Box::new(song),
            };
        } else if let Some(query) = ctx_cross_source_query {
            action = PlaylistTabAction::CrossSourceSearch(query);
        } else if let Some(song) = ctx_download_song {
            action = PlaylistTabAction::RequestDownload {
                songs: vec![song],
                clear_selection: false,
            };
        } else if let Some(song) = ctx_detail_song {
            action = PlaylistTabAction::OpenTrackDetail(Box::new(song));
        } else if let Some(copied) = ctx_copied_label {
            action = PlaylistTabAction::Status(format!("已复制：{copied}"));
        }

        action
    }
}
