//! Modern minimalist dual-mode desktop theme (Pure White / Deep Obsidian) with 5 curated accent
//! colors, crisp CJK + symbol fonts, icon decoding, and Win32 integration.

use std::cell::Cell;
use std::path::Path;
use std::sync::Arc;

use egui::{
    Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Stroke, StrokeKind, Visuals,
};
use zusic_core::{AccentColor, ThemeMode};

const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color32 {
    let pr = ((r as u16 * a as u16 + 127) / 255) as u8;
    let pg = ((g as u16 * a as u16 + 127) / 255) as u8;
    let pb = ((b as u16 * a as u16 + 127) / 255) as u8;
    Color32::from_rgba_premultiplied(pr, pg, pb, a)
}

/// Legacy palette constants retained for compatibility with tests and utility helpers.
pub struct Palette;

impl Palette {
    pub const BG: Color32 = Color32::from_rgb(0xFF, 0xFF, 0xFF);
    pub const SURFACE: Color32 = Color32::from_rgb(0xFF, 0xFF, 0xFF);
    pub const SURFACE_ALT: Color32 = Color32::from_rgb(0xF6, 0xF7, 0xF9);
    pub const BORDER: Color32 = Color32::from_rgb(0xEA, 0xEC, 0xF0);
    pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(0x18, 0x19, 0x1C);
    pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(0x61, 0x66, 0x6D);
    pub const ACCENT: Color32 = Color32::from_rgb(0x3B, 0x9E, 0xFF);
    pub const ACCENT_HOVER: Color32 = Color32::from_rgb(0x25, 0x89, 0xF5);
    pub const ACCENT_TEXT: Color32 = Color32::from_rgb(0xFF, 0xFF, 0xFF);
    pub const ACCENT_SOFT: Color32 = rgba(59, 158, 255, 28);
    pub const DANGER: Color32 = Color32::from_rgb(0xD9, 0x30, 0x36);
    pub const DANGER_SOFT: Color32 = rgba(217, 48, 54, 24);
    pub const SUCCESS: Color32 = Color32::from_rgb(0x12, 0x99, 0x5B);
    pub const SUCCESS_SOFT: Color32 = rgba(18, 153, 91, 24);
    pub const WARNING: Color32 = Color32::from_rgb(0xC2, 0x72, 0x00);
    pub const WARNING_SOFT: Color32 = rgba(194, 114, 0, 26);
    pub const LOG_BG: Color32 = Color32::from_rgb(0x14, 0x15, 0x19);
    pub const LOG_FG: Color32 = Color32::from_rgb(0xDC, 0xE2, 0xEC);
    pub const SELECTED_BG: Color32 = rgba(59, 158, 255, 36);

    pub const GLASS_PANEL: Color32 = Color32::from_rgb(0xF7, 0xF8, 0xFA);
    pub const GLASS_CARD: Color32 = Color32::from_rgb(0xFF, 0xFF, 0xFF);
    pub const GLASS_ELEVATED: Color32 = Color32::from_rgb(0xFA, 0xFA, 0xFC);
    pub const GLASS_SUBTLE: Color32 = Color32::from_rgb(0xF2, 0xF4, 0xF7);
    pub const GLASS_BORDER: Color32 = Color32::from_rgb(0xE8, 0xEB, 0xF0);
    pub const GLASS_SPECULAR: Color32 = Color32::from_rgb(0xEE, 0xF1, 0xF5);
    pub const PROGRESS_TRACK: Color32 = Color32::from_rgb(0xE6, 0xE9, 0xEF);
    pub const GLASS_LOG_BG: Color32 = Color32::from_rgb(0x14, 0x15, 0x19);
}

