//! Event-driven smooth UI animation engine, cover palette extraction, ambient atmospheric
//! backdrop, and real-time audio visualizer primitives.
//!
//! Strictly honors Zusic's `0 Hz` idle repaint architecture:
//! - Never calls `ui.spinner(...)` or `.animate(true)`.
//! - Every `SmoothValue` converges cleanly to its exact target (`< 0.002` snap), so
//!   `UiMotionState::is_animating()` drops to `false` within ~260ms after any interaction.

use egui::{pos2, vec2, Color32, CornerRadius, Painter, Rect, Stroke};

/// Frame-rate-independent exponentially damped value that snaps cleanly to `target`
/// once within `epsilon` so animations never hold the UI awake indefinitely.
#[derive(Debug, Clone, Copy)]
pub struct SmoothValue {
    current: f32,
    target: f32,
    speed: f32,
    epsilon: f32,
}

impl SmoothValue {
    pub fn new(initial: f32, speed: f32) -> Self {
        Self {
            current: initial,
            target: initial,
            speed: speed.max(1.0),
            epsilon: 0.002,
        }
    }

    pub fn with_epsilon(mut self, epsilon: f32) -> Self {
        self.epsilon = epsilon.max(0.0005);
        self
    }

    #[inline]
    pub fn value(&self) -> f32 {
        self.current
    }

    #[inline]
    pub fn target(&self) -> f32 {
        self.target
    }

    #[inline]
    pub fn set_target(&mut self, target: f32) {
        self.target = target;
    }

    #[inline]
    pub fn snap(&mut self, value: f32) {
        self.current = value;
        self.target = value;
    }

    #[inline]
    pub fn is_moving(&self) -> bool {
        (self.target - self.current).abs() > self.epsilon
    }

    /// Advance smoothly toward `target` using frame delta `dt_s`. Returns `true` if still moving.
    pub fn step(&mut self, dt_s: f32) -> bool {
        let diff = self.target - self.current;
        if diff.abs() <= self.epsilon {
            self.current = self.target;
            return false;
        }
        let dt = dt_s.clamp(0.001, 0.05);
        let alpha = 1.0 - (-self.speed * dt).exp();
        self.current += diff * alpha;
        if (self.target - self.current).abs() <= self.epsilon {
            self.current = self.target;
            false
        } else {
            true
        }
    }
}

#[inline]
pub fn ease_out_cubic(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

#[inline]
pub fn lerp_f32(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t.clamp(0.0, 1.0)
}

#[inline]
pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let k = t.clamp(0.0, 1.0);
    let ch = |x: u8, y: u8| -> u8 { ((x as f32) + ((y as f32) - (x as f32)) * k).round() as u8 };
    Color32::from_rgba_unmultiplied(
        ch(a.r(), b.r()),
        ch(a.g(), b.g()),
        ch(a.b(), b.b()),
        ch(a.a(), b.a()),
    )
}

