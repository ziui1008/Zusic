//! Persistent unified bottom player bar (LX Music / Apple Music inspired) with playback queue,
//! play-next insertion, smooth hover animations, real-time 16-band audio spectrum, cover-tinted
//! ambient glow, damped smooth lyrics scrolling, and desktop lyrics controls.

use egui::{pos2, vec2, Color32, CornerRadius, Rect, RichText, Sense, Stroke};
use zusic_app::ZusicAppService;
use zusic_core::{
    active_lrc_index, format_duration_ms, has_bilingual_translations, now_epoch_seconds,
    parse_bilingual_lrc, song_history_key, LocalTrackEntry, LrcLine, PlaybackSession,
    PlaybackSnapshot, PlaybackStatus, SongInfo, MAX_SESSION_QUEUE_TRACKS,
};

use crate::desktop_lyrics::DesktopLyricsState;

use crate::icons::{circle_play_button, icon_button, icon_button_colored, paint_icon, Icon};
use crate::motion::{
    ease_out_cubic, lerp_color, lerp_f32, paint_ambient_cover_backdrop, paint_dancing_eq_bars,
    paint_spectrum_visualizer, paint_vertical_edge_fade, with_alpha, SmoothValue, UiMotionState,
};
use crate::theme::{
    active_theme, active_theme_mode, glass_elevated_frame, micro_badge, source_short_name_zh,
};

/// Playback queue ordering mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlayMode {
    #[default]
    ListLoop,
    SingleLoop,
    Shuffle,
}

impl PlayMode {
    pub fn next(self) -> Self {
        match self {
            Self::ListLoop => Self::SingleLoop,
            Self::SingleLoop => Self::Shuffle,
            Self::Shuffle => Self::ListLoop,
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::ListLoop => "列表循环",
            Self::SingleLoop => "单曲循环",
            Self::Shuffle => "随机播放",
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Self::ListLoop => Icon::RepeatAll,
            Self::SingleLoop => Icon::RepeatOne,
            Self::Shuffle => Icon::Shuffle,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ListLoop => "list_loop",
            Self::SingleLoop => "single_loop",
            Self::Shuffle => "shuffle",
        }
    }

    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "single_loop" | "single" => Self::SingleLoop,
            "shuffle" | "random" => Self::Shuffle,
            _ => Self::ListLoop,
        }
    }
}

/// High-level actions emitted by the player bar or immersive view back to `GuiApp`.
#[derive(Debug, Clone)]
pub enum PlayerBarAction {
    None,
    PlaySong(SongInfo),
    DownloadSong(SongInfo),
    OpenTrackDetail(SongInfo),
    ToggleFavorite(SongInfo),
    ToggleDesktopLyrics,
    UnlockDesktopLyrics,
    Status(String),
}

/// Stateful UI controller for the persistent bottom player bar, queue, and immersive lyrics stage.
pub struct PlayerBar {
    pub snapshot: PlaybackSnapshot,
    pub parsed_lrc: Vec<LrcLine>,
    cached_song_key: Option<String>,
    cached_lyric_len: usize,
    cached_trans_len: usize,
    pub show_bilingual_lyrics: bool,
    pub lyrics_panel_open: bool,
    pub queue_popup_open: bool,
    queue_btn_rect: Option<Rect>,
    queue_opened_this_frame: bool,
    pub play_mode: PlayMode,
    pub queue: Vec<SongInfo>,
    pub queue_index: Option<usize>,
    pub lyrics_offset_ms: i64,
    pub lyrics_font_size: f32,
    last_scrolled_lrc_idx: Option<usize>,
    manual_scroll_until_s: f64,
    lyrics_scroll_smooth: SmoothValue,
    lyrics_scroll_initialized: bool,
    dragging_seek_ms: Option<u64>,
    previous_status: PlaybackStatus,
    user_stopped: bool,
    pending_auto_advance: bool,
    pub pending_resume_position_ms: Option<u64>,
    pub consecutive_play_errors: u32,
    pending_error_skip: bool,
    pub shuffle_counter: u64,
}

impl Default for PlayerBar {
    fn default() -> Self {
        Self {
            snapshot: PlaybackSnapshot::default(),
            parsed_lrc: Vec::new(),
            cached_song_key: None,
            cached_lyric_len: 0,
            cached_trans_len: 0,
            show_bilingual_lyrics: true,
            lyrics_panel_open: false,
            queue_popup_open: false,
            queue_btn_rect: None,
            queue_opened_this_frame: false,
            play_mode: PlayMode::ListLoop,
            queue: Vec::new(),
            queue_index: None,
            lyrics_offset_ms: 0,
            lyrics_font_size: 15.0,
            last_scrolled_lrc_idx: None,
            manual_scroll_until_s: 0.0,
            lyrics_scroll_smooth: SmoothValue::new(0.0, 10.0).with_epsilon(0.5),
            lyrics_scroll_initialized: false,
            dragging_seek_ms: None,
            previous_status: PlaybackStatus::Idle,
            user_stopped: false,
            pending_auto_advance: false,
            pending_resume_position_ms: None,
            consecutive_play_errors: 0,
            pending_error_skip: false,
            shuffle_counter: 0,
        }
    }
}

impl PlayerBar {
    pub fn new() -> Self {
        Self::default()
    }

    /// Restore queue, play mode, audio volume/mute, and last displayed track position from
    /// sanitized `session.json` without auto-starting audio playback on launch.
    pub fn restore_from_session(&mut self, session: &PlaybackSession, service: &ZusicAppService) {
        let norm = session.clone().normalized();
        self.play_mode = PlayMode::from_str_lossy(&norm.play_mode);
        self.lyrics_offset_ms = norm.lyrics_offset_ms;
        self.lyrics_font_size = norm.lyrics_font_size;
        self.queue = norm
            .queue
            .iter()
            .map(LocalTrackEntry::to_song_info)
            .collect();
        self.queue_index = norm.queue_index;

        let mut snap = service.playback_snapshot();
        if (snap.volume - norm.volume).abs() > 0.005 {
            snap = service.preview_set_volume(norm.volume);
        }
        if norm.muted != snap.muted {
            snap = service.preview_toggle_mute();
        }

        if let Some(song) = self
            .queue_index
            .and_then(|idx| self.queue.get(idx))
            .cloned()
        {
            let dur_ms = song.duration_s.filter(|&d| d > 0).map(|d| d * 1000);
            let pos_ms = match dur_ms {
                Some(d) if d > 0 => norm.position_ms.min(d.saturating_sub(500)),
                _ => norm.position_ms,
            };
            snap.status = PlaybackStatus::Idle;
            snap.song = Some(song);
            snap.position_ms = pos_ms;
            snap.duration_ms = dur_ms;
            snap.can_seek = false;
            snap.ended_naturally = false;
            self.pending_resume_position_ms = (pos_ms >= 2_000).then_some(pos_ms);
        } else {
            self.pending_resume_position_ms = None;
        }
        self.snapshot = snap;
        self.previous_status = self.snapshot.status;
    }

    /// Export sanitized playback session state (zero signed URLs, cookies, or `raw_data`).
    pub fn export_session(&self, desktop_lyrics: &DesktopLyricsState) -> PlaybackSession {
        let now = now_epoch_seconds();
        let queue: Vec<LocalTrackEntry> = self
            .queue
            .iter()
            .take(MAX_SESSION_QUEUE_TRACKS)
            .map(|s| LocalTrackEntry::from_song(s, now))
            .collect();
        let queue_index = self.queue_index.filter(|&i| i < queue.len());
        let position_ms = match self.snapshot.status {
            PlaybackStatus::Playing | PlaybackStatus::Paused => self.snapshot.position_ms,
            _ => self
                .pending_resume_position_ms
                .unwrap_or(self.snapshot.position_ms),
        };
        PlaybackSession {
            queue,
            queue_index,
            position_ms,
            volume: self.snapshot.volume,
            muted: self.snapshot.muted,
            play_mode: self.play_mode.as_str().to_string(),
            lyrics_offset_ms: self.lyrics_offset_ms,
            lyrics_font_size: self.lyrics_font_size,
            desktop_lyrics: desktop_lyrics.to_session(),
        }
        .normalized()
    }

    /// Consume the saved resume timestamp if `song` matches the restored track; clear otherwise.
    pub fn take_pending_resume_position_ms(&mut self, song: &SongInfo) -> Option<u64> {
        let pos = self.pending_resume_position_ms.take()?;
        if self.is_same_song(song) && pos >= 2_000 {
            Some(pos)
        } else {
            None
        }
    }