/// Complete theme token set supporting Pure White Light and Deep Obsidian Dark + 5 Accent Colors.
#[derive(Debug, Clone, Copy)]
pub struct ThemeTokens {
    pub bg: Color32,
    pub sidebar_bg: Color32,
    pub player_bg: Color32,
    pub surface: Color32,
    pub input_bg: Color32,
    pub row_hover: Color32,
    pub row_alt: Color32,
    pub divider: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_text: Color32,
    pub accent_soft: Color32,
    pub danger: Color32,
    pub danger_soft: Color32,
    pub success: Color32,
    pub success_soft: Color32,
    pub warning: Color32,
    pub warning_soft: Color32,
    pub selected_bg: Color32,
    // Compatibility semantic aliases
    pub glass_panel: Color32,
    pub glass_card: Color32,
    pub glass_elevated: Color32,
    pub glass_subtle: Color32,
    pub glass_border: Color32,
    pub glass_specular: Color32,
    pub progress_track: Color32,
    pub glass_log_bg: Color32,
    pub log_fg: Color32,
    pub shadow_card_alpha: u8,
    pub shadow_elevated_alpha: u8,
}

const fn accent_palette(
    mode: ThemeMode,
    accent: AccentColor,
) -> (Color32, Color32, Color32, Color32, Color32) {
    match (mode, accent) {
        // (accent, accent_hover, accent_text, accent_soft, selected_bg)
        (ThemeMode::Light, AccentColor::Emerald) => (
            Color32::from_rgb(0x12, 0xA1, 0x64),
            Color32::from_rgb(0x0E, 0x87, 0x53),
            Color32::from_rgb(0xFF, 0xFF, 0xFF),
            rgba(18, 161, 100, 26),
            rgba(18, 161, 100, 32),
        ),
        (ThemeMode::Dark, AccentColor::Emerald) => (
            Color32::from_rgb(0x2B, 0xD4, 0x88),
            Color32::from_rgb(0x4C, 0xE0, 0x9E),
            Color32::from_rgb(0x0A, 0x1A, 0x12),
            rgba(43, 212, 136, 34),
            rgba(43, 212, 136, 44),
        ),
        (ThemeMode::Light, AccentColor::Ocean) => (
            Color32::from_rgb(0x3B, 0x9E, 0xFF),
            Color32::from_rgb(0x25, 0x89, 0xF5),
            Color32::from_rgb(0xFF, 0xFF, 0xFF),
            rgba(59, 158, 255, 28),
            rgba(59, 158, 255, 36),
        ),
        (ThemeMode::Dark, AccentColor::Ocean) => (
            Color32::from_rgb(0x64, 0xB5, 0xFF),
            Color32::from_rgb(0x85, 0xC7, 0xFF),
            Color32::from_rgb(0x08, 0x16, 0x26),
            rgba(100, 181, 255, 34),
            rgba(100, 181, 255, 46),
        ),
        (ThemeMode::Light, AccentColor::Rose) => (
            Color32::from_rgb(0xE6, 0x39, 0x56),
            Color32::from_rgb(0xC8, 0x28, 0x43),
            Color32::from_rgb(0xFF, 0xFF, 0xFF),
            rgba(230, 57, 86, 24),
            rgba(230, 57, 86, 30),
        ),
        (ThemeMode::Dark, AccentColor::Rose) => (
            Color32::from_rgb(0xFF, 0x5E, 0x7A),
            Color32::from_rgb(0xFF, 0x80, 0x96),
            Color32::from_rgb(0x24, 0x09, 0x10),
            rgba(255, 94, 122, 34),
            rgba(255, 94, 122, 46),
        ),
        (ThemeMode::Light, AccentColor::Amber) => (
            Color32::from_rgb(0xD9, 0x77, 0x06),
            Color32::from_rgb(0xB4, 0x53, 0x09),
            Color32::from_rgb(0xFF, 0xFF, 0xFF),
            rgba(217, 119, 6, 26),
            rgba(217, 119, 6, 32),
        ),
        (ThemeMode::Dark, AccentColor::Amber) => (
            Color32::from_rgb(0xF5, 0xA6, 0x23),
            Color32::from_rgb(0xFF, 0xBC, 0x4A),
            Color32::from_rgb(0x21, 0x15, 0x04),
            rgba(245, 166, 35, 34),
            rgba(245, 166, 35, 46),
        ),
        (ThemeMode::Light, AccentColor::Violet) => (
            Color32::from_rgb(0x7C, 0x3A, 0xED),
            Color32::from_rgb(0x65, 0x28, 0xCC),
            Color32::from_rgb(0xFF, 0xFF, 0xFF),
            rgba(124, 58, 237, 24),
            rgba(124, 58, 237, 30),
        ),
        (ThemeMode::Dark, AccentColor::Violet) => (
            Color32::from_rgb(0xA7, 0x8B, 0xFA),
            Color32::from_rgb(0xC0, 0xAC, 0xFC),
            Color32::from_rgb(0x16, 0x0D, 0x2B),
            rgba(167, 139, 250, 34),
            rgba(167, 139, 250, 46),
        ),
    }
}

