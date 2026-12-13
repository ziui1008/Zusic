//! Persistent unified bottom player bar (LX Music / Apple Music inspired) with playback queue,
//! play modes, top-edge hairline seek bar, custom thin volume control, and immersive lyrics stage.

use egui::{pos2, vec2, Color32, CornerRadius, Rect, RichText, Sense, Stroke};
use zusic_app::ZusicAppService;
use zusic_core::{
    active_lrc_index, format_duration_ms, parse_lrc, song_history_key, LrcLine, PlaybackSnapshot,
    PlaybackStatus, SongInfo,
};

use crate::icons::{circle_play_button, icon_button, paint_icon, Icon};
use crate::theme::{active_theme, glass_elevated_frame, micro_badge, source_short_name_zh};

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
}

/// High-level actions emitted by the player bar or immersive view back to `GuiApp`.
#[derive(Debug, Clone)]
pub enum PlayerBarAction {
    None,
    PlaySong(SongInfo),
    DownloadSong(SongInfo),
    OpenTrackDetail(SongInfo),
}

/// Stateful UI controller for the persistent bottom player bar, queue, and immersive lyrics stage.
#[derive(Default)]
pub struct PlayerBar {
    pub snapshot: PlaybackSnapshot,
    pub parsed_lrc: Vec<LrcLine>,
    cached_song_key: Option<String>,
    cached_lyric_len: usize,
    pub lyrics_panel_open: bool,
    pub queue_popup_open: bool,
    pub play_mode: PlayMode,
    pub queue: Vec<SongInfo>,
    pub queue_index: Option<usize>,
    last_scrolled_lrc_idx: Option<usize>,
    dragging_seek_ms: Option<u64>,
    previous_status: PlaybackStatus,
    user_stopped: bool,
    pending_auto_advance: bool,
    shuffle_counter: u64,
}

