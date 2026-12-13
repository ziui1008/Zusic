//! Native transparent, always-on-top Desktop Floating Lyrics window (LX Music signature feature).
//!
//! Uses `egui::Context::show_viewport_immediate` to create a borderless, transparent,
//! taskbar-hidden secondary native Win32 viewport with:
//! - Drag-to-move when unlocked (`ViewportCommand::StartDrag`)
//! - Lockable mouse-passthrough (`with_mouse_passthrough`) so it never blocks games/editors
//! - Hover floating controls (prev / play-pause / next / font size / lock / close)
//! - Crisp drop-shadow dual-line synced lyrics readable on any desktop wallpaper

use egui::{pos2, vec2, Align2, Color32, CornerRadius, FontId, Sense, ViewportBuilder, ViewportId};
use zusic_core::DesktopLyricsSession;

use crate::icons::{icon_button_colored, Icon};
use crate::player_bar::PlayerBar;
use crate::theme::active_theme;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopLyricsAction {
    None,
    Prev,
    TogglePause,
    Next,
    Close,
    ToggleLock,
}

#[derive(Debug, Clone)]
pub struct DesktopLyricsState {
    pub open: bool,
    pub locked: bool,
    pub font_size: f32,
    pub pos: Option<[f32; 2]>,
    pub size: Option<[f32; 2]>,
}

impl Default for DesktopLyricsState {
    fn default() -> Self {
        Self {
            open: false,
            locked: false,
            font_size: 24.0,
            pos: None,
            size: None,
        }
    }
}

impl DesktopLyricsState {
    pub fn from_session(s: &DesktopLyricsSession) -> Self {
        let font_size = if s.font_size.is_finite() {
            s.font_size.clamp(16.0, 38.0)
        } else {
            24.0
        };
        let pos = match (s.pos_x, s.pos_y) {
            (Some(x), Some(y))
                if x.is_finite()
                    && y.is_finite()
                    && (-4000.0..=8000.0).contains(&x)
                    && (-2000.0..=4000.0).contains(&y) =>
            {
                Some([x, y])
            }
            _ => None,
        };
        let size = match (s.width, s.height) {
            (Some(w), Some(h)) if w.is_finite() && h.is_finite() => {
                Some([w.clamp(320.0, 2400.0), h.clamp(88.0, 600.0)])
            }
            _ => None,
        };
        Self {
            open: s.open,
            locked: s.open && s.locked,
            font_size,
            pos,
            size,
        }
    }