pub const fn build_theme_tokens(mode: ThemeMode, accent: AccentColor) -> ThemeTokens {
    let (acc, acc_hover, acc_text, acc_soft, sel_bg) = accent_palette(mode, accent);
    match mode {
        ThemeMode::Light => ThemeTokens {
            bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            sidebar_bg: Color32::from_rgb(0xF7, 0xF8, 0xFA),
            player_bg: Color32::from_rgb(0xFA, 0xFA, 0xFC),
            surface: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            input_bg: Color32::from_rgb(0xF2, 0xF4, 0xF7),
            row_hover: Color32::from_rgb(0xF4, 0xF6, 0xF9),
            row_alt: Color32::from_rgb(0xFA, 0xFB, 0xFD),
            divider: Color32::from_rgb(0xEC, 0xEF, 0xF3),
            text_primary: Color32::from_rgb(0x18, 0x19, 0x1C),
            text_secondary: Color32::from_rgb(0x61, 0x66, 0x6D),
            text_muted: Color32::from_rgb(0x94, 0x99, 0xA0),
            accent: acc,
            accent_hover: acc_hover,
            accent_text: acc_text,
            accent_soft: acc_soft,
            danger: Color32::from_rgb(0xD9, 0x30, 0x36),
            danger_soft: rgba(217, 48, 54, 24),
            success: Color32::from_rgb(0x12, 0x99, 0x5B),
            success_soft: rgba(18, 153, 91, 24),
            warning: Color32::from_rgb(0xC2, 0x72, 0x00),
            warning_soft: rgba(194, 114, 0, 26),
            selected_bg: sel_bg,
            glass_panel: Color32::from_rgb(0xF7, 0xF8, 0xFA),
            glass_card: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            glass_elevated: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            glass_subtle: Color32::from_rgb(0xF2, 0xF4, 0xF7),
            glass_border: Color32::from_rgb(0xE8, 0xEB, 0xF0),
            glass_specular: Color32::from_rgb(0xEC, 0xEF, 0xF4),
            progress_track: Color32::from_rgb(0xE6, 0xE9, 0xEF),
            glass_log_bg: Color32::from_rgb(0x14, 0x15, 0x19),
            log_fg: Color32::from_rgb(0xDC, 0xE2, 0xEC),
            shadow_card_alpha: 12,
            shadow_elevated_alpha: 24,
        },
        ThemeMode::Dark => ThemeTokens {
            bg: Color32::from_rgb(0x12, 0x12, 0x15),
            sidebar_bg: Color32::from_rgb(0x17, 0x17, 0x1B),
            player_bg: Color32::from_rgb(0x16, 0x16, 0x1A),
            surface: Color32::from_rgb(0x1C, 0x1C, 0x21),
            input_bg: Color32::from_rgb(0x22, 0x22, 0x28),
            row_hover: Color32::from_rgb(0x1F, 0x1F, 0x26),
            row_alt: Color32::from_rgb(0x18, 0x18, 0x1D),
            divider: Color32::from_rgb(0x26, 0x26, 0x2E),
            text_primary: Color32::from_rgb(0xF2, 0xF3, 0xF5),
            text_secondary: Color32::from_rgb(0xA1, 0xA5, 0xAE),
            text_muted: Color32::from_rgb(0x6E, 0x73, 0x7E),
            accent: acc,
            accent_hover: acc_hover,
            accent_text: acc_text,
            accent_soft: acc_soft,
            danger: Color32::from_rgb(0xF2, 0x6D, 0x6D),
            danger_soft: rgba(242, 109, 109, 34),
            success: Color32::from_rgb(0x34, 0xD3, 0x89),
            success_soft: rgba(52, 211, 137, 32),
            warning: Color32::from_rgb(0xF5, 0xB0, 0x41),
            warning_soft: rgba(245, 176, 65, 34),
            selected_bg: sel_bg,
            glass_panel: Color32::from_rgb(0x17, 0x17, 0x1B),
            glass_card: Color32::from_rgb(0x1C, 0x1C, 0x21),
            glass_elevated: Color32::from_rgb(0x20, 0x20, 0x26),
            glass_subtle: Color32::from_rgb(0x22, 0x22, 0x28),
            glass_border: Color32::from_rgb(0x2A, 0x2A, 0x33),
            glass_specular: Color32::from_rgb(0x2B, 0x2B, 0x35),
            progress_track: Color32::from_rgb(0x2C, 0x2C, 0x36),
            glass_log_bg: Color32::from_rgb(0x0D, 0x0D, 0x10),
            log_fg: Color32::from_rgb(0xDC, 0xE2, 0xEC),
            shadow_card_alpha: 42,
            shadow_elevated_alpha: 84,
        },
    }
}

