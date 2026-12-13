//! Desktop palette, CJK + symbol font configuration, icon decoding, and Win32 integration.

use std::path::Path;
use std::sync::Arc;

use egui::{
    Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Stroke, StrokeKind, Visuals,
};

const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color32 {
    let pr = ((r as u16 * a as u16 + 127) / 255) as u8;
    let pg = ((g as u16 * a as u16 + 127) / 255) as u8;
    let pb = ((b as u16 * a as u16 + 127) / 255) as u8;
    Color32::from_rgba_premultiplied(pr, pg, pb, a)
}

/// Palette matching the Zusic desktop Liquid Glass theme.
pub struct Palette;

impl Palette {
    pub const BG: Color32 = Color32::from_rgb(0xED, 0xF2, 0xF8);
    pub const SURFACE: Color32 = Color32::from_rgb(0xFF, 0xFF, 0xFF);
    pub const SURFACE_ALT: Color32 = Color32::from_rgb(0xEE, 0xF2, 0xF6);
    pub const BORDER: Color32 = Color32::from_rgb(0xD5, 0xDC, 0xE4);
    pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(0x14, 0x1E, 0x28);
    pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(0x4B, 0x5B, 0x6B);
    pub const ACCENT: Color32 = Color32::from_rgb(0x00, 0x66, 0xCC);
    pub const ACCENT_HOVER: Color32 = Color32::from_rgb(0x00, 0x52, 0xA8);
    pub const ACCENT_TEXT: Color32 = Color32::from_rgb(0xFF, 0xFF, 0xFF);
    pub const ACCENT_SOFT: Color32 = rgba(0, 102, 204, 28);
    pub const DANGER: Color32 = Color32::from_rgb(0xC4, 0x2B, 0x1C);
    pub const DANGER_SOFT: Color32 = rgba(196, 43, 28, 24);
    pub const SUCCESS: Color32 = Color32::from_rgb(0x0F, 0x7B, 0x0F);
    pub const SUCCESS_SOFT: Color32 = rgba(15, 123, 15, 24);
    pub const WARNING: Color32 = Color32::from_rgb(0x9D, 0x5D, 0x00);
    pub const WARNING_SOFT: Color32 = rgba(157, 93, 0, 26);
    pub const LOG_BG: Color32 = Color32::from_rgb(0x11, 0x16, 0x1D);
    pub const LOG_FG: Color32 = Color32::from_rgb(0xDC, 0xE4, 0xEE);
    pub const SELECTED_BG: Color32 = Color32::from_rgb(0xCC, 0xE4, 0xF7);