impl PlayerBar {
    pub fn new() -> Self {
        Self::default()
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

    pub fn cycle_play_mode(&mut self) {
        self.play_mode = self.play_mode.next();
    }

    pub fn mark_user_stopped(&mut self) {
        self.user_stopped = true;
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

        if next_key != self.cached_song_key || next_lyric_len != self.cached_lyric_len {
            self.parsed_lrc = snapshot
                .song
                .as_ref()
                .and_then(|s| s.lyric.as_deref())
                .map(parse_lrc)
                .unwrap_or_default();
            self.cached_song_key = next_key;
            self.cached_lyric_len = next_lyric_len;
            self.last_scrolled_lrc_idx = None;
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
        if snapshot.status == PlaybackStatus::Playing || snapshot.status == PlaybackStatus::Loading
        {
            self.user_stopped = false;
            self.pending_auto_advance = false;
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

    pub fn active_lrc_line(&self) -> Option<(usize, &LrcLine)> {
        let idx = active_lrc_index(&self.parsed_lrc, self.snapshot.position_ms)?;
        self.parsed_lrc.get(idx).map(|line| (idx, line))
    }

    /// Compatibility wrapper without cover texture (used by existing headless tests).
    pub fn show_bottom_bar(&mut self, ctx: &egui::Context, service: &ZusicAppService) {
        let _ = self.show_unified_bar(ctx, service, None);
    }

    /// Render the persistent unified bottom player bar with top-edge hairline progress scrubber,
    /// rounded album art, centered transport + queue controls, and sleek volume slider.
    pub fn show_unified_bar(
        &mut self,
        ctx: &egui::Context,
        service: &ZusicAppService,
        cover_texture: Option<&egui::TextureHandle>,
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
                // 1. Full-width ultra-sleek top-edge interactive seek scrubber (LX / Spotify style)
                let full_w = ui.available_width().max(120.0);
                let (bar_rect, bar_resp) = ui.allocate_exact_size(
                    vec2(full_w, 10.0),
                    if can_seek {
                        Sense::click_and_drag()
                    } else {
                        Sense::hover()
                    },
                );
                if ui.is_rect_visible(bar_rect) {
                    let hovered_or_dragged = can_seek && (bar_resp.hovered() || bar_resp.dragged());
                    let track_h = if hovered_or_dragged { 5.0 } else { 2.5 };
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
                    if hovered_or_dragged {
                        let knob_x = (track_rect.left() + track_rect.width() * progress_frac)
                            .clamp(track_rect.left() + 5.0, track_rect.right() - 5.0);
                        let knob_c = pos2(knob_x, track_rect.center().y);
                        painter.circle_filled(knob_c, 5.5, t.accent);
                        painter.circle_stroke(knob_c, 5.5, Stroke::new(1.5_f32, t.bg));
                    }
                }
                if can_seek {
                    let bar_resp = bar_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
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
                        let left_w = (total_w * 0.34).clamp(180.0, 340.0);
                        let right_w = (total_w * 0.34).clamp(190.0, 340.0);
                        let center_w = (total_w - left_w - right_w).max(160.0);

                        ui.horizontal_centered(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;

                            // === LEFT: 48x48 Album Art + Title / Artist / Badge ===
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
                                                ui.spacing_mut().item_spacing.x = 6.0;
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

                                            // Subtitle row: status error/loading OR live lyric line OR artist + source
                                            match status {
                                                PlaybackStatus::Loading => {
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new("正在缓冲解码...")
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
                                        if icon_button(
                                            ui,
                                            Icon::Queue,
                                            30.0,
                                            15.0,
                                            self.queue_popup_open,
                                            &queue_tip,
                                        )
                                        .clicked()
                                        {
                                            self.queue_popup_open = !self.queue_popup_open;
                                        }
                                    });
                                },
                            );

                            // === RIGHT: Time · Volume · Lyrics · Download Current ===
                            ui.allocate_ui_with_layout(
                                vec2(right_w, 50.0),
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;

                                    if let Some(ref song) = song_opt {
                                        if icon_button(
                                            ui,
                                            Icon::Download,
                                            30.0,
                                            15.0,
                                            false,
                                            "下载当前歌曲",
                                        )
                                        .clicked()
                                        {
                                            action = PlayerBarAction::DownloadSong(song.clone());
                                        }
                                    }

                                    if icon_button(
                                        ui,
                                        Icon::Lyrics,
                                        30.0,
                                        15.0,
                                        self.lyrics_panel_open,
                                        "展开 / 收起沉浸歌词页",
                                    )
                                    .clicked()
                                        && song_opt.is_some()
                                    {
                                        self.lyrics_panel_open = !self.lyrics_panel_open;
                                    }

                                    // Custom sleek thin volume slider
                                    let vol_frac = if self.snapshot.muted {
                                        0.0
                                    } else {
                                        self.snapshot.volume.clamp(0.0, 1.0)
                                    };
                                    if let Some(new_vol) =
                                        paint_thin_volume_slider(ui, vol_frac, 70.0)
                                    {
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
                                        28.0,
                                        15.0,
                                        false,
                                        "静音 / 取消静音",
                                    )
                                    .clicked()
                                    {
                                        let snap = service.preview_toggle_mute();
                                        self.sync_snapshot(snap);
                                    }

                                    ui.add_space(4.0);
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

        // Floating sleek Play Queue drawer anchored above the bottom player bar
        if self.queue_popup_open {
            if let Some(chosen) = self.show_queue_drawer(ctx) {
                action = PlayerBarAction::PlaySong(chosen);
            }
        }

        action
    }

    fn show_queue_drawer(&mut self, ctx: &egui::Context) -> Option<SongInfo> {
        let mut chosen: Option<SongInfo> = None;
        let t = active_theme();
        let mut open = self.queue_popup_open;
        let screen = ctx.screen_rect();
        let pos = pos2(
            (screen.right() - 348.0).max(20.0),
            (screen.bottom() - 448.0).max(56.0),
        );

        egui::Window::new("播放队列")
            .id(egui::Id::new("zusic_play_queue_drawer"))
            .open(&mut open)
            .fixed_pos(pos)
            .fixed_size(vec2(332.0, 360.0))
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .frame(glass_elevated_frame())
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("播放队列 ({})", self.queue.len()))
                            .size(14.0)
                            .strong()
                            .color(t.text_primary),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icon_button(ui, Icon::Close, 24.0, 12.0, false, "关闭队列").clicked()
                        {
                            self.queue_popup_open = false;
                        }
                        if !self.queue.is_empty()
                            && ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("清空").size(11.5).color(t.text_secondary),
                                    )
                                    .fill(Color32::TRANSPARENT),
                                )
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
                        ui.add_space(100.0);
                        ui.label(
                            RichText::new("当前队列为空，双击列表歌曲即可加入播放")
                                .size(12.0)
                                .color(t.text_muted),
                        );
                    });
                } else {
                    let row_h = 40.0_f32;
                    egui::ScrollArea::vertical()
                        .id_salt("play_queue_scroll")
                        .show_rows(ui, row_h, self.queue.len(), |ui, range| {
                            ui.set_width(ui.available_width());
                            let mut clicked_idx: Option<usize> = None;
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
                                        if ui.is_rect_visible(rect) {
                                            if is_cur {
                                                ui.painter().rect_filled(
                                                    rect,
                                                    CornerRadius::same(8),
                                                    t.accent_soft,
                                                );
                                            } else if resp.hovered() {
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
                                            let mut child_ui = ui.new_child(
                                                egui::UiBuilder::new()
                                                    .id_salt(("queue_row_inner", idx))
                                                    .max_rect(rect.shrink2(vec2(10.0, 4.0)))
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
                                        }
                                        if resp
                                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                                            .clicked()
                                        {
                                            clicked_idx = Some(idx);
                                            chosen = Some(song.clone());
                                        }
                                    });
                                }
                            }
                            if let Some(ci) = clicked_idx {
                                self.queue_index = Some(ci);
                            }
                        });
                }
            });

        self.queue_popup_open = open && self.queue_popup_open;
        chosen
    }

    /// Render the full-stage Immersive Now Playing & Synced Lyrics view inside the CentralPanel.
    pub fn show_immersive_view(
        &mut self,
        ui: &mut egui::Ui,
        service: &ZusicAppService,
        cover_texture: Option<&egui::TextureHandle>,
    ) -> PlayerBarAction {
        let mut action = PlayerBarAction::None;
        let Some(song) = self.snapshot.song.clone() else {
            self.lyrics_panel_open = false;
            return action;
        };
        let t = active_theme();
        let title = song.song_name.as_deref().unwrap_or("未知歌曲");
        let artist = song.singers.as_deref().unwrap_or("未知歌手");
        let album = song.album.as_deref().filter(|a| !a.trim().is_empty());
        let src_label = song
            .source
            .as_deref()
            .map(|sid| source_short_name_zh(sid, sid))
            .unwrap_or("未知音源");

        let active_idx = active_lrc_index(&self.parsed_lrc, self.snapshot.position_ms);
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

        // Top action strip inside immersive stage
        ui.horizontal(|ui| {
            let back_btn =
                egui::Button::new(RichText::new("← 返回列表").size(13.0).color(t.text_primary))
                    .fill(t.input_bg)
                    .corner_radius(CornerRadius::same(18));
            if ui
                .add(back_btn)
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .clicked()
            {
                self.lyrics_panel_open = false;
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new("下载此曲").size(12.5).color(t.accent_text),
                        )
                        .fill(t.accent)
                        .corner_radius(CornerRadius::same(18)),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    action = PlayerBarAction::DownloadSong(song.clone());
                }
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new("曲目详情").size(12.5).color(t.text_secondary),
                        )
                        .fill(t.input_bg)
                        .corner_radius(CornerRadius::same(18)),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    action = PlayerBarAction::OpenTrackDetail(song.clone());
                }
            });
        });

        ui.add_space(16.0);

        let avail = ui.available_size();
        let left_w = (avail.x * 0.40).clamp(240.0, 360.0);
        let right_w = (avail.x - left_w - 28.0).max(260.0);
        let stage_h = (avail.y - 8.0).max(260.0);

        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 28.0;

            // Left column: Generous 240x240 album cover + track metadata
            ui.allocate_ui_with_layout(
                vec2(left_w, stage_h),
                egui::Layout::top_down(egui::Align::Center),
                |ui| {
                    ui.add_space(((stage_h - 340.0) * 0.35).max(8.0));
                    let cover_dim = (left_w - 32.0).clamp(180.0, 248.0);
                    let _ = paint_album_cover_tile(ui, cover_dim, 16, cover_texture, true);

                    ui.add_space(18.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(title)
                                .size(20.0)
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
                        let badge_count = 1 + usize::from(
                            song.ext.as_deref().is_some_and(|e| !e.trim().is_empty()),
                        );
                        let est_w = badge_count as f32 * 56.0;
                        ui.add_space(((ui.available_width() - est_w) * 0.5).max(0.0));
                        micro_badge(ui, src_label, t.accent, t.accent_soft);
                        if let Some(ext) = song.ext.as_deref().filter(|e| !e.trim().is_empty()) {
                            micro_badge(
                                ui,
                                &ext.to_ascii_uppercase(),
                                t.text_secondary,
                                t.input_bg,
                            );
                        }
                    });
                },
            );

            // Right column: Large centered synced LRC lyrics stage
            ui.allocate_ui_with_layout(
                vec2(right_w, stage_h),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                    let raw_lyric = song.lyric.as_deref().unwrap_or("");
                    seek_target_ms = render_immersive_lrc_view(
                        ui,
                        "immersive_synced_lyrics_scroll",
                        stage_h,
                        &self.parsed_lrc,
                        raw_lyric,
                        active_idx,
                        should_auto_scroll,
                        can_seek,
                    );
                },
            );
        });

        if let Some(target_ms) = seek_target_ms {
            let snap = service.preview_seek(target_ms);
            self.sync_snapshot(snap);
        }

        action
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
        let active_idx = active_lrc_index(&self.parsed_lrc, self.snapshot.position_ms);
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