pub const LIGHT_THEME: ThemeTokens = build_theme_tokens(ThemeMode::Light, AccentColor::Ocean);
pub const DARK_THEME: ThemeTokens = build_theme_tokens(ThemeMode::Dark, AccentColor::Ocean);

thread_local! {
    static ACTIVE_THEME_MODE: Cell<ThemeMode> = const { Cell::new(ThemeMode::Light) };
    static ACTIVE_ACCENT_COLOR: Cell<AccentColor> = const { Cell::new(AccentColor::Ocean) };
}

pub fn set_active_theme_mode(mode: ThemeMode) {
    ACTIVE_THEME_MODE.with(|cell| cell.set(mode));
}

pub fn active_theme_mode() -> ThemeMode {
    ACTIVE_THEME_MODE.with(Cell::get)
}

pub fn set_active_accent_color(accent: AccentColor) {
    ACTIVE_ACCENT_COLOR.with(|cell| cell.set(accent));
}

pub fn active_accent_color() -> AccentColor {
    ACTIVE_ACCENT_COLOR.with(Cell::get)
}

pub fn theme_tokens(mode: ThemeMode) -> ThemeTokens {
    build_theme_tokens(mode, active_accent_color())
}

pub fn theme_tokens_with_accent(mode: ThemeMode, accent: AccentColor) -> ThemeTokens {
    build_theme_tokens(mode, accent)
}

pub fn active_theme() -> ThemeTokens {
    build_theme_tokens(active_theme_mode(), active_accent_color())
}

pub fn accent_swatch_color(accent: AccentColor, mode: ThemeMode) -> Color32 {
    accent_palette(mode, accent).0
}

const EMBEDDED_ICO: &[u8] = include_bytes!("../../../assets/zusic.ico");

/// Decode the embedded `.ico` asset into `egui::IconData`.
pub fn load_app_icon() -> Option<egui::IconData> {
    let img = image::load_from_memory_with_format(EMBEDDED_ICO, image::ImageFormat::Ico).ok()?;
    let rgba = img.into_rgba8();
    let (width, height) = rgba.dimensions();
    Some(egui::IconData {
        rgba: rgba.into_raw(),
        width,
        height,
    })
}