    pub fn reset_consecutive_play_errors(&mut self) {
        self.consecutive_play_errors = 0;
        self.pending_error_skip = false;
    }

    /// Consume a pending playback-error auto-skip signal with a consecutive-failure circuit breaker.
    /// Returns `None` if no new error occurred, `Some(true)` to auto-skip to next track,
    /// or `Some(false)` when the consecutive failure limit was reached (circuit tripped).
    pub fn take_pending_error_skip(&mut self, max_consecutive: u32) -> Option<bool> {
        if !self.pending_error_skip {
            return None;
        }
        self.pending_error_skip = false;
        let cap = max_consecutive.max(1);
        if self.queue.len() > 1 && self.consecutive_play_errors <= cap {
            Some(true)
        } else {
            Some(false)
        }
    }

    /// Update the active playback queue and record the current playing index.
    pub fn set_queue(&mut self, songs: Vec<SongInfo>, current_index: usize) {
        if songs.is_empty() {
            self.queue.clear();
            self.queue_index = None;
            return;
        }
        self.queue = songs;
        self.queue_index = Some(current_index.min(self.queue.len() - 1));
    }

    /// Ensure the currently playing song exists in the queue and align `queue_index`.
    pub fn ensure_song_in_queue(&mut self, song: &SongInfo) {
        if let Some(pos) = self.queue.iter().position(|s| songs_match(s, song)) {
            self.queue_index = Some(pos);
        } else {
            self.queue.push(song.clone());
            self.queue_index = Some(self.queue.len() - 1);
        }
    }

    /// LX Music style "稍后播放 / 下一首播放": insert `song` directly after the currently
    /// playing track (moving it if already elsewhere in the queue).
    pub fn insert_play_next(&mut self, song: SongInfo) {
        if self.queue.is_empty() {
            self.queue.push(song);
            self.queue_index = Some(0);
            return;
        }
        let mut cur = self.queue_index.unwrap_or(0).min(self.queue.len() - 1);
        if let Some(existing) = self.queue.iter().position(|s| songs_match(s, &song)) {
            if existing == cur {
                return;
            }
            self.queue.remove(existing);
            if existing < cur {
                cur = cur.saturating_sub(1);
                self.queue_index = Some(cur);
            }
        }
        let insert_pos = (cur + 1).min(self.queue.len());
        self.queue.insert(insert_pos, song);
    }

    /// Remove a single track at `idx` from the playback queue while preserving `queue_index`.
    pub fn remove_from_queue(&mut self, idx: usize) {
        if idx >= self.queue.len() {
            return;
        }
        self.queue.remove(idx);
        if self.queue.is_empty() {
            self.queue_index = None;
            return;
        }
        if let Some(cur) = self.queue_index {
            if idx < cur {
                self.queue_index = Some(cur - 1);
            } else if cur >= self.queue.len() {
                self.queue_index = Some(self.queue.len() - 1);
            }
        }
    }

    pub fn cycle_play_mode(&mut self) {
        self.play_mode = self.play_mode.next();
    }

    pub fn mark_user_stopped(&mut self) {
        self.user_stopped = true;
    }

    pub fn is_lyrics_scroll_animating(&self) -> bool {
        self.lyrics_scroll_smooth.is_moving()
    }

