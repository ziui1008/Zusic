//! Playlist Parser tab for URL resolution, track inspection, and batch downloading.

use egui_extras::{Column, TableBuilder};
use zusic_app::ZusicAppService;
use zusic_core::{AppError, AppEvent, DownloadTask, SongInfo};

use crate::dialogs::format_song_size;
use crate::search_tab::source_display_name;
use crate::theme::Palette;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BannerKind {
    Muted,
    Success,
    Error,
}

#[derive(Debug, Clone)]
pub enum PlaylistTabAction {
    None,
    OpenTrackDetail(SongInfo),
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
            status_text: "Enter a playlist URL and click Parse Playlist.".to_string(),
            status_kind: BannerKind::Muted,
        }
    }

    pub fn trigger_parse(&mut self, service: &ZusicAppService) -> Option<String> {
        let url = self.url_input.trim().to_string();
        if url.is_empty() {
            self.status_text = "Please enter a playlist URL.".to_string();
            self.status_kind = BannerKind::Error;
            return None;
        }
        if let Some(ref active) = self.active_request_id {
            service.cancel_operation(active);
        }
        match service.start_playlist_parse(&url) {
            Ok(req_id) => {
                self.active_request_id = Some(req_id.clone());
                self.status_text = "Resolving playlist URL...".to_string();
                self.status_kind = BannerKind::Muted;
                Some(req_id)
            }
            Err(err) => {
                self.status_text = format!("Failed to start playlist parse: {err}");
                self.status_kind = BannerKind::Error;
                None
            }
        }
    }

    pub fn cancel_parse(&mut self, service: &ZusicAppService) -> bool {
        if let Some(ref req_id) = self.active_request_id {
            let ok = service.cancel_operation(req_id);
            self.status_text = "Cancelling playlist parse...".to_string();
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
                if self.active_request_id.is_none() {
                    self.active_request_id = Some(request_id.clone());
                }
                if self.active_request_id.as_deref() == Some(request_id.as_str()) {
                    self.status_text = format!("Parsing {playlist_url}...");
                    self.status_kind = BannerKind::Muted;
                }
                None
            }
            AppEvent::PlaylistProgress {
                request_id,
                source,
                completed,
                total,
                ..
            } => {
                if self.active_request_id.as_deref() == Some(request_id.as_str()) {
                    self.status_text = format!("Parsing ({source}): {completed}/{total}");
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
                if self
                    .active_request_id
                    .as_deref()
                    .is_some_and(|id| id != request_id.as_str())
                {
                    return None;
                }
                self.active_request_id = None;
                if *cancelled {
                    self.status_text = "Playlist parsing cancelled.".to_string();
                    self.status_kind = BannerKind::Muted;
                    return Some("Playlist parsing cancelled.".to_string());
                }
                self.playlist_name = if playlist_name.trim().is_empty() {
                    "playlist".to_string()
                } else {
                    playlist_name.clone()
                };
                self.set_tracks(tracks.clone());
                let src_disp = source_display_name(service, Some(source.as_str()));
                let mut summary = format!(
                    "[{src_disp}] {} — {} tracks loaded",
                    self.playlist_name,
                    tracks.len()
                );
                if *failed_count > 0 {
                    summary.push_str(&format!(" ({failed_count} failed)"));
                }
                self.status_text = summary;
                self.status_kind = BannerKind::Success;
                Some(format!(
                    "Playlist '{}': {} tracks.",
                    self.playlist_name,
                    tracks.len()
                ))
            }
            AppEvent::PlaylistFailed {
                request_id,
                error_message,
                ..
            } => {
                if self
                    .active_request_id
                    .as_deref()
                    .is_some_and(|id| id != request_id.as_str())
                {
                    return None;
                }
                self.active_request_id = None;
                let msg = format!("Playlist parse failed: {error_message}");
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

    pub fn select_all(&mut self) {
        self.checked.fill(true);
    }

    pub fn invert_selection(&mut self) {
        for flag in &mut self.checked {
            *flag = !*flag;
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

    fn enqueue(&self, songs: &[SongInfo], service: &ZusicAppService) -> Result<Vec<DownloadTask>, AppError> {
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

    pub fn download_selected(&self, service: &ZusicAppService) -> Result<Vec<DownloadTask>, AppError> {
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
        let mut action = PlaylistTabAction::None;

        // Top URL input bar
        egui::Frame::NONE
            .fill(Palette::SURFACE_ALT)
            .inner_margin(egui::Margin::symmetric(8, 8))
            .corner_radius(4.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Playlist URL:");
                    let is_parsing = self.active_request_id.is_some();
                    let edit = egui::TextEdit::singleline(&mut self.url_input)
                        .hint_text("Paste NetEase / QQ / Kugou / Kuwo / Migu / Qianqian playlist URL...")
                        .desired_width((ui.available_width() - 190.0).max(160.0));
                    let resp = ui.add(edit);
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        self.trigger_parse(service);
                    }

                    let parse_btn = egui::Button::new(
                        egui::RichText::new("Parse Playlist").color(Palette::ACCENT_TEXT),
                    )
                    .fill(Palette::ACCENT);
                    if ui.add_enabled(!is_parsing, parse_btn).clicked() {
                        self.trigger_parse(service);
                    }

                    if ui
                        .add_enabled(is_parsing, egui::Button::new("Cancel"))
                        .clicked()
                    {
                        self.cancel_parse(service);
                    }
                });
            });

        ui.add_space(6.0);

        // Action toolbar + status banner
        ui.horizontal(|ui| {
            if ui.button("Select All").clicked() {
                self.select_all();
            }
            if ui.button("Invert").clicked() {
                self.invert_selection();
            }
            if ui.button("Clear").clicked() {
                self.clear_selection();
            }

            ui.add_space(6.0);
            let banner_color = match self.status_kind {
                BannerKind::Muted => Palette::TEXT_SECONDARY,
                BannerKind::Success => Palette::SUCCESS,
                BannerKind::Error => Palette::DANGER,
            };
            ui.colored_label(banner_color, &self.status_text);

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Download All").clicked() {
                    match self.download_all(service) {
                        Ok(tasks) if !tasks.is_empty() => {
                            action = PlaylistTabAction::TasksEnqueued(tasks);
                        }
                        Ok(_) => {
                            action = PlaylistTabAction::Status(
                                "No playlist tracks loaded.".to_string(),
                            );
                        }
                        Err(err) => {
                            action = PlaylistTabAction::Status(format!(
                                "Playlist download failed: {err}"
                            ));
                        }
                    }
                }
                let dl_sel = egui::Button::new(
                    egui::RichText::new("Download Selected").color(Palette::ACCENT_TEXT),
                )
                .fill(Palette::ACCENT);
                if ui.add(dl_sel).clicked() {
                    match self.download_selected(service) {
                        Ok(tasks) if !tasks.is_empty() => {
                            action = PlaylistTabAction::TasksEnqueued(tasks);
                        }
                        Ok(_) => {
                            action = PlaylistTabAction::Status(
                                "No playlist tracks selected.".to_string(),
                            );
                        }
                        Err(err) => {
                            action = PlaylistTabAction::Status(format!(
                                "Playlist download failed: {err}"
                            ));
                        }
                    }
                }
            });
        });

        ui.add_space(6.0);

        // 10-column checkable table
        let avail_h = ui.available_height().max(180.0);
        let mut double_clicked_row: Option<usize> = None;

        egui::Frame::group(ui.style())
            .fill(Palette::SURFACE)
            .show(ui, |ui| {
                ui.set_min_height(avail_h - 6.0);
                TableBuilder::new(ui)
                    .striped(true)
                    .resizable(true)
                    .sense(egui::Sense::click())
                    .max_scroll_height(avail_h - 14.0)
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(Column::initial(40.0).at_least(32.0)) // Pick
                    .column(Column::initial(40.0).at_least(30.0)) // #
                    .column(Column::initial(220.0).at_least(120.0).resizable(true)) // Title
                    .column(Column::initial(150.0).at_least(80.0).resizable(true)) // Artists
                    .column(Column::initial(150.0).at_least(80.0).resizable(true)) // Album
                    .column(Column::initial(74.0).at_least(54.0)) // Duration
                    .column(Column::initial(78.0).at_least(56.0)) // Size
                    .column(Column::initial(60.0).at_least(46.0)) // Format
                    .column(Column::initial(115.0).at_least(80.0)) // Source
                    .column(Column::remainder().at_least(70.0)) // Episodes
                    .header(24.0, |mut header| {
                        for title in [
                            "Pick", "#", "Title", "Artists", "Album", "Duration", "Size",
                            "Format", "Source", "Episodes",
                        ] {
                            header.col(|ui| {
                                ui.strong(title);
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(24.0, self.tracks.len(), |mut row| {
                            let idx = row.index();
                            row.set_selected(self.focused_index == Some(idx));

                            let song = &self.tracks[idx];
                            let ep_info = song
                                .episodes
                                .as_ref()
                                .filter(|e| !e.is_empty())
                                .map(|e| format!("{} eps", e.len()))
                                .unwrap_or_default();
                            let src_disp = source_display_name(service, song.source.as_deref());
                            let size_disp = format_song_size(song);

                            row.col(|ui| {
                                if let Some(flag) = self.checked.get_mut(idx) {
                                    ui.checkbox(flag, "");
                                }
                            });
                            row.col(|ui| {
                                ui.label((idx + 1).to_string());
                            });
                            row.col(|ui| {
                                ui.label(song.song_name.as_deref().unwrap_or("Unknown"));
                            });
                            row.col(|ui| {
                                ui.label(song.singers.as_deref().unwrap_or(""));
                            });
                            row.col(|ui| {
                                ui.label(song.album.as_deref().unwrap_or(""));
                            });
                            row.col(|ui| {
                                ui.label(song.duration.as_deref().unwrap_or("-:-:-"));
                            });
                            row.col(|ui| {
                                ui.label(size_disp);
                            });
                            row.col(|ui| {
                                ui.label(
                                    song.ext
                                        .as_deref()
                                        .unwrap_or("")
                                        .to_ascii_uppercase(),
                                );
                            });
                            row.col(|ui| {
                                ui.label(src_disp);
                            });
                            row.col(|ui| {
                                ui.label(ep_info);
                            });

                            let resp = row.response();
                            if resp.clicked() {
                                self.focused_index = Some(idx);
                            }
                            if resp.double_clicked() {
                                self.focused_index = Some(idx);
                                double_clicked_row = Some(idx);
                            }
                        });
                    });
            });

        if let Some(idx) = double_clicked_row {
            if let Some(song) = self.tracks.get(idx).cloned() {
                action = PlaylistTabAction::OpenTrackDetail(song);
            }
        }

        action
    }
}