    // Liquid Glass tokens
    pub const GLASS_PANEL: Color32 = rgba(255, 255, 255, 214);
    pub const GLASS_CARD: Color32 = rgba(255, 255, 255, 228);
    pub const GLASS_ELEVATED: Color32 = rgba(252, 254, 255, 242);
    pub const GLASS_SUBTLE: Color32 = rgba(240, 246, 252, 196);
    pub const GLASS_BORDER: Color32 = rgba(194, 210, 228, 175);
    pub const GLASS_SPECULAR: Color32 = rgba(255, 255, 255, 235);
    pub const PROGRESS_TRACK: Color32 = rgba(210, 224, 240, 150);
    pub const GLASS_LOG_BG: Color32 = rgba(17, 22, 29, 232);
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
/// fallbacks for crisp CJK rendering, IME support, and `☐`/`☑` symbols.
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

/// Apply the clean Liquid Glass light Windows desktop visuals to the `egui::Context`.
pub fn apply_theme(ctx: &egui::Context) {
    let mut visuals = Visuals::light();
    visuals.window_fill = Palette::GLASS_ELEVATED;
    visuals.window_stroke = Stroke::new(1.0_f32, Palette::GLASS_BORDER);
    visuals.window_corner_radius = CornerRadius::same(14);
    visuals.window_shadow = egui::epaint::Shadow {
        offset: [0, 8],
        blur: 24,
        spread: 0,
        color: Color32::from_black_alpha(26),
    };
    visuals.panel_fill = Palette::BG;
    visuals.faint_bg_color = Palette::GLASS_SUBTLE;
    visuals.extreme_bg_color = Palette::SURFACE;
    visuals.override_text_color = Some(Palette::TEXT_PRIMARY);
    visuals.selection.bg_fill = Palette::SELECTED_BG;
    visuals.selection.stroke = Stroke::new(1.0_f32, Palette::ACCENT);

    visuals.widgets.noninteractive.bg_fill = Palette::GLASS_SUBTLE;
    visuals.widgets.noninteractive.weak_bg_fill = Palette::GLASS_CARD;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, Palette::GLASS_BORDER);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, Palette::TEXT_PRIMARY);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(8);

    visuals.widgets.inactive.bg_fill = Palette::GLASS_CARD;
    visuals.widgets.inactive.weak_bg_fill = Palette::GLASS_SUBTLE;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, Palette::GLASS_BORDER);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, Palette::TEXT_PRIMARY);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(8);

    visuals.widgets.hovered.bg_fill = Palette::GLASS_SPECULAR;
    visuals.widgets.hovered.weak_bg_fill = Palette::GLASS_SPECULAR;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, Palette::ACCENT);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, Palette::TEXT_PRIMARY);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(8);

    visuals.widgets.active.bg_fill = Palette::SELECTED_BG;
    visuals.widgets.active.weak_bg_fill = Palette::SELECTED_BG;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, Palette::ACCENT_HOVER);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, Palette::TEXT_PRIMARY);
    visuals.widgets.active.corner_radius = CornerRadius::same(8);

    ctx.set_visuals(visuals);
}

/// Paint static frosted atmospheric Liquid Glass backdrop on the background layer.
/// Uses only 1 base rect + 3 static translucent `circle_filled` radial ambient orbs (< 0.1ms GPU cost).
pub fn paint_liquid_backdrop(ctx: &egui::Context) {
    let rect = ctx.screen_rect();
    if !rect.is_positive() {
        return;
    }
    let painter = ctx.layer_painter(egui::LayerId::background());
    painter.rect_filled(rect, 0.0, Palette::BG);

    let span = rect.width().max(rect.height()).max(600.0);

    // Top-left soft sky cyan orb
    let c1 = egui::pos2(
        rect.left() + rect.width() * 0.16,
        rect.top() + rect.height() * 0.14,
    );
    painter.circle_filled(
        c1,
        span * 0.34,
        Color32::from_rgba_unmultiplied(110, 185, 255, 28),
    );
    painter.circle_filled(
        c1,
        span * 0.21,
        Color32::from_rgba_unmultiplied(140, 205, 255, 16),
    );

    // Top-right cool periwinkle orb
    let c2 = egui::pos2(
        rect.left() + rect.width() * 0.84,
        rect.top() + rect.height() * 0.18,
    );
    painter.circle_filled(
        c2,
        span * 0.30,
        Color32::from_rgba_unmultiplied(145, 165, 255, 22),
    );

    // Bottom-center mint-ice orb
    let c3 = egui::pos2(
        rect.left() + rect.width() * 0.52,
        rect.bottom() - rect.height() * 0.10,
    );
    painter.circle_filled(
        c3,
        span * 0.32,
        Color32::from_rgba_unmultiplied(120, 220, 210, 20),
    );
}

/// Reusable Liquid Glass elevated workspace card frame.
pub fn glass_card_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(Palette::GLASS_CARD)
        .stroke(Stroke::new(1.0_f32, Palette::GLASS_BORDER))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(egui::Margin::same(10))
        .shadow(egui::epaint::Shadow {
            offset: [0, 4],
            blur: 14,
            spread: 0,
            color: Color32::from_black_alpha(14),
        })
}

