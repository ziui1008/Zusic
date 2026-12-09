//! Search Results tab with 10-column checkable table, 180x180 cover inspector + 64-entry LRU, and episode/detail triggers.

use std::collections::{HashMap, VecDeque};

use egui_extras::{Column, TableBuilder};
use zusic_app::ZusicAppService;
use zusic_core::{AppError, DownloadTask, SongInfo};

use crate::dialogs::format_song_size;
use crate::theme::Palette;

pub const MAX_COVER_CACHE: usize = 64;
pub const COVER_BOX_SIZE: [f32; 2] = [180.0, 180.0];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoverDisplayState {
    Empty,
    Loading,
    Loaded { identifier: String, bytes: Vec<u8> },
    Invalid,
}

#[derive(Debug, Clone)]
pub enum SearchTabAction {
    None,
    OpenEpisodePicker(SongInfo),
    OpenTrackDetail(SongInfo),
    TasksEnqueued(Vec<DownloadTask>),
    Status(String),
}

/// Bounded 64-entry LRU cache for cover image bytes.
#[derive(Debug, Default)]
pub struct CoverLruCache {
    map: HashMap<String, Vec<u8>>,
    order: VecDeque<String>,
    capacity: usize,
}

impl CoverLruCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
            capacity: capacity.max(1),
        }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.map.contains_key(key)
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }

    pub fn get(&mut self, key: &str) -> Option<&[u8]> {
        if self.map.contains_key(key) {
            self.touch(key);
            self.map.get(key).map(Vec::as_slice)
        } else {
            None
        }
    }

    pub fn insert(&mut self, key: String, bytes: Vec<u8>) -> Option<String> {
        let mut evicted = None;
        if self.map.contains_key(&key) {
            self.map.insert(key.clone(), bytes);
            self.touch(&key);
        } else {
            if self.map.len() >= self.capacity {
                if let Some(oldest) = self.order.pop_front() {
                    self.map.remove(&oldest);
                    evicted = Some(oldest);
                }
            }
            self.order.push_back(key.clone());
            self.map.insert(key, bytes);
        }
        evicted
    }

    fn touch(&mut self, key: &str) {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
            self.order.push_back(key.to_string());
        }
    }
}

pub fn source_display_name(service: &ZusicAppService, source_id: Option<&str>) -> String {
    let Some(sid) = source_id else {
        return String::new();
    };
    for meta in service.list_source_metadata() {
        if meta.source_id == sid {
            return meta.display_name;
        }
    }
    sid.to_string()
}

pub struct SearchTab {
    pub songs: Vec<SongInfo>,
    pub checked: Vec<bool>,
    pub focused_index: Option<usize>,
    pub current_keyword: String,
    pub active_cover_id: Option<String>,
    pub cover_cache: CoverLruCache,
    pub cover_display: CoverDisplayState,
    cover_textures: HashMap<String, egui::TextureHandle>,
}

impl Default for SearchTab {
    fn default() -> Self {
        Self::new()
    }
}

impl SearchTab {
    pub fn new() -> Self {
        Self {
            songs: Vec::new(),
            checked: Vec::new(),
            focused_index: None,
            current_keyword: String::new(),
            active_cover_id: None,
            cover_cache: CoverLruCache::new(MAX_COVER_CACHE),
            cover_display: CoverDisplayState::Empty,
            cover_textures: HashMap::new(),
        }
    }

    pub fn set_results(&mut self, songs: Vec<SongInfo>, keyword: String) {
        self.songs = songs;
        self.checked = vec![false; self.songs.len()];
        self.focused_index = None;
        self.current_keyword = keyword;
        self.active_cover_id = None;
        self.cover_cache.clear();
        self.cover_textures.clear();
        self.cover_display = CoverDisplayState::Empty;
    }

    pub fn cover_identifier_for(idx: usize, song: &SongInfo) -> String {
        let base = song.identifier.as_deref().map(str::trim).unwrap_or("");
        if !base.is_empty() {
            let src = song.source.as_deref().unwrap_or("src");
            format!("{src}:{base}")
        } else {
            let url = song.cover_url.as_deref().unwrap_or("");
            format!("row:{idx}:{url}")
        }
    }

    pub fn select_row(&mut self, idx: usize, service: &ZusicAppService) {
        if idx >= self.songs.len() {
            return;
        }
        self.focused_index = Some(idx);
        let song = self.songs[idx].clone();
        let cover_url = song.cover_url.as_deref().map(str::trim).unwrap_or("");
        if cover_url.is_empty() || !cover_url.starts_with("http") {
            self.active_cover_id = None;
            self.cover_display = CoverDisplayState::Empty;
            return;
        }

        let cover_id = Self::cover_identifier_for(idx, &song);
        self.active_cover_id = Some(cover_id.clone());

        if let Some(cached) = self.cover_cache.get(&cover_id) {
            self.cover_display = CoverDisplayState::Loaded {
                identifier: cover_id,
                bytes: cached.to_vec(),
            };
            return;
        }

        self.cover_display = CoverDisplayState::Loading;
        service.start_cover_fetch(cover_id, cover_url.to_string(), Some(song));
    }

