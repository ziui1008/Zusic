//! Playlist Parser tab for URL resolution, track inspection, and batch downloading.

use std::collections::{HashSet, VecDeque};

use egui_extras::{Column, TableBuilder};
use zusic_app::ZusicAppService;
use zusic_core::{song_history_key, AppError, AppEvent, DownloadTask, SongInfo};

use crate::dialogs::format_song_size;
use crate::player_bar::PlayerBar;
use crate::search_tab::source_display_name;
use crate::table_utils::{
    compute_visible_track_indices, format_song_copy_text, TableSortState, TrackSortColumn,
};
use crate::theme::{active_theme, glass_card_frame, glass_progress_bar, glass_toolbar_frame};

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
    TasksEnqueued(Vec<DownloadTask>),
    Status(String),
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
        compute_visible_track_indices(&self.tracks, &self.filter_text, self.sort)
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

    pub fn download_selected(
        &self,
        service: &ZusicAppService,
    ) -> Result<Vec<DownloadTask>, AppError> {
        let chosen: Vec<SongInfo> = self
            .tracks
            .iter()
            .enumerate()
            .filter_map(|(idx, s)| {
                if self.checked.get(idx).copied().unwrap_or(false) {
                    Some(s.clone())
                } else {
                    None
                }
            })
            .collect();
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
        let mut action = PlaylistTabAction::None;

        // Top URL input bar
        glass_toolbar_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("歌单链接：");
                let is_parsing = self.active_request_id.is_some();
                let edit = egui::TextEdit::singleline(&mut self.url_input)
                    .hint_text("粘贴网易云 / QQ / 酷狗 / 酷我 / 咪咕 / 千千歌单链接...")
                    .desired_width((ui.available_width() - 190.0).max(160.0));
                let resp = ui.add(edit);
                if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    self.trigger_parse(service);
                }

                let parse_btn = egui::Button::new(
                    egui::RichText::new("解析歌单").color(active_theme().accent_text),
                )
                .fill(active_theme().accent);
                if ui.add_enabled(!is_parsing, parse_btn).clicked() {
                    self.trigger_parse(service);
                }

                if ui
                    .add_enabled(is_parsing, egui::Button::new("取消"))
                    .clicked()
                {
                    self.cancel_parse(service);
                }
            });
        });

        // Prominent playlist loading progress bar when active
        if self.active_request_id.is_some() {
            ui.add_space(6.0);
            glass_toolbar_frame().show(ui, |ui| {
                let (frac, bar_text) = if self.progress_total > 0 {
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
                            "正在解析歌单 ({src_disp}): {}/{} 首 ({:.0}%)",
                            self.progress_completed,
                            self.progress_total,
                            f * 100.0
                        ),
                    )
                } else {
                    let t = ui.input(|i| i.time) as f32;
                    let pulse = 0.25 + 0.15 * (t * 4.0).sin();
                    let msg = if self.progress_message.trim().is_empty() {
                        "正在连接并识别歌单...".to_string()
                    } else {
                        self.progress_message.clone()
                    };
                    (pulse, msg)
                };
                let bar_w = ui.available_width().max(180.0);
                glass_progress_bar(ui, frac, &bar_text, bar_w, 20.0);
            });
        }

        ui.add_space(6.0);

        // Action toolbar + status banner
        ui.horizontal(|ui| {
            if ui.button("全选").clicked() {
                self.select_all();
            }
            if ui.button("反选").clicked() {
                self.invert_selection();
            }
            if ui.button("清空").clicked() {
                self.clear_selection();
            }

            ui.separator();
            let preview_target = self
                .focused_index
                .and_then(|idx| self.tracks.get(idx).cloned())
                .or_else(|| {
                    self.tracks.iter().enumerate().find_map(|(i, s)| {
                        self.checked
                            .get(i)
                            .copied()
                            .unwrap_or(false)
                            .then(|| s.clone())
                    })
                });
            let is_playing = preview_target
                .as_ref()
                .is_some_and(|s| player.is_some_and(|p| p.is_song_playing(s)));
            let preview_label = if is_playing {
                "⏸ 暂停"
            } else {
                "▶ 试听"
            };
            if ui
                .add_enabled(preview_target.is_some(), egui::Button::new(preview_label))
                .clicked()
            {
                if is_playing {
                    action = PlaylistTabAction::PreviewTogglePause;
                } else if let Some(song) = preview_target {
                    action = PlaylistTabAction::PreviewPlay(Box::new(song));
                }
            }

            ui.separator();
            ui.add(
                egui::TextEdit::singleline(&mut self.filter_text)
                    .hint_text("筛选歌单曲目...")
                    .desired_width(140.0),
            );
            if !self.filter_text.is_empty() && ui.small_button("×").clicked() {
                self.filter_text.clear();
            }

            ui.add_space(6.0);
            let t = active_theme();
            let banner_color = match self.status_kind {
                BannerKind::Muted => t.text_secondary,
                BannerKind::Success => t.success,
                BannerKind::Error => t.danger,
            };

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("全部下载").clicked() {
                    match self.download_all(service) {
                        Ok(tasks) if !tasks.is_empty() => {
                            action = PlaylistTabAction::TasksEnqueued(tasks);
                        }
                        Ok(_) => {
                            action =
                                PlaylistTabAction::Status("当前没有可下载的歌单曲目。".to_string());
                        }
                        Err(err) => {
                            action =
                                PlaylistTabAction::Status(format!("歌单下载加入队列失败: {err}"));
                        }
                    }
                }
                let dl_sel =
                    egui::Button::new(egui::RichText::new("下载所选").color(t.accent_text))
                        .fill(t.accent);
                if ui.add(dl_sel).clicked() {
                    match self.download_selected(service) {
                        Ok(tasks) if !tasks.is_empty() => {
                            action = PlaylistTabAction::TasksEnqueued(tasks);
                        }
                        Ok(_) => {
                            action = PlaylistTabAction::Status(
                                "请先勾选需要下载的歌单曲目。".to_string(),
                            );
                        }
                        Err(err) => {
                            action =
                                PlaylistTabAction::Status(format!("歌单下载加入队列失败: {err}"));
                        }
                    }
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&self.status_text).color(banner_color),
                        )
                        .truncate(),
                    );
                });
            });
        });

        ui.add_space(6.0);

        // 10-column checkable table
        let avail_h = ui.available_height().max(180.0);
        let t = active_theme();
        let visible_indices = self.visible_indices();
        let mut double_clicked_row: Option<usize> = None;
        let mut ctx_preview_song: Option<SongInfo> = None;
        let mut ctx_toggle_pause = false;
        let mut ctx_download_song: Option<SongInfo> = None;
        let mut ctx_detail_song: Option<SongInfo> = None;
        let mut ctx_copied_label: Option<String> = None;

        glass_card_frame()
            .inner_margin(egui::Margin::same(8))
            .show(ui, |ui| {
                ui.set_min_height(avail_h - 16.0);
                TableBuilder::new(ui)
                    .striped(true)
                    .resizable(true)
                    .sense(egui::Sense::click())
                    .max_scroll_height(avail_h - 24.0)
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(Column::initial(36.0).at_least(30.0).clip(true)) // Pick
                    .column(Column::initial(36.0).at_least(28.0).clip(true)) // #
                    .column(
                        Column::initial(190.0)
                            .at_least(100.0)
                            .resizable(true)
                            .clip(true),
                    ) // Title
                    .column(
                        Column::initial(125.0)
                            .at_least(70.0)
                            .resizable(true)
                            .clip(true),
                    ) // Artists
                    .column(
                        Column::initial(125.0)
                            .at_least(70.0)
                            .resizable(true)
                            .clip(true),
                    ) // Album
                    .column(Column::initial(64.0).at_least(50.0).clip(true)) // Duration
                    .column(Column::initial(70.0).at_least(54.0).clip(true)) // Size
                    .column(Column::initial(54.0).at_least(42.0).clip(true)) // Format
                    .column(Column::initial(92.0).at_least(68.0).clip(true)) // Source
                    .column(Column::remainder().at_least(60.0).clip(true)) // Episodes
                    .header(24.0, |mut header| {
                        let cols: [(&str, Option<TrackSortColumn>); 10] = [
                            ("选", None),
                            ("#", None),
                            ("歌曲名", Some(TrackSortColumn::Title)),
                            ("歌手", Some(TrackSortColumn::Artist)),
                            ("专辑", Some(TrackSortColumn::Album)),
                            ("时长", Some(TrackSortColumn::Duration)),
                            ("大小", Some(TrackSortColumn::Size)),
                            ("格式", Some(TrackSortColumn::Format)),
                            ("来源", Some(TrackSortColumn::Source)),
                            ("剧集", None),
                        ];
                        for (title, sort_col) in cols {
                            header.col(|ui| {
                                if let Some(col) = sort_col {
                                    let label = self.sort.header_label(col, title);
                                    if ui
                                        .add(
                                            egui::Label::new(egui::RichText::new(label).strong())
                                                .sense(egui::Sense::click()),
                                        )
                                        .on_hover_text("点击按此列排序")
                                        .clicked()
                                    {
                                        self.sort.toggle(col);
                                    }
                                } else {
                                    ui.strong(title);
                                }
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(24.0, visible_indices.len(), |mut row| {
                            let visible_pos = row.index();
                            let idx = visible_indices[visible_pos];
                            row.set_selected(self.focused_index == Some(idx));

                            let song = &self.tracks[idx];
                            let ep_info = song
                                .episodes
                                .as_ref()
                                .filter(|e| !e.is_empty())
                                .map(|e| format!("{} 集", e.len()))
                                .unwrap_or_default();
                            let src_disp = source_display_name(service, song.source.as_deref());
                            let size_disp = format_song_size(song);

                            row.col(|ui| {
                                if let Some(flag) = self.checked.get_mut(idx) {
                                    ui.checkbox(flag, "");
                                }
                            });
                            row.col(|ui| {
                                ui.label((visible_pos + 1).to_string());
                            });
                            row.col(|ui| {
                                if player.is_some_and(|p| p.is_same_song(song)) {
                                    let note_color =
                                        if player.is_some_and(|p| p.is_song_playing(song)) {
                                            t.accent
                                        } else {
                                            t.text_secondary
                                        };
                                    ui.colored_label(note_color, "♪");
                                }
                                let is_dl = song_history_key(song)
                                    .is_some_and(|k| self.downloaded_keys.contains(&k));
                                if is_dl {
                                    ui.colored_label(t.success, "[已下载]");
                                }
                                ui.add(
                                    egui::Label::new(song.song_name.as_deref().unwrap_or("未知"))
                                        .truncate(),
                                );
                            });
                            row.col(|ui| {
                                ui.add(
                                    egui::Label::new(song.singers.as_deref().unwrap_or(""))
                                        .truncate(),
                                );
                            });
                            row.col(|ui| {
                                ui.add(
                                    egui::Label::new(song.album.as_deref().unwrap_or(""))
                                        .truncate(),
                                );
                            });
                            row.col(|ui| {
                                ui.add(
                                    egui::Label::new(song.duration.as_deref().unwrap_or("-:-:-"))
                                        .truncate(),
                                );
                            });
                            row.col(|ui| {
                                ui.add(egui::Label::new(size_disp).truncate());
                            });
                            row.col(|ui| {
                                ui.add(
                                    egui::Label::new(
                                        song.ext.as_deref().unwrap_or("").to_ascii_uppercase(),
                                    )
                                    .truncate(),
                                );
                            });
                            row.col(|ui| {
                                ui.add(egui::Label::new(src_disp).truncate());
                            });
                            row.col(|ui| {
                                ui.add(egui::Label::new(ep_info).truncate());
                            });

                            let resp = row.response();
                            if resp.clicked() {
                                self.focused_index = Some(idx);
                            }
                            if resp.double_clicked() {
                                self.focused_index = Some(idx);
                                double_clicked_row = Some(idx);
                            }
                            let row_song = song.clone();
                            let row_playing = player.is_some_and(|p| p.is_song_playing(&row_song));
                            resp.context_menu(|ui| {
                                if row_playing {
                                    if ui.button("⏸ 暂停试听").clicked() {
                                        ctx_toggle_pause = true;
                                        ui.close_menu();
                                    }
                                } else if ui.button("▶ 试听此曲").clicked() {
                                    ctx_preview_song = Some(row_song.clone());
                                    ui.close_menu();
                                }
                                if ui.button("⬇ 下载此曲").clicked() {
                                    ctx_download_song = Some(row_song.clone());
                                    ui.close_menu();
                                }
                                if ui.button("📋 复制歌名与歌手").clicked() {
                                    let txt = format_song_copy_text(&row_song);
                                    ui.ctx().copy_text(txt.clone());
                                    ctx_copied_label = Some(txt);
                                    ui.close_menu();
                                }
                                ui.separator();
                                if ui.button("ℹ 查看详情...").clicked() {
                                    ctx_detail_song = Some(row_song.clone());
                                    ui.close_menu();
                                }
                            });
                        });
                    });
            });

        if let Some(idx) = double_clicked_row {
            if let Some(song) = self.tracks.get(idx).cloned() {
                action = PlaylistTabAction::OpenTrackDetail(Box::new(song));
            }
        }
        if ctx_toggle_pause {
            action = PlaylistTabAction::PreviewTogglePause;
        } else if let Some(song) = ctx_preview_song {
            action = PlaylistTabAction::PreviewPlay(Box::new(song));
        } else if let Some(song) = ctx_download_song {
            match self.enqueue(&[song], service) {
                Ok(tasks) if !tasks.is_empty() => action = PlaylistTabAction::TasksEnqueued(tasks),
                Ok(_) => {}
                Err(err) => {
                    action = PlaylistTabAction::Status(format!("歌单下载加入队列失败: {err}"));
                }
            }
        } else if let Some(song) = ctx_detail_song {
            action = PlaylistTabAction::OpenTrackDetail(Box::new(song));
        } else if let Some(copied) = ctx_copied_label {
            action = PlaylistTabAction::Status(format!("已复制：{copied}"));
        }

        action
    }
}
