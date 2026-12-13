//! Mini Liquid Glass audio preview player bar and synchronized LRC lyrics viewer.

use egui::RichText;
use zusic_app::ZusicAppService;
use zusic_core::{
    active_lrc_index, format_duration_ms, parse_lrc, song_history_key, LrcLine, PlaybackSnapshot,
    PlaybackStatus, SongInfo,
};

use crate::theme::{glass_elevated_frame, glass_pill_badge, source_display_name_zh, Palette};

/// Stateful UI controller for the mini preview player bar and synchronized LRC overlay.
#[derive(Default)]
pub struct PlayerBar {
    pub snapshot: PlaybackSnapshot,
    pub parsed_lrc: Vec<LrcLine>,
    cached_song_key: Option<String>,
    cached_lyric_len: usize,
    pub lyrics_panel_open: bool,
    last_scrolled_lrc_idx: Option<usize>,
    dragging_seek_ms: Option<u64>,
}

impl PlayerBar {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn sync_snapshot(&mut self, snapshot: PlaybackSnapshot) {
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
        self.snapshot = snapshot;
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
        match (song_history_key(cur), song_history_key(song)) {
            (Some(a), Some(b)) => a == b,
            _ => cur.song_name == song.song_name && cur.singers == song.singers,
        }
    }

    pub fn is_song_playing(&self, song: &SongInfo) -> bool {
        self.snapshot.status == PlaybackStatus::Playing && self.is_same_song(song)
    }

    pub fn active_lrc_line(&self) -> Option<(usize, &LrcLine)> {
        let idx = active_lrc_index(&self.parsed_lrc, self.snapshot.position_ms)?;
        self.parsed_lrc.get(idx).map(|line| (idx, line))
    }