    pub fn next_song(&mut self, manual: bool) -> Option<SongInfo> {
        if self.queue.is_empty() {
            return self.snapshot.song.clone();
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
        self.queue.get(next_idx).cloned()
    }

    pub fn prev_song(&mut self) -> Option<SongInfo> {
        if self.queue.is_empty() {
            return self.snapshot.song.clone();
        }
        let len = self.queue.len();
        let cur = self.queue_index.unwrap_or(0).min(len - 1);
        let prev_idx = if cur == 0 { len - 1 } else { cur - 1 };
        self.queue_index = Some(prev_idx);
        self.queue.get(prev_idx).cloned()
    }

    /// Synchronize snapshot from `ZusicAppService`. Returns `true` when the active track finished
    /// naturally (so the host can auto-advance according to `play_mode`).
    pub fn sync_snapshot(&mut self, snapshot: PlaybackSnapshot) -> bool {
        let next_key = snapshot.song.as_ref().and_then(song_history_key);
        let next_lyric_len = snapshot
            .song
            .as_ref()
            .and_then(|s| s.lyric.as_deref())
            .map(str::len)
            .unwrap_or(0);
        let next_trans_len = snapshot
            .song
            .as_ref()
            .and_then(|s| s.lyric_translation.as_deref())
            .map(str::len)
            .unwrap_or(0);

        if next_key != self.cached_song_key
            || next_lyric_len != self.cached_lyric_len
            || next_trans_len != self.cached_trans_len
        {
            self.parsed_lrc = snapshot
                .song
                .as_ref()
                .and_then(|s| {
                    s.lyric
                        .as_deref()
                        .map(|raw| parse_bilingual_lrc(raw, s.lyric_translation.as_deref()))
                })
                .unwrap_or_default();
            self.cached_song_key = next_key;
            self.cached_lyric_len = next_lyric_len;
            self.cached_trans_len = next_trans_len;
            self.last_scrolled_lrc_idx = None;
            self.lyrics_scroll_initialized = false;
            self.lyrics_offset_ms = 0;
            self.manual_scroll_until_s = 0.0;
            self.dragging_seek_ms = None;
        }

        if !snapshot.can_seek
            || !matches!(
                snapshot.status,
                PlaybackStatus::Playing | PlaybackStatus::Paused
            )
        {
            self.dragging_seek_ms = None;
        }

        let became_naturally_ended = snapshot.ended_naturally
            && (!self.snapshot.ended_naturally || self.previous_status == PlaybackStatus::Playing);
        let natural_finish = became_naturally_ended
            && snapshot.status == PlaybackStatus::Idle
            && snapshot.song.is_some()
            && !self.user_stopped;

        if natural_finish {
            self.pending_auto_advance = true;
        }
        let became_error = snapshot.status == PlaybackStatus::Error
            && self.previous_status != PlaybackStatus::Error
            && !self.user_stopped;
        if became_error {
            self.consecutive_play_errors = self.consecutive_play_errors.saturating_add(1);
            self.pending_error_skip = true;
        }
        if snapshot.status == PlaybackStatus::Playing {
            self.consecutive_play_errors = 0;
            self.pending_error_skip = false;
            self.user_stopped = false;
            self.pending_auto_advance = false;
        } else if snapshot.status == PlaybackStatus::Loading {
            self.user_stopped = false;
            self.pending_auto_advance = false;
            self.pending_error_skip = false;
        }
        self.previous_status = snapshot.status;
        self.snapshot = snapshot;
        natural_finish
    }

    pub fn take_pending_auto_advance(&mut self) -> bool {
        std::mem::take(&mut self.pending_auto_advance)
    }

    pub fn is_active(&self) -> bool {
        self.snapshot.status.is_active()
    }

    pub fn is_playing(&self) -> bool {
        self.snapshot.status == PlaybackStatus::Playing
    }

    pub fn is_loading(&self) -> bool {
        self.snapshot.status == PlaybackStatus::Loading
    }

    pub fn is_same_song(&self, song: &SongInfo) -> bool {
        let Some(ref cur) = self.snapshot.song else {
            return false;
        };
        songs_match(cur, song)
    }

    pub fn is_song_playing(&self, song: &SongInfo) -> bool {
        self.snapshot.status == PlaybackStatus::Playing && self.is_same_song(song)
    }

    pub fn effective_lyric_pos_ms(&self) -> u64 {
        let base = self.snapshot.position_ms as i64 + self.lyrics_offset_ms;
        base.max(0) as u64
    }

    pub fn active_lrc_line(&self) -> Option<(usize, &LrcLine)> {
        let idx = active_lrc_index(&self.parsed_lrc, self.effective_lyric_pos_ms())?;
        self.parsed_lrc.get(idx).map(|line| (idx, line))
    }

    pub fn next_lrc_line(&self) -> Option<&LrcLine> {
        let idx = active_lrc_index(&self.parsed_lrc, self.effective_lyric_pos_ms())?;
        self.parsed_lrc.get(idx + 1)
    }

    /// Compatibility wrapper without cover texture (used by existing headless tests).
    pub fn show_bottom_bar(&mut self, ctx: &egui::Context, service: &ZusicAppService) {
        let mut motion = UiMotionState::new();
        let _ =
            self.show_unified_bar_with_state(ctx, service, None, &mut motion, false, false, false);
    }

    /// Compatibility wrapper preserving original 3-argument signature.
    pub fn show_unified_bar(
        &mut self,
        ctx: &egui::Context,
        service: &ZusicAppService,
        cover_texture: Option<&egui::TextureHandle>,
    ) -> PlayerBarAction {
        let mut motion = UiMotionState::new();
        self.show_unified_bar_with_state(
            ctx,
            service,
            cover_texture,
            &mut motion,
            false,
            false,
            false,
        )
    }

    /// Full-featured unified bottom player bar with smooth hover animations, heart favorite toggle,
    /// desktop lyrics controls, and animated slide-up Play Queue drawer.
    #[allow(clippy::too_many_arguments)]
    pub fn show_unified_bar_with_state(
        &mut self,
        ctx: &egui::Context,
        service: &ZusicAppService,
        cover_texture: Option<&egui::TextureHandle>,
        motion: &mut UiMotionState,
        is_current_favorite: bool,
        desktop_lyrics_open: bool,
        desktop_lyrics_locked: bool,
    ) -> PlayerBarAction {
        let mut action = PlayerBarAction::None;
        let t = active_theme();
        let song_opt = self.snapshot.song.clone();
        let status = self.snapshot.status;
        let duration_ms = self
            .snapshot
            .duration_ms
            .or_else(|| {
                song_opt
                    .as_ref()
                    .and_then(|s| s.duration_s)
                    .filter(|&d| d > 0)
                    .map(|d| d * 1000)
            })
            .unwrap_or(0);
        let displayed_pos_ms = self.dragging_seek_ms.unwrap_or(self.snapshot.position_ms);
        let can_seek = self.snapshot.can_seek
            && duration_ms > 0
            && matches!(status, PlaybackStatus::Playing | PlaybackStatus::Paused);
        let progress_frac = if duration_ms > 0 {
            (displayed_pos_ms as f32 / duration_ms as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };

        egui::TopBottomPanel::bottom("mini_player_panel")
            .exact_height(74.0)
            .frame(egui::Frame::NONE.fill(t.player_bg))
            .show(ctx, |ui| {
                // 1. Full-width ultra-sleek animated top-edge interactive seek scrubber
                let full_w = ui.available_width().max(120.0);
                let (bar_rect, bar_resp) = ui.allocate_exact_size(
                    vec2(full_w, 10.0),
                    if can_seek {
                        Sense::click_and_drag()
                    } else {
                        Sense::hover()
                    },
                );
                let hovered_or_dragged = can_seek && (bar_resp.hovered() || bar_resp.dragged());
                motion
                    .seek_hover
                    .set_target(if hovered_or_dragged { 1.0 } else { 0.0 });
                let seek_k = motion.seek_hover.value();

                if ui.is_rect_visible(bar_rect) {
                    let track_h = lerp_f32(2.5, 5.5, seek_k);
                    let track_rect = Rect::from_min_size(
                        pos2(bar_rect.left(), bar_rect.top()),
                        vec2(bar_rect.width(), track_h),
                    );
                    let painter = ui.painter();
                    painter.rect_filled(track_rect, CornerRadius::ZERO, t.divider);
                    if progress_frac > 0.0005 {
                        let fill_w =
                            (track_rect.width() * progress_frac).clamp(2.0, track_rect.width());
                        painter.rect_filled(
                            Rect::from_min_size(track_rect.min, vec2(fill_w, track_h)),
                            CornerRadius::ZERO,
                            t.accent,
                        );
                    }
                    if seek_k > 0.02 {
                        let knob_x = (track_rect.left() + track_rect.width() * progress_frac)
                            .clamp(track_rect.left() + 6.0, track_rect.right() - 6.0);
                        let knob_c = pos2(knob_x, track_rect.center().y);
                        let r = 6.0 * seek_k;
                        painter.circle_filled(knob_c, r + 2.5, with_alpha(t.accent, 0.22 * seek_k));
                        painter.circle_filled(knob_c, r, t.accent);
                        painter.circle_stroke(knob_c, r, Stroke::new(1.5_f32, t.bg));
                    }
                }
                if can_seek {
                    let hover_tip = bar_resp
                        .hover_pos()
                        .map(|p| {
                            let ratio = ((p.x - bar_rect.left()) / bar_rect.width().max(1.0))
                                .clamp(0.0, 1.0);
                            let target_ms = (ratio as f64 * duration_ms as f64).round() as u64;
                            format_duration_ms(target_ms)
                        })
                        .unwrap_or_default();
                    let bar_resp = bar_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                    let bar_resp = if !hover_tip.is_empty() {
                        bar_resp.on_hover_text(hover_tip)
                    } else {
                        bar_resp
                    };
                    if let Some(pointer) = bar_resp.interact_pointer_pos() {
                        let ratio = ((pointer.x - bar_rect.left()) / bar_rect.width().max(1.0))
                            .clamp(0.0, 1.0);
                        let target_ms = (ratio as f64 * duration_ms as f64).round() as u64;
                        if bar_resp.dragged() {
                            self.dragging_seek_ms = Some(target_ms);
                        } else if bar_resp.drag_stopped() || bar_resp.clicked() {
                            self.dragging_seek_ms = None;
                            let snap = service.preview_seek(target_ms);
                            self.sync_snapshot(snap);
                        }
                    } else if bar_resp.drag_stopped() {
                        if let Some(target_ms) = self.dragging_seek_ms.take() {
                            let snap = service.preview_seek(target_ms);
                            self.sync_snapshot(snap);
                        }
                    }
                }

                // 2. Three-column balanced playback bar content (64px body)
                egui::Frame::NONE
                    .inner_margin(egui::Margin {
                        left: 16,
                        right: 16,
                        top: 4,
                        bottom: 10,
                    })
                    .show(ui, |ui| {
                        let body_rect = ui.available_rect_before_wrap();
                        let total_w = body_rect.width().max(320.0);
                        let left_w = (total_w * 0.34).clamp(185.0, 350.0);
                        let right_w = (total_w * 0.36).clamp(215.0, 365.0);
                        let center_w = (total_w - left_w - right_w).max(150.0);

                        ui.horizontal_centered(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;

                            // === LEFT: 48x48 Album Art + Title / Heart / Badge / Live Lyric ===
                            ui.allocate_ui_with_layout(
                                vec2(left_w, 50.0),
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 12.0;
                                    let cover_resp = paint_album_cover_tile(
                                        ui,
                                        48.0,
                                        8,
                                        cover_texture,
                                        song_opt.is_some(),
                                        false,
                                    );
                                    if song_opt.is_some() && cover_resp.clicked() {
                                        self.lyrics_panel_open = !self.lyrics_panel_open;
                                    }

                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = 3.0;
                                        if let Some(ref song) = song_opt {
                                            let title =
                                                song.song_name.as_deref().unwrap_or("未知歌曲");
                                            let artist =
                                                song.singers.as_deref().unwrap_or("未知歌手");
                                            let active_lrc = self
                                                .active_lrc_line()
                                                .map(|(_, line)| line.text.clone());

                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing.x = 5.0;
                                                let title_resp = ui
                                                    .add(
                                                        egui::Label::new(
                                                            RichText::new(title)
                                                                .size(13.5)
                                                                .strong()
                                                                .color(t.text_primary),
                                                        )
                                                        .truncate()
                                                        .sense(Sense::click()),
                                                    )
                                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                                    .on_hover_text("点击展开沉浸歌词详情");
                                                if title_resp.clicked() {
                                                    self.lyrics_panel_open =
                                                        !self.lyrics_panel_open;
                                                }

                                                let heart_color = if is_current_favorite {
                                                    Some(Color32::from_rgb(244, 63, 94))
                                                } else {
                                                    None
                                                };
                                                if icon_button_colored(
                                                    ui,
                                                    if is_current_favorite {
                                                        Icon::HeartFilled
                                                    } else {
                                                        Icon::HeartOutline
                                                    },
                                                    22.0,
                                                    13.0,
                                                    heart_color,
                                                    false,
                                                    if is_current_favorite {
                                                        "取消喜欢"
                                                    } else {
                                                        "添加到我喜欢的音乐"
                                                    },
                                                )
                                                .clicked()
                                                {
                                                    action = PlayerBarAction::ToggleFavorite(
                                                        song.clone(),
                                                    );
                                                }

                                                if let Some(ext) = song
                                                    .ext
                                                    .as_deref()
                                                    .filter(|e| !e.trim().is_empty())
                                                {
                                                    let upper = ext.to_ascii_uppercase();
                                                    let (fg, bg) =
                                                        if upper == "FLAC" || upper == "WAV" {
                                                            (t.accent, t.accent_soft)
                                                        } else {
                                                            (t.text_secondary, t.input_bg)
                                                        };
                                                    micro_badge(ui, &upper, fg, bg);
                                                }
                                            });

                                            match status {
                                                PlaybackStatus::Loading => {
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new("正在缓冲 320k 音流...")
                                                                .size(11.5)
                                                                .color(t.accent),
                                                        )
                                                        .truncate(),
                                                    );
                                                }
                                                PlaybackStatus::Error => {
                                                    let err_txt = self
                                                        .snapshot
                                                        .error
                                                        .as_deref()
                                                        .unwrap_or("试听失败");
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(err_txt)
                                                                .size(11.5)
                                                                .color(t.danger),
                                                        )
                                                        .truncate(),
                                                    );
                                                }
                                                _ => {
                                                    let sub = if let Some(ref lrc) = active_lrc {
                                                        lrc.clone()
                                                    } else if let Some(src) = song.source.as_deref()
                                                    {
                                                        format!(
                                                            "{artist} · {}",
                                                            source_short_name_zh(src, src)
                                                        )
                                                    } else {
                                                        artist.to_string()
                                                    };
                                                    let sub_color = if active_lrc.is_some()
                                                        && status == PlaybackStatus::Playing
                                                    {
                                                        t.accent
                                                    } else {
                                                        t.text_secondary
                                                    };
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(sub)
                                                                .size(11.5)
                                                                .color(sub_color),
                                                        )
                                                        .truncate(),
                                                    );
                                                }
                                            }
                                        } else {
                                            ui.label(
                                                RichText::new("Zusic 播放器")
                                                    .size(13.0)
                                                    .strong()
                                                    .color(t.text_secondary),
                                            );
                                            ui.label(
                                                RichText::new("双击任意歌曲即可试听")
                                                    .size(11.5)
                                                    .color(t.text_muted),
                                            );
                                        }
                                    });
                                },
                            );

                            // === CENTER: Mode · Prev · Accent Circle Play/Pause · Next · Queue ===
                            ui.allocate_ui_with_layout(
                                vec2(center_w, 50.0),
                                egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
                                |ui| {
                                    ui.horizontal_centered(|ui| {
                                        let ctrl_w = 30.0 * 4.0 + 38.0 + 10.0 * 4.0;
                                        let pad = ((ui.available_width() - ctrl_w) * 0.5).max(0.0);
                                        ui.add_space(pad);
                                        ui.spacing_mut().item_spacing.x = 10.0;

                                        if icon_button(
                                            ui,
                                            self.play_mode.icon(),
                                            30.0,
                                            15.0,
                                            self.play_mode != PlayMode::ListLoop,
                                            &format!(
                                                "播放模式：{}（点击切换）",
                                                self.play_mode.label_zh()
                                            ),
                                        )
                                        .clicked()
                                        {
                                            self.cycle_play_mode();
                                        }

                                        if icon_button(ui, Icon::Prev, 30.0, 15.0, false, "上一首")
                                            .clicked()
                                        {
                                            if let Some(prev) = self.prev_song() {
                                                action = PlayerBarAction::PlaySong(prev);
                                            }
                                        }

                                        let has_song = song_opt.is_some();
                                        let play_tip = match status {
                                            PlaybackStatus::Playing => "暂停 (Space)",
                                            PlaybackStatus::Paused => "继续播放 (Space)",
                                            PlaybackStatus::Loading => "正在缓冲...",
                                            _ => "播放",
                                        };
                                        if circle_play_button(
                                            ui,
                                            status == PlaybackStatus::Playing,
                                            has_song && status != PlaybackStatus::Loading,
                                            38.0,
                                            play_tip,
                                        )
                                        .clicked()
                                        {
                                            match status {
                                                PlaybackStatus::Playing
                                                | PlaybackStatus::Paused => {
                                                    let snap = service.preview_toggle_pause();
                                                    self.sync_snapshot(snap);
                                                }
                                                PlaybackStatus::Idle | PlaybackStatus::Error => {
                                                    if let Some(song) = song_opt.clone() {
                                                        action = PlayerBarAction::PlaySong(song);
                                                    }
                                                }
                                                PlaybackStatus::Loading => {}
                                            }
                                        }

                                        if icon_button(ui, Icon::Next, 30.0, 15.0, false, "下一首")
                                            .clicked()
                                        {
                                            if let Some(next) = self.next_song(true) {
                                                action = PlayerBarAction::PlaySong(next);
                                            }
                                        }

                                        let queue_tip =
                                            format!("播放队列（{} 首）", self.queue.len());
                                        let queue_resp = icon_button(
                                            ui,
                                            Icon::Queue,
                                            30.0,
                                            15.0,
                                            self.queue_popup_open,
                                            &queue_tip,
                                        );
                                        self.queue_btn_rect = Some(queue_resp.rect);
                                        self.queue_opened_this_frame = false;
                                        if queue_resp.clicked() {
                                            self.queue_popup_open = !self.queue_popup_open;
                                            if self.queue_popup_open {
                                                self.queue_opened_this_frame = true;
                                            }
                                        }
                                    });
                                },
                            );

                            // === RIGHT: Time · Volume · Desktop Lyrics · Immersive Lyrics · Download ===
                            ui.allocate_ui_with_layout(
                                vec2(right_w, 50.0),
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 5.0;

                                    if let Some(ref song) = song_opt {
                                        if icon_button(
                                            ui,
                                            Icon::Download,
                                            28.0,
                                            15.0,
                                            false,
                                            "下载当前歌曲（按设置音质）",
                                        )
                                        .clicked()
                                        {
                                            action = PlayerBarAction::DownloadSong(song.clone());
                                        }
                                    }

                                    if icon_button(
                                        ui,
                                        Icon::Lyrics,
                                        28.0,
                                        15.0,
                                        self.lyrics_panel_open,
                                        "展开 / 收起沉浸播放详情页",
                                    )
                                    .clicked()
                                        && song_opt.is_some()
                                    {
                                        self.lyrics_panel_open = !self.lyrics_panel_open;
                                    }

                                    if desktop_lyrics_open
                                        && desktop_lyrics_locked
                                        && icon_button_colored(
                                            ui,
                                            Icon::Unlock,
                                            26.0,
                                            14.0,
                                            Some(t.warning),
                                            true,
                                            "桌面歌词已锁定穿透，点击解锁",
                                        )
                                        .clicked()
                                    {
                                        action = PlayerBarAction::UnlockDesktopLyrics;
                                    }

                                    if icon_button(
                                        ui,
                                        Icon::DesktopLyrics,
                                        28.0,
                                        15.0,
                                        desktop_lyrics_open,
                                        if desktop_lyrics_open {
                                            "关闭桌面悬浮歌词"
                                        } else {
                                            "打开桌面悬浮歌词（透明置顶）"
                                        },
                                    )
                                    .clicked()
                                    {
                                        action = PlayerBarAction::ToggleDesktopLyrics;
                                    }

                                    // Smoothly animated thin volume slider
                                    let vol_frac = if self.snapshot.muted {
                                        0.0
                                    } else {
                                        self.snapshot.volume.clamp(0.0, 1.0)
                                    };
                                    if let Some(new_vol) = paint_thin_volume_slider(
                                        ui,
                                        vol_frac,
                                        64.0,
                                        &mut motion.volume_hover,
                                    ) {
                                        let snap = service.preview_set_volume(new_vol);
                                        self.sync_snapshot(snap);
                                    }

                                    let vol_icon =
                                        if self.snapshot.muted || self.snapshot.volume <= 0.001 {
                                            Icon::VolumeMuted
                                        } else {
                                            Icon::VolumeHigh
                                        };
                                    if icon_button(
                                        ui,
                                        vol_icon,
                                        26.0,
                                        15.0,
                                        false,
                                        "静音 / 取消静音",
                                    )
                                    .clicked()
                                    {
                                        let snap = service.preview_toggle_mute();
                                        self.sync_snapshot(snap);
                                    }

                                    ui.add_space(2.0);
                                    let time_label = if duration_ms > 0 {
                                        format!(
                                            "{} / {}",
                                            format_duration_ms(displayed_pos_ms),
                                            format_duration_ms(duration_ms)
                                        )
                                    } else if song_opt.is_some() {
                                        format!("{} / --:--", format_duration_ms(displayed_pos_ms))
                                    } else {
                                        "00:00 / 00:00".to_string()
                                    };
                                    ui.label(
                                        RichText::new(time_label)
                                            .monospace()
                                            .size(11.0)
                                            .color(t.text_muted),
                                    );
                                },
                            );
                        });
                    });
            });

        // Smooth slide-up Play Queue drawer anchored above the bottom player bar
        motion
            .queue_drawer
            .set_target(if self.queue_popup_open { 1.0 } else { 0.0 });
        let drawer_p = ease_out_cubic(motion.queue_drawer.value());
        if drawer_p > 0.01 {
            if let Some(chosen) = self.show_queue_drawer(ctx, drawer_p) {
                action = PlayerBarAction::PlaySong(chosen);
            }
        }

        action
    }

    fn show_queue_drawer(&mut self, ctx: &egui::Context, anim_p: f32) -> Option<SongInfo> {
        let mut chosen: Option<SongInfo> = None;
        let t = active_theme();
        let mut open = self.queue_popup_open;
        let screen = ctx.screen_rect();
        let slide_y = (1.0 - anim_p) * 28.0;
        let pos = pos2(
            (screen.right() - 362.0).max(20.0),
            (screen.bottom() - 462.0 + slide_y).max(56.0),
        );

        let mut frame = glass_elevated_frame();
        frame.fill = with_alpha(frame.fill, anim_p);
        frame.stroke.color = with_alpha(frame.stroke.color, anim_p);

        let win_resp = egui::Window::new("播放队列")
            .id(egui::Id::new("zusic_play_queue_drawer"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .fixed_size(vec2(346.0, 376.0))
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .frame(frame)
            .show(ctx, |ui| {
                ui.multiply_opacity(anim_p);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("播放队列 ({})", self.queue.len()))
                            .size(14.0)
                            .strong()
                            .color(t.text_primary),
                    );
                    micro_badge(ui, self.play_mode.label_zh(), t.accent, t.accent_soft);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icon_button(ui, Icon::Close, 24.0, 12.0, false, "关闭队列").clicked()
                        {
                            open = false;
                        }
                        if !self.queue.is_empty()
                            && ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("清空").size(11.5).color(t.text_secondary),
                                    )
                                    .fill(Color32::TRANSPARENT),
                                )
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                        {
                            self.queue.clear();
                            self.queue_index = None;
                        }
                    });
                });
                ui.add_space(6.0);
                ui.separator();
                ui.add_space(4.0);

                if self.queue.is_empty() {
                    ui.vertical_centered(|ui| {
                        ui.add_space(106.0);
                        ui.label(
                            RichText::new("当前队列为空，双击列表歌曲即可加入播放")
                                .size(12.0)
                                .color(t.text_muted),
                        );
                    });
                } else {
                    let row_h = 42.0_f32;
                    let is_playing_now = self.is_playing();
                    let spectrum = self.snapshot.spectrum;
                    let mut remove_idx: Option<usize> = None;
                    let mut clicked_idx: Option<usize> = None;

                    egui::ScrollArea::vertical()
                        .id_salt("play_queue_scroll")
                        .show_rows(ui, row_h, self.queue.len(), |ui, range| {
                            ui.set_width(ui.available_width());
                            for idx in range {
                                if let Some(song) = self.queue.get(idx) {
                                    let is_cur = self
                                        .queue_index
                                        .map(|qi| qi == idx)
                                        .unwrap_or_else(|| self.is_same_song(song));
                                    ui.push_id(("queue_row", idx), |ui| {
                                        let (rect, resp) = ui.allocate_exact_size(
                                            vec2(ui.available_width(), row_h),
                                            Sense::click(),
                                        );
                                        let row_hovered =
                                            resp.hovered() || ui.rect_contains_pointer(rect);
                                        if ui.is_rect_visible(rect) {
                                            if is_cur {
                                                ui.painter().rect_filled(
                                                    rect,
                                                    CornerRadius::same(8),
                                                    t.accent_soft,
                                                );
                                            } else if row_hovered {
                                                ui.painter().rect_filled(
                                                    rect,
                                                    CornerRadius::same(8),
                                                    t.row_hover,
                                                );
                                            }
                                            let title =
                                                song.song_name.as_deref().unwrap_or("未知歌曲");
                                            let artist =
                                                song.singers.as_deref().unwrap_or("未知歌手");
                                            let title_color =
                                                if is_cur { t.accent } else { t.text_primary };

                                            let mut text_left = rect.left() + 10.0;
                                            if is_cur {
                                                let eq_rect = Rect::from_center_size(
                                                    pos2(rect.left() + 16.0, rect.center().y),
                                                    vec2(14.0, 14.0),
                                                );
                                                paint_dancing_eq_bars(
                                                    ui.painter(),
                                                    eq_rect,
                                                    &spectrum,
                                                    t.accent,
                                                    is_playing_now,
                                                );
                                                text_left = rect.left() + 28.0;
                                            }

                                            let text_right = if row_hovered {
                                                rect.right() - 34.0
                                            } else {
                                                rect.right() - 10.0
                                            };
                                            let text_rect = Rect::from_min_max(
                                                pos2(text_left, rect.top() + 4.0),
                                                pos2(
                                                    text_right.max(text_left + 40.0),
                                                    rect.bottom() - 4.0,
                                                ),
                                            );
                                            let mut child_ui = ui.new_child(
                                                egui::UiBuilder::new()
                                                    .id_salt(("queue_row_inner", idx))
                                                    .max_rect(text_rect)
                                                    .layout(egui::Layout::top_down(
                                                        egui::Align::LEFT,
                                                    )),
                                            );
                                            child_ui.spacing_mut().item_spacing.y = 1.0;
                                            child_ui.add(
                                                egui::Label::new(
                                                    RichText::new(title)
                                                        .size(12.5)
                                                        .strong()
                                                        .color(title_color),
                                                )
                                                .truncate(),
                                            );
                                            child_ui.add(
                                                egui::Label::new(
                                                    RichText::new(artist)
                                                        .size(11.0)
                                                        .color(t.text_muted),
                                                )
                                                .truncate(),
                                            );

                                            if row_hovered {
                                                let del_rect = Rect::from_center_size(
                                                    pos2(rect.right() - 16.0, rect.center().y),
                                                    vec2(24.0, 24.0),
                                                );
                                                let mut del_ui = ui.new_child(
                                                    egui::UiBuilder::new()
                                                        .id_salt(("queue_del", idx))
                                                        .max_rect(del_rect)
                                                        .layout(
                                                            egui::Layout::centered_and_justified(
                                                                egui::Direction::LeftToRight,
                                                            ),
                                                        ),
                                                );
                                                if icon_button(
                                                    &mut del_ui,
                                                    Icon::Close,
                                                    22.0,
                                                    11.0,
                                                    false,
                                                    "从队列移除",
                                                )
                                                .clicked()
                                                {
                                                    remove_idx = Some(idx);
                                                }
                                            }
                                        }
                                        if remove_idx != Some(idx)
                                            && resp
                                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                                .clicked()
                                        {
                                            clicked_idx = Some(idx);
                                            chosen = Some(song.clone());
                                        }
                                    });
                                }
                            }
                        });
                    if let Some(ri) = remove_idx {
                        self.remove_from_queue(ri);
                    } else if let Some(ci) = clicked_idx {
                        self.queue_index = Some(ci);
                    }
                }
            });

        if open && !self.queue_opened_this_frame {
            if let Some(ref inner) = win_resp {
                let drawer_rect = inner.response.rect;
                let clicked_outside = ctx.input(|i| {
                    if !i.pointer.any_pressed() {
                        return false;
                    }
                    let pos = i
                        .pointer
                        .press_origin()
                        .or_else(|| i.pointer.interact_pos());
                    pos.is_some_and(|p| {
                        !drawer_rect.contains(p)
                            && !self.queue_btn_rect.is_some_and(|br| br.contains(p))
                    })
                });
                if clicked_outside {
                    open = false;
                }
            }
        }
        self.queue_opened_this_frame = false;
        self.queue_popup_open = open;
        chosen
    }

    /// Compatibility signature for headless tests.
    pub fn show_immersive_view(
        &mut self,
        ui: &mut egui::Ui,
        service: &ZusicAppService,
        cover_texture: Option<&egui::TextureHandle>,
    ) -> PlayerBarAction {
        let t = active_theme();
        self.show_immersive_view_animated(
            ui,
            service,
            cover_texture,
            (t.accent, t.accent_hover),
            1.0,
            0.016,
            false,
            false,
        )
    }

    /// Render the full-stage Immersive Now Playing & Synced Lyrics view with cover-tinted ambient
    /// glow, floating elevated album art, real-time 16-band audio spectrum, smooth damped lyrics
    /// scrolling, edge fade masks, and lyrics offset/font/copy controls.
    #[allow(clippy::too_many_arguments)]
    pub fn show_immersive_view_animated(
        &mut self,
        ui: &mut egui::Ui,
        service: &ZusicAppService,
        cover_texture: Option<&egui::TextureHandle>,
        ambient_palette: (Color32, Color32),
        anim_p: f32,
        dt_s: f32,
        is_current_favorite: bool,
        desktop_lyrics_open: bool,
    ) -> PlayerBarAction {
        let mut action = PlayerBarAction::None;
        let Some(song) = self.snapshot.song.clone() else {
            self.lyrics_panel_open = false;
            return action;
        };
        let t = active_theme();
        let stage_rect = ui.max_rect();
        let slide_offset_y = (1.0 - anim_p) * 34.0;

        let is_dark = active_theme_mode() == zusic_core::ThemeMode::Dark;
        // 1. Cover-dominant-color ambient atmospheric backdrop
        paint_ambient_cover_backdrop(
            ui.painter(),
            stage_rect,
            ambient_palette.0,
            ambient_palette.1,
            is_dark,
            anim_p,
        );

        let title = song.song_name.as_deref().unwrap_or("未知歌曲");
        let artist = song.singers.as_deref().unwrap_or("未知歌手");
        let album = song.album.as_deref().filter(|a| !a.trim().is_empty());
        let src_label = song
            .source
            .as_deref()
            .map(|sid| source_short_name_zh(sid, sid))
            .unwrap_or("未知音源");

        let effective_pos = self.effective_lyric_pos_ms();
        let active_idx = active_lrc_index(&self.parsed_lrc, effective_pos);
        let now_s = ui.ctx().input(|i| i.time);
        let manual_paused = now_s < self.manual_scroll_until_s;
        let can_seek = self.snapshot.can_seek
            && matches!(
                self.snapshot.status,
                PlaybackStatus::Playing | PlaybackStatus::Paused
            );

        let mut seek_target_ms: Option<u64> = None;

        let inner_rect = stage_rect
            .shrink2(vec2(22.0, 14.0))
            .translate(vec2(0.0, slide_offset_y));
        let mut stage_ui = ui.new_child(
            egui::UiBuilder::new()
                .id_salt("immersive_stage_content")
                .max_rect(inner_rect)
                .layout(egui::Layout::top_down(egui::Align::LEFT)),
        );
        stage_ui.multiply_opacity(anim_p);

        // Top action strip inside immersive stage (Back + Lyrics Tools + Actions)
        stage_ui.horizontal(|ui| {
            let back_btn =
                egui::Button::new(RichText::new("← 返回列表").size(13.0).color(t.text_primary))
                    .fill(with_alpha(t.surface, 0.85))
                    .stroke(Stroke::new(1.0_f32, t.divider))
                    .corner_radius(CornerRadius::same(18));
            if ui
                .add(back_btn)
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                self.lyrics_panel_open = false;
            }

            if manual_paused && !self.parsed_lrc.is_empty() {
                ui.add_space(6.0);
                if ui
                    .add(
                        egui::Button::new(RichText::new("恢复歌词跟随").size(12.0).color(t.accent))
                            .fill(t.accent_soft)
                            .corner_radius(CornerRadius::same(14)),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    self.manual_scroll_until_s = 0.0;
                }
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;

                if ui
                    .add(
                        egui::Button::new(
                            RichText::new("下载此曲").size(12.0).color(t.accent_text),
                        )
                        .fill(t.accent)
                        .corner_radius(CornerRadius::same(16)),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    action = PlayerBarAction::DownloadSong(song.clone());
                }

                if icon_button_colored(
                    ui,
                    if is_current_favorite {
                        Icon::HeartFilled
                    } else {
                        Icon::HeartOutline
                    },
                    30.0,
                    15.0,
                    if is_current_favorite {
                        Some(Color32::from_rgb(244, 63, 94))
                    } else {
                        None
                    },
                    is_current_favorite,
                    if is_current_favorite {
                        "取消喜欢"
                    } else {
                        "收藏到我喜欢的音乐"
                    },
                )
                .clicked()
                {
                    action = PlayerBarAction::ToggleFavorite(song.clone());
                }

                if icon_button(
                    ui,
                    Icon::DesktopLyrics,
                    30.0,
                    15.0,
                    desktop_lyrics_open,
                    "开关桌面悬浮歌词",
                )
                .clicked()
                {
                    action = PlayerBarAction::ToggleDesktopLyrics;
                }

                if ui
                    .add(
                        egui::Button::new(
                            RichText::new("曲目详情").size(12.0).color(t.text_secondary),
                        )
                        .fill(with_alpha(t.surface, 0.80))
                        .stroke(Stroke::new(1.0_f32, t.divider))
                        .corner_radius(CornerRadius::same(16)),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    action = PlayerBarAction::OpenTrackDetail(song.clone());
                }

                // Copy lyrics
                if !self.parsed_lrc.is_empty()
                    && icon_button(ui, Icon::Copy, 28.0, 14.0, false, "复制纯文本歌词").clicked()
                {
                    let plain = self
                        .parsed_lrc
                        .iter()
                        .map(|l| l.text.as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    ui.ctx().copy_text(plain);
                    action = PlayerBarAction::Status("已复制歌词到剪贴板".to_string());
                }

                // Bilingual translation toggle ("译")
                if has_bilingual_translations(&self.parsed_lrc)
                    && ui
                        .add(
                            egui::Button::new(RichText::new("译").size(11.5).strong().color(
                                if self.show_bilingual_lyrics {
                                    t.accent
                                } else {
                                    t.text_secondary
                                },
                            ))
                            .fill(if self.show_bilingual_lyrics {
                                t.accent_soft
                            } else {
                                with_alpha(t.surface, 0.72)
                            })
                            .corner_radius(CornerRadius::same(12)),
                        )
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text(if self.show_bilingual_lyrics {
                            "隐藏歌词翻译"
                        } else {
                            "显示双语翻译歌词"
                        })
                        .clicked()
                {
                    self.show_bilingual_lyrics = !self.show_bilingual_lyrics;
                }

                // Font size controls (A+ / A-)
                if ui
                    .add(
                        egui::Button::new(RichText::new("A+").size(11.5).color(t.text_secondary))
                            .fill(with_alpha(t.surface, 0.72))
                            .corner_radius(CornerRadius::same(12)),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text("增大歌词字号")
                    .clicked()
                {
                    self.lyrics_font_size = (self.lyrics_font_size + 1.5).min(22.0);
                }
                if ui
                    .add(
                        egui::Button::new(RichText::new("A-").size(11.5).color(t.text_secondary))
                            .fill(with_alpha(t.surface, 0.72))
                            .corner_radius(CornerRadius::same(12)),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text("减小歌词字号")
                    .clicked()
                {
                    self.lyrics_font_size = (self.lyrics_font_size - 1.5).max(12.5);
                }

                // Lyrics timing offset controls (+0.5s / offset / -0.5s)
                if !self.parsed_lrc.is_empty() {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("+0.5s").size(11.0).color(t.text_secondary),
                            )
                            .fill(with_alpha(t.surface, 0.72))
                            .corner_radius(CornerRadius::same(12)),
                        )
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text("歌词提前 0.5 秒")
                        .clicked()
                    {
                        self.lyrics_offset_ms = (self.lyrics_offset_ms + 500).min(15_000);
                    }
                    if self.lyrics_offset_ms != 0 {
                        let off_s = self.lyrics_offset_ms as f64 / 1000.0;
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(format!("{off_s:+.1}s"))
                                        .size(11.0)
                                        .color(t.accent),
                                )
                                .fill(t.accent_soft)
                                .corner_radius(CornerRadius::same(12)),
                            )
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text("点击重置歌词偏移")
                            .clicked()
                        {
                            self.lyrics_offset_ms = 0;
                        }
                    }
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("-0.5s").size(11.0).color(t.text_secondary),
                            )
                            .fill(with_alpha(t.surface, 0.72))
                            .corner_radius(CornerRadius::same(12)),
                        )
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text("歌词延后 0.5 秒")
                        .clicked()
                    {
                        self.lyrics_offset_ms = (self.lyrics_offset_ms - 500).max(-15_000);
                    }
                }
            });
        });

        stage_ui.add_space(14.0);

        let avail = stage_ui.available_size();
        let left_w = (avail.x * 0.40).clamp(248.0, 380.0);
        let right_w = (avail.x - left_w - 30.0).max(260.0);
        let stage_h = (avail.y - 6.0).max(260.0);

        let playing_now = self.is_playing();
        let spectrum = self.snapshot.spectrum;

        stage_ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 30.0;

            // Left column: Floating elevated rounded album art + metadata + live 16-bar spectrum
            ui.allocate_ui_with_layout(
                vec2(left_w, stage_h),
                egui::Layout::top_down(egui::Align::Center),
                |ui| {
                    ui.add_space(((stage_h - 420.0) * 0.34).max(6.0));
                    let cover_dim = (left_w - 36.0).clamp(188.0, 256.0);
                    let _ = paint_album_cover_tile(ui, cover_dim, 18, cover_texture, false, true);

                    ui.add_space(18.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(title)
                                .size(21.0)
                                .strong()
                                .color(t.text_primary),
                        )
                        .wrap(),
                    );
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(RichText::new(artist).size(14.0).color(t.text_secondary))
                            .wrap(),
                    );
                    if let Some(alb) = album {
                        ui.add_space(2.0);
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("专辑：{alb}"))
                                    .size(12.0)
                                    .color(t.text_muted),
                            )
                            .wrap(),
                        );
                    }
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        let has_ext = song.ext.as_deref().is_some_and(|e| !e.trim().is_empty());
                        let est_w = if has_ext { 126.0 } else { 64.0 };
                        ui.add_space(((ui.available_width() - est_w) * 0.5).max(0.0));
                        micro_badge(ui, src_label, t.accent, t.accent_soft);
                        if let Some(ext) = song.ext.as_deref().filter(|e| !e.trim().is_empty()) {
                            micro_badge(
                                ui,
                                &ext.to_ascii_uppercase(),
                                t.text_secondary,
                                with_alpha(t.surface, 0.8),
                            );
                        }
                    });

                    // Real-time 16-band audio spectrum directly below album metadata
                    ui.add_space(18.0);
                    let spec_w = (cover_dim * 0.92).clamp(160.0, 240.0);
                    let (spec_rect, _) = ui.allocate_exact_size(vec2(spec_w, 42.0), Sense::hover());
                    if ui.is_rect_visible(spec_rect) {
                        paint_spectrum_visualizer(
                            ui.painter(),
                            spec_rect,
                            &spectrum,
                            lerp_color(t.accent, ambient_palette.0, 0.45),
                            ambient_palette.1,
                            playing_now,
                        );
                    }
                },
            );

            // Right column: Smooth damped synchronized LRC lyrics stage with edge fade masks
            ui.allocate_ui_with_layout(
                vec2(right_w, stage_h),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                    let raw_lyric = song.lyric.as_deref().unwrap_or("");
                    let (clicked_ms, user_scrolled) = self.render_smooth_immersive_lrc(
                        ui,
                        stage_h,
                        raw_lyric,
                        active_idx,
                        manual_paused,
                        can_seek,
                        dt_s,
                    );
                    if user_scrolled {
                        self.manual_scroll_until_s = now_s + 4.0;
                    }
                    seek_target_ms = clicked_ms;
                },
            );
        });

        if let Some(target_ms) = seek_target_ms {
            self.manual_scroll_until_s = 0.0;
            let snap = service.preview_seek(target_ms);
            self.sync_snapshot(snap);
        }

        action
    }

    #[allow(clippy::too_many_arguments)]
    fn render_smooth_immersive_lrc(
        &mut self,
        ui: &mut egui::Ui,
        max_height: f32,
        raw_lyric: &str,
        active_idx: Option<usize>,
        manual_paused: bool,
        can_seek: bool,
        dt_s: f32,
    ) -> (Option<u64>, bool) {
        let t = active_theme();
        let mut clicked_seek_ms: Option<u64> = None;
        let mut user_scrolled = false;

        if self.parsed_lrc.is_empty() {
            let text = if raw_lyric.trim().is_empty() {
                "暂无同步歌词\n\n部分曲目未提供歌词或纯音乐无歌词"
            } else {
                raw_lyric
            };
            egui::ScrollArea::vertical()
                .id_salt("immersive_synced_lyrics_empty")
                .max_height(max_height)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add_space(max_height * 0.28);
                    ui.vertical_centered(|ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(text)
                                    .size(self.lyrics_font_size)
                                    .color(t.text_secondary),
                            )
                            .wrap(),
                        );
                    });
                });
            return (None, false);
        }

        let viewport_top = ui.cursor().top();
        let viewport_left = ui.cursor().left();
        let viewport_w = ui.available_width();
        let viewport_rect = Rect::from_min_size(
            pos2(viewport_left, viewport_top),
            vec2(viewport_w, max_height),
        );

        // Detect manual scroll wheel inside the lyrics area so we never fight the user.
        if ui.rect_contains_pointer(viewport_rect) {
            let wheel_y = ui.ctx().input(|i| i.smooth_scroll_delta.y);
            if wheel_y.abs() > 0.5 {
                user_scrolled = true;
            }
        }

        let top_pad = (max_height * 0.32).max(40.0);
        let base_font = self.lyrics_font_size;
        let active_font = base_font + 5.5;
        let mut active_line_center_in_content: Option<f32> = None;

        let mut scroll_area = egui::ScrollArea::vertical()
            .id_salt("immersive_synced_lyrics_scroll")
            .max_height(max_height)
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded);

        if !manual_paused && !user_scrolled && self.lyrics_scroll_initialized {
            scroll_area =
                scroll_area.vertical_scroll_offset(self.lyrics_scroll_smooth.value().max(0.0));
        }

        let out = scroll_area.show(ui, |ui| {
            ui.set_width(ui.available_width());
            let content_top = ui.cursor().top();
            ui.add_space(top_pad);

            for (idx, line) in self.parsed_lrc.iter().enumerate() {
                let is_active = active_idx == Some(idx);
                let dist = active_idx.map(|a| a.abs_diff(idx)).unwrap_or(99);
                let is_past = active_idx.is_some_and(|a| idx < a);

                let line_top = ui.cursor().top();
                let frame = if is_active {
                    egui::Frame::NONE
                        .fill(with_alpha(t.accent_soft, 0.85))
                        .corner_radius(CornerRadius::same(12))
                        .inner_margin(egui::Margin::symmetric(16, 10))
                } else {
                    egui::Frame::NONE.inner_margin(egui::Margin::symmetric(16, 7))
                };

                let frame_resp = frame.show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let color = if is_active {
                        t.accent
                    } else if dist == 1 {
                        t.text_primary
                    } else if is_past {
                        with_alpha(t.text_muted, 0.72)
                    } else {
                        with_alpha(t.text_secondary, 0.82)
                    };
                    let size = if is_active {
                        active_font
                    } else if dist == 1 {
                        base_font + 0.8
                    } else {
                        base_font
                    };
                    let mut rt = RichText::new(&line.text).size(size).color(color);
                    if is_active {
                        rt = rt.strong();
                    }
                    let mut label = ui.add(egui::Label::new(rt).wrap().sense(if can_seek {
                        Sense::click()
                    } else {
                        Sense::hover()
                    }));
                    if self.show_bilingual_lyrics {
                        if let Some(ref trans) = line.translation {
                            if !trans.trim().is_empty() {
                                let tr_color = if is_active {
                                    with_alpha(t.accent, 0.85)
                                } else {
                                    with_alpha(t.text_secondary, 0.72)
                                };
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(trans)
                                            .size((size * 0.76).max(11.5))
                                            .color(tr_color),
                                    )
                                    .wrap(),
                                );
                            }
                        }
                    }
                    if can_seek {
                        label = label
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(format!("跳转到 {}", format_duration_ms(line.time_ms)));
                        if label.clicked() {
                            clicked_seek_ms = Some(line.time_ms);
                        }
                    }
                });

                if is_active {
                    let line_mid =
                        (line_top + frame_resp.response.rect.bottom()) * 0.5 - content_top;
                    active_line_center_in_content = Some(line_mid);
                }
            }

            ui.add_space((max_height * 0.42).max(56.0));
        });

        let current_offset = out.state.offset.y;
        let max_scroll = (out.content_size.y - max_height).max(0.0);

        if manual_paused || user_scrolled {
            self.lyrics_scroll_smooth.snap(current_offset);
            self.lyrics_scroll_initialized = true;
        } else if let Some(center_y) = active_line_center_in_content {
            let desired = (center_y - max_height * 0.44).clamp(0.0, max_scroll);
            if !self.lyrics_scroll_initialized {
                self.lyrics_scroll_smooth.snap(desired);
                self.lyrics_scroll_initialized = true;
            } else {
                self.lyrics_scroll_smooth.set_target(desired);
                self.lyrics_scroll_smooth.step(dt_s);
            }
        }

        // Soft gradient top & bottom fade masks (Apple Music / LX Music lyrics viewport finish)
        let fade_base = if active_theme_mode() == zusic_core::ThemeMode::Dark {
            Color32::from_rgb(16, 17, 22)
        } else {
            Color32::from_rgb(249, 250, 253)
        };
        paint_vertical_edge_fade(ui.painter(), out.inner_rect, fade_base, 44.0);

        (clicked_seek_ms, user_scrolled)
    }

    /// Compatibility floating lyrics window (used only if invoked directly outside CentralPanel).
    pub fn show_lyrics_window(&mut self, ctx: &egui::Context, service: &ZusicAppService) {
        if !self.lyrics_panel_open {
            return;
        }
        let Some(song) = self.snapshot.song.clone() else {
            self.lyrics_panel_open = false;
            return;
        };

        let mut open = self.lyrics_panel_open;
        let title = song.song_name.as_deref().unwrap_or("同步歌词");
        let active_idx = active_lrc_index(&self.parsed_lrc, self.effective_lyric_pos_ms());
        let should_auto_scroll = active_idx.is_some() && active_idx != self.last_scrolled_lrc_idx;
        if should_auto_scroll {
            self.last_scrolled_lrc_idx = active_idx;
        }
        let can_seek = self.snapshot.can_seek
            && matches!(
                self.snapshot.status,
                PlaybackStatus::Playing | PlaybackStatus::Paused
            );

        let mut seek_target_ms: Option<u64> = None;
        egui::Window::new(format!("同步歌词 — {title}"))
            .id(egui::Id::new("zusic_synced_lyrics_window"))
            .open(&mut open)
            .resizable(true)
            .collapsible(false)
            .default_size(vec2(380.0, 420.0))
            .frame(glass_elevated_frame())
            .show(ctx, |ui| {
                let raw_lyric = song.lyric.as_deref().unwrap_or("");
                let avail_h = ui.available_height().max(160.0);
                seek_target_ms = render_synced_lrc_view(
                    ui,
                    "floating_synced_lyrics_scroll",
                    avail_h,
                    &self.parsed_lrc,
                    raw_lyric,
                    active_idx,
                    should_auto_scroll,
                    can_seek,
                );
            });

        self.lyrics_panel_open = open;
        if let Some(target_ms) = seek_target_ms {
            let snap = service.preview_seek(target_ms);
            self.sync_snapshot(snap);
        }
    }
}

