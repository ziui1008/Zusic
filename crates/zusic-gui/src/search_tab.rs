//! Search Results tab with 10-column checkable table, 180x180 cover inspector + 64-entry LRU, and episode/detail triggers.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};

use egui_extras::{Column, TableBuilder};
use zusic_app::ZusicAppService;
use zusic_core::{
    active_lrc_index, song_history_key, AppError, DownloadTask, PlaybackStatus, SongInfo,
};

use crate::dialogs::format_song_size;
use crate::player_bar::{render_synced_lrc_view, PlayerBar};
use crate::table_utils::{
    compute_visible_track_indices, format_song_copy_text, TableSortState, TrackSortColumn,
};
use crate::theme::{
    active_theme, glass_card_frame, glass_pill_badge, glass_progress_bar, glass_toolbar_frame,
    source_display_name_zh,
};

pub const MAX_COVER_CACHE: usize = 64;
pub const COVER_BOX_SIZE: [f32; 2] = [180.0, 180.0];
const MAX_CONCURRENT_COVER_DECODES: usize = 2;

struct DecodedCoverResult {
    generation: u64,
    identifier: String,
    image: Option<egui::ColorImage>,
}

fn decode_cover_thumbnail(bytes: &[u8]) -> Option<egui::ColorImage> {
    let img = image::load_from_memory(bytes).ok()?;
    let thumb = img.thumbnail(180, 180).to_rgba8();
    let (w, h) = thumb.dimensions();
    Some(egui::ColorImage::from_rgba_unmultiplied(
        [w as usize, h as usize],
        thumb.as_raw(),
    ))
}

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
    PreviewPlay(SongInfo),
    PreviewTogglePause,
    PreviewSeek(u64),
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

    pub fn remove(&mut self, key: &str) -> bool {
        if self.map.remove(key).is_some() {
            if let Some(pos) = self.order.iter().position(|k| k == key) {
                self.order.remove(pos);
            }
            true
        } else {
            false
        }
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
    let zh = source_display_name_zh(sid, "");
    if !zh.is_empty() {
        return zh.to_string();
    }
    for meta in service.list_source_metadata() {
        if meta.source_id == sid {
            return source_display_name_zh(sid, &meta.display_name).to_string();
        }
    }
    sid.to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceSearchStatus {
    Pending,
    Running { completed: usize, total: usize },
    Done { count: usize, elapsed_ms: u64 },
    Failed(String),
    TimedOut,
}

#[derive(Debug, Clone, Default)]
pub struct SearchProgressState {
    pub active: bool,
    pub search_id: Option<String>,
    pub keyword: String,
    pub total_sources: usize,
    pub completed_sources: usize,
    pub had_streaming_results: bool,
    pub source_states: BTreeMap<String, SourceSearchStatus>,
}

impl SearchProgressState {
    pub fn begin(&mut self, search_id: &str, keyword: &str, sources: &[String]) {
        self.active = true;
        self.search_id = Some(search_id.to_string());
        self.keyword = keyword.to_string();
        self.total_sources = sources.len();
        self.completed_sources = 0;
        self.had_streaming_results = false;
        self.source_states = sources
            .iter()
            .map(|s| (s.clone(), SourceSearchStatus::Pending))
            .collect();
    }

    pub fn update_source_progress(&mut self, source: &str, completed: usize, total: usize) {
        if source.trim().is_empty() {
            return;
        }
        let entry = self
            .source_states
            .entry(source.to_string())
            .or_insert(SourceSearchStatus::Pending);
        if matches!(
            entry,
            SourceSearchStatus::Pending | SourceSearchStatus::Running { .. }
        ) {
            *entry = SourceSearchStatus::Running { completed, total };
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn mark_source_completed(
        &mut self,
        source: &str,
        count: usize,
        error: Option<&str>,
        timed_out: bool,
        completed_sources: usize,
        total_sources: usize,
        elapsed_ms: u64,
    ) {
        self.completed_sources = completed_sources;
        self.total_sources = self.total_sources.max(total_sources);
        if !source.trim().is_empty() {
            let status = if timed_out {
                SourceSearchStatus::TimedOut
            } else if let Some(err) = error {
                SourceSearchStatus::Failed(err.to_string())
            } else {
                SourceSearchStatus::Done { count, elapsed_ms }
            };
            self.source_states.insert(source.to_string(), status);
        }
    }

    pub fn finish(&mut self, _cancelled: bool) {
        self.active = false;
    }

    pub fn fraction(&self) -> f32 {
        if self.source_states.is_empty() {
            if self.total_sources == 0 {
                return 0.0;
            }
            return (self.completed_sources as f32 / self.total_sources as f32).clamp(0.0, 1.0);
        }
        let sum: f32 = self
            .source_states
            .values()
            .map(|st| match st {
                SourceSearchStatus::Pending => 0.0,
                SourceSearchStatus::Running { completed, total } => {
                    (*completed as f32 / (*total).max(1) as f32).clamp(0.0, 0.99)
                }
                SourceSearchStatus::Done { .. }
                | SourceSearchStatus::Failed(_)
                | SourceSearchStatus::TimedOut => 1.0,
            })
            .sum();
        (sum / self.source_states.len() as f32).clamp(0.0, 1.0)
    }
}

fn song_identity_key(song: &SongInfo) -> (String, String, String) {
    let src = song.source.as_deref().unwrap_or("").trim().to_string();
    let id = song.identifier.as_deref().unwrap_or("").trim();
    if !id.is_empty() {
        (src, id.to_string(), String::new())
    } else {
        (
            src,
            song.song_name.as_deref().unwrap_or("").trim().to_string(),
            song.singers.as_deref().unwrap_or("").trim().to_string(),
        )
    }
}

pub struct SearchTab {
    pub songs: Vec<SongInfo>,
    pub checked: Vec<bool>,
    pub focused_index: Option<usize>,
    pub current_keyword: String,
    pub active_cover_id: Option<String>,
    pub cover_cache: CoverLruCache,
    pub cover_display: CoverDisplayState,
    pub progress: SearchProgressState,
    pub downloaded_keys: HashSet<String>,
    pub filter_text: String,
    pub sort: TableSortState,
    cover_textures: HashMap<String, egui::TextureHandle>,
    decode_tx: mpsc::Sender<DecodedCoverResult>,
    decode_rx: mpsc::Receiver<DecodedCoverResult>,
    pending_decodes: HashSet<String>,
    active_decode_workers: Arc<AtomicUsize>,
    decode_generation: u64,
    last_inspector_lrc_idx: Option<usize>,
}

impl Default for SearchTab {
    fn default() -> Self {
        Self::new()
    }
}

impl SearchTab {
    pub fn new() -> Self {
        let (decode_tx, decode_rx) = mpsc::channel();
        Self {
            songs: Vec::new(),
            checked: Vec::new(),
            focused_index: None,
            current_keyword: String::new(),
            active_cover_id: None,
            cover_cache: CoverLruCache::new(MAX_COVER_CACHE),
            cover_display: CoverDisplayState::Empty,
            progress: SearchProgressState::default(),
            downloaded_keys: HashSet::new(),
            filter_text: String::new(),
            sort: TableSortState::default(),
            cover_textures: HashMap::new(),
            decode_tx,
            decode_rx,
            pending_decodes: HashSet::new(),
            active_decode_workers: Arc::new(AtomicUsize::new(0)),
            decode_generation: 0,
            last_inspector_lrc_idx: None,
        }
    }

    pub fn begin_new_search(&mut self, search_id: &str, keyword: &str, sources: &[String]) {
        self.songs.clear();
        self.checked.clear();
        self.focused_index = None;
        self.current_keyword = keyword.to_string();
        self.active_cover_id = None;
        self.cover_cache.clear();
        self.cover_textures.clear();
        self.pending_decodes.clear();
        self.decode_generation = self.decode_generation.wrapping_add(1);
        self.cover_display = CoverDisplayState::Empty;
        self.progress.begin(search_id, keyword, sources);
    }

    pub fn append_source_results(&mut self, results: Vec<SongInfo>) {
        if results.is_empty() {
            return;
        }
        let added = results.len();
        self.songs.extend(results);
        self.checked.extend(std::iter::repeat_n(false, added));
    }

    pub fn reconcile_results(&mut self, results: Vec<SongInfo>, keyword: String) {
        let mut checked_map: HashMap<(String, String, String), VecDeque<bool>> = HashMap::new();
        for (idx, song) in self.songs.iter().enumerate() {
            let key = song_identity_key(song);
            let flag = self.checked.get(idx).copied().unwrap_or(false);
            checked_map.entry(key).or_default().push_back(flag);
        }

        let focused_key = self
            .focused_index
            .and_then(|idx| self.songs.get(idx))
            .map(song_identity_key);

        self.songs = results;
        self.current_keyword = keyword;
        self.checked = self
            .songs
            .iter()
            .map(|song| {
                let key = song_identity_key(song);
                checked_map
                    .get_mut(&key)
                    .and_then(VecDeque::pop_front)
                    .unwrap_or(false)
            })
            .collect();

        self.focused_index =
            focused_key.and_then(|fk| self.songs.iter().position(|s| song_identity_key(s) == fk));

        if self.focused_index.is_none() {
            self.active_cover_id = None;
            self.cover_display = CoverDisplayState::Empty;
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
        self.pending_decodes.clear();
        self.decode_generation = self.decode_generation.wrapping_add(1);
        self.cover_display = CoverDisplayState::Empty;
    }

    pub fn cover_identifier_for(_idx: usize, song: &SongInfo) -> String {
        let src = song.source.as_deref().unwrap_or("src");
        let base = song.identifier.as_deref().map(str::trim).unwrap_or("");
        if !base.is_empty() {
            format!("{src}:{base}")
        } else {
            let url = song.cover_url.as_deref().map(str::trim).unwrap_or("");
            format!("{src}:url:{url}")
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

    pub fn visible_indices(&self) -> Vec<usize> {
        compute_visible_track_indices(&self.songs, &self.filter_text, self.sort)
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

    pub fn enqueue_selected(
        &self,
        service: &ZusicAppService,
    ) -> Result<Vec<DownloadTask>, AppError> {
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
        self.pending_decodes.clear();
        self.decode_generation = self.decode_generation.wrapping_add(1);
        self.cover_display = CoverDisplayState::Empty;
    }

    pub fn has_pending_cover_decode(&self) -> bool {
        !self.pending_decodes.is_empty()
    }

    #[cfg(test)]
    pub fn has_decoded_texture(&self, identifier: &str) -> bool {
        self.cover_textures.contains_key(identifier)
    }

    pub fn schedule_cover_decode(
        &mut self,
        ctx: Option<&egui::Context>,
        identifier: &str,
        bytes: &[u8],
    ) {
        if self.cover_textures.contains_key(identifier) || self.pending_decodes.contains(identifier)
        {
            return;
        }
        if self.active_decode_workers.load(Ordering::Acquire) >= MAX_CONCURRENT_COVER_DECODES {
            return;
        }
        self.pending_decodes.insert(identifier.to_string());
        self.active_decode_workers.fetch_add(1, Ordering::AcqRel);

        let generation = self.decode_generation;
        let id_owned = identifier.to_string();
        let bytes_owned = bytes.to_vec();
        let tx = self.decode_tx.clone();
        let workers = Arc::clone(&self.active_decode_workers);
        let ctx_opt = ctx.cloned();

        std::thread::spawn(move || {
            let image = decode_cover_thumbnail(&bytes_owned);
            let _ = tx.send(DecodedCoverResult {
                generation,
                identifier: id_owned,
                image,
            });
            workers.fetch_sub(1, Ordering::AcqRel);
            if let Some(egui_ctx) = ctx_opt {
                egui_ctx.request_repaint();
            }
        });
    }

    pub fn poll_decoded_covers(&mut self, ctx: &egui::Context) {
        while let Ok(res) = self.decode_rx.try_recv() {
            if res.generation != self.decode_generation {
                continue;
            }
            self.pending_decodes.remove(&res.identifier);
            match res.image {
                Some(color_image) => {
                    if self.cover_cache.contains_key(&res.identifier) {
                        let handle = ctx.load_texture(
                            format!("cover_{}", res.identifier),
                            color_image,
                            egui::TextureOptions::LINEAR,
                        );
                        self.cover_textures.insert(res.identifier, handle);
                    }
                }
                None => {
                    self.cover_cache.remove(&res.identifier);
                    self.cover_textures.remove(&res.identifier);
                    if self.active_cover_id.as_deref() == Some(res.identifier.as_str()) {
                        self.cover_display = CoverDisplayState::Invalid;
                    }
                }
            }
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, service: &ZusicAppService) -> SearchTabAction {
        self.ui_with_player(ui, service, None)
    }

    pub fn ui_with_player(
        &mut self,
        ui: &mut egui::Ui,
        service: &ZusicAppService,
        player: Option<&PlayerBar>,
    ) -> SearchTabAction {
        self.poll_decoded_covers(ui.ctx());
        let mut action = SearchTabAction::None;
        let t = active_theme();
        let visible_indices = self.visible_indices();

        // Toolbar
        glass_toolbar_frame().show(ui, |ui| {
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
                    .focused_song()
                    .cloned()
                    .or_else(|| self.checked_songs().into_iter().next());
                let focused_is_playing = preview_target
                    .as_ref()
                    .is_some_and(|s| player.is_some_and(|p| p.is_song_playing(s)));
                let preview_btn_label = if focused_is_playing {
                    "⏸ 暂停试听"
                } else {
                    "▶ 试听"
                };
                if ui
                    .add_enabled(
                        preview_target.is_some(),
                        egui::Button::new(preview_btn_label),
                    )
                    .clicked()
                {
                    if focused_is_playing {
                        action = SearchTabAction::PreviewTogglePause;
                    } else if let Some(song) = preview_target {
                        action = SearchTabAction::PreviewPlay(song);
                    }
                }

                let has_focused = self.focused_song().is_some();
                let has_episodes = self
                    .focused_song()
                    .and_then(|s| s.episodes.as_ref())
                    .is_some_and(|eps| !eps.is_empty());

                if ui
                    .add_enabled(has_episodes, egui::Button::new("展开剧集..."))
                    .clicked()
                {
                    if let Some(song) = self.focused_song().cloned() {
                        action = SearchTabAction::OpenEpisodePicker(song);
                    }
                }

                if ui
                    .add_enabled(has_focused, egui::Button::new("详情..."))
                    .clicked()
                {
                    if let Some(song) = self.focused_song().cloned() {
                        action = SearchTabAction::OpenTrackDetail(song);
                    }
                }

                ui.separator();
                ui.add(
                    egui::TextEdit::singleline(&mut self.filter_text)
                        .hint_text("筛选歌名/歌手/格式...")
                        .desired_width(145.0),
                );
                if !self.filter_text.is_empty() && ui.small_button("×").clicked() {
                    self.filter_text.clear();
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let dl_btn =
                        egui::Button::new(egui::RichText::new("下载所选").color(t.accent_text))
                            .fill(t.accent);
                    if ui.add(dl_btn).clicked() {
                        match self.enqueue_selected(service) {
                            Ok(tasks) if !tasks.is_empty() => {
                                action = SearchTabAction::TasksEnqueued(tasks);
                            }
                            Ok(_) => {
                                action = SearchTabAction::Status(
                                    "请先勾选或选中需要下载的曲目。".to_string(),
                                );
                            }
                            Err(err) => {
                                action =
                                    SearchTabAction::Status(format!("加入下载队列失败: {err}"));
                            }
                        }
                    }

                    ui.add_space(8.0);
                    let count_text = if self.filter_text.trim().is_empty() {
                        format!(
                            "共 {} 条 | 已选 {}",
                            self.songs.len(),
                            self.selected_count()
                        )
                    } else {
                        format!(
                            "显示 {}/{} 条 | 已选 {}",
                            visible_indices.len(),
                            self.songs.len(),
                            self.selected_count()
                        )
                    };
                    ui.colored_label(t.text_secondary, count_text);
                });
            });
        });

        // Compact Search Progress Strip (visible during active search or after streaming search)
        if self.progress.active || !self.progress.source_states.is_empty() {
            ui.add_space(6.0);
            glass_toolbar_frame().show(ui, |ui| {
                let frac = self.progress.fraction();
                let bar_text = if self.progress.active {
                    format!(
                        "正在搜索 ({}/{} 音源完成 · 已找到 {} 首)",
                        self.progress.completed_sources,
                        self.progress.total_sources.max(1),
                        self.songs.len()
                    )
                } else {
                    format!(
                        "搜索完成 ({}/{} 音源 · 共 {} 首结果)",
                        self.progress.completed_sources,
                        self.progress.total_sources.max(1),
                        self.songs.len()
                    )
                };
                let bar_w = ui.available_width().max(180.0);
                glass_progress_bar(ui, frac, &bar_text, bar_w, 18.0);

                if !self.progress.source_states.is_empty() {
                    ui.add_space(5.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(6.0, 4.0);
                        for (sid, status) in &self.progress.source_states {
                            let src_name = source_display_name_zh(sid, sid);
                            let (badge_text, fg, bg) = match status {
                                SourceSearchStatus::Pending => {
                                    (format!("{src_name} 待命"), t.text_secondary, t.glass_subtle)
                                }
                                SourceSearchStatus::Running { completed, total } => {
                                    let txt = if *total > 0 {
                                        format!("{src_name} ⏳ {completed}/{total}")
                                    } else {
                                        format!("{src_name} ⏳")
                                    };
                                    (txt, t.accent, t.accent_soft)
                                }
                                SourceSearchStatus::Done { count, .. } => {
                                    (format!("{src_name} ✓ {count}"), t.success, t.success_soft)
                                }
                                SourceSearchStatus::Failed(_) => {
                                    (format!("{src_name} ✗"), t.danger, t.danger_soft)
                                }
                                SourceSearchStatus::TimedOut => {
                                    (format!("{src_name} ⏱"), t.warning, t.warning_soft)
                                }
                            };
                            glass_pill_badge(ui, &badge_text, fg, bg);
                        }
                    });
                }
            });
        }

        ui.add_space(6.0);

        // Main Split: Left 10-col table, Right Track Inspector
        let avail_w = ui.available_width();
        let inspector_w = 270.0_f32.min((avail_w * 0.30).max(220.0));
        let table_w = (avail_w - inspector_w - 12.0).max(320.0);
        let content_h = ui.available_height().max(200.0);

        let mut clicked_row: Option<usize> = None;
        let mut double_clicked_row: Option<usize> = None;
        let mut ctx_download_song: Option<SongInfo> = None;
        let mut ctx_preview_song: Option<SongInfo> = None;
        let mut ctx_toggle_pause = false;
        let mut ctx_detail_song: Option<SongInfo> = None;
        let mut ctx_episode_song: Option<SongInfo> = None;
        let mut ctx_copied_label: Option<String> = None;

        ui.horizontal_top(|ui| {
            // Left: 10-column TableBuilder
            ui.allocate_ui_with_layout(
                egui::vec2(table_w, content_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    glass_card_frame()
                        .inner_margin(egui::Margin::same(8))
                        .show(ui, |ui| {
                            ui.set_min_height(content_h - 16.0);
                            TableBuilder::new(ui)
                                .striped(true)
                                .resizable(true)
                                .sense(egui::Sense::click())
                                .max_scroll_height(content_h - 24.0)
                                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                                .column(Column::initial(34.0).at_least(28.0).clip(true)) // Pick
                                .column(Column::initial(32.0).at_least(26.0).clip(true)) // #
                                .column(
                                    Column::initial(150.0)
                                        .at_least(80.0)
                                        .resizable(true)
                                        .clip(true),
                                ) // Title
                                .column(
                                    Column::initial(96.0)
                                        .at_least(60.0)
                                        .resizable(true)
                                        .clip(true),
                                ) // Artists
                                .column(
                                    Column::initial(96.0)
                                        .at_least(60.0)
                                        .resizable(true)
                                        .clip(true),
                                ) // Album
                                .column(Column::initial(56.0).at_least(46.0).clip(true)) // Duration
                                .column(Column::initial(64.0).at_least(50.0).clip(true)) // Size
                                .column(Column::initial(48.0).at_least(40.0).clip(true)) // Format
                                .column(Column::initial(74.0).at_least(56.0).clip(true)) // Source
                                .column(Column::remainder().at_least(50.0).clip(true)) // Episodes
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
                                                        egui::Label::new(
                                                            egui::RichText::new(label).strong(),
                                                        )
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
                                        let is_focused = self.focused_index == Some(idx);
                                        row.set_selected(is_focused);

                                        let song = &self.songs[idx];
                                        let ep_info = song
                                            .episodes
                                            .as_ref()
                                            .filter(|e| !e.is_empty())
                                            .map(|e| format!("{} 集", e.len()))
                                            .unwrap_or_default();
                                        let ext_display = song
                                            .ext
                                            .as_deref()
                                            .map(|s| s.to_ascii_uppercase())
                                            .unwrap_or_else(|| {
                                                if song
                                                    .episodes
                                                    .as_ref()
                                                    .is_some_and(|e| !e.is_empty())
                                                {
                                                    "专辑/剧集".to_string()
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
                                            ui.label((visible_pos + 1).to_string());
                                        });
                                        row.col(|ui| {
                                            if player.is_some_and(|p| p.is_same_song(song)) {
                                                let note_color = if player
                                                    .is_some_and(|p| p.is_song_playing(song))
                                                {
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
                                                egui::Label::new(
                                                    song.song_name.as_deref().unwrap_or("未知"),
                                                )
                                                .truncate(),
                                            );
                                        });
                                        row.col(|ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    song.singers.as_deref().unwrap_or(""),
                                                )
                                                .truncate(),
                                            );
                                        });
                                        row.col(|ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    song.album.as_deref().unwrap_or(""),
                                                )
                                                .truncate(),
                                            );
                                        });
                                        row.col(|ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    song.duration.as_deref().unwrap_or("-:-:-"),
                                                )
                                                .truncate(),
                                            );
                                        });
                                        row.col(|ui| {
                                            ui.add(egui::Label::new(size_disp).truncate());
                                        });
                                        row.col(|ui| {
                                            ui.add(egui::Label::new(ext_display).truncate());
                                        });
                                        row.col(|ui| {
                                            ui.add(egui::Label::new(src_disp).truncate());
                                        });
                                        row.col(|ui| {
                                            ui.add(egui::Label::new(ep_info).truncate());
                                        });

                                        let resp = row.response();
                                        if resp.clicked() {
                                            clicked_row = Some(idx);
                                        }
                                        if resp.double_clicked() {
                                            double_clicked_row = Some(idx);
                                        }
                                        let row_song = song.clone();
                                        let row_playing =
                                            player.is_some_and(|p| p.is_song_playing(&row_song));
                                        let row_has_eps = row_song
                                            .episodes
                                            .as_ref()
                                            .is_some_and(|e| !e.is_empty());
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
                                            if row_has_eps && ui.button("📂 展开剧集...").clicked()
                                            {
                                                ctx_episode_song = Some(row_song.clone());
                                                ui.close_menu();
                                            }
                                            if ui.button("ℹ 查看详情...").clicked() {
                                                ctx_detail_song = Some(row_song.clone());
                                                ui.close_menu();
                                            }
                                        });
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
                    glass_card_frame()
                        .inner_margin(egui::Margin::same(10))
                        .show(ui, |ui| {
                            ui.set_min_height(content_h - 16.0);
                            ui.strong("曲目预览");
                            ui.separator();

                            // 180x180 cover box
                            ui.vertical_centered(|ui| {
                                egui::Frame::NONE
                                    .fill(t.glass_subtle)
                                    .stroke(egui::Stroke::new(1.0_f32, t.glass_border))
                                    .corner_radius(egui::CornerRadius::same(10))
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
                                        let loaded_id = match &self.cover_display {
                                            CoverDisplayState::Loaded { identifier, .. } => {
                                                Some(identifier.clone())
                                            }
                                            _ => None,
                                        };
                                        if let Some(identifier) = loaded_id {
                                            if let Some(tex) =
                                                self.cover_textures.get(&identifier).cloned()
                                            {
                                                ui.centered_and_justified(|ui| {
                                                    ui.add(egui::Image::new(&tex).max_size(
                                                        egui::vec2(
                                                            COVER_BOX_SIZE[0],
                                                            COVER_BOX_SIZE[1],
                                                        ),
                                                    ));
                                                });
                                            } else {
                                                let bytes_opt = match &self.cover_display {
                                                    CoverDisplayState::Loaded { bytes, .. } => {
                                                        Some(bytes.clone())
                                                    }
                                                    _ => None,
                                                };
                                                if let Some(bytes) = bytes_opt {
                                                    self.schedule_cover_decode(
                                                        Some(ui.ctx()),
                                                        &identifier,
                                                        &bytes,
                                                    );
                                                }
                                                ui.centered_and_justified(|ui| {
                                                    ui.colored_label(
                                                        t.text_secondary,
                                                        "封面解码中...",
                                                    );
                                                });
                                            }
                                        } else {
                                            match &self.cover_display {
                                                CoverDisplayState::Empty => {
                                                    ui.centered_and_justified(|ui| {
                                                        ui.colored_label(
                                                            t.text_secondary,
                                                            "暂无封面",
                                                        );
                                                    });
                                                }
                                                CoverDisplayState::Loading => {
                                                    ui.centered_and_justified(|ui| {
                                                        ui.colored_label(
                                                            t.text_secondary,
                                                            "封面加载中...",
                                                        );
                                                    });
                                                }
                                                CoverDisplayState::Invalid => {
                                                    ui.centered_and_justified(|ui| {
                                                        ui.colored_label(t.danger, "封面无效");
                                                    });
                                                }
                                                CoverDisplayState::Loaded { .. } => {}
                                            }
                                        }
                                    });
                            });

                            ui.add_space(6.0);
                            if let Some(song) = self.focused_song() {
                                ui.strong(song.song_name.as_deref().unwrap_or("未知歌曲"));
                                ui.colored_label(
                                    t.text_secondary,
                                    format!(
                                        "{} | {}",
                                        song.singers.as_deref().unwrap_or("未知歌手"),
                                        song.album.as_deref().unwrap_or("-")
                                    ),
                                );
                                let mut tech = vec![
                                    format!("ID: {}", song.identifier.as_deref().unwrap_or("-")),
                                    format!(
                                        "格式: {}",
                                        song.ext.as_deref().unwrap_or("-").to_ascii_uppercase()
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
                                ui.colored_label(t.text_secondary, tech.join(" | "));
                                ui.add_space(4.0);
                                let song_cloned = song.clone();
                                let is_this_playing =
                                    player.is_some_and(|p| p.is_song_playing(&song_cloned));
                                let is_this_paused = player.is_some_and(|p| {
                                    p.is_same_song(&song_cloned)
                                        && p.snapshot.status == PlaybackStatus::Paused
                                });
                                ui.horizontal(|ui| {
                                    let btn_text = if is_this_playing {
                                        "⏸ 暂停试听"
                                    } else if is_this_paused {
                                        "▶ 继续试听"
                                    } else {
                                        "▶ 试听此曲"
                                    };
                                    let btn = egui::Button::new(
                                        egui::RichText::new(btn_text).color(t.accent_text),
                                    )
                                    .fill(t.accent);
                                    if ui.add(btn).clicked() {
                                        if is_this_playing || is_this_paused {
                                            action = SearchTabAction::PreviewTogglePause;
                                        } else {
                                            action = SearchTabAction::PreviewPlay(song_cloned);
                                        }
                                    }
                                });
                            } else {
                                ui.strong("请选择一首曲目");
                            }

                            ui.add_space(6.0);
                            let focused_is_synced = self.focused_song().is_some_and(|s| {
                                player
                                    .is_some_and(|p| p.is_same_song(s) && !p.parsed_lrc.is_empty())
                            });
                            if focused_is_synced {
                                ui.colored_label(t.accent, "实时同步歌词（点击可跳转）");
                            } else {
                                ui.colored_label(t.text_secondary, "歌词预览");
                            }
                            let lyric_h = (ui.available_height() - 8.0).max(80.0);
                            if focused_is_synced {
                                if let Some(p) = player {
                                    let active_idx =
                                        active_lrc_index(&p.parsed_lrc, p.snapshot.position_ms);
                                    let auto_scroll = active_idx.is_some()
                                        && active_idx != self.last_inspector_lrc_idx;
                                    if auto_scroll {
                                        self.last_inspector_lrc_idx = active_idx;
                                    }
                                    let can_seek = p.snapshot.can_seek
                                        && matches!(
                                            p.snapshot.status,
                                            PlaybackStatus::Playing | PlaybackStatus::Paused
                                        );
                                    let raw_lrc = self
                                        .focused_song()
                                        .and_then(|s| s.lyric.as_deref())
                                        .unwrap_or("");
                                    if let Some(seek_ms) = render_synced_lrc_view(
                                        ui,
                                        "search_inspector_synced_lyrics",
                                        lyric_h,
                                        &p.parsed_lrc,
                                        raw_lrc,
                                        active_idx,
                                        auto_scroll,
                                        can_seek,
                                    ) {
                                        action = SearchTabAction::PreviewSeek(seek_ms);
                                    }
                                }
                            } else {
                                self.last_inspector_lrc_idx = None;
                                let mut lyric_str: &str = self
                                    .focused_song()
                                    .and_then(|s| s.lyric.as_deref())
                                    .filter(|s| !s.trim().is_empty())
                                    .unwrap_or("（暂无歌词）");
                                egui::ScrollArea::vertical()
                                    .id_salt("search_inspector_lyrics")
                                    .max_height(lyric_h)
                                    .show(ui, |ui| {
                                        ui.add(
                                            egui::TextEdit::multiline(&mut lyric_str)
                                                .desired_width(f32::INFINITY),
                                        );
                                    });
                            }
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
        if ctx_toggle_pause {
            action = SearchTabAction::PreviewTogglePause;
        } else if let Some(song) = ctx_preview_song {
            action = SearchTabAction::PreviewPlay(song);
        } else if let Some(song) = ctx_download_song {
            match service.enqueue_downloads(std::slice::from_ref(&song), &self.current_keyword) {
                Ok(tasks) if !tasks.is_empty() => action = SearchTabAction::TasksEnqueued(tasks),
                Ok(_) => {}
                Err(err) => action = SearchTabAction::Status(format!("加入下载队列失败: {err}")),
            }
        } else if let Some(song) = ctx_episode_song {
            action = SearchTabAction::OpenEpisodePicker(song);
        } else if let Some(song) = ctx_detail_song {
            action = SearchTabAction::OpenTrackDetail(song);
        } else if let Some(copied) = ctx_copied_label {
            action = SearchTabAction::Status(format!("已复制：{copied}"));
        }

        action
    }
}