    pub fn handle_cover_fetched(
        &mut self,
        identifier: &str,
        _cover_url: &str,
        image_bytes: &[u8],
        _error: Option<&str>,
    ) {
        if !image_bytes.is_empty() {
            if let Some(evicted) = self
                .cover_cache
                .insert(identifier.to_string(), image_bytes.to_vec())
            {
                self.cover_textures.remove(&evicted);
            }
        }
        if self.active_cover_id.as_deref() != Some(identifier) {
            return;
        }
        if image_bytes.is_empty() {
            self.cover_display = CoverDisplayState::Empty;
        } else {
            self.cover_display = CoverDisplayState::Loaded {
                identifier: identifier.to_string(),
                bytes: image_bytes.to_vec(),
            };
        }
    }

    pub fn focused_song(&self) -> Option<&SongInfo> {
        self.focused_index.and_then(|idx| self.songs.get(idx))
    }

    pub fn selected_count(&self) -> usize {
        self.checked.iter().filter(|&&c| c).count()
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

    pub fn toggle_row(&mut self, idx: usize) {
        if let Some(flag) = self.checked.get_mut(idx) {
            *flag = !*flag;
        }
    }

    pub fn checked_songs(&self) -> Vec<SongInfo> {
        self.songs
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

    pub fn enqueue_selected(&self, service: &ZusicAppService) -> Result<Vec<DownloadTask>, AppError> {
        let mut chosen = self.checked_songs();
        if chosen.is_empty() {
            if let Some(focused) = self.focused_song() {
                chosen.push(focused.clone());
            }
        }
        if chosen.is_empty() {
            return Ok(Vec::new());
        }
        service.enqueue_downloads(&chosen, &self.current_keyword)
    }

    pub fn release_resources(&mut self) {
        self.active_cover_id = None;
        self.cover_cache.clear();
        self.cover_textures.clear();
        self.cover_display = CoverDisplayState::Empty;
    }

    fn get_or_decode_texture(
        &mut self,
        ctx: &egui::Context,
        identifier: &str,
        bytes: &[u8],
    ) -> Option<egui::TextureHandle> {
        if let Some(tex) = self.cover_textures.get(identifier) {
            return Some(tex.clone());
        }
        let img = image::load_from_memory(bytes).ok()?;
        let thumb = img.thumbnail(180, 180).to_rgba8();
        let (w, h) = thumb.dimensions();
        let color_image = egui::ColorImage::from_rgba_unmultiplied(
            [w as usize, h as usize],
            thumb.as_raw(),
        );
        let handle = ctx.load_texture(
            format!("cover_{identifier}"),
            color_image,
            egui::TextureOptions::LINEAR,
        );
        self.cover_textures
            .insert(identifier.to_string(), handle.clone());
        Some(handle)
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, service: &ZusicAppService) -> SearchTabAction {
        let mut action = SearchTabAction::None;

        // Toolbar
        egui::Frame::NONE
            .fill(Palette::SURFACE_ALT)
            .inner_margin(egui::Margin::symmetric(8, 6))
            .corner_radius(4.0)
            .show(ui, |ui| {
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

                    ui.separator();

                    let has_focused = self.focused_song().is_some();
                    let has_episodes = self
                        .focused_song()
                        .and_then(|s| s.episodes.as_ref())
                        .is_some_and(|eps| !eps.is_empty());

                    if ui
                        .add_enabled(has_episodes, egui::Button::new("Expand Episodes..."))
                        .clicked()
                    {
                        if let Some(song) = self.focused_song().cloned() {
                            action = SearchTabAction::OpenEpisodePicker(song);
                        }
                    }

                    if ui
                        .add_enabled(has_focused, egui::Button::new("Details..."))
                        .clicked()
                    {
                        if let Some(song) = self.focused_song().cloned() {
                            action = SearchTabAction::OpenTrackDetail(song);
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let dl_btn = egui::Button::new(
                            egui::RichText::new("Download Selected").color(Palette::ACCENT_TEXT),
                        )
                        .fill(Palette::ACCENT);
                        if ui.add(dl_btn).clicked() {
                            match self.enqueue_selected(service) {
                                Ok(tasks) if !tasks.is_empty() => {
                                    action = SearchTabAction::TasksEnqueued(tasks);
                                }
                                Ok(_) => {
                                    action = SearchTabAction::Status(
                                        "No search track selected to download.".to_string(),
                                    );
                                }
                                Err(err) => {
                                    action = SearchTabAction::Status(format!(
                                        "Download enqueue failed: {err}"
                                    ));
                                }
                            }
                        }

                        ui.add_space(8.0);
                        ui.colored_label(
                            Palette::TEXT_SECONDARY,
                            format!(
                                "{} results | {} selected",
                                self.songs.len(),
                                self.selected_count()
                            ),
                        );
                    });
                });
            });

        ui.add_space(6.0);

        // Main Split: Left 10-col table, Right Track Inspector
        let avail_w = ui.available_width();
        let inspector_w = 270.0_f32.min((avail_w * 0.30).max(220.0));
        let table_w = (avail_w - inspector_w - 12.0).max(320.0);
        let content_h = ui.available_height().max(200.0);

        let mut clicked_row: Option<usize> = None;
        let mut double_clicked_row: Option<usize> = None;

        ui.horizontal_top(|ui| {
            // Left: 10-column TableBuilder
            ui.allocate_ui_with_layout(
                egui::vec2(table_w, content_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    egui::Frame::group(ui.style())
                        .fill(Palette::SURFACE)
                        .show(ui, |ui| {
                            ui.set_min_height(content_h - 8.0);
                            TableBuilder::new(ui)
                                .striped(true)
                                .resizable(true)
                                .sense(egui::Sense::click())
                                .max_scroll_height(content_h - 16.0)
                                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                                .column(Column::initial(40.0).at_least(32.0)) // Pick
                                .column(Column::initial(36.0).at_least(28.0)) // #
                                .column(Column::initial(180.0).at_least(100.0).resizable(true)) // Title
                                .column(Column::initial(120.0).at_least(70.0).resizable(true)) // Artists
                                .column(Column::initial(120.0).at_least(70.0).resizable(true)) // Album
                                .column(Column::initial(68.0).at_least(50.0)) // Duration
                                .column(Column::initial(72.0).at_least(54.0)) // Size
                                .column(Column::initial(56.0).at_least(44.0)) // Format
                                .column(Column::initial(100.0).at_least(70.0)) // Source
                                .column(Column::remainder().at_least(64.0)) // Episodes
                                .header(24.0, |mut header| {
                                    for title in [
                                        "Pick", " #", "Title", "Artists", "Album", "Duration",
                                        "Size", "Format", "Source", "Episodes",
                                    ] {
                                        header.col(|ui| {
                                            ui.strong(title.trim_start());
                                        });
                                    }
                                })
                                .body(|body| {
                                    body.rows(24.0, self.songs.len(), |mut row| {
                                        let idx = row.index();
                                        let is_focused = self.focused_index == Some(idx);
                                        row.set_selected(is_focused);

                                        let song = &self.songs[idx];
                                        let ep_info = song
                                            .episodes
                                            .as_ref()
                                            .filter(|e| !e.is_empty())
                                            .map(|e| format!("{} eps", e.len()))
                                            .unwrap_or_default();
                                        let ext_display = song
                                            .ext
                                            .as_deref()
                                            .map(|s| s.to_ascii_uppercase())
                                            .unwrap_or_else(|| {
                                                if song.episodes.as_ref().is_some_and(|e| !e.is_empty())
                                                {
                                                    "EPISODES".to_string()
                                                } else {
                                                    String::new()
                                                }
                                            });
                                        let src_disp =
                                            source_display_name(service, song.source.as_deref());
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
                                            ui.label(ext_display);
                                        });
                                        row.col(|ui| {
                                            ui.label(src_disp);
                                        });
                                        row.col(|ui| {
                                            ui.label(ep_info);
                                        });

                                        let resp = row.response();
                                        if resp.clicked() {
                                            clicked_row = Some(idx);
                                        }
                                        if resp.double_clicked() {
                                            double_clicked_row = Some(idx);
                                        }
                                    });
                                });
                        });
                },
            );

            ui.add_space(4.0);

            // Right: Track Inspector
            ui.allocate_ui_with_layout(
                egui::vec2(inspector_w, content_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    egui::Frame::group(ui.style())
                        .fill(Palette::SURFACE)
                        .inner_margin(8.0)
                        .show(ui, |ui| {
                            ui.set_min_height(content_h - 8.0);
                            ui.strong("Track Inspector");
                            ui.separator();

                            // 180x180 cover box
                            ui.vertical_centered(|ui| {
                                egui::Frame::NONE
                                    .fill(Palette::SURFACE_ALT)
                                    .stroke(egui::Stroke::new(1.0_f32, Palette::BORDER))
                                    .inner_margin(4.0)
                                    .show(ui, |ui| {
                                        ui.set_min_size(egui::vec2(
                                            COVER_BOX_SIZE[0],
                                            COVER_BOX_SIZE[1],
                                        ));
                                        ui.set_max_size(egui::vec2(
                                            COVER_BOX_SIZE[0],
                                            COVER_BOX_SIZE[1],
                                        ));
                                        match self.cover_display.clone() {
                                            CoverDisplayState::Empty => {
                                                ui.centered_and_justified(|ui| {
                                                    ui.colored_label(
                                                        Palette::TEXT_SECONDARY,
                                                        "No Cover",
                                                    );
                                                });
                                            }
                                            CoverDisplayState::Loading => {
                                                ui.centered_and_justified(|ui| {
                                                    ui.colored_label(
                                                        Palette::TEXT_SECONDARY,
                                                        "Loading cover...",
                                                    );
                                                });
                                            }
                                            CoverDisplayState::Invalid => {
                                                ui.centered_and_justified(|ui| {
                                                    ui.colored_label(
                                                        Palette::DANGER,
                                                        "Invalid Cover",
                                                    );
                                                });
                                            }
                                            CoverDisplayState::Loaded { identifier, bytes } => {
                                                if let Some(tex) = self.get_or_decode_texture(
                                                    ui.ctx(),
                                                    &identifier,
                                                    &bytes,
                                                ) {
                                                    ui.centered_and_justified(|ui| {
                                                        ui.add(
                                                            egui::Image::new(&tex).max_size(
                                                                egui::vec2(
                                                                    COVER_BOX_SIZE[0],
                                                                    COVER_BOX_SIZE[1],
                                                                ),
                                                            ),
                                                        );
                                                    });
                                                } else {
                                                    self.cover_display = CoverDisplayState::Invalid;
                                                    ui.centered_and_justified(|ui| {
                                                        ui.colored_label(
                                                            Palette::DANGER,
                                                            "Invalid Cover",
                                                        );
                                                    });
                                                }
                                            }
                                        }
                                    });
                            });

                            ui.add_space(6.0);
                            if let Some(song) = self.focused_song() {
                                ui.strong(song.song_name.as_deref().unwrap_or("Unknown"));
                                ui.colored_label(
                                    Palette::TEXT_SECONDARY,
                                    format!(
                                        "{} | {}",
                                        song.singers.as_deref().unwrap_or("Unknown Artist"),
                                        song.album.as_deref().unwrap_or("-")
                                    ),
                                );
                                let mut tech = vec![
                                    format!("ID: {}", song.identifier.as_deref().unwrap_or("-")),
                                    format!(
                                        "Format: {}",
                                        song.ext
                                            .as_deref()
                                            .unwrap_or("-")
                                            .to_ascii_uppercase()
                                    ),
                                ];
                                if let Some(br) = song.bitrate {
                                    tech.push(format!("{br} kbps"));
                                }
                                if let Some(ref codec) = song.codec {
                                    if !codec.trim().is_empty() {
                                        tech.push(codec.clone());
                                    }
                                }
                                ui.colored_label(Palette::TEXT_SECONDARY, tech.join(" | "));
                            } else {
                                ui.strong("Select a track");
                            }

                            ui.add_space(6.0);
                            ui.colored_label(Palette::TEXT_SECONDARY, "Lyrics Preview");
                            let lyric_h = (ui.available_height() - 8.0).max(80.0);
                            let mut lyric_str = self
                                .focused_song()
                                .and_then(|s| s.lyric.as_deref())
                                .filter(|s| !s.trim().is_empty())
                                .unwrap_or("(No lyrics)")
                                .to_string();
                            egui::ScrollArea::vertical()
                                .id_salt("search_inspector_lyrics")
                                .max_height(lyric_h)
                                .show(ui, |ui| {
                                    ui.add(
                                        egui::TextEdit::multiline(&mut lyric_str)
                                            .desired_width(f32::INFINITY)
                                            .interactive(true),
                                    );
                                });
                        });
                },
            );
        });

        if let Some(idx) = clicked_row {
            self.select_row(idx, service);
        }
        if let Some(idx) = double_clicked_row {
            self.select_row(idx, service);
            if let Some(song) = self.songs.get(idx).cloned() {
                if song.episodes.as_ref().is_some_and(|e| !e.is_empty()) {
                    action = SearchTabAction::OpenEpisodePicker(song);
                } else {
                    action = SearchTabAction::OpenTrackDetail(song);
                }
            }
        }

        action
    }
}