/// Configure `egui` fonts with Microsoft YaHei UI (`msyh.ttc`) and Segoe UI Symbol (`seguisym.ttf`)
/// fallbacks for crisp CJK rendering and IME support.
pub fn configure_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".to_string());
    let fonts_dir = Path::new(&windir).join("Fonts");
    let cjk_candidates = [
        ("msyh", fonts_dir.join("msyh.ttc")),
        ("msyh_ttf", fonts_dir.join("msyh.ttf")),
        ("simhei", fonts_dir.join("simhei.ttf")),
    ];
    let symbol_candidates = [("seguisym", fonts_dir.join("seguisym.ttf"))];

    let mut loaded_names: Vec<String> = Vec::new();
    for (name, path) in cjk_candidates {
        if path.exists() {
            if let Ok(bytes) = std::fs::read(&path) {
                fonts
                    .font_data
                    .insert(name.to_string(), Arc::new(FontData::from_owned(bytes)));
                loaded_names.push(name.to_string());
                break;
            }
        }
    }
    for (name, path) in symbol_candidates {
        if path.exists() {
            if let Ok(bytes) = std::fs::read(&path) {
                fonts
                    .font_data
                    .insert(name.to_string(), Arc::new(FontData::from_owned(bytes)));
                loaded_names.push(name.to_string());
            }
        }
    }

    if !loaded_names.is_empty() {
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            let list = fonts.families.entry(family).or_default();
            for name in &loaded_names {
                if !list.contains(name) {
                    list.push(name.clone());
                }
            }
        }
    }

    ctx.set_fonts(fonts);
}

/// Apply the default Pure White Modern Minimalist theme to `egui::Context`.
pub fn apply_theme(ctx: &egui::Context) {
    apply_theme_with_accent(ctx, ThemeMode::Light, active_accent_color());
}

/// Apply Light or Dark mode using the currently active accent color.
pub fn apply_theme_mode(ctx: &egui::Context, mode: ThemeMode) {
    apply_theme_with_accent(ctx, mode, active_accent_color());
}

/// Apply Modern Minimalist visuals with explicit Light/Dark mode and 5-color Accent palette.
pub fn apply_theme_with_accent(ctx: &egui::Context, mode: ThemeMode, accent: AccentColor) {
    set_active_theme_mode(mode);
    set_active_accent_color(accent);
    let t = build_theme_tokens(mode, accent);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.button_padding = egui::vec2(10.0, 5.0);
    style.spacing.scroll.bar_width = 5.0;
    style.spacing.scroll.bar_inner_margin = 3.0;
    style.spacing.scroll.bar_outer_margin = 2.0;

    let mut visuals = match mode {
        ThemeMode::Light => Visuals::light(),
        ThemeMode::Dark => Visuals::dark(),
    };
    visuals.window_fill = t.glass_elevated;
    visuals.window_stroke = Stroke::new(1.0_f32, t.divider);
    visuals.window_corner_radius = CornerRadius::same(14);
    visuals.window_shadow = egui::epaint::Shadow {
        offset: [0, 10],
        blur: 28,
        spread: 0,
        color: Color32::from_black_alpha(t.shadow_elevated_alpha),
    };
    visuals.popup_shadow = egui::epaint::Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: Color32::from_black_alpha(t.shadow_elevated_alpha),
    };
    visuals.panel_fill = t.bg;
    visuals.faint_bg_color = t.row_alt;
    visuals.extreme_bg_color = t.input_bg;
    visuals.override_text_color = Some(t.text_primary);
    visuals.selection.bg_fill = t.selected_bg;
    visuals.selection.stroke = Stroke::new(1.0_f32, t.accent);
    visuals.text_cursor.stroke = Stroke::new(1.8_f32, t.accent);

    // Clean borderless flat widgets: rely on subtle fill shifts instead of noisy 1px outlines
    visuals.widgets.noninteractive.bg_fill = t.glass_subtle;
    visuals.widgets.noninteractive.weak_bg_fill = t.bg;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, t.divider);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, t.text_primary);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(8);

    visuals.widgets.inactive.bg_fill = t.input_bg;
    visuals.widgets.inactive.weak_bg_fill = t.input_bg;
    visuals.widgets.inactive.bg_stroke = Stroke::NONE;
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, t.text_primary);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(8);

    visuals.widgets.hovered.bg_fill = t.glass_specular;
    visuals.widgets.hovered.weak_bg_fill = t.glass_specular;
    visuals.widgets.hovered.bg_stroke = Stroke::NONE;
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, t.text_primary);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(8);

    visuals.widgets.active.bg_fill = t.selected_bg;
    visuals.widgets.active.weak_bg_fill = t.selected_bg;
    visuals.widgets.active.bg_stroke = Stroke::NONE;
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, t.accent);
    visuals.widgets.active.corner_radius = CornerRadius::same(8);

    visuals.widgets.open.bg_fill = t.glass_specular;
    visuals.widgets.open.weak_bg_fill = t.glass_specular;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0_f32, t.divider);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0_f32, t.text_primary);
    visuals.widgets.open.corner_radius = CornerRadius::same(8);

    style.visuals = visuals;
    ctx.set_style(style);
}

