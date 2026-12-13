//! Crisp vector geometric icons painted directly via `egui::Painter` (zero emoji/ASCII hacks).

use egui::{pos2, vec2, Color32, CornerRadius, Painter, Pos2, Rect, Response, Sense, Stroke, Ui};

use crate::theme::active_theme;

/// Consistent semantic vector icon set across sidebar, header, track rows, and player bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    BrandLogo,
    Search,
    Playlist,
    Download,
    Settings,
    Play,
    Pause,
    Prev,
    Next,
    RepeatAll,
    RepeatOne,
    Shuffle,
    VolumeHigh,
    VolumeMuted,
    Lyrics,
    Queue,
    Sun,
    Moon,
    MoreDots,
    Folder,
    Terminal,
    Check,
    Close,
    ChevronLeft,
    MusicNote,
    Retry,
    HeartOutline,
    HeartFilled,
    Plus,
    Trash,
    PlayNext,
    DesktopLyrics,
    Lock,
    Unlock,
    Copy,
    Edit,
    SwapSource,
}

/// Paint a crisp anti-aliased vector icon centered inside `rect`.
pub fn paint_icon(painter: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let c = rect.center();
    let s = rect.width().min(rect.height());
    let r = s * 0.5;
    let sw = (s * 0.105).clamp(1.3, 2.0);
    let stroke = Stroke::new(sw, color);

    match icon {
        Icon::BrandLogo => {
            // Rounded note glyph inside brand pill
            let stem_x = c.x + r * 0.18;
            let top_y = c.y - r * 0.56;
            let bot_y = c.y + r * 0.34;
            painter.line_segment([pos2(stem_x, bot_y), pos2(stem_x, top_y)], stroke);
            painter.line_segment(
                [
                    pos2(stem_x, top_y),
                    pos2(stem_x + r * 0.44, top_y + r * 0.24),
                ],
                Stroke::new(sw * 1.15, color),
            );
            painter.circle_filled(pos2(stem_x - r * 0.24, bot_y), r * 0.26, color);
        }
        Icon::Search => {
            let lens_c = pos2(c.x - r * 0.12, c.y - r * 0.12);
            let lens_r = r * 0.52;
            painter.circle_stroke(lens_c, lens_r, stroke);
            let dir = vec2(0.707, 0.707);
            painter.line_segment(
                [lens_c + dir * (lens_r * 0.95), c + vec2(r * 0.72, r * 0.72)],
                Stroke::new(sw * 1.1, color),
            );
        }
        Icon::Playlist => {
            let x0 = c.x - r * 0.68;
            let x1 = c.x + r * 0.28;
            for dy in [-0.46_f32, -0.04, 0.38] {
                let y = c.y + r * dy;
                painter.line_segment([pos2(x0, y), pos2(x1, y)], stroke);
            }
            // Small music note at right
            let nx = c.x + r * 0.56;
            painter.line_segment([pos2(nx, c.y + r * 0.40), pos2(nx, c.y - r * 0.32)], stroke);
            painter.line_segment(
                [
                    pos2(nx, c.y - r * 0.32),
                    pos2(nx + r * 0.26, c.y - r * 0.20),
                ],
                stroke,
            );
            painter.circle_filled(pos2(nx - r * 0.14, c.y + r * 0.42), r * 0.16, color);
        }
        Icon::Download => {
            // Downward arrow
            painter.line_segment(
                [pos2(c.x, c.y - r * 0.66), pos2(c.x, c.y + r * 0.28)],
                stroke,
            );
            painter.line_segment(
                [
                    pos2(c.x - r * 0.36, c.y - r * 0.06),
                    pos2(c.x, c.y + r * 0.30),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    pos2(c.x + r * 0.36, c.y - r * 0.06),
                    pos2(c.x, c.y + r * 0.30),
                ],
                stroke,
            );
            // Tray base
            let y_base = c.y + r * 0.64;
            painter.line_segment(
                [pos2(c.x - r * 0.62, y_base), pos2(c.x + r * 0.62, y_base)],
                stroke,
            );
        }
        Icon::Settings => {
            // 3 clean horizontal sliders (modern Apple/LX preferences icon)
            let x0 = c.x - r * 0.68;
            let x1 = c.x + r * 0.68;
            let knobs = [(-0.46_f32, -0.22_f32), (0.0, 0.28), (0.46, -0.06)];
            for (dy, kx) in knobs {
                let y = c.y + r * dy;
                painter.line_segment([pos2(x0, y), pos2(x1, y)], Stroke::new(sw * 0.9, color));
                painter.circle_filled(pos2(c.x + r * kx, y), r * 0.18, color);
            }
        }
        Icon::Play => {
            let pts = vec![
                pos2(c.x - r * 0.38, c.y - r * 0.56),
                pos2(c.x + r * 0.58, c.y),
                pos2(c.x - r * 0.38, c.y + r * 0.56),
            ];
            painter.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
        }
        Icon::Pause => {
            let bar_w = (r * 0.30).max(2.2);
            let bar_h = r * 1.06;
            let gap = r * 0.22;
            let cr = CornerRadius::same(2);
            painter.rect_filled(
                Rect::from_center_size(pos2(c.x - gap - bar_w * 0.5, c.y), vec2(bar_w, bar_h)),
                cr,
                color,
            );
            painter.rect_filled(
                Rect::from_center_size(pos2(c.x + gap + bar_w * 0.5, c.y), vec2(bar_w, bar_h)),
                cr,
                color,
            );
        }
        Icon::Prev => {
            let bar_x = c.x - r * 0.46;
            painter.line_segment(
                [pos2(bar_x, c.y - r * 0.46), pos2(bar_x, c.y + r * 0.46)],
                Stroke::new(sw * 1.15, color),
            );
            let pts = vec![
                pos2(c.x + r * 0.50, c.y - r * 0.48),
                pos2(c.x - r * 0.30, c.y),
                pos2(c.x + r * 0.50, c.y + r * 0.48),
            ];
            painter.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
        }
        Icon::Next => {
            let bar_x = c.x + r * 0.46;
            painter.line_segment(
                [pos2(bar_x, c.y - r * 0.46), pos2(bar_x, c.y + r * 0.46)],
                Stroke::new(sw * 1.15, color),
            );
            let pts = vec![
                pos2(c.x - r * 0.50, c.y - r * 0.48),
                pos2(c.x + r * 0.30, c.y),
                pos2(c.x - r * 0.50, c.y + r * 0.48),
            ];
            painter.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
        }
        Icon::RepeatAll | Icon::RepeatOne => {
            let lx = c.x - r * 0.58;
            let rx = c.x + r * 0.58;
            let ty = c.y - r * 0.34;
            let by = c.y + r * 0.34;
            // Top bar + right arrowhead
            painter.line_segment([pos2(lx, ty), pos2(rx, ty)], stroke);
            painter.line_segment([pos2(lx, ty), pos2(lx, c.y - r * 0.04)], stroke);
            painter.line_segment([pos2(rx - r * 0.24, ty - r * 0.22), pos2(rx, ty)], stroke);
            painter.line_segment([pos2(rx - r * 0.24, ty + r * 0.22), pos2(rx, ty)], stroke);
            // Bottom bar + left arrowhead
            painter.line_segment([pos2(rx, by), pos2(lx, by)], stroke);
            painter.line_segment([pos2(rx, by), pos2(rx, c.y + r * 0.04)], stroke);
            painter.line_segment([pos2(lx + r * 0.24, by - r * 0.22), pos2(lx, by)], stroke);
            painter.line_segment([pos2(lx + r * 0.24, by + r * 0.22), pos2(lx, by)], stroke);
            if icon == Icon::RepeatOne {
                painter.circle_filled(c, (r * 0.18).max(1.8), color);
            }
        }
        Icon::Shuffle => {
            let lx = c.x - r * 0.62;
            let rx = c.x + r * 0.62;
            let ty = c.y - r * 0.36;
            let by = c.y + r * 0.36;
            painter.line_segment([pos2(lx, ty), pos2(rx, by)], stroke);
            painter.line_segment([pos2(lx, by), pos2(rx, ty)], stroke);
            // Right arrows
            painter.line_segment([pos2(rx - r * 0.26, ty), pos2(rx, ty)], stroke);
            painter.line_segment([pos2(rx, ty), pos2(rx, ty + r * 0.26)], stroke);
            painter.line_segment([pos2(rx - r * 0.26, by), pos2(rx, by)], stroke);
            painter.line_segment([pos2(rx, by), pos2(rx, by - r * 0.26)], stroke);
        }
        Icon::VolumeHigh | Icon::VolumeMuted => {
            let speaker = [
                pos2(c.x - r * 0.66, c.y - r * 0.22),
                pos2(c.x - r * 0.34, c.y - r * 0.22),
                pos2(c.x + r * 0.04, c.y - r * 0.56),
                pos2(c.x + r * 0.04, c.y + r * 0.56),
                pos2(c.x - r * 0.34, c.y + r * 0.22),
                pos2(c.x - r * 0.66, c.y + r * 0.22),
            ];
            painter.add(egui::Shape::convex_polygon(
                vec![speaker[0], speaker[1], speaker[4], speaker[5]],
                color,
                Stroke::NONE,
            ));
            painter.add(egui::Shape::convex_polygon(
                vec![speaker[1], speaker[2], speaker[3], speaker[4]],
                color,
                Stroke::NONE,
            ));
            if icon == Icon::VolumeHigh {
                // Two subtle sound wave arcs approximated with clean segments
                for (dx, half_h) in [(0.34_f32, 0.26_f32), (0.60, 0.46)] {
                    let x = c.x + r * dx;
                    let pts = [
                        pos2(x - r * 0.08, c.y - r * half_h),
                        pos2(x + r * 0.04, c.y),
                        pos2(x - r * 0.08, c.y + r * half_h),
                    ];
                    painter.line_segment([pts[0], pts[1]], stroke);
                    painter.line_segment([pts[1], pts[2]], stroke);
                }
            } else {
                // Crisp X for mute
                let x0 = c.x + r * 0.26;
                let x1 = c.x + r * 0.68;
                let y0 = c.y - r * 0.24;
                let y1 = c.y + r * 0.24;
                painter.line_segment([pos2(x0, y0), pos2(x1, y1)], stroke);
                painter.line_segment([pos2(x0, y1), pos2(x1, y0)], stroke);
            }
        }
        Icon::Lyrics => {
            // Rounded square badge with 3 horizontal lyric bars
            let box_rect = Rect::from_center_size(c, vec2(s * 0.82, s * 0.78));
            painter.rect_stroke(
                box_rect,
                CornerRadius::same(3),
                stroke,
                egui::StrokeKind::Inside,
            );
            let x0 = c.x - r * 0.42;
            painter.line_segment(
                [
                    pos2(x0, c.y - r * 0.22),
                    pos2(c.x + r * 0.42, c.y - r * 0.22),
                ],
                Stroke::new(sw * 0.9, color),
            );
            painter.line_segment(
                [
                    pos2(x0, c.y + r * 0.04),
                    pos2(c.x + r * 0.42, c.y + r * 0.04),
                ],
                Stroke::new(sw * 0.9, color),
            );
            painter.line_segment(
                [
                    pos2(x0, c.y + r * 0.30),
                    pos2(c.x + r * 0.16, c.y + r * 0.30),
                ],
                Stroke::new(sw * 0.9, color),
            );
        }
        Icon::Queue => {
            let x0 = c.x - r * 0.62;
            let x1 = c.x + r * 0.62;
            painter.line_segment([pos2(x0, c.y - r * 0.42), pos2(x1, c.y - r * 0.42)], stroke);
            painter.line_segment([pos2(x0, c.y), pos2(x1, c.y)], stroke);
            painter.line_segment(
                [
                    pos2(x0, c.y + r * 0.42),
                    pos2(c.x + r * 0.24, c.y + r * 0.42),
                ],
                stroke,
            );
        }
        Icon::Sun => {
            painter.circle_stroke(c, r * 0.36, stroke);
            for i in 0..8 {
                let ang = (i as f32) * std::f32::consts::FRAC_PI_4;
                let dir = vec2(ang.cos(), ang.sin());
                painter.line_segment([c + dir * (r * 0.56), c + dir * (r * 0.78)], stroke);
            }
        }
        Icon::Moon => {
            // Crescent moon using 2 overlapping strokes/arc segments
            let pts: Vec<Pos2> = (0..=10)
                .map(|i| {
                    let a = -0.35 + (i as f32 / 10.0) * 4.15;
                    c + vec2(a.cos(), a.sin()) * (r * 0.58)
                })
                .collect();
            for pair in pts.windows(2) {
                painter.line_segment([pair[0], pair[1]], stroke);
            }
            let inner: Vec<Pos2> = (0..=8)
                .map(|i| {
                    let a = -0.25 + (i as f32 / 8.0) * 3.1;
                    pos2(c.x + r * 0.24, c.y - r * 0.20) + vec2(a.cos(), a.sin()) * (r * 0.42)
                })
                .collect();
            for pair in inner.windows(2) {
                painter.line_segment([pair[0], pair[1]], Stroke::new(sw * 0.85, color));
            }
        }
        Icon::MoreDots => {
            let dot_r = (r * 0.16).max(1.4);
            for dx in [-0.48_f32, 0.0, 0.48] {
                painter.circle_filled(pos2(c.x + r * dx, c.y), dot_r, color);
            }
        }
        Icon::Folder => {
            let folder =
                Rect::from_center_size(pos2(c.x, c.y + r * 0.12), vec2(s * 0.82, s * 0.56));
            painter.rect_stroke(
                folder,
                CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Inside,
            );
            painter.line_segment(
                [
                    pos2(folder.left() + 1.0, folder.top()),
                    pos2(folder.left() + s * 0.34, folder.top() - s * 0.12),
                ],
                stroke,
            );
        }
        Icon::Terminal => {
            let box_rect = Rect::from_center_size(c, vec2(s * 0.84, s * 0.70));
            painter.rect_stroke(
                box_rect,
                CornerRadius::same(3),
                stroke,
                egui::StrokeKind::Inside,
            );
            // `>_`
            painter.line_segment(
                [
                    pos2(c.x - r * 0.40, c.y - r * 0.18),
                    pos2(c.x - r * 0.14, c.y),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    pos2(c.x - r * 0.40, c.y + r * 0.18),
                    pos2(c.x - r * 0.14, c.y),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    pos2(c.x + r * 0.04, c.y + r * 0.18),
                    pos2(c.x + r * 0.38, c.y + r * 0.18),
                ],
                stroke,
            );
        }
        Icon::Check => {
            painter.line_segment(
                [
                    pos2(c.x - r * 0.52, c.y + r * 0.02),
                    pos2(c.x - r * 0.12, c.y + r * 0.42),
                ],
                Stroke::new(sw * 1.15, color),
            );
            painter.line_segment(
                [
                    pos2(c.x - r * 0.12, c.y + r * 0.42),
                    pos2(c.x + r * 0.58, c.y - r * 0.40),
                ],
                Stroke::new(sw * 1.15, color),
            );
        }
        Icon::Close => {
            let d = r * 0.46;
            painter.line_segment([pos2(c.x - d, c.y - d), pos2(c.x + d, c.y + d)], stroke);
            painter.line_segment([pos2(c.x - d, c.y + d), pos2(c.x + d, c.y - d)], stroke);
        }
        Icon::ChevronLeft => {
            painter.line_segment(
                [
                    pos2(c.x + r * 0.24, c.y - r * 0.48),
                    pos2(c.x - r * 0.26, c.y),
                ],
                Stroke::new(sw * 1.15, color),
            );
            painter.line_segment(
                [
                    pos2(c.x - r * 0.26, c.y),
                    pos2(c.x + r * 0.24, c.y + r * 0.48),
                ],
                Stroke::new(sw * 1.15, color),
            );
        }
        Icon::MusicNote => {
            // Double eighth note (album cover placeholder / playing indicator)
            let x1 = c.x - r * 0.24;
            let x2 = c.x + r * 0.42;
            let y_top = c.y - r * 0.50;
            let y_bot = c.y + r * 0.34;
            painter.line_segment([pos2(x1, y_bot), pos2(x1, y_top + r * 0.12)], stroke);
            painter.line_segment([pos2(x2, y_bot - r * 0.10), pos2(x2, y_top)], stroke);
            painter.line_segment(
                [pos2(x1, y_top + r * 0.12), pos2(x2, y_top)],
                Stroke::new(sw * 1.3, color),
            );
            painter.circle_filled(pos2(x1 - r * 0.16, y_bot), r * 0.20, color);
            painter.circle_filled(pos2(x2 - r * 0.16, y_bot - r * 0.10), r * 0.20, color);
        }
        Icon::Retry => {
            let pts: Vec<Pos2> = (0..=12)
                .map(|i| {
                    let a = -0.6 + (i as f32 / 12.0) * 4.8;
                    c + vec2(a.cos(), a.sin()) * (r * 0.56)
                })
                .collect();
            for pair in pts.windows(2) {
                painter.line_segment([pair[0], pair[1]], stroke);
            }
            if let Some(&tip) = pts.last() {
                painter.line_segment([tip, tip + vec2(-r * 0.28, -r * 0.16)], stroke);
                painter.line_segment([tip, tip + vec2(-r * 0.04, -r * 0.32)], stroke);
            }
        }
        Icon::HeartOutline | Icon::HeartFilled => {
            let pts = vec![
                pos2(c.x, c.y + r * 0.64),
                pos2(c.x - r * 0.64, c.y + r * 0.04),
                pos2(c.x - r * 0.68, c.y - r * 0.34),
                pos2(c.x - r * 0.36, c.y - r * 0.60),
                pos2(c.x, c.y - r * 0.30),
                pos2(c.x + r * 0.36, c.y - r * 0.60),
                pos2(c.x + r * 0.68, c.y - r * 0.34),
                pos2(c.x + r * 0.64, c.y + r * 0.04),
            ];
            if matches!(icon, Icon::HeartFilled) {
                painter.add(egui::Shape::convex_polygon(
                    vec![
                        pos2(c.x, c.y + r * 0.64),
                        pos2(c.x - r * 0.66, c.y - r * 0.04),
                        pos2(c.x, c.y - r * 0.26),
                        pos2(c.x + r * 0.66, c.y - r * 0.04),
                    ],
                    color,
                    Stroke::NONE,
                ));
                painter.circle_filled(pos2(c.x - r * 0.34, c.y - r * 0.22), r * 0.36, color);
                painter.circle_filled(pos2(c.x + r * 0.34, c.y - r * 0.22), r * 0.36, color);
            } else {
                painter.add(egui::Shape::closed_line(pts, stroke));
            }
        }
        Icon::Plus => {
            painter.line_segment(
                [pos2(c.x - r * 0.56, c.y), pos2(c.x + r * 0.56, c.y)],
                stroke,
            );
            painter.line_segment(
                [pos2(c.x, c.y - r * 0.56), pos2(c.x, c.y + r * 0.56)],
                stroke,
            );
        }
        Icon::Trash => {
            let y_top = c.y - r * 0.44;
            painter.line_segment(
                [pos2(c.x - r * 0.60, y_top), pos2(c.x + r * 0.60, y_top)],
                stroke,
            );
            painter.line_segment(
                [
                    pos2(c.x - r * 0.22, y_top - r * 0.22),
                    pos2(c.x + r * 0.22, y_top - r * 0.22),
                ],
                stroke,
            );
            let body = Rect::from_min_max(
                pos2(c.x - r * 0.44, y_top),
                pos2(c.x + r * 0.44, c.y + r * 0.62),
            );
            painter.rect_stroke(
                body,
                CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Inside,
            );
            painter.line_segment(
                [
                    pos2(c.x - r * 0.15, y_top + r * 0.22),
                    pos2(c.x - r * 0.15, c.y + r * 0.42),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    pos2(c.x + r * 0.15, y_top + r * 0.22),
                    pos2(c.x + r * 0.15, c.y + r * 0.42),
                ],
                stroke,
            );
        }
        Icon::PlayNext => {
            // Queue lines + small play triangle
            let x0 = c.x - r * 0.68;
            let x1 = c.x + r * 0.16;
            for dy in [-0.46_f32, 0.0, 0.46] {
                painter.line_segment([pos2(x0, c.y + r * dy), pos2(x1, c.y + r * dy)], stroke);
            }
            let tri = vec![
                pos2(c.x + r * 0.34, c.y - r * 0.36),
                pos2(c.x + r * 0.78, c.y),
                pos2(c.x + r * 0.34, c.y + r * 0.36),
            ];
            painter.add(egui::Shape::convex_polygon(tri, color, Stroke::NONE));
        }
        Icon::DesktopLyrics => {
            // Rounded monitor frame with "词" lyric wave lines inside
            let box_r = Rect::from_center_size(c, vec2(s * 0.84, s * 0.68));
            painter.rect_stroke(
                box_r,
                CornerRadius::same(3),
                stroke,
                egui::StrokeKind::Inside,
            );
            painter.line_segment(
                [
                    pos2(c.x - r * 0.42, c.y - r * 0.12),
                    pos2(c.x + r * 0.42, c.y - r * 0.12),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    pos2(c.x - r * 0.28, c.y + r * 0.20),
                    pos2(c.x + r * 0.28, c.y + r * 0.20),
                ],
                stroke,
            );
        }
        Icon::Lock | Icon::Unlock => {
            let body = Rect::from_min_max(
                pos2(c.x - r * 0.50, c.y - r * 0.05),
                pos2(c.x + r * 0.50, c.y + r * 0.62),
            );
            painter.rect_stroke(
                body,
                CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Inside,
            );
            let shackle_x = if matches!(icon, Icon::Unlock) {
                r * 0.18
            } else {
                0.0
            };
            let arc: Vec<Pos2> = (0..=8)
                .map(|i| {
                    let a = std::f32::consts::PI + (i as f32 / 8.0) * std::f32::consts::PI;
                    pos2(
                        c.x + shackle_x + a.cos() * r * 0.30,
                        c.y - r * 0.08 + a.sin() * r * 0.34,
                    )
                })
                .collect();
            for pair in arc.windows(2) {
                painter.line_segment([pair[0], pair[1]], stroke);
            }
        }
        Icon::Copy => {
            let back = Rect::from_min_max(
                pos2(c.x - r * 0.22, c.y - r * 0.60),
                pos2(c.x + r * 0.58, c.y + r * 0.26),
            );
            let front = Rect::from_min_max(
                pos2(c.x - r * 0.58, c.y - r * 0.24),
                pos2(c.x + r * 0.22, c.y + r * 0.60),
            );
            painter.rect_stroke(
                back,
                CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Inside,
            );
            painter.rect_stroke(
                front,
                CornerRadius::same(2),
                stroke,
                egui::StrokeKind::Inside,
            );
        }
        Icon::Edit => {
            painter.line_segment(
                [
                    pos2(c.x - r * 0.46, c.y + r * 0.46),
                    pos2(c.x + r * 0.42, c.y - r * 0.42),
                ],
                Stroke::new(sw * 1.25, color),
            );
            painter.line_segment(
                [
                    pos2(c.x - r * 0.56, c.y + r * 0.56),
                    pos2(c.x + r * 0.56, c.y + r * 0.56),
                ],
                stroke,
            );
        }
        Icon::SwapSource => {
            // Double opposing arrows
            let y1 = c.y - r * 0.26;
            let y2 = c.y + r * 0.26;
            painter.line_segment([pos2(c.x - r * 0.58, y1), pos2(c.x + r * 0.58, y1)], stroke);
            painter.line_segment(
                [
                    pos2(c.x + r * 0.28, y1 - r * 0.24),
                    pos2(c.x + r * 0.58, y1),
                ],
                stroke,
            );
            painter.line_segment([pos2(c.x + r * 0.58, y2), pos2(c.x - r * 0.58, y2)], stroke);
            painter.line_segment(
                [
                    pos2(c.x - r * 0.28, y2 + r * 0.24),
                    pos2(c.x - r * 0.58, y2),
                ],
                stroke,
            );
        }
    }
}