/// Paint a rounded album cover artwork tile (or sleek tinted music-note placeholder).
fn paint_album_cover_tile(
    ui: &mut egui::Ui,
    size: f32,
    radius: u8,
    cover_texture: Option<&egui::TextureHandle>,
    clickable: bool,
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
                Stroke::new(1.0_f32, t.divider),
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
            .on_hover_text("展开 / 收起沉浸歌词页")
    } else {
        resp
    }
}

/// Custom sleek thin volume slider (no bulky default egui slider).
fn paint_thin_volume_slider(ui: &mut egui::Ui, volume: f32, width: f32) -> Option<f32> {
    let t = active_theme();
    let (rect, resp) = ui.allocate_exact_size(vec2(width, 20.0), Sense::click_and_drag());
    let hovered = resp.hovered() || resp.dragged();

    if ui.is_rect_visible(rect) {
        let track_h = if hovered { 5.0 } else { 3.5 };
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
        if hovered {
            let kx =
                (track.left() + width * clamped).clamp(track.left() + 4.0, track.right() - 4.0);
            painter.circle_filled(pos2(kx, track.center().y), 5.0, t.accent);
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

/// Large-typography synchronized lyrics stage for the Immersive Now Playing view.
#[allow(clippy::too_many_arguments)]
fn render_immersive_lrc_view(
    ui: &mut egui::Ui,
    scroll_id: &str,
    max_height: f32,
    lines: &[LrcLine],
    raw_lyric: &str,
    active_idx: Option<usize>,
    auto_scroll: bool,
    can_seek: bool,
) -> Option<u64> {
    let t = active_theme();
    let mut clicked_seek_ms: Option<u64> = None;

    if lines.is_empty() {
        let text = if raw_lyric.trim().is_empty() {
            "暂无同步歌词\n\n部分曲目未提供歌词或纯音乐无歌词"
        } else {
            raw_lyric
        };
        egui::ScrollArea::vertical()
            .id_salt(scroll_id)
            .max_height(max_height)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.add_space(40.0);
                ui.vertical_centered(|ui| {
                    ui.add(
                        egui::Label::new(RichText::new(text).size(14.5).color(t.text_secondary))
                            .wrap(),
                    );
                });
            });
        return None;
    }

    egui::ScrollArea::vertical()
        .id_salt(scroll_id)
        .max_height(max_height)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add_space((max_height * 0.22).max(24.0));
            for (idx, line) in lines.iter().enumerate() {
                let is_active = active_idx == Some(idx);
                let is_past = active_idx.is_some_and(|a| idx < a);

                let frame = if is_active {
                    egui::Frame::NONE
                        .fill(t.accent_soft)
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(egui::Margin::symmetric(14, 9))
                } else {
                    egui::Frame::NONE.inner_margin(egui::Margin::symmetric(14, 6))
                };

                let frame_resp = frame.show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let color = if is_active {
                        t.accent
                    } else if is_past {
                        t.text_muted
                    } else {
                        t.text_secondary
                    };
                    let rt = if is_active {
                        RichText::new(&line.text).size(19.0).strong().color(color)
                    } else {
                        RichText::new(&line.text).size(14.5).color(color)
                    };
                    let mut label = ui.add(egui::Label::new(rt).wrap().sense(if can_seek {
                        Sense::click()
                    } else {
                        Sense::hover()
                    }));
                    if can_seek {
                        label = label
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(format!("跳转到 {}", format_duration_ms(line.time_ms)));
                        if label.clicked() {
                            clicked_seek_ms = Some(line.time_ms);
                        }
                    }
                });

                if is_active && auto_scroll {
                    frame_resp.response.scroll_to_me(Some(egui::Align::Center));
                }
            }
            ui.add_space((max_height * 0.30).max(40.0));
        });

    clicked_seek_ms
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