/// Reusable Liquid Glass subtle toolbar/filter strip frame.
pub fn glass_toolbar_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(Palette::GLASS_SUBTLE)
        .stroke(Stroke::new(1.0_f32, Palette::GLASS_BORDER))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(10, 7))
}

/// Reusable Liquid Glass elevated modal/popover frame.
pub fn glass_elevated_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(Palette::GLASS_ELEVATED)
        .stroke(Stroke::new(1.0_f32, Palette::GLASS_BORDER))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(egui::Margin::same(14))
        .shadow(egui::epaint::Shadow {
            offset: [0, 8],
            blur: 24,
            spread: 0,
            color: Color32::from_black_alpha(26),
        })
}

/// Pill-shaped status/source indicator badge with 1px hairline border.
pub fn glass_pill_badge(ui: &mut egui::Ui, text: &str, fg: Color32, bg_tint: Color32) {
    egui::Frame::NONE
        .fill(bg_tint)
        .stroke(Stroke::new(1.0_f32, Palette::GLASS_BORDER))
        .corner_radius(CornerRadius::same(255))
        .inner_margin(egui::Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).size(11.5).color(fg));
        });
}

/// Sleek Liquid Glass progress bar with crisp centered text over both filled & unfilled regions.
/// NEVER calls `.animate(true)` and NEVER calls `ctx.request_repaint()` internally.
pub fn glass_progress_bar(
    ui: &mut egui::Ui,
    fraction: f32,
    text: &str,
    width: f32,
    height: f32,
) -> egui::Response {
    glass_progress_bar_colored(ui, fraction, text, width, height, Palette::ACCENT)
}

/// Variant of `glass_progress_bar` allowing a custom fill tint (e.g., muted/failed download rows).
/// NEVER calls `.animate(true)` and NEVER calls `ctx.request_repaint()` internally.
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
        let painter = ui.painter();
        let radius = (h * 0.5).min(8.0);
        let corner = CornerRadius::same(radius.round() as u8);

        // Track background + hairline border
        painter.rect_filled(rect, corner, Palette::PROGRESS_TRACK);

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

            // Subtle top specular highlight on the filled portion
            let spec_h = (fr.height() * 0.35).max(2.0);
            let spec_rect = egui::Rect::from_min_size(
                egui::pos2(fr.left() + 1.0, fr.top() + 1.0),
                egui::vec2((fr.width() - 2.0).max(0.0), spec_h),
            );
            if spec_rect.width() > 2.0 {
                let clip = base_clip.intersect(fr);
                if clip.is_positive() {
                    painter.with_clip_rect(clip).rect_filled(
                        spec_rect,
                        corner,
                        Color32::from_rgba_unmultiplied(255, 255, 255, 48),
                    );
                }
            }
            Some(fr)
        } else {
            None
        };

        painter.rect_stroke(
            rect,
            corner,
            Stroke::new(1.0_f32, Palette::GLASS_BORDER),
            StrokeKind::Inside,
        );

        if !text.is_empty() {
            let font_id = egui::FontId::proportional((h * 0.66).clamp(10.5, 12.5));
            let text_dark =
                painter.layout_no_wrap(text.to_string(), font_id.clone(), Palette::TEXT_PRIMARY);
            let text_pos = egui::pos2(
                rect.center().x - text_dark.size().x * 0.5,
                rect.center().y - text_dark.size().y * 0.5,
            );

            match fill_rect {
                Some(fr) => {
                    // Draw light text clipped to filled region, dark text clipped to unfilled region
                    let filled_clip = base_clip.intersect(fr);
                    if filled_clip.is_positive() {
                        painter.with_clip_rect(filled_clip).galley(
                            text_pos,
                            painter.layout_no_wrap(text.to_string(), font_id, Palette::ACCENT_TEXT),
                            Palette::ACCENT_TEXT,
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
                                Palette::TEXT_PRIMARY,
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
                            Palette::TEXT_PRIMARY,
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
        zusic_core::QualityPreference::High320k => "320k 高品",
        zusic_core::QualityPreference::Standard => "标准音质",
    }
}
