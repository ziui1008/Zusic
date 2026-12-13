//! Modern borderless Search Results view (LX Music / Apple Music inspired) with full-width
//! breathable track rows, hover action icons, double-click instant play, floating batch bar,
//! and bounded 64-entry cover LRU cache shared with the bottom player & immersive lyrics stage.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};

use egui::{pos2, vec2, Color32, CornerRadius, Rect, RichText, Sense, Stroke};
use zusic_app::ZusicAppService;
use zusic_core::{
    song_history_key, AppError, DownloadTask, LocalPlaylist, PlaybackStatus, SongInfo,
};

use crate::icons::{icon_button, icon_button_colored, paint_icon, Icon};
use crate::motion::{extract_cover_palette, paint_dancing_eq_bars};
use crate::player_bar::PlayerBar;
use crate::table_utils::{
    clean_album_display, compute_smart_ranked_indices, fixed_column_cell, format_song_copy_text,
    songs_fingerprint, TableSortState, TrackSortColumn,
};
use crate::theme::{
    active_theme, glass_elevated_frame, glass_pill_badge, micro_badge, source_display_name_zh,
    source_short_name_zh, thin_progress_bar,
};

pub const MAX_COVER_CACHE: usize = 64;
pub const COVER_BOX_SIZE: [f32; 2] = [240.0, 240.0];
const MAX_CONCURRENT_COVER_DECODES: usize = 2;

struct DecodedCoverResult {
    generation: u64,
    identifier: String,
    image: Option<egui::ColorImage>,
    palette: Option<(Color32, Color32)>,
}

fn decode_cover_thumbnail(bytes: &[u8]) -> Option<(egui::ColorImage, (Color32, Color32))> {
    let img = image::load_from_memory(bytes).ok()?;
    let thumb = img.thumbnail(320, 320).to_rgba8();
    let (w, h) = thumb.dimensions();
    let raw = thumb.as_raw();
    let palette = extract_cover_palette(raw, w, h);
    let color_img = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], raw);
    Some((color_img, palette))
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
    PlayNext(SongInfo),
    ToggleFavorite(SongInfo),
    AddToLocalPlaylist {
        playlist_id: String,
        song: SongInfo,
    },
    CrossSourceSearch(String),
    SearchHistoryClick(String),
    RemoveSearchHistory(String),
    ClearSearchHistory,
    RequestDownload {
        songs: Vec<SongInfo>,
        clear_selection: bool,
    },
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