    /// Render the floating Liquid Glass mini player bar above the status bar when a song is loaded.
    pub fn show_bottom_bar(&mut self, ctx: &egui::Context, service: &ZusicAppService) {
        let Some(song) = self.snapshot.song.clone() else {
            return;
        };

        let status = self.snapshot.status;
        let duration_ms = self
            .snapshot
            .duration_ms
            .or_else(|| song.duration_s.filter(|&d| d > 0).map(|d| d * 1000))
            .unwrap_or(0);
        let displayed_pos_ms = self.dragging_seek_ms.unwrap_or(self.snapshot.position_ms);

        let title = song.song_name.as_deref().unwrap_or("未知歌曲");
        let artist = song.singers.as_deref().unwrap_or("未知歌手");
        let src_label = song
            .source
            .as_deref()
            .map(|sid| source_display_name_zh(sid, sid))
            .unwrap_or("未知音源");
        let ext_label = song
            .ext
            .as_deref()
            .filter(|e| !e.trim().is_empty())
            .map(|e| e.to_ascii_uppercase())
            .unwrap_or_default();
        let meta_badge = if ext_label.is_empty() {
            src_label.to_string()
        } else {
            format!("{ext_label} · {src_label}")
        };
        let active_lrc_text = self.active_lrc_line().map(|(_, line)| line.text.clone());

        egui::TopBottomPanel::bottom("mini_player_panel")
            .frame(
                egui::Frame::NONE
                    .fill(Palette::GLASS_ELEVATED)
                    .stroke(egui::Stroke::new(1.0_f32, Palette::GLASS_BORDER))
                    .inner_margin(egui::Margin::symmetric(12, 7)),
            )
            .show(ctx, |ui| {
                // Row 1: Track info + live single-line LRC ticker + lyrics/volume/close
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .button("×")
                            .on_hover_text("停止试听并关闭播放条")
                            .clicked()
                        {
                            self.lyrics_panel_open = false;
                            let snap = service.preview_close();
                            self.sync_snapshot(snap);
                            return;
                        }

                        // Volume slider
                        let mut vol_pct = if self.snapshot.muted {
                            0.0_f32
                        } else {
                            self.snapshot.volume * 100.0
                        };
                        let vol_slider = ui.add(
                            egui::Slider::new(&mut vol_pct, 0.0..=100.0)
                                .show_value(false)
                                .max_decimals(0),
                        );
                        if vol_slider.changed() {
                            let snap = service.preview_set_volume(vol_pct / 100.0);
                            self.sync_snapshot(snap);
                        }

                        let mute_icon = if self.snapshot.muted || self.snapshot.volume <= 0.001 {
                            "静音"
                        } else {
                            "音量"
                        };
                        if ui
                            .button(mute_icon)
                            .on_hover_text("静音 / 取消静音")
                            .clicked()
                        {
                            let snap = service.preview_toggle_mute();
                            self.sync_snapshot(snap);
                        }

                        let lrc_btn = if self.lyrics_panel_open {
                            egui::Button::new(RichText::new("词").color(Palette::ACCENT_TEXT))
                                .fill(Palette::ACCENT)
                        } else {
                            egui::Button::new("词")
                        };
                        if ui
                            .add(lrc_btn)
                            .on_hover_text("展开 / 收起同步歌词")
                            .clicked()
                        {
                            self.lyrics_panel_open = !self.lyrics_panel_open;
                        }

                        ui.add_space(6.0);

                        // Left side: track title, artist, badge, status / live lyric line
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.label(
                                RichText::new(format!("♪ {title}"))
                                    .strong()
                                    .color(Palette::TEXT_PRIMARY),
                            );
                            ui.label(
                                RichText::new(format!("— {artist}"))
                                    .size(12.0)
                                    .color(Palette::TEXT_SECONDARY),
                            );
                            glass_pill_badge(
                                ui,
                                &meta_badge,
                                Palette::ACCENT,
                                Palette::ACCENT_SOFT,
                            );

                            match status {
                                PlaybackStatus::Loading => {
                                    glass_pill_badge(
                                        ui,
                                        "缓冲解码中...",
                                        Palette::WARNING,
                                        Palette::WARNING_SOFT,
                                    );
                                }
                                PlaybackStatus::Paused => {
                                    glass_pill_badge(
                                        ui,
                                        "已暂停",
                                        Palette::TEXT_SECONDARY,
                                        Palette::GLASS_SUBTLE,
                                    );
                                }
                                PlaybackStatus::Error => {
                                    let err_txt =
                                        self.snapshot.error.as_deref().unwrap_or("试听失败");
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(err_txt)
                                                .size(12.0)
                                                .color(Palette::DANGER),
                                        )
                                        .truncate(),
                                    );
                                }
                                PlaybackStatus::Playing => {
                                    if let Some(ref line) = active_lrc_text {
                                        ui.add_space(4.0);
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(line)
                                                    .size(12.5)
                                                    .strong()
                                                    .color(Palette::ACCENT),
                                            )
                                            .truncate(),
                                        );
                                    }
                                }
                                PlaybackStatus::Idle => {
                                    glass_pill_badge(
                                        ui,
                                        "已停止",
                                        Palette::TEXT_SECONDARY,
                                        Palette::GLASS_SUBTLE,
                                    );
                                }
                            }
                        });
                    });
                });

                ui.add_space(4.0);

                // Row 2: Transport buttons + seekable progress slider + timestamps
                ui.horizontal(|ui| {
                    let play_label = match status {
                        PlaybackStatus::Playing => "⏸ 暂停",
                        PlaybackStatus::Paused => "▶ 继续",
                        PlaybackStatus::Loading => "⏳ 加载",
                        PlaybackStatus::Idle | PlaybackStatus::Error => "▶ 播放",
                    };
                    let play_btn =
                        egui::Button::new(RichText::new(play_label).color(Palette::ACCENT_TEXT))
                            .fill(Palette::ACCENT);
                    if ui
                        .add_enabled(status != PlaybackStatus::Loading, play_btn)
                        .clicked()
                    {
                        match status {
                            PlaybackStatus::Playing | PlaybackStatus::Paused => {
                                let snap = service.preview_toggle_pause();
                                self.sync_snapshot(snap);
                            }
                            PlaybackStatus::Idle | PlaybackStatus::Error => {
                                let _ = service.start_preview_play(song.clone());
                                self.sync_snapshot(service.playback_snapshot());
                            }
                            PlaybackStatus::Loading => {}
                        }
                    }

                    if ui
                        .add_enabled(
                            matches!(
                                status,
                                PlaybackStatus::Playing
                                    | PlaybackStatus::Paused
                                    | PlaybackStatus::Loading
                            ),
                            egui::Button::new("⏹ 停止"),
                        )
                        .clicked()
                    {
                        let snap = service.preview_stop();
                        self.sync_snapshot(snap);
                    }

                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format_duration_ms(displayed_pos_ms))
                            .monospace()
                            .size(11.5)
                            .color(Palette::TEXT_SECONDARY),
                    );

                    let max_ms = duration_ms.max(1);
                    let mut pos_val = displayed_pos_ms.min(max_ms) as f64;
                    let can_interact = self.snapshot.can_seek
                        && duration_ms > 0
                        && matches!(status, PlaybackStatus::Playing | PlaybackStatus::Paused);

                    let slider_w = (ui.available_width() - 56.0).max(120.0);
                    ui.spacing_mut().slider_width = slider_w;
                    let slider_resp = ui.add_enabled(
                        can_interact,
                        egui::Slider::new(&mut pos_val, 0.0..=(max_ms as f64))
                            .show_value(false)
                            .trailing_fill(true),
                    );
                    if slider_resp.dragged() {
                        self.dragging_seek_ms = Some(pos_val.round() as u64);
                    } else if slider_resp.drag_stopped() {
                        let target = self
                            .dragging_seek_ms
                            .take()
                            .unwrap_or(pos_val.round() as u64);
                        let snap = service.preview_seek(target);
                        self.sync_snapshot(snap);
                    } else if slider_resp.changed() && !slider_resp.dragged() {
                        self.dragging_seek_ms = None;
                        let snap = service.preview_seek(pos_val.round() as u64);
                        self.sync_snapshot(snap);
                    }

                    ui.label(
                        RichText::new(if duration_ms > 0 {
                            format_duration_ms(duration_ms)
                        } else {
                            "--:--".to_string()
                        })
                        .monospace()
                        .size(11.5)
                        .color(Palette::TEXT_SECONDARY),
                    );
                });
            });
    }

    /// Render the collapsible floating synchronized LRC lyrics window.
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
        let artist = song.singers.as_deref().unwrap_or("");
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
            .default_size(egui::vec2(380.0, 420.0))
            .frame(glass_elevated_frame())
            .show(ctx, |ui| {
                if !artist.trim().is_empty() {
                    ui.colored_label(Palette::TEXT_SECONDARY, artist);
                    ui.add_space(4.0);
                }
                ui.separator();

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

/// Reusable synchronized LRC view with active-line highlight, auto-scroll-to-center on line change,
/// and click-to-seek support. Falls back cleanly to static lyric text when no LRC timestamps exist.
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
                        .fill(Palette::ACCENT_SOFT)
                        .corner_radius(egui::CornerRadius::same(8))
                        .inner_margin(egui::Margin::symmetric(8, 5))
                } else {
                    egui::Frame::NONE.inner_margin(egui::Margin::symmetric(8, 3))
                };

                let frame_resp = frame.show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let text_color = if is_active {
                        Palette::ACCENT
                    } else if is_past {
                        Palette::TEXT_SECONDARY
                    } else {
                        Palette::TEXT_PRIMARY
                    };
                    let mut rt = RichText::new(&line.text).color(text_color);
                    if is_active {
                        rt = rt.strong().size(14.5);
                    } else {
                        rt = rt.size(12.5);
                    }
                    let label = ui.add(egui::Label::new(rt).wrap().sense(if can_seek {
                        egui::Sense::click()
                    } else {
                        egui::Sense::hover()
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