fn songs_match(a: &SongInfo, b: &SongInfo) -> bool {
    match (song_history_key(a), song_history_key(b)) {
        (Some(ka), Some(kb)) => ka == kb,
        _ => a.song_name == b.song_name && a.singers == b.singers,
    }
}

/// Paint a rounded album cover artwork tile with optional multi-layer floating elevation shadow.
fn paint_album_cover_tile(
    ui: &mut egui::Ui,
    size: f32,
    radius: u8,
    cover_texture: Option<&egui::TextureHandle>,
    clickable: bool,
    elevated_shadow: bool,
) -> egui::Response {
    let t = active_theme();
    let sense = if clickable {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), sense);
    if ui.is_rect_visible(rect) {
        let cr = CornerRadius::same(radius);
        let painter = ui.painter();

        let is_dark = active_theme_mode() == zusic_core::ThemeMode::Dark;
        if elevated_shadow {
            for (expand, dy, alpha) in [(16.0_f32, 12.0_f32, 14_u8), (9.0, 7.0, 22), (4.0, 3.0, 30)]
            {
                let sh_rect = rect.expand(expand).translate(vec2(0.0, dy));
                painter.rect_filled(
                    sh_rect,
                    CornerRadius::same(radius.saturating_add(expand as u8 / 2)),
                    Color32::from_black_alpha(if is_dark { alpha + 18 } else { alpha }),
                );
            }
        }

        if let Some(tex) = cover_texture {
            painter.rect_filled(rect, cr, t.input_bg);
            painter.image(
                tex.id(),
                rect,
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::WHITE,
            );
            painter.rect_stroke(
                rect,
                cr,
                Stroke::new(
                    1.0_f32,
                    if elevated_shadow {
                        Color32::from_white_alpha(if is_dark { 30 } else { 90 })
                    } else {
                        t.divider
                    },
                ),
                egui::StrokeKind::Inside,
            );
        } else {
            painter.rect_filled(rect, cr, t.accent_soft);
            let icon_rect = Rect::from_center_size(rect.center(), vec2(size * 0.42, size * 0.42));
            paint_icon(painter, icon_rect, Icon::MusicNote, t.accent);
        }
        if clickable && resp.hovered() {
            painter.rect_filled(rect, cr, Color32::from_black_alpha(38));
        }
    }
    if clickable {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("展开 / 收起沉浸播放详情页")
    } else {
        resp
    }
}