#[derive(Debug, Default)]
struct SearchVisibleCache {
    songs_fp: u64,
    keyword: String,
    filter_text: String,
    source_filter: Option<String>,
    sort: TableSortState,
    indices: Vec<usize>,
    initialized: bool,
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
    pub source_filter: Option<String>,
    cover_textures: HashMap<String, egui::TextureHandle>,
    cover_palettes: HashMap<String, (Color32, Color32)>,
    requested_covers: HashSet<String>,
    decode_tx: mpsc::Sender<DecodedCoverResult>,
    decode_rx: mpsc::Receiver<DecodedCoverResult>,
    pending_decodes: HashSet<String>,
    active_decode_workers: Arc<AtomicUsize>,
    decode_generation: u64,
    last_clicked_visible_pos: Option<usize>,
    visible_cache: RefCell<SearchVisibleCache>,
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
            source_filter: None,
            cover_textures: HashMap::new(),
            cover_palettes: HashMap::new(),
            requested_covers: HashSet::new(),
            decode_tx,
            decode_rx,
            pending_decodes: HashSet::new(),
            active_decode_workers: Arc::new(AtomicUsize::new(0)),
            decode_generation: 0,
            last_clicked_visible_pos: None,
            visible_cache: RefCell::new(SearchVisibleCache::default()),
        }
    }

    pub fn begin_new_search(&mut self, search_id: &str, keyword: &str, sources: &[String]) {
        self.songs.clear();
        self.checked.clear();
        self.focused_index = None;
        self.source_filter = None;
        self.last_clicked_visible_pos = None;
        self.current_keyword = keyword.to_string();
        self.active_cover_id = None;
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
        self.source_filter = None;
        self.last_clicked_visible_pos = None;
        self.current_keyword = keyword;
        self.active_cover_id = None;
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

    /// Ensure cover art for a song (e.g. currently playing track) is fetched and decoded,
    /// returning the ready `TextureHandle` when available.
    pub fn ensure_cover_for_song(
        &mut self,
        ctx: &egui::Context,
        service: &ZusicAppService,
        song: &SongInfo,
    ) -> Option<&egui::TextureHandle> {
        let cover_url = song.cover_url.as_deref().map(str::trim).unwrap_or("");
        if cover_url.is_empty() || !cover_url.starts_with("http") {
            return None;
        }
        let cover_id = Self::cover_identifier_for(0, song);
        if self.cover_textures.contains_key(&cover_id) {
            return self.cover_textures.get(&cover_id);
        }
        if self.pending_decodes.contains(&cover_id) {
            return None;
        }
        if let Some(bytes) = self.cover_cache.get(&cover_id).map(|b| b.to_vec()) {
            self.schedule_cover_decode(Some(ctx), &cover_id, &bytes);
            return self.cover_textures.get(&cover_id);
        }
        if self.requested_covers.insert(cover_id.clone()) {
            service.start_cover_fetch(cover_id, cover_url.to_string(), Some(song.clone()));
        }
        None
    }

    pub fn cover_texture_for_song(&self, song: &SongInfo) -> Option<&egui::TextureHandle> {
        let cover_id = Self::cover_identifier_for(0, song);
        self.cover_textures.get(&cover_id)
    }

    pub fn cover_palette_for_song(&self, song: &SongInfo) -> Option<(Color32, Color32)> {
        let cover_id = Self::cover_identifier_for(0, song);
        self.cover_palettes.get(&cover_id).copied()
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
        self.requested_covers.insert(cover_id.clone());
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
                self.cover_palettes.remove(&evicted);
                self.requested_covers.remove(&evicted);
            }
        } else {
            // Allow future retries and prevent unbounded HashSet growth on failed cover fetches.
            self.requested_covers.remove(identifier);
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
        let songs_fp = songs_fingerprint(&self.songs);
        {
            let cache = self.visible_cache.borrow();
            if cache.initialized
                && cache.songs_fp == songs_fp
                && cache.keyword == self.current_keyword
                && cache.filter_text == self.filter_text
                && cache.source_filter == self.source_filter
                && cache.sort == self.sort
            {
                return cache.indices.clone();
            }
        }
        let base = compute_smart_ranked_indices(
            &self.songs,
            &self.current_keyword,
            &self.filter_text,
            self.sort,
        );
        let computed: Vec<usize> = match self.source_filter.as_deref() {
            Some(target) => base
                .into_iter()
                .filter(|&idx| {
                    self.songs.get(idx).and_then(|s| s.source.as_deref()) == Some(target)
                })
                .collect(),
            None => base,
        };
        let mut cache = self.visible_cache.borrow_mut();
        cache.songs_fp = songs_fp;
        cache.keyword.clone_from(&self.current_keyword);
        cache.filter_text.clone_from(&self.filter_text);
        cache.source_filter.clone_from(&self.source_filter);
        cache.sort = self.sort;
        cache.indices = computed.clone();
        cache.initialized = true;
        computed
    }

    pub fn visible_songs(&self) -> Vec<SongInfo> {
        self.visible_indices()
            .into_iter()
            .filter_map(|idx| self.songs.get(idx).cloned())
            .collect()
    }

    pub fn select_all(&mut self) {
        if self.filter_text.trim().is_empty() && self.source_filter.is_none() {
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
        if self.filter_text.trim().is_empty() && self.source_filter.is_none() {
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

    pub fn selected_songs(&self) -> Vec<SongInfo> {
        let mut chosen = self.checked_songs();
        if chosen.is_empty() {
            if let Some(focused) = self.focused_song() {
                chosen.push(focused.clone());
            }
        }
        chosen
    }

    pub fn enqueue_selected(
        &self,
        service: &ZusicAppService,
    ) -> Result<Vec<DownloadTask>, AppError> {
        let chosen = self.selected_songs();
        if chosen.is_empty() {
            return Ok(Vec::new());
        }
        service.enqueue_downloads(&chosen, &self.current_keyword)
    }

    pub fn release_resources(&mut self) {
        self.active_cover_id = None;
        self.cover_cache.clear();
        self.cover_textures.clear();
        self.cover_palettes.clear();
        self.requested_covers.clear();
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
            let decoded = decode_cover_thumbnail(&bytes_owned);
            let (image, palette) = match decoded {
                Some((img, pal)) => (Some(img), Some(pal)),
                None => (None, None),
            };
            let _ = tx.send(DecodedCoverResult {
                generation,
                identifier: id_owned,
                image,
                palette,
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
                        self.cover_textures.insert(res.identifier.clone(), handle);
                        if let Some(pal) = res.palette {
                            self.cover_palettes.insert(res.identifier, pal);
                        }
                    }
                }
                None => {
                    self.cover_cache.remove(&res.identifier);
                    self.cover_textures.remove(&res.identifier);
                    self.cover_palettes.remove(&res.identifier);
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
        let empty_favs = HashSet::new();
        self.ui_full(ui, service, player, &empty_favs, &[], &[])
    }

    #[allow(clippy::too_many_arguments)]
    pub fn ui_full(
        &mut self,
        ui: &mut egui::Ui,
        service: &ZusicAppService,
        player: Option<&PlayerBar>,
        favorite_keys: &HashSet<String>,
        local_playlists: &[LocalPlaylist],
        search_history: &[String],
    ) -> SearchTabAction {
        self.poll_decoded_covers(ui.ctx());
        let mut action = SearchTabAction::None;
        let t = active_theme();

        // Collect unique sources present in current results for LX-style source filter tabs
        let mut source_counts: Vec<(String, usize)> = Vec::new();
        for song in &self.songs {
            if let Some(sid) = song.source.as_deref() {
                if let Some(entry) = source_counts.iter_mut().find(|(k, _)| k == sid) {
                    entry.1 += 1;
                } else {
                    source_counts.push((sid.to_string(), 1));
                }
            }
        }
        if let Some(ref active_src) = self.source_filter {
            if !source_counts.iter().any(|(k, _)| k == active_src) {
                self.source_filter = None;
            }
        }

        let visible_indices = self.visible_indices();

        // 1. Clean Top Result Filter Bar (LX-style source underline tabs + inline result filter)
        if !self.songs.is_empty() || self.progress.active {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;

                // Source tabs: 全部 | 网易云 | QQ | ...
                render_source_tab_chip(
                    ui,
                    &format!("全部 {}", self.songs.len()),
                    self.source_filter.is_none(),
                    || {},
                    &mut self.source_filter,
                    None,
                );
                for (sid, cnt) in &source_counts {
                    let short = source_short_name_zh(sid, sid);
                    let selected = self.source_filter.as_deref() == Some(sid.as_str());
                    render_source_tab_chip(
                        ui,
                        &format!("{short} {cnt}"),
                        selected,
                        || {},
                        &mut self.source_filter,
                        Some(sid.clone()),
                    );
                }

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    // Compact result-list filter pill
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
                                        .hint_text("结果内筛选...")
                                        .desired_width(126.0),
                                );
                                if !self.filter_text.is_empty()
                                    && icon_button(ui, Icon::Close, 18.0, 10.0, false, "清除筛选")
                                        .clicked()
                                {
                                    self.filter_text.clear();
                                }
                            });
                        });

                    if !visible_indices.is_empty()
                        && ui
                            .add(
                                egui::Button::new(
                                    RichText::new("播放全部").size(12.0).color(t.accent),
                                )
                                .fill(t.accent_soft)
                                .corner_radius(CornerRadius::same(14)),
                            )
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                    {
                        if let Some(&first_idx) = visible_indices.first() {
                            if let Some(song) = self.songs.get(first_idx).cloned() {
                                action = SearchTabAction::PreviewPlay(song);
                            }
                        }
                    }

                    if !self.songs.is_empty() {
                        let is_smart = self.sort.column == TrackSortColumn::Default;
                        let sort_label = if is_smart {
                            "智能排序"
                        } else {
                            "恢复智能排序"
                        };
                        let sort_btn = egui::Button::new(
                            RichText::new(sort_label).size(11.5).color(if is_smart {
                                t.accent
                            } else {
                                t.text_secondary
                            }),
                        )
                        .fill(if is_smart { t.accent_soft } else { t.input_bg })
                        .corner_radius(CornerRadius::same(14));
                        let tip = "默认按关键词匹配度、平台热度、跨源共振与原版音质综合智能排序";
                        if ui
                            .add(sort_btn)
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(tip)
                            .clicked()
                            && !is_smart
                        {
                            self.sort = TableSortState::default();
                        }
                    }
                });
            });
            ui.add_space(6.0);
        }

        // 2. Streaming Search Progress Bar (sleek thin bar + compact source pills, only while searching)
        if self.progress.active {
            let frac = self.progress.fraction();
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!(
                        "正在搜索“{}” ({}/{})",
                        self.progress.keyword,
                        self.progress.completed_sources,
                        self.progress.total_sources
                    ))
                    .size(12.0)
                    .color(t.accent),
                );
                ui.add_space(6.0);
                thin_progress_bar(ui, frac, 140.0, 4.0, t.accent);
                ui.add_space(6.0);
                for (sid, st) in &self.progress.source_states {
                    let short = source_short_name_zh(sid, sid);
                    let (label, fg, bg) = match st {
                        SourceSearchStatus::Pending => {
                            (format!("{short} · 等待"), t.text_muted, t.input_bg)
                        }
                        SourceSearchStatus::Running { completed, total } if *total > 0 => (
                            format!("{short} {completed}/{total}"),
                            t.accent,
                            t.accent_soft,
                        ),
                        SourceSearchStatus::Running { .. } => {
                            (format!("{short} · 搜索中"), t.accent, t.accent_soft)
                        }
                        SourceSearchStatus::Done { count, .. } => {
                            (format!("{short} {count}"), t.success, t.success_soft)
                        }
                        SourceSearchStatus::Failed(_) => {
                            (format!("{short} 失败"), t.danger, t.danger_soft)
                        }
                        SourceSearchStatus::TimedOut => {
                            (format!("{short} 超时"), t.warning, t.warning_soft)
                        }
                    };
                    glass_pill_badge(ui, &label, fg, bg);
                }
            });
            ui.add_space(6.0);
        }

        // 3. Empty Welcome State with LX Music style Search History Pills
        if self.songs.is_empty() && !self.progress.active {
            let avail_h = ui.available_height().max(220.0);
            ui.vertical_centered(|ui| {
                ui.add_space((avail_h * 0.18).max(24.0));
                let (icon_rect, _) = ui.allocate_exact_size(vec2(52.0, 52.0), Sense::hover());
                ui.painter()
                    .rect_filled(icon_rect, CornerRadius::same(16), t.accent_soft);
                paint_icon(
                    ui.painter(),
                    Rect::from_center_size(icon_rect.center(), vec2(26.0, 26.0)),
                    Icon::MusicNote,
                    t.accent,
                );
                ui.add_space(14.0);
                ui.label(
                    RichText::new("发现你想听的音乐")
                        .size(18.0)
                        .strong()
                        .color(t.text_primary),
                );
                ui.add_space(6.0);
                ui.label(
                    RichText::new(
                        "在顶部搜索框输入歌名、歌手或专辑按回车 · 也支持直接粘贴歌单链接",
                    )
                    .size(12.5)
                    .color(t.text_secondary),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        "双击立即标准音质极速试听 · 悬停一键收藏/下载 · 右键支持「下一首播放」与「跨源换源」",
                    )
                    .size(11.5)
                    .color(t.text_muted),
                );

                if !search_history.is_empty() {
                    ui.add_space(24.0);
                    let hist_w = (ui.available_width() * 0.72).clamp(320.0, 620.0);
                    ui.allocate_ui(vec2(hist_w, 120.0), |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("最近搜索")
                                    .size(12.5)
                                    .strong()
                                    .color(t.text_secondary),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("清空历史")
                                                .size(11.5)
                                                .color(t.text_muted),
                                        )
                                        .fill(Color32::TRANSPARENT),
                                    )
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .clicked()
                                {
                                    action = SearchTabAction::ClearSearchHistory;
                                }
                            });
                        });
                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                            for term in search_history {
                                egui::Frame::NONE
                                    .fill(t.input_bg)
                                    .corner_radius(CornerRadius::same(14))
                                    .inner_margin(egui::Margin {
                                        left: 10,
                                        right: 6,
                                        top: 4,
                                        bottom: 4,
                                    })
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 4.0;
                                            if ui
                                                .add(
                                                    egui::Label::new(
                                                        RichText::new(term)
                                                            .size(12.0)
                                                            .color(t.text_primary),
                                                    )
                                                    .sense(Sense::click()),
                                                )
                                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                                .clicked()
                                            {
                                                action =
                                                    SearchTabAction::SearchHistoryClick(term.clone());
                                            }
                                            if icon_button(
                                                ui,
                                                Icon::Close,
                                                16.0,
                                                9.0,
                                                false,
                                                "移除此条历史",
                                            )
                                            .clicked()
                                            {
                                                action = SearchTabAction::RemoveSearchHistory(
                                                    term.clone(),
                                                );
                                            }
                                        });
                                    });
                            }
                        });
                    });
                }
            });
            return action;
        }

        // 4. Clean Borderless Full-Width Track List
        let selected_count = self.selected_count();
        let batch_bar_reserve = if selected_count > 0 { 52.0 } else { 0.0 };
        let list_h = (ui.available_height() - batch_bar_reserve).max(160.0);

        let mut clicked_row: Option<(usize, usize, bool, bool)> = None;
        let mut double_clicked_row: Option<usize> = None;
        let mut ctx_download_song: Option<SongInfo> = None;
        let mut ctx_preview_song: Option<SongInfo> = None;
        let mut ctx_toggle_pause = false;
        let mut ctx_play_next_song: Option<SongInfo> = None;
        let mut ctx_toggle_fav_song: Option<SongInfo> = None;
        let mut ctx_add_to_playlist: Option<(String, SongInfo)> = None;
        let mut ctx_cross_source_query: Option<String> = None;
        let mut ctx_detail_song: Option<SongInfo> = None;
        let mut ctx_episode_song: Option<SongInfo> = None;
        let mut ctx_copied_label: Option<String> = None;

        let total_w = ui.available_width().max(520.0);
        let col_idx_w = 46.0_f32;
        let col_artist_w = (total_w * 0.19).clamp(105.0, 200.0);
        let col_album_w = (total_w * 0.19).clamp(105.0, 210.0);
        let col_right_w = 166.0_f32;
        let col_title_w =
            (total_w - col_idx_w - col_artist_w - col_album_w - col_right_w - 24.0).max(175.0);

        // Minimal hairline header row (exact fixed-width aligned columns!)
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            fixed_column_cell(
                ui,
                col_idx_w,
                26.0,
                egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
                |ui| {
                    ui.label(RichText::new("#").size(11.5).color(t.text_muted));
                },
            );
            render_sort_header(
                ui,
                &mut self.sort,
                TrackSortColumn::Title,
                "歌曲",
                col_title_w,
            );
            render_sort_header(
                ui,
                &mut self.sort,
                TrackSortColumn::Artist,
                "歌手",
                col_artist_w,
            );
            render_sort_header(
                ui,
                &mut self.sort,
                TrackSortColumn::Album,
                "专辑",
                col_album_w,
            );
            render_sort_header(
                ui,
                &mut self.sort,
                TrackSortColumn::Duration,
                "时长",
                col_right_w,
            );
        });

        // Subtle hairline divider under header
        let (sep_rect, _) = ui.allocate_exact_size(vec2(total_w, 1.0), Sense::hover());
        ui.painter()
            .rect_filled(sep_rect, CornerRadius::ZERO, t.divider);
        ui.add_space(4.0);

        // Virtualized breathable 44px rows
        let row_h = 44.0_f32;
        let show_source_tag = self.source_filter.is_none();
        let spectrum = player.map(|p| p.snapshot.spectrum).unwrap_or([0.0; 16]);
        egui::ScrollArea::vertical()
            .id_salt("modern_search_track_list")
            .max_height((list_h - 32.0).max(120.0))
            .show_rows(ui, row_h, visible_indices.len(), |ui, row_range| {
                ui.set_width(ui.available_width());
                for visible_pos in row_range {
                    let idx = visible_indices[visible_pos];
                    let song = &self.songs[idx];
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
                    let has_eps = song.episodes.as_ref().is_some_and(|e| !e.is_empty());

                    ui.push_id(("search_row", idx), |ui| {
                        let (row_rect, row_resp) = ui
                            .allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
                        let pointer_in_row = ui.rect_contains_pointer(row_rect);
                        let show_actions = pointer_in_row || is_focused || is_same_playing;

                        if ui.is_rect_visible(row_rect) {
                            let bg = if is_same_playing {
                                t.accent_soft
                            } else if is_checked {
                                t.selected_bg
                            } else if pointer_in_row || is_focused {
                                t.row_hover
                            } else {
                                Color32::TRANSPARENT
                            };
                            if bg != Color32::TRANSPARENT {
                                ui.painter()
                                    .rect_filled(row_rect, CornerRadius::same(8), bg);
                            }

                            // Build row inner layout inside `row_rect`
                            let mut rui = ui.new_child(
                                egui::UiBuilder::new()
                                    .id_salt(("search_row_inner", idx))
                                    .max_rect(row_rect)
                                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
                            );
                            rui.spacing_mut().item_spacing.x = 0.0;

                            // Col 1: Index / Checkbox / Playing MusicNote
                            fixed_column_cell(
                                &mut rui,
                                col_idx_w,
                                row_h,
                                egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
                                |ui| {
                                    if is_checked || pointer_in_row || selected_count > 0 {
                                        if let Some(flag) = self.checked.get_mut(idx) {
                                            let cb_resp = paint_modern_checkbox(ui, *flag);
                                            if cb_resp.clicked() {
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

                            // Col 2: Title + crisp micro tags (FLAC /已下载 / 源 / 剧集)
                            fixed_column_cell(
                                &mut rui,
                                col_title_w,
                                row_h,
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.add_space(6.0);
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    let title_str = song.song_name.as_deref().unwrap_or("未知歌曲");
                                    let title_color = if is_same_playing {
                                        t.accent
                                    } else {
                                        t.text_primary
                                    };
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(title_str)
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
                                        if upper == "FLAC" || upper == "WAV" {
                                            micro_badge(ui, &upper, t.accent, t.accent_soft);
                                        } else {
                                            micro_badge(ui, &upper, t.text_muted, t.input_bg);
                                        }
                                    }
                                    if is_dl {
                                        micro_badge(ui, "已下载", t.success, t.success_soft);
                                    }
                                    if has_eps {
                                        let n = song.episodes.as_ref().map_or(0, Vec::len);
                                        micro_badge(
                                            ui,
                                            &format!("{n}集"),
                                            t.warning,
                                            t.warning_soft,
                                        );
                                    }
                                    if show_source_tag {
                                        if let Some(sid) = song.source.as_deref() {
                                            let short = source_short_name_zh(sid, sid);
                                            micro_badge(ui, short, t.text_secondary, t.input_bg);
                                        }
                                    }
                                },
                            );

                            // Col 3: Artist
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

                            // Col 4: Album (clean `"NULL"` placeholders to `"—"`)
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

                            // Col 5: Hover Action Icons OR clean duration timestamp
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
                                            if has_eps {
                                                "展开剧集 / 详情"
                                            } else {
                                                "查看曲目详情"
                                            },
                                        )
                                        .clicked()
                                        {
                                            if has_eps {
                                                ctx_episode_song = Some(song.clone());
                                            } else {
                                                ctx_detail_song = Some(song.clone());
                                            }
                                        }

                                        if icon_button(
                                            ui,
                                            Icon::Download,
                                            26.0,
                                            13.5,
                                            false,
                                            "立即下载此曲",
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

                                        let play_icon = if is_playing_now {
                                            Icon::Pause
                                        } else {
                                            Icon::Play
                                        };
                                        let play_tip = if is_playing_now {
                                            "暂停试听"
                                        } else if is_paused_now {
                                            "继续试听"
                                        } else {
                                            "立即试听 (320k)"
                                        };
                                        if icon_button(
                                            ui,
                                            play_icon,
                                            26.0,
                                            13.0,
                                            is_playing_now,
                                            play_tip,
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
                                                "已收藏到我喜欢的音乐",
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
                            let mods = ui.input(|i| i.modifiers);
                            clicked_row =
                                Some((visible_pos, idx, mods.ctrl || mods.command, mods.shift));
                        }
                        if row_resp.double_clicked() {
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
                            if has_eps && ui.button("展开剧集...").clicked() {
                                ctx_episode_song = Some(row_song.clone());
                                ui.close_menu();
                            }
                            if ui.button("查看详情...").clicked() {
                                ctx_detail_song = Some(row_song.clone());
                                ui.close_menu();
                            }
                        });
                    });
                }
            });

        // 5. Floating Batch Action Pill (only visible when >=1 tracks are checked!)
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
                            let dl_btn = egui::Button::new(
                                RichText::new(format!("批量下载 ({selected_count})"))
                                    .strong()
                                    .color(t.accent_text),
                            )
                            .fill(t.accent)
                            .corner_radius(CornerRadius::same(8));
                            if ui
                                .add(dl_btn)
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                            {
                                let chosen = self.selected_songs();
                                if !chosen.is_empty() {
                                    action = SearchTabAction::RequestDownload {
                                        songs: chosen,
                                        clear_selection: true,
                                    };
                                }
                            }
                        });
                    });
                });
        }

        // Handle deferred row clicks & context actions
        if let Some((vis_pos, idx, ctrl, shift)) = clicked_row {
            if shift {
                if let Some(anchor) = self.last_clicked_visible_pos {
                    let (lo, hi) = if anchor <= vis_pos {
                        (anchor, vis_pos)
                    } else {
                        (vis_pos, anchor)
                    };
                    for pos in lo..=hi {
                        if let Some(&target_idx) = visible_indices.get(pos) {
                            if let Some(flag) = self.checked.get_mut(target_idx) {
                                *flag = true;
                            }
                        }
                    }
                }
            } else if ctrl {
                self.toggle_row(idx);
            }
            self.last_clicked_visible_pos = Some(vis_pos);
            self.select_row(idx, service);
        }

        if let Some(idx) = double_clicked_row {
            self.select_row(idx, service);
            if let Some(song) = self.songs.get(idx).cloned() {
                if song.episodes.as_ref().is_some_and(|e| !e.is_empty()) {
                    action = SearchTabAction::OpenEpisodePicker(song);
                } else if player.is_some_and(|p| {
                    p.is_same_song(&song)
                        && matches!(
                            p.snapshot.status,
                            PlaybackStatus::Playing | PlaybackStatus::Paused
                        )
                }) {
                    action = SearchTabAction::PreviewTogglePause;
                } else {
                    action = SearchTabAction::PreviewPlay(song);
                }
            }
        }

        if ctx_toggle_pause {
            action = SearchTabAction::PreviewTogglePause;
        } else if let Some(song) = ctx_preview_song {
            action = SearchTabAction::PreviewPlay(song);
        } else if let Some(song) = ctx_play_next_song {
            action = SearchTabAction::PlayNext(song);
        } else if let Some(song) = ctx_toggle_fav_song {
            action = SearchTabAction::ToggleFavorite(song);
        } else if let Some((playlist_id, song)) = ctx_add_to_playlist {
            action = SearchTabAction::AddToLocalPlaylist { playlist_id, song };
        } else if let Some(query) = ctx_cross_source_query {
            action = SearchTabAction::CrossSourceSearch(query);
        } else if let Some(song) = ctx_download_song {
            action = SearchTabAction::RequestDownload {
                songs: vec![song],
                clear_selection: false,
            };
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

fn render_source_tab_chip(
    ui: &mut egui::Ui,
    label: &str,
    selected: bool,
    _noop: impl FnOnce(),
    filter_slot: &mut Option<String>,
    target: Option<String>,
) {
    let t = active_theme();
    let text = if selected {
        RichText::new(label).size(12.5).strong().color(t.accent)
    } else {
        RichText::new(label).size(12.5).color(t.text_secondary)
    };
    let resp = ui
        .add(
            egui::Button::new(text)
                .fill(if selected {
                    t.accent_soft
                } else {
                    Color32::TRANSPARENT
                })
                .corner_radius(CornerRadius::same(14)),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if selected {
        let r = resp.rect;
        let underline = Rect::from_min_max(
            pos2(r.left() + 8.0, r.bottom() - 2.0),
            pos2(r.right() - 8.0, r.bottom()),
        );
        ui.painter()
            .rect_filled(underline, CornerRadius::same(1), t.accent);
    }
    if resp.clicked() {
        *filter_slot = target;
    }
}

fn render_sort_header(
    ui: &mut egui::Ui,
    sort: &mut TableSortState,
    col: TrackSortColumn,
    title: &str,
    width: f32,
) {
    let t = active_theme();
    let label = sort.header_label(col, title);
    let layout = if col == TrackSortColumn::Duration {
        egui::Layout::right_to_left(egui::Align::Center)
    } else {
        egui::Layout::left_to_right(egui::Align::Center)
    };
    fixed_column_cell(ui, width, 26.0, layout, |ui| {
        if col == TrackSortColumn::Duration {
            ui.add_space(8.0);
        } else {
            ui.add_space(6.0);
        }
        let active = sort.column == col;
        let resp = ui
            .add(
                egui::Label::new(RichText::new(label).size(11.5).color(if active {
                    t.accent
                } else {
                    t.text_muted
                }))
                .sense(Sense::click()),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("点击切换排序");
        if resp.clicked() {
            sort.toggle(col);
        }
    });
}

/// Crisp minimalist rounded checkbox painted directly for clean alignment inside 44px rows.
pub(crate) fn paint_modern_checkbox(ui: &mut egui::Ui, checked: bool) -> egui::Response {
    let t = active_theme();
    let (rect, resp) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let cr = CornerRadius::same(4);
        let painter = ui.painter();
        if checked {
            painter.rect_filled(rect, cr, t.accent);
            paint_icon(
                painter,
                Rect::from_center_size(rect.center(), vec2(11.0, 11.0)),
                Icon::Check,
                t.accent_text,
            );
        } else {
            let stroke_col = if resp.hovered() {
                t.accent
            } else {
                t.text_muted
            };
            painter.rect_stroke(
                rect,
                cr,
                Stroke::new(1.3_f32, stroke_col),
                egui::StrokeKind::Inside,
            );
        }
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}