    pub fn to_session(&self) -> DesktopLyricsSession {
        DesktopLyricsSession {
            open: self.open,
            locked: self.open && self.locked,
            font_size: self.font_size.clamp(16.0, 38.0),
            pos_x: self.pos.map(|p| p[0]),
            pos_y: self.pos.map(|p| p[1]),
            width: self.size.map(|sz| sz[0]),
            height: self.size.map(|sz| sz[1]),
        }
    }
    pub fn show(&mut self, ctx: &egui::Context, player: &PlayerBar) -> DesktopLyricsAction {
        if !self.open {
            return DesktopLyricsAction::None;
        }

        let t = active_theme();
        let active_text = player
            .active_lrc_line()
            .map(|(_, l)| l.text.clone())
            .or_else(|| {
                player.snapshot.song.as_ref().map(|s| {
                    let name = s.song_name.as_deref().unwrap_or("未知歌曲");
                    let artist = s.singers.as_deref().unwrap_or("");
                    if artist.is_empty() {
                        name.to_string()
                    } else {
                        format!("{name} — {artist}")
                    }
                })
            })
            .unwrap_or_else(|| "Zusic 桌面歌词 · 双击任意歌曲开始播放".to_string());
        let next_text = player
            .next_lrc_line()
            .map(|l| l.text.clone())
            .unwrap_or_default();
        let is_playing = player.is_playing();
        let locked = self.locked;
        let mut font_size = self.font_size;
        let mut action = DesktopLyricsAction::None;

        let viewport_id = ViewportId::from_hash_of("zusic_desktop_lyrics_viewport");
        let initial_size = self.size.unwrap_or([640.0, 122.0]);
        let mut builder = ViewportBuilder::default()
            .with_title("Zusic 桌面歌词")
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top()
            .with_taskbar(false)
            .with_resizable(true)
            .with_inner_size(initial_size)
            .with_min_inner_size([320.0, 88.0])
            .with_mouse_passthrough(locked);
        if let Some([x, y]) = self.pos {
            builder = builder.with_position(pos2(x, y));
        }

        let mut observed_pos = self.pos;
        let mut observed_size = self.size;

        ctx.show_viewport_immediate(viewport_id, builder, |vp_ctx, _class| {
            // Sync passthrough flag live when toggling lock state
            vp_ctx.send_viewport_cmd(egui::ViewportCommand::MousePassthrough(locked));

            let (outer_rect, inner_rect, close_req) = vp_ctx.input(|i| {
                (
                    i.viewport().outer_rect,
                    i.viewport().inner_rect,
                    i.viewport().close_requested(),
                )
            });
            if let Some(r) = outer_rect {
                if r.min.x.is_finite() && r.min.y.is_finite() {
                    observed_pos = Some([r.min.x, r.min.y]);
                }
            }
            if let Some(r) = inner_rect {
                if r.width().is_finite() && r.height().is_finite() && r.width() >= 200.0 {
                    observed_size = Some([
                        r.width().clamp(320.0, 2400.0),
                        r.height().clamp(88.0, 600.0),
                    ]);
                }
            }
            if close_req {
                action = DesktopLyricsAction::Close;
            }

            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.fill(Color32::TRANSPARENT))
                .show(vp_ctx, |ui| {
                    let full_rect = ui.max_rect();
                    let hovered = !locked && ui.rect_contains_pointer(full_rect);

                    // Subtle translucent dark glass pill only while unlocked & hovered
                    if hovered {
                        ui.painter().rect_filled(
                            full_rect.shrink(4.0),
                            CornerRadius::same(14),
                            Color32::from_rgba_unmultiplied(15, 17, 23, 200),
                        );
                    }

                    // Drag surface when unlocked
                    if !locked {
                        let drag_resp = ui.interact(
                            full_rect,
                            egui::Id::new("desktop_lyrics_drag_surface"),
                            Sense::drag(),
                        );
                        if drag_resp.drag_started() {
                            vp_ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                        }
                    }

                    // Hover mini toolbar at top center
                    if hovered {
                        let bar_rect = egui::Rect::from_center_size(
                            pos2(full_rect.center().x, full_rect.top() + 20.0),
                            vec2(260.0, 26.0),
                        );
                        let mut bar_ui = ui.new_child(
                            egui::UiBuilder::new()
                                .id_salt("desktop_lyrics_toolbar")
                                .max_rect(bar_rect)
                                .layout(egui::Layout::centered_and_justified(
                                    egui::Direction::LeftToRight,
                                )),
                        );
                        bar_ui.horizontal_centered(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            let light_fg = Some(Color32::from_rgb(236, 240, 248));
                            if icon_button_colored(
                                ui,
                                Icon::Prev,
                                24.0,
                                12.0,
                                light_fg,
                                false,
                                "上一首",
                            )
                            .clicked()
                            {
                                action = DesktopLyricsAction::Prev;
                            }
                            if icon_button_colored(
                                ui,
                                if is_playing { Icon::Pause } else { Icon::Play },
                                24.0,
                                12.0,
                                Some(t.accent),
                                false,
                                if is_playing { "暂停" } else { "播放" },
                            )
                            .clicked()
                            {
                                action = DesktopLyricsAction::TogglePause;
                            }
                            if icon_button_colored(
                                ui,
                                Icon::Next,
                                24.0,
                                12.0,
                                light_fg,
                                false,
                                "下一首",
                            )
                            .clicked()
                            {
                                action = DesktopLyricsAction::Next;
                            }
                            if ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new("A-")
                                            .size(11.0)
                                            .color(Color32::from_rgb(220, 226, 236)),
                                    )
                                    .fill(Color32::TRANSPARENT),
                                )
                                .on_hover_text("缩小桌面歌词")
                                .clicked()
                            {
                                font_size = (font_size - 2.0).max(16.0);
                            }
                            if ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new("A+")
                                            .size(11.0)
                                            .color(Color32::from_rgb(220, 226, 236)),
                                    )
                                    .fill(Color32::TRANSPARENT),
                                )
                                .on_hover_text("放大桌面歌词")
                                .clicked()
                            {
                                font_size = (font_size + 2.0).min(38.0);
                            }
                            if icon_button_colored(
                                ui,
                                Icon::Lock,
                                24.0,
                                12.0,
                                light_fg,
                                false,
                                "锁定桌面歌词（鼠标穿透，可在主窗底栏解锁）",
                            )
                            .clicked()
                            {
                                action = DesktopLyricsAction::ToggleLock;
                            }
                            if icon_button_colored(
                                ui,
                                Icon::Close,
                                24.0,
                                11.0,
                                light_fg,
                                false,
                                "关闭桌面歌词",
                            )
                            .clicked()
                            {
                                action = DesktopLyricsAction::Close;
                            }
                        });
                    }

                    // Dual-line crisp shadowed lyrics centered vertically
                    let painter = ui.painter();
                    let center_x = full_rect.center().x;
                    let main_y = if next_text.is_empty() {
                        full_rect.center().y + 4.0
                    } else {
                        full_rect.center().y - 4.0
                    };

                    paint_shadowed_lyric_line(
                        painter,
                        pos2(center_x, main_y),
                        &active_text,
                        FontId::proportional(font_size),
                        t.accent,
                    );

                    if !next_text.is_empty() {
                        paint_shadowed_lyric_line(
                            painter,
                            pos2(center_x, main_y + font_size * 1.12),
                            &next_text,
                            FontId::proportional((font_size * 0.66).max(12.0)),
                            Color32::from_rgba_unmultiplied(238, 242, 250, 215),
                        );
                    }
                });
        });

        self.font_size = font_size;
        self.pos = observed_pos;
        self.size = observed_size;
        match action {
            DesktopLyricsAction::Close => {
                self.open = false;
                self.locked = false;
            }
            DesktopLyricsAction::ToggleLock => {
                self.locked = !self.locked;
            }
            _ => {}
        }
        action
    }
}

fn paint_shadowed_lyric_line(
    painter: &egui::Painter,
    center: egui::Pos2,
    text: &str,
    font: FontId,
    color: Color32,
) {
    let shadow = Color32::from_rgba_unmultiplied(0, 0, 0, 210);
    for (dx, dy) in [
        (-1.5_f32, 1.5_f32),
        (1.5, 1.5),
        (0.0, 2.0),
        (-1.0, -1.0),
        (1.0, -1.0),
    ] {
        painter.text(
            pos2(center.x + dx, center.y + dy),
            Align2::CENTER_CENTER,
            text,
            font.clone(),
            shadow,
        );
    }
    painter.text(center, Align2::CENTER_CENTER, text, font, color);
}
