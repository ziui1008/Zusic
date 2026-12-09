//! Desktop palette, CJK + symbol font configuration, icon decoding, and Win32 integration.

use std::path::Path;
use std::sync::Arc;

use egui::{Color32, CornerRadius, FontData, FontDefinitions, FontFamily, Stroke, Visuals};

/// Palette matching the Zusic desktop theme.
pub struct Palette;

impl Palette {
    pub const BG: Color32 = Color32::from_rgb(0xF5, 0xF7, 0xFA);
    pub const SURFACE: Color32 = Color32::from_rgb(0xFF, 0xFF, 0xFF);
    pub const SURFACE_ALT: Color32 = Color32::from_rgb(0xEE, 0xF2, 0xF6);
    pub const BORDER: Color32 = Color32::from_rgb(0xD5, 0xDC, 0xE4);
    pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(0x16, 0x20, 0x2A);
    pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(0x52, 0x60, 0x6D);
    pub const ACCENT: Color32 = Color32::from_rgb(0x00, 0x67, 0xC0);
    pub const ACCENT_HOVER: Color32 = Color32::from_rgb(0x00, 0x5A, 0x9E);
    pub const ACCENT_TEXT: Color32 = Color32::from_rgb(0xFF, 0xFF, 0xFF);
    pub const DANGER: Color32 = Color32::from_rgb(0xC4, 0x2B, 0x1C);
    pub const SUCCESS: Color32 = Color32::from_rgb(0x0F, 0x7B, 0x0F);
    pub const WARNING: Color32 = Color32::from_rgb(0x9D, 0x5D, 0x00);
    pub const LOG_BG: Color32 = Color32::from_rgb(0x11, 0x16, 0x1D);
    pub const LOG_FG: Color32 = Color32::from_rgb(0xDC, 0xE4, 0xEE);
    pub const SELECTED_BG: Color32 = Color32::from_rgb(0xCC, 0xE4, 0xF7);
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

    let font_candidates: [(&str, &str); 2] = [
        ("msyh", r"C:\Windows\Fonts\msyh.ttc"),
        ("seguisym", r"C:\Windows\Fonts\seguisym.ttf"),
    ];

    let mut loaded_names: Vec<String> = Vec::new();
    for (name, path_str) in font_candidates {
        let path = Path::new(path_str);
        if path.exists() {
            if let Ok(bytes) = std::fs::read(path) {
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

/// Apply the clean light Windows desktop visuals to the `egui::Context`.
pub fn apply_theme(ctx: &egui::Context) {
    let mut visuals = Visuals::light();
    visuals.window_fill = Palette::BG;
    visuals.panel_fill = Palette::BG;
    visuals.faint_bg_color = Palette::SURFACE_ALT;
    visuals.extreme_bg_color = Palette::SURFACE;
    visuals.override_text_color = Some(Palette::TEXT_PRIMARY);
    visuals.selection.bg_fill = Palette::SELECTED_BG;
    visuals.selection.stroke = Stroke::new(1.0_f32, Palette::ACCENT);

    visuals.widgets.noninteractive.bg_fill = Palette::SURFACE_ALT;
    visuals.widgets.noninteractive.weak_bg_fill = Palette::SURFACE;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, Palette::BORDER);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, Palette::TEXT_PRIMARY);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(4);

    visuals.widgets.inactive.bg_fill = Palette::SURFACE;
    visuals.widgets.inactive.weak_bg_fill = Palette::SURFACE;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, Palette::BORDER);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, Palette::TEXT_PRIMARY);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(4);

    visuals.widgets.hovered.bg_fill = Palette::SURFACE_ALT;
    visuals.widgets.hovered.weak_bg_fill = Palette::SURFACE_ALT;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, Palette::ACCENT);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, Palette::TEXT_PRIMARY);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(4);

    visuals.widgets.active.bg_fill = Palette::SELECTED_BG;
    visuals.widgets.active.weak_bg_fill = Palette::SELECTED_BG;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, Palette::ACCENT_HOVER);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, Palette::TEXT_PRIMARY);
    visuals.widgets.active.corner_radius = CornerRadius::same(4);

    ctx.set_visuals(visuals);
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

/// Reveal a specific file in Windows Explorer (`explorer.exe /select,<path>` with `CREATE_NO_WINDOW`).
#[cfg(windows)]
pub fn reveal_file_in_explorer(path: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;

    std::process::Command::new("explorer.exe")
        .arg(format!("/select,{}", path.display()))
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed to reveal {}: {e}", path.display()))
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