/// Custom sleek thin volume slider with smooth hover expansion.
fn paint_thin_volume_slider(
    ui: &mut egui::Ui,
    volume: f32,
    width: f32,
    hover_anim: &mut SmoothValue,
) -> Option<f32> {
    let t = active_theme();
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 20.0), Sense::click_and_drag());
    let hovered = resp.hovered() || resp.dragged();
    hover_anim.set_target(if hovered { 1.0 } else { 0.0 });
    let k = hover_anim.value();

    if ui.is_rect_visible(rect) {
        let track_h = lerp_f32(3.2, 5.2, k);
        let track = Rect::from_center_size(rect.center(), vec2(width, track_h));
        let cr = CornerRadius::same(3);
        let painter = ui.painter();
        painter.rect_filled(track, cr, t.progress_track);
        let clamped = volume.clamp(0.0, 1.0);
        if clamped > 0.005 {
            let fw = (width * clamped).max(track_h).min(width);
            painter.rect_filled(
                Rect::from_min_size(track.min, vec2(fw, track_h)),
                cr,
                t.accent,
            );
        }
        if k > 0.02 {
            let kx =
                (track.left() + width * clamped).clamp(track.left() + 4.5, track.right() - 4.5);
            painter.circle_filled(pos2(kx, track.center().y), 5.0 * k, t.accent);
        }
    }

    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if (resp.clicked() || resp.dragged()) && resp.interact_pointer_pos().is_some() {
        let pos = resp.interact_pointer_pos().unwrap();
        let next = ((pos.x - rect.left()) / width.max(1.0)).clamp(0.0, 1.0);
        return Some(next);
    }
    None
}