/// Paint clean pure-canvas backdrop (zero noisy orbs, zero overhead).
pub fn paint_liquid_backdrop(ctx: &egui::Context) {
    let rect = ctx.screen_rect();
    if !rect.is_positive() {
        return;
    }
    let t = active_theme();
    let painter = ctx.layer_painter(egui::LayerId::background());
    painter.rect_filled(rect, 0.0, t.bg);
}

/// Clean flat modern card frame with hairline border and generous padding.
pub fn glass_card_frame() -> egui::Frame {
    let t = active_theme();
    egui::Frame::NONE
        .fill(t.surface)
        .stroke(Stroke::new(1.0_f32, t.divider))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(egui::Margin::same(14))
}

/// Clean modern section card frame for Settings / Playlist Hero panels.
pub fn section_card_frame() -> egui::Frame {
    let t = active_theme();
    egui::Frame::NONE
        .fill(t.row_alt)
        .stroke(Stroke::new(1.0_f32, t.divider))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(egui::Margin::same(16))
}

/// Clean subtle toolbar strip without heavy borders.
pub fn glass_toolbar_frame() -> egui::Frame {
    let t = active_theme();
    egui::Frame::NONE
        .fill(t.row_alt)
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(12, 8))
}

/// Elevated modal/popover frame with crisp soft shadow.
pub fn glass_elevated_frame() -> egui::Frame {
    let t = active_theme();
    egui::Frame::NONE
        .fill(t.glass_elevated)
        .stroke(Stroke::new(1.0_f32, t.divider))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(egui::Margin::same(16))
        .shadow(egui::epaint::Shadow {
            offset: [0, 10],
            blur: 28,
            spread: 0,
            color: Color32::from_black_alpha(t.shadow_elevated_alpha),
        })
}

/// Crisp borderless pill badge (Apple Music / LX Music style).
pub fn glass_pill_badge(ui: &mut egui::Ui, text: &str, fg: Color32, bg_tint: Color32) {
    egui::Frame::NONE
        .fill(bg_tint)
        .corner_radius(CornerRadius::same(255))
        .inner_margin(egui::Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).size(11.0).color(fg));
        });
}

/// Compact micro tag (e.g. `FLAC`, `320K`, `已下载`) inline with song titles.
pub fn micro_badge(ui: &mut egui::Ui, text: &str, fg: Color32, bg_tint: Color32) {
    egui::Frame::NONE
        .fill(bg_tint)
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(5, 1))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).size(10.0).strong().color(fg));
        });
}

/// Ultra-slim modern linear progress bar (4-6px tall, no inner text clutter).
pub fn thin_progress_bar(
    ui: &mut egui::Ui,
    fraction: f32,
    width: f32,
    height: f32,
    fill_color: Color32,
) -> egui::Response {
    let w = width.max(24.0);
    let h = height.max(3.0);
    let (rect, response) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        let t = active_theme();
        let painter = ui.painter();
        let radius = CornerRadius::same((h * 0.5).ceil() as u8);
        painter.rect_filled(rect, radius, t.progress_track);
        let clamped = if fraction.is_finite() {
            fraction.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if clamped > 0.001 {
            let fill_w = (rect.width() * clamped).max(h).min(rect.width());
            let fr = egui::Rect::from_min_size(rect.min, egui::vec2(fill_w, rect.height()));
            painter.rect_filled(fr, radius, fill_color);
        }
    }
    response
}