/// Icon button with an explicit active/custom foreground color (e.g. rose favorite heart).
pub fn icon_button_colored(
    ui: &mut Ui,
    icon: Icon,
    box_size: f32,
    icon_size: f32,
    fg_override: Option<Color32>,
    active_bg: bool,
    tooltip: &str,
) -> Response {
    let t = active_theme();
    let (rect, response) = ui.allocate_exact_size(vec2(box_size, box_size), Sense::click());
    if ui.is_rect_visible(rect) {
        let bg = if active_bg {
            t.accent_soft
        } else if response.is_pointer_button_down_on() {
            t.selected_bg
        } else if response.hovered() {
            t.row_hover
        } else {
            Color32::TRANSPARENT
        };
        if bg != Color32::TRANSPARENT {
            ui.painter()
                .rect_filled(rect, CornerRadius::same((box_size * 0.28) as u8), bg);
        }
        let fg = fg_override.unwrap_or(if response.hovered() {
            t.text_primary
        } else {
            t.text_secondary
        });
        let icon_rect = Rect::from_center_size(rect.center(), vec2(icon_size, icon_size));
        paint_icon(ui.painter(), icon_rect, icon, fg);
    }
    let resp = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    if tooltip.is_empty() {
        resp
    } else {
        resp.on_hover_text(tooltip)
    }
}