/// Compact reusable synchronized LRC view (retained for dialogs/inline previews).
#[allow(clippy::too_many_arguments)]
pub fn render_synced_lrc_view(
    ui: &mut egui::Ui,
    scroll_id: &str,
    max_height: f32,
    lines: &[LrcLine],
    raw_lyric: &str,
    active_idx: Option<usize>,
    auto_scroll: bool,
    can_seek: bool,
) -> Option<u64> {
    let mut clicked_seek_ms: Option<u64> = None;

    if lines.is_empty() {
        let mut fallback: &str = if raw_lyric.trim().is_empty() {
            "（暂无歌词）"
        } else {
            raw_lyric
        };
        egui::ScrollArea::vertical()
            .id_salt(scroll_id)
            .max_height(max_height)
            .show(ui, |ui| {
                ui.add(egui::TextEdit::multiline(&mut fallback).desired_width(f32::INFINITY));
            });
        return None;
    }

    let t = active_theme();
    egui::ScrollArea::vertical()
        .id_salt(scroll_id)
        .max_height(max_height)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            for (idx, line) in lines.iter().enumerate() {
                let is_active = active_idx == Some(idx);
                let is_past = active_idx.is_some_and(|a| idx < a);

                let frame = if is_active {
                    egui::Frame::NONE
                        .fill(t.accent_soft)
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(egui::Margin::symmetric(8, 5))
                } else {
                    egui::Frame::NONE.inner_margin(egui::Margin::symmetric(8, 3))
                };

                let frame_resp = frame.show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let text_color = if is_active {
                        t.accent
                    } else if is_past {
                        t.text_muted
                    } else {
                        t.text_secondary
                    };
                    let mut rt = RichText::new(&line.text).color(text_color);
                    if is_active {
                        rt = rt.strong().size(14.5);
                    } else {
                        rt = rt.size(12.5);
                    }
                    let label = ui.add(egui::Label::new(rt).wrap().sense(if can_seek {
                        Sense::click()
                    } else {
                        Sense::hover()
                    }));
                    if can_seek && label.clicked() {
                        clicked_seek_ms = Some(line.time_ms);
                    }
                    if can_seek {
                        label.on_hover_text(format!(
                            "点击跳转到 {}",
                            format_duration_ms(line.time_ms)
                        ));
                    }
                });

                if is_active && auto_scroll {
                    frame_resp.response.scroll_to_me(Some(egui::Align::Center));
                }
            }
        });

    clicked_seek_ms
}