/// Clean progress bar with centered text over both filled & unfilled regions.
/// NEVER calls `.animate(true)` and NEVER calls `ctx.request_repaint()` internally.
pub fn glass_progress_bar(
    ui: &mut egui::Ui,
    fraction: f32,
    text: &str,
    width: f32,
    height: f32,
) -> egui::Response {
    glass_progress_bar_colored(ui, fraction, text, width, height, active_theme().accent)
}

/// Variant of `glass_progress_bar` allowing a custom fill tint.
pub fn glass_progress_bar_colored(
    ui: &mut egui::Ui,
    fraction: f32,
    text: &str,
    width: f32,
    height: f32,
    fill_color: Color32,
) -> egui::Response {
    let w = width.max(28.0);
    let h = height.max(12.0);
    let (rect, response) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::hover());

    if ui.is_rect_visible(rect) {
        let t = active_theme();
        let painter = ui.painter();
        let radius = (h * 0.5).min(8.0);
        let corner = CornerRadius::same(radius.round() as u8);

        painter.rect_filled(rect, corner, t.progress_track);

        let clamped = if fraction.is_finite() {
            fraction.clamp(0.0, 1.0)
        } else {
            0.0
        };

        let base_clip = painter.clip_rect();
        let fill_rect = if clamped > 0.001 {
            let fill_w = (rect.width() * clamped)
                .max(h.min(rect.width()) * 0.55)
                .min(rect.width());
            let fr = egui::Rect::from_min_size(rect.min, egui::vec2(fill_w, rect.height()));
            painter.rect_filled(fr, corner, fill_color);
            Some(fr)
        } else {
            None
        };

        painter.rect_stroke(
            rect,
            corner,
            Stroke::new(0.5_f32, t.divider),
            StrokeKind::Inside,
        );

        if !text.is_empty() {
            let font_id = egui::FontId::proportional((h * 0.64).clamp(10.5, 12.0));
            let text_dark =
                painter.layout_no_wrap(text.to_string(), font_id.clone(), t.text_primary);
            let text_pos = egui::pos2(
                rect.center().x - text_dark.size().x * 0.5,
                rect.center().y - text_dark.size().y * 0.5,
            );

            match fill_rect {
                Some(fr) => {
                    let filled_clip = base_clip.intersect(fr);
                    if filled_clip.is_positive() {
                        painter.with_clip_rect(filled_clip).galley(
                            text_pos,
                            painter.layout_no_wrap(text.to_string(), font_id, t.accent_text),
                            t.accent_text,
                        );
                    }
                    let unfilled =
                        egui::Rect::from_min_max(egui::pos2(fr.right(), rect.top()), rect.max);
                    if unfilled.width() > 0.5 {
                        let unfilled_clip = base_clip.intersect(unfilled);
                        if unfilled_clip.is_positive() {
                            painter.with_clip_rect(unfilled_clip).galley(
                                text_pos,
                                text_dark,
                                t.text_primary,
                            );
                        }
                    }
                }
                None => {
                    let rect_clip = base_clip.intersect(rect);
                    if rect_clip.is_positive() {
                        painter.with_clip_rect(rect_clip).galley(
                            text_pos,
                            text_dark,
                            t.text_primary,
                        );
                    }
                }
            }
        }
    }

    response
}

/// Set the Windows AppUserModelID for proper taskbar grouping and icon pinning.
#[cfg(windows)]
pub fn set_app_user_model_id(app_id: &str) {
    use windows_sys::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
    let wide: Vec<u16> = app_id.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = SetCurrentProcessExplicitAppUserModelID(wide.as_ptr());
    }
}

#[cfg(not(windows))]
pub fn set_app_user_model_id(_app_id: &str) {}