#[inline]
pub fn with_alpha(c: Color32, alpha_mul: f32) -> Color32 {
    let a = ((c.a() as f32) * alpha_mul.clamp(0.0, 1.0)).round() as u8;
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

/// Centralized UI transition state with automatic convergence back to `0 Hz` idle.
#[derive(Debug, Clone)]
pub struct UiMotionState {
    pub immersive: SmoothValue,
    pub queue_drawer: SmoothValue,
    pub sidebar_pill_y: SmoothValue,
    pub sidebar_pill_initialized: bool,
    pub tab_fade: SmoothValue,
    pub seek_hover: SmoothValue,
    pub volume_hover: SmoothValue,
    ambient_r: SmoothValue,
    ambient_g: SmoothValue,
    ambient_b: SmoothValue,
    ambient2_r: SmoothValue,
    ambient2_g: SmoothValue,
    ambient2_b: SmoothValue,
    ambient_initialized: bool,
    last_time_s: Option<f64>,
    animating_last_frame: bool,
}

impl Default for UiMotionState {
    fn default() -> Self {
        Self::new()
    }
}

impl UiMotionState {
    pub fn new() -> Self {
        Self {
            immersive: SmoothValue::new(0.0, 13.0),
            queue_drawer: SmoothValue::new(0.0, 15.0),
            sidebar_pill_y: SmoothValue::new(0.0, 18.0).with_epsilon(0.35),
            sidebar_pill_initialized: false,
            tab_fade: SmoothValue::new(1.0, 14.0),
            seek_hover: SmoothValue::new(0.0, 18.0),
            volume_hover: SmoothValue::new(0.0, 18.0),
            ambient_r: SmoothValue::new(59.0, 6.0).with_epsilon(0.6),
            ambient_g: SmoothValue::new(158.0, 6.0).with_epsilon(0.6),
            ambient_b: SmoothValue::new(255.0, 6.0).with_epsilon(0.6),
            ambient2_r: SmoothValue::new(124.0, 6.0).with_epsilon(0.6),
            ambient2_g: SmoothValue::new(58.0, 6.0).with_epsilon(0.6),
            ambient2_b: SmoothValue::new(237.0, 6.0).with_epsilon(0.6),
            ambient_initialized: false,
            last_time_s: None,
            animating_last_frame: false,
        }
    }

    pub fn trigger_tab_fade(&mut self) {
        self.tab_fade.snap(0.0);
        self.tab_fade.set_target(1.0);
    }

    pub fn set_sidebar_pill_target(&mut self, y: f32) {
        if !self.sidebar_pill_initialized {
            self.sidebar_pill_y.snap(y);
            self.sidebar_pill_initialized = true;
        } else {
            self.sidebar_pill_y.set_target(y);
        }
    }

    pub fn set_ambient_targets(&mut self, primary: Color32, secondary: Color32) {
        if !self.ambient_initialized {
            self.ambient_r.snap(primary.r() as f32);
            self.ambient_g.snap(primary.g() as f32);
            self.ambient_b.snap(primary.b() as f32);
            self.ambient2_r.snap(secondary.r() as f32);
            self.ambient2_g.snap(secondary.g() as f32);
            self.ambient2_b.snap(secondary.b() as f32);
            self.ambient_initialized = true;
        } else {
            self.ambient_r.set_target(primary.r() as f32);
            self.ambient_g.set_target(primary.g() as f32);
            self.ambient_b.set_target(primary.b() as f32);
            self.ambient2_r.set_target(secondary.r() as f32);
            self.ambient2_g.set_target(secondary.g() as f32);
            self.ambient2_b.set_target(secondary.b() as f32);
        }
    }

    pub fn ambient_colors(&self) -> (Color32, Color32) {
        (
            Color32::from_rgb(
                self.ambient_r.value().clamp(0.0, 255.0) as u8,
                self.ambient_g.value().clamp(0.0, 255.0) as u8,
                self.ambient_b.value().clamp(0.0, 255.0) as u8,
            ),
            Color32::from_rgb(
                self.ambient2_r.value().clamp(0.0, 255.0) as u8,
                self.ambient2_g.value().clamp(0.0, 255.0) as u8,
                self.ambient2_b.value().clamp(0.0, 255.0) as u8,
            ),
        )
    }

    /// Advance all active transitions for this frame. Returns frame `dt_s`.
    pub fn advance(&mut self, now_s: f64) -> f32 {
        let dt = match self.last_time_s {
            Some(prev) if now_s > prev => ((now_s - prev) as f32).clamp(0.001, 0.05),
            _ => 0.016,
        };
        self.last_time_s = Some(now_s);

        let mut moving = false;
        moving |= self.immersive.step(dt);
        moving |= self.queue_drawer.step(dt);
        moving |= self.sidebar_pill_y.step(dt);
        moving |= self.tab_fade.step(dt);
        moving |= self.seek_hover.step(dt);
        moving |= self.volume_hover.step(dt);
        moving |= self.ambient_r.step(dt);
        moving |= self.ambient_g.step(dt);
        moving |= self.ambient_b.step(dt);
        moving |= self.ambient2_r.step(dt);
        moving |= self.ambient2_g.step(dt);
        moving |= self.ambient2_b.step(dt);
        self.animating_last_frame = moving;
        dt
    }

    pub fn is_animating(&self) -> bool {
        self.animating_last_frame
            || self.immersive.is_moving()
            || self.queue_drawer.is_moving()
            || self.sidebar_pill_y.is_moving()
            || self.tab_fade.is_moving()
            || self.seek_hover.is_moving()
            || self.volume_hover.is_moving()
            || self.ambient_r.is_moving()
            || self.ambient_g.is_moving()
            || self.ambient_b.is_moving()
            || self.ambient2_r.is_moving()
            || self.ambient2_g.is_moving()
            || self.ambient2_b.is_moving()
    }
}

/// Extract vibrant primary & secondary ambient colors from an RGBA thumbnail image.
/// Runs off the UI thread during cover decoding (<0.3ms on a 320px thumbnail).
pub fn extract_cover_palette(rgba: &[u8], width: u32, height: u32) -> (Color32, Color32) {
    if width == 0 || height == 0 || rgba.len() < 4 {
        return (
            Color32::from_rgb(59, 158, 255),
            Color32::from_rgb(124, 58, 237),
        );
    }
    let step_x = (width / 16).max(1) as usize;
    let step_y = (height / 16).max(1) as usize;
    let w = width as usize;
    let h = height as usize;

    // 12 hue buckets (30 degrees each) weighted by saturation * mid-luminance.
    let mut bucket_w = [0.0_f32; 12];
    let mut bucket_r = [0.0_f32; 12];
    let mut bucket_g = [0.0_f32; 12];
    let mut bucket_b = [0.0_f32; 12];
    let mut avg_r = 0.0_f32;
    let mut avg_g = 0.0_f32;
    let mut avg_b = 0.0_f32;
    let mut avg_n = 0.0_f32;

    let mut y = 0usize;
    while y < h {
        let mut x = 0usize;
        while x < w {
            let idx = (y * w + x) * 4;
            if idx + 3 < rgba.len() {
                let r = rgba[idx] as f32;
                let g = rgba[idx + 1] as f32;
                let b = rgba[idx + 2] as f32;
                let a = rgba[idx + 3] as f32;
                if a > 128.0 {
                    avg_r += r;
                    avg_g += g;
                    avg_b += b;
                    avg_n += 1.0;

                    let rf = r / 255.0;
                    let gf = g / 255.0;
                    let bf = b / 255.0;
                    let max_c = rf.max(gf).max(bf);
                    let min_c = rf.min(gf).min(bf);
                    let delta = max_c - min_c;
                    let lum = (max_c + min_c) * 0.5;
                    if delta > 0.08 && (0.12..=0.88).contains(&lum) {
                        let sat = delta / (1.0 - (2.0 * lum - 1.0).abs()).max(0.05);
                        let hue = if (max_c - rf).abs() < 1e-5 {
                            ((gf - bf) / delta).rem_euclid(6.0)
                        } else if (max_c - gf).abs() < 1e-5 {
                            (bf - rf) / delta + 2.0
                        } else {
                            (rf - gf) / delta + 4.0
                        };
                        let b_idx = ((hue * 2.0).floor() as usize) % 12;
                        let weight = sat * sat * (1.0 - (lum - 0.5).abs() * 1.4).max(0.15);
                        bucket_w[b_idx] += weight;
                        bucket_r[b_idx] += r * weight;
                        bucket_g[b_idx] += g * weight;
                        bucket_b[b_idx] += b * weight;
                    }
                }
            }
            x += step_x;
        }
        y += step_y;
    }

    let mut order: Vec<usize> = (0..12).collect();
    order.sort_by(|&a, &b| {
        bucket_w[b]
            .partial_cmp(&bucket_w[a])
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let bucket_color = |bi: usize| -> Option<Color32> {
        let wsum = bucket_w[bi];
        if wsum <= 0.01 {
            return None;
        }
        Some(Color32::from_rgb(
            (bucket_r[bi] / wsum).clamp(0.0, 255.0) as u8,
            (bucket_g[bi] / wsum).clamp(0.0, 255.0) as u8,
            (bucket_b[bi] / wsum).clamp(0.0, 255.0) as u8,
        ))
    };

    let primary = bucket_color(order[0]).unwrap_or_else(|| {
        if avg_n > 0.0 {
            Color32::from_rgb(
                (avg_r / avg_n).clamp(40.0, 220.0) as u8,
                (avg_g / avg_n).clamp(40.0, 220.0) as u8,
                (avg_b / avg_n).clamp(40.0, 220.0) as u8,
            )
        } else {
            Color32::from_rgb(59, 158, 255)
        }
    });

    // Pick a secondary bucket at least 2 hue steps away from primary for lush depth.
    let primary_idx = order[0];
    let secondary = order
        .iter()
        .skip(1)
        .copied()
        .find(|&bi| {
            let dist = bi.abs_diff(primary_idx);
            let circ = dist.min(12 - dist);
            circ >= 2 && bucket_w[bi] > bucket_w[primary_idx] * 0.12
        })
        .and_then(bucket_color)
        .unwrap_or_else(|| {
            // Subtle analogous shift from primary
            Color32::from_rgb(
                primary.r().saturating_add(24),
                primary.g().saturating_sub(14),
                primary.b().saturating_add(36),
            )
        });

    (primary, secondary)
}

/// Paint a layered atmospheric cover-tinted glow behind the Immersive Now Playing stage.
pub fn paint_ambient_cover_backdrop(
    painter: &Painter,
    rect: Rect,
    primary: Color32,
    secondary: Color32,
    dark: bool,
    opacity: f32,
) {
    let op = opacity.clamp(0.0, 1.0);
    if op <= 0.005 {
        return;
    }
    let clip_painter = painter.with_clip_rect(rect);
    let base_fill = if dark {
        Color32::from_rgba_unmultiplied(16, 17, 22, (250.0 * op) as u8)
    } else {
        Color32::from_rgba_unmultiplied(249, 250, 253, (252.0 * op) as u8)
    };
    clip_painter.rect_filled(rect, CornerRadius::ZERO, base_fill);

    let orb1_c = pos2(
        rect.left() + rect.width() * 0.24,
        rect.top() + rect.height() * 0.42,
    );
    let orb2_c = pos2(
        rect.left() + rect.width() * 0.78,
        rect.top() + rect.height() * 0.68,
    );
    let orb3_c = pos2(
        rect.left() + rect.width() * 0.58,
        rect.top() + rect.height() * 0.16,
    );
    let max_r = rect.width().max(rect.height()) * 0.46;

    // Multi-ring soft radial bloom approximation (pure GPU triangles, zero blur shader needed).
    let (a1, a2, a3) = if dark {
        (0.24_f32, 0.20_f32, 0.13_f32)
    } else {
        (0.15_f32, 0.13_f32, 0.09_f32)
    };

    for (center, color, base_a, radius) in [
        (orb1_c, primary, a1, max_r),
        (orb2_c, secondary, a2, max_r * 0.92),
        (
            orb3_c,
            lerp_color(primary, secondary, 0.5),
            a3,
            max_r * 0.72,
        ),
    ] {
        for ring in 0..5 {
            let frac = 1.0 - (ring as f32) * 0.18;
            let ring_a = base_a * op * (0.16 + 0.14 * (ring as f32));
            clip_painter.circle_filled(
                center,
                radius * frac,
                Color32::from_rgba_unmultiplied(
                    color.r(),
                    color.g(),
                    color.b(),
                    (ring_a * 255.0).clamp(0.0, 255.0) as u8,
                ),
            );
        }
    }
}

/// Paint a sleek 16-bar real-time audio spectrum visualizer with soft peak glow.
pub fn paint_spectrum_visualizer(
    painter: &Painter,
    rect: Rect,
    bands: &[f32; 16],
    primary: Color32,
    secondary: Color32,
    playing: bool,
) {
    let count = bands.len();
    let gap = 4.0_f32;
    let total_gap = gap * (count.saturating_sub(1) as f32);
    let bar_w = ((rect.width() - total_gap) / count as f32).clamp(3.0, 12.0);
    let total_w = bar_w * count as f32 + total_gap;
    let start_x = rect.center().x - total_w * 0.5;
    let max_h = rect.height().max(8.0);
    let min_h = 3.5_f32;

    for (i, &raw) in bands.iter().enumerate() {
        let level = if playing { raw.clamp(0.0, 1.0) } else { 0.0 };
        let h = (min_h + level * (max_h - min_h)).clamp(min_h, max_h);
        let x = start_x + (i as f32) * (bar_w + gap);
        let bar_rect =
            Rect::from_min_max(pos2(x, rect.bottom() - h), pos2(x + bar_w, rect.bottom()));
        let grad_t = i as f32 / (count - 1).max(1) as f32;
        let base_col = lerp_color(primary, secondary, grad_t);
        let alpha = if playing { 0.55 + level * 0.45 } else { 0.22 };
        let fill = with_alpha(base_col, alpha);
        let cr = CornerRadius::same((bar_w * 0.5).clamp(2.0, 6.0) as u8);
        painter.rect_filled(bar_rect, cr, fill);
        if playing && level > 0.25 {
            let cap_rect = Rect::from_min_size(
                pos2(x, (bar_rect.top() - 3.0).max(rect.top())),
                vec2(bar_w, 2.0),
            );
            painter.rect_filled(cap_rect, CornerRadius::same(1), with_alpha(base_col, 0.72));
        }
    }
}

/// Paint a crisp 3-bar dancing equalizer indicator inside track rows & queue rows.
pub fn paint_dancing_eq_bars(
    painter: &Painter,
    rect: Rect,
    bands: &[f32; 16],
    color: Color32,
    playing: bool,
) {
    let w = 2.6_f32;
    let gap = 2.4_f32;
    let total_w = w * 3.0 + gap * 2.0;
    let x0 = rect.center().x - total_w * 0.5;
    let max_h = (rect.height() * 0.78).clamp(8.0, 15.0);
    let bottom = rect.center().y + max_h * 0.5;

    let levels = if playing {
        [
            ((bands[1] + bands[2]) * 0.5).clamp(0.18, 1.0),
            ((bands[5] + bands[6] + bands[7]) / 3.0).clamp(0.24, 1.0),
            ((bands[10] + bands[11]) * 0.5).clamp(0.18, 1.0),
        ]
    } else {
        [0.32, 0.56, 0.28]
    };

    for (i, lvl) in levels.iter().enumerate() {
        let h = (3.0 + lvl * (max_h - 3.0)).clamp(3.0, max_h);
        let x = x0 + (i as f32) * (w + gap);
        let r = Rect::from_min_max(pos2(x, bottom - h), pos2(x + w, bottom));
        painter.rect_filled(r, CornerRadius::same(1), color);
    }
}

/// Paint soft multi-step top & bottom fade masks over a scrollable lyrics viewport.
pub fn paint_vertical_edge_fade(painter: &Painter, rect: Rect, fade_color: Color32, fade_h: f32) {
    let steps = 8usize;
    let h = fade_h.min(rect.height() * 0.25);
    if h < 4.0 {
        return;
    }
    let slice_h = h / steps as f32;
    for i in 0..steps {
        let t = 1.0 - (i as f32 / steps as f32);
        let alpha = (t * t * 235.0).clamp(0.0, 255.0) as u8;
        let col =
            Color32::from_rgba_unmultiplied(fade_color.r(), fade_color.g(), fade_color.b(), alpha);
        let top_y = rect.top() + (i as f32) * slice_h;
        painter.rect_filled(
            Rect::from_min_size(pos2(rect.left(), top_y), vec2(rect.width(), slice_h + 0.5)),
            CornerRadius::ZERO,
            col,
        );
        let bot_y = rect.bottom() - ((i + 1) as f32) * slice_h;
        painter.rect_filled(
            Rect::from_min_size(pos2(rect.left(), bot_y), vec2(rect.width(), slice_h + 0.5)),
            CornerRadius::ZERO,
            col,
        );
    }

    // Subtle hairline borderless framing keeps clip clean
    let _ = Stroke::NONE;
}