/// Borderless icon-only square button with smooth circular/rounded hover state.
pub fn icon_button(
    ui: &mut Ui,
    icon: Icon,
    box_size: f32,
    icon_size: f32,
    active: bool,
    tooltip: &str,
) -> Response {
    let t = active_theme();
    let (rect, response) = ui.allocate_exact_size(vec2(box_size, box_size), Sense::click());
    if ui.is_rect_visible(rect) {
        let bg = if active {
            t.accent_soft
        } else if response.is_pointer_button_down_on() {
            t.selected_bg
        } else if response.hovered() {
            t.row_hover
        } else {
            Color32::TRANSPARENT
        };
        if bg != Color32::TRANSPARENT {
            ui.painter()
                .rect_filled(rect, CornerRadius::same((box_size * 0.28) as u8), bg);
        }
        let fg = if active {
            t.accent
        } else if response.hovered() {
            t.text_primary
        } else {
            t.text_secondary
        };
        let icon_rect = Rect::from_center_size(rect.center(), vec2(icon_size, icon_size));
        paint_icon(ui.painter(), icon_rect, icon, fg);
    }
    let resp = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    if tooltip.is_empty() {
        resp
    } else {
        resp.on_hover_text(tooltip)
    }
}

/// Primary accent circular Play / Pause button (Spotify / Apple Music / LX Music centerpiece).
pub fn circle_play_button(
    ui: &mut Ui,
    playing: bool,
    enabled: bool,
    diameter: f32,
    tooltip: &str,
) -> Response {
    let t = active_theme();
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(vec2(diameter, diameter), sense);
    if ui.is_rect_visible(rect) {
        let bg = if !enabled {
            t.progress_track
        } else if response.hovered() {
            t.accent_hover
        } else {
            t.accent
        };
        let fg = if enabled { t.accent_text } else { t.text_muted };
        ui.painter()
            .circle_filled(rect.center(), diameter * 0.5, bg);
        let icon = if playing { Icon::Pause } else { Icon::Play };
        let icon_s = diameter * 0.44;
        let offset = if playing { 0.0 } else { diameter * 0.03 };
        let icon_rect = Rect::from_center_size(
            pos2(rect.center().x + offset, rect.center().y),
            vec2(icon_s, icon_s),
        );
        paint_icon(ui.painter(), icon_rect, icon, fg);
    }
    let resp = if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    };
    if tooltip.is_empty() {
        resp
    } else {
        resp.on_hover_text(tooltip)
    }
}