/// Open a folder in Windows Explorer via `ShellExecuteW` without spawning a console window.
#[cfg(windows)]
pub fn open_folder_in_explorer(path: &Path) -> Result<(), String> {
    use std::ptr;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    std::fs::create_dir_all(path)
        .map_err(|e| format!("Failed to create directory {}: {e}", path.display()))?;

    let op: Vec<u16> = "open".encode_utf16().chain(std::iter::once(0)).collect();
    let target: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    let res = unsafe {
        ShellExecuteW(
            ptr::null_mut(),
            op.as_ptr(),
            target.as_ptr(),
            ptr::null(),
            ptr::null(),
            SW_SHOWNORMAL,
        )
    } as isize;

    if res <= 32 {
        Err(format!(
            "ShellExecuteW failed with code {res} for {}",
            path.display()
        ))
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
pub fn open_folder_in_explorer(path: &Path) -> Result<(), String> {
    std::fs::create_dir_all(path)
        .map_err(|e| format!("Failed to create directory {}: {e}", path.display()))?;
    std::process::Command::new("xdg-open")
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Unable to open folder {}: {e}", path.display()))
}

/// Reveal a specific file in Windows Explorer (`explorer.exe /select,"<path>"` with `CREATE_NO_WINDOW`).
#[cfg(windows)]
pub fn reveal_file_in_explorer(path: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;

    if !path.exists() {
        return Err(format!("文件不存在：{}", path.display()));
    }
    let escaped = path.to_string_lossy().replace('"', "");
    std::process::Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{escaped}\""))
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("无法在资源管理器中定位 {}: {e}", path.display()))
}

#[cfg(not(windows))]
pub fn reveal_file_in_explorer(path: &Path) -> Result<(), String> {
    let target = path.parent().unwrap_or(path);
    open_folder_in_explorer(target)
}

pub fn source_display_name_zh<'a>(source_id: &str, fallback: &'a str) -> &'a str {
    match source_id {
        "NeteaseMusicClient" => "网易云音乐",
        "QQMusicClient" => "QQ音乐",
        "KugouMusicClient" => "酷狗音乐",
        "KuwoMusicClient" => "酷我音乐",
        "MiguMusicClient" => "咪咕音乐",
        "QianqianMusicClient" => "千千音乐",
        "BilibiliMusicClient" => "哔哩哔哩",
        "XimalayaMusicClient" => "喜马拉雅",
        _ => fallback,
    }
}

pub fn source_short_name_zh<'a>(source_id: &str, fallback: &'a str) -> &'a str {
    match source_id {
        "NeteaseMusicClient" => "网易云",
        "QQMusicClient" => "QQ",
        "KugouMusicClient" => "酷狗",
        "KuwoMusicClient" => "酷我",
        "MiguMusicClient" => "咪咕",
        "QianqianMusicClient" => "千千",
        "BilibiliMusicClient" => "B站",
        "XimalayaMusicClient" => "喜马拉雅",
        _ => fallback,
    }
}

pub fn task_status_zh(status: zusic_core::TaskStatus) -> &'static str {
    match status {
        zusic_core::TaskStatus::Queued => "排队中",
        zusic_core::TaskStatus::Downloading => "下载中",
        zusic_core::TaskStatus::Paused => "已暂停",
        zusic_core::TaskStatus::Tagging => "写入标签",
        zusic_core::TaskStatus::Completed => "已完成",
        zusic_core::TaskStatus::Failed => "失败",
        zusic_core::TaskStatus::Cancelled => "已取消",
    }
}

pub fn env_stage_zh(stage: &str) -> &str {
    match stage {
        "downloading" => "正在下载",
        "extracting" => "正在解压安装",
        "verifying" => "正在校验",
        _ => stage,
    }
}

pub fn quality_preference_zh(quality: zusic_core::QualityPreference) -> &'static str {
    match quality {
        zusic_core::QualityPreference::LosslessFirst => "无损优先",
        zusic_core::QualityPreference::High320k => "320K 高品",
        zusic_core::QualityPreference::Standard => "标准音质",
    }
}

pub fn theme_mode_zh(mode: ThemeMode) -> &'static str {
    match mode {
        ThemeMode::Light => "纯净浅色",
        ThemeMode::Dark => "深邃暗黑",
    }
}

pub fn accent_color_zh(accent: AccentColor) -> &'static str {
    match accent {
        AccentColor::Ocean => "淡蓝色",
        AccentColor::Emerald => "翡翠绿",
        AccentColor::Rose => "绯樱红",
        AccentColor::Amber => "琥珀橙",
        AccentColor::Violet => "星云紫",
    }
}
