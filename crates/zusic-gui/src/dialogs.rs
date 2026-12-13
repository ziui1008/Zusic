//! Modal dialogs: EpisodePickerDialog, TrackDetailDialog, and CookieHelpDialog.

use zusic_core::{DependencyStatus, EnvironmentReport, SongInfo};

use crate::table_utils::fixed_column_cell;
use crate::theme::{
    active_theme, env_stage_zh, glass_card_frame, glass_elevated_frame, glass_progress_bar,
};

#[derive(Debug, Clone)]
pub struct EpisodePickerDialog {
    pub parent_song: SongInfo,
    pub parent_folder: String,
    pub episodes: Vec<SongInfo>,
    pub checked: Vec<bool>,
}

impl EpisodePickerDialog {
    pub fn new(parent_song: SongInfo) -> Self {
        let folder_raw = format!(
            "{} - {}",
            parent_song.song_name.as_deref().unwrap_or("Album"),
            parent_song.singers.as_deref().unwrap_or("Unknown")
        );
        let parent_folder = SongInfo::sanitize_component(Some(&folder_raw), "episodes");
        let episodes = parent_song.episodes.clone().unwrap_or_default();
        let checked = vec![true; episodes.len()];
        Self {
            parent_song,
            parent_folder,
            episodes,
            checked,
        }
    }

    pub fn select_all(&mut self) {
        self.checked.fill(true);
    }

    pub fn invert_selection(&mut self) {
        for flag in &mut self.checked {
            *flag = !*flag;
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

    pub fn selected_count(&self) -> usize {
        self.checked.iter().filter(|&&c| c).count()
    }

    /// Build prepared `SongInfo` episodes preserving sanitized `parent_folder` and parent `source`.
    pub fn build_prepared_episodes(&self) -> Vec<SongInfo> {
        let mut chosen = Vec::new();
        for (idx, ep) in self.episodes.iter().enumerate() {
            if !self.checked.get(idx).copied().unwrap_or(false) {
                continue;
            }
            let mut ep_copy = ep.clone();
            let raw_folder = ep_copy
                .parent_folder
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    ep_copy
                        .raw_data
                        .get("parent_folder")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or(&self.parent_folder);
            let sanitized_folder =
                SongInfo::sanitize_component(Some(raw_folder), &self.parent_folder);
            ep_copy.parent_folder = Some(sanitized_folder.clone());
            if let Some(obj) = ep_copy.raw_data.as_object_mut() {
                obj.entry("parent_folder".to_string())
                    .or_insert_with(|| serde_json::Value::String(sanitized_folder));
            }
            if ep_copy
                .source
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
            {
                ep_copy.source = self.parent_song.source.clone();
            }
            chosen.push(ep_copy);
        }
        chosen
    }

    /// Render the modal dialog. Returns `Some(true)` on Download Selected, `Some(false)` on Cancel/Close,
    /// or `None` while still open.
    pub fn show(&mut self, ctx: &egui::Context) -> Option<bool> {
        let mut open = true;
        let mut action: Option<bool> = None;
        let title_name = self.parent_song.song_name.as_deref().unwrap_or("剧集列表");

        egui::Window::new(format!("剧集选择 - {title_name}"))
            .id(egui::Id::new("zusic_episode_picker_dialog"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .frame(glass_elevated_frame())
            .default_size([740.0, 480.0])
            .min_size([600.0, 380.0])
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let header_title = format!(
                        "{} — {}（共 {} 集）",
                        self.parent_song.song_name.as_deref().unwrap_or("专辑"),
                        self.parent_song.singers.as_deref().unwrap_or("未知"),
                        self.episodes.len()
                    );
                    ui.strong(header_title);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.colored_label(
                            active_theme().text_secondary,
                            format!("保存子目录: {}", self.parent_folder),
                        );
                    });
                });
                ui.add_space(6.0);

                ui.horizontal(|ui| {
                    if ui.button("全选").clicked() {
                        self.select_all();
                    }
                    if ui.button("反选").clicked() {
                        self.invert_selection();
                    }
                    if ui.button("清空").clicked() {
                        self.clear_selection();
                    }
                });
                ui.add_space(6.0);

                let avail_h = (ui.available_height() - 42.0).max(160.0);
                glass_card_frame()
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_min_height(avail_h - 8.0);
                        let t = active_theme();
                        let total_w = ui.available_width().max(520.0);
                        let col_chk_w = 40.0_f32;
                        let col_idx_w = 38.0_f32;
                        let col_dur_w = 78.0_f32;
                        let col_size_w = 82.0_f32;
                        let col_ext_w = 56.0_f32;
                        let col_title_w =
                            (total_w - col_chk_w - col_idx_w - col_dur_w - col_size_w - col_ext_w)
                                .max(160.0);

                        let header_h = 24.0_f32;
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            let lr = egui::Layout::left_to_right(egui::Align::Center);
                            for (w, label) in [
                                (col_chk_w, "选"),
                                (col_idx_w, "#"),
                                (col_title_w, "剧集标题"),
                                (col_dur_w, "时长"),
                                (col_size_w, "大小"),
                                (col_ext_w, "格式"),
                            ] {
                                fixed_column_cell(ui, w, header_h, lr, |ui| {
                                    ui.strong(label);
                                });
                            }
                        });
                        ui.separator();

                        let row_h = 26.0_f32;
                        egui::ScrollArea::vertical()
                            .id_salt("zusic_episode_picker_scroll")
                            .max_height((avail_h - 46.0).max(110.0))
                            .show_rows(ui, row_h, self.episodes.len(), |ui, row_range| {
                                ui.set_width(total_w);
                                let lr = egui::Layout::left_to_right(egui::Align::Center);
                                for idx in row_range {
                                    let ep = &self.episodes[idx];
                                    let (row_rect, _) = ui.allocate_exact_size(
                                        egui::vec2(total_w, row_h),
                                        egui::Sense::hover(),
                                    );
                                    if idx % 2 == 1 && ui.is_rect_visible(row_rect) {
                                        ui.painter().rect_filled(
                                            row_rect,
                                            egui::CornerRadius::same(4),
                                            t.row_hover,
                                        );
                                    }
                                    let mut rui = ui.new_child(
                                        egui::UiBuilder::new()
                                            .id_salt(("ep_row", idx))
                                            .max_rect(row_rect)
                                            .layout(lr),
                                    );
                                    rui.spacing_mut().item_spacing.x = 0.0;

                                    fixed_column_cell(&mut rui, col_chk_w, row_h, lr, |ui| {
                                        if let Some(flag) = self.checked.get_mut(idx) {
                                            ui.checkbox(flag, "");
                                        }
                                    });
                                    fixed_column_cell(&mut rui, col_idx_w, row_h, lr, |ui| {
                                        ui.label((idx + 1).to_string());
                                    });
                                    fixed_column_cell(&mut rui, col_title_w, row_h, lr, |ui| {
                                        let fallback = format!("第 {} 集", idx + 1);
                                        ui.add(
                                            egui::Label::new(
                                                ep.song_name.as_deref().unwrap_or(&fallback),
                                            )
                                            .truncate(),
                                        );
                                    });
                                    fixed_column_cell(&mut rui, col_dur_w, row_h, lr, |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                ep.duration.as_deref().unwrap_or("-:-:-"),
                                            )
                                            .truncate(),
                                        );
                                    });
                                    fixed_column_cell(&mut rui, col_size_w, row_h, lr, |ui| {
                                        let size_str = format_song_size(ep);
                                        ui.add(egui::Label::new(size_str).truncate());
                                    });
                                    fixed_column_cell(&mut rui, col_ext_w, row_h, lr, |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                ep.ext
                                                    .as_deref()
                                                    .unwrap_or("")
                                                    .to_ascii_uppercase(),
                                            )
                                            .truncate(),
                                        );
                                    });
                                }
                            });
                    });

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let t = active_theme();
                    ui.colored_label(
                        t.text_secondary,
                        format!(
                            "已选 {} / 共 {} 集",
                            self.selected_count(),
                            self.episodes.len()
                        ),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("取消").clicked() {
                            action = Some(false);
                        }
                        let dl_btn =
                            egui::Button::new(egui::RichText::new("下载所选").color(t.accent_text))
                                .fill(t.accent);
                        if ui.add(dl_btn).clicked() {
                            action = Some(true);
                        }
                    });
                });
            });

        if !open && action.is_none() {
            action = Some(false);
        }
        action
    }
}

#[derive(Debug, Clone)]
pub struct TrackDetailDialog {
    pub song: SongInfo,
}

impl TrackDetailDialog {
    pub fn new(song: SongInfo) -> Self {
        Self { song }
    }

    pub fn metadata_rows(&self) -> Vec<(&'static str, String)> {
        let size_str = format_song_size(&self.song);
        let source_str = self
            .song
            .source
            .as_deref()
            .map(|sid| crate::theme::source_display_name_zh(sid, sid).to_string())
            .unwrap_or_default();
        vec![
            ("歌曲名", self.song.song_name.clone().unwrap_or_default()),
            ("歌手", self.song.singers.clone().unwrap_or_default()),
            ("专辑", self.song.album.clone().unwrap_or_default()),
            ("音源", source_str),
            ("标识 ID", self.song.identifier.clone().unwrap_or_default()),
            (
                "格式",
                self.song.ext.as_deref().unwrap_or("").to_ascii_uppercase(),
            ),
            (
                "时长",
                self.song
                    .duration
                    .clone()
                    .unwrap_or_else(|| "-:-:-".to_string()),
            ),
            ("大小", size_str),
            (
                "码率 / 编码",
                format!(
                    "{} kbps / {}",
                    self.song
                        .bitrate
                        .map(|b| b.to_string())
                        .unwrap_or_else(|| "-".to_string()),
                    self.song.codec.as_deref().unwrap_or("-")
                ),
            ),
            (
                "采样率 / 声道",
                format!(
                    "{} Hz / {}",
                    self.song
                        .samplerate
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "-".to_string()),
                    self.song
                        .channels
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "-".to_string())
                ),
            ),
            ("协议", self.song.protocol.clone()),
            ("封面链接", self.song.cover_url.clone().unwrap_or_default()),
            (
                "下载链接",
                self.song.download_url.clone().unwrap_or_default(),
            ),
            (
                "上级文件夹",
                self.song.parent_folder.clone().unwrap_or_default(),
            ),
        ]
    }

    /// Render modal. Returns `true` when user closes it.
    pub fn show(&self, ctx: &egui::Context) -> bool {
        let mut open = true;
        let mut closed = false;
        let title_name = self.song.song_name.as_deref().unwrap_or("未知曲目");
        let rows = self.metadata_rows();

        egui::Window::new(format!("曲目详情 - {title_name}"))
            .id(egui::Id::new("zusic_track_detail_dialog"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .frame(glass_elevated_frame())
            .default_size([620.0, 520.0])
            .min_size([520.0, 420.0])
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                let meta_max_h = (ui.available_height() * 0.52).clamp(140.0, 280.0);
                glass_card_frame()
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.strong("音频元数据");
                        ui.add_space(4.0);
                        egui::ScrollArea::vertical()
                            .id_salt("track_detail_meta_scroll")
                            .max_height(meta_max_h)
                            .show(ui, |ui| {
                                egui::Grid::new("track_detail_meta_grid")
                                    .num_columns(2)
                                    .spacing([12.0, 4.0])
                                    .show(ui, |ui| {
                                        for (label, val) in &rows {
                                            ui.label(format!("{label}："));
                                            let mut readonly_val: &str = val.as_str();
                                            ui.add(
                                                egui::TextEdit::singleline(&mut readonly_val)
                                                    .desired_width(f32::INFINITY),
                                            );
                                            ui.end_row();
                                        }
                                    });
                            });
                    });

                ui.add_space(6.0);
                ui.strong("歌词内容");
                let lyric_h = (ui.available_height() - 38.0).max(80.0);
                glass_card_frame()
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("track_detail_lyric_scroll")
                            .max_height(lyric_h)
                            .show(ui, |ui| {
                                let mut lyric_buf: &str = self
                                    .song
                                    .lyric
                                    .as_deref()
                                    .filter(|s| !s.trim().is_empty())
                                    .unwrap_or("（暂无歌词）");
                                ui.add(
                                    egui::TextEdit::multiline(&mut lyric_buf)
                                        .desired_width(f32::INFINITY),
                                );
                            });
                    });

                ui.add_space(6.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("关闭").clicked() {
                        closed = true;
                    }
                });
            });

        closed || !open
    }
}

#[derive(Debug, Clone, Default)]
pub struct CookieHelpDialog;

impl CookieHelpDialog {
    pub const HELP_TEXT: &'static str = "\
支持的 Cookie 格式
------------------
1. 分号分隔的浏览器 Cookie 字符串：
   MUSIC_U=abc123; __csrf=xyz789

2. JSON 对象字符串：
   {\"MUSIC_U\": \"abc123\", \"__csrf\": \"xyz789\"}

请求阶段说明
------------
- 搜索 Cookie：在关键词搜索接口请求时携带。
- 解析 Cookie：在获取曲目播放链接或歌单解析时携带。
- 下载 Cookie：在拉取音频流与专辑封面时携带。

覆盖优先级
----------
1. 音源内置默认请求参数
2. 全局请求头 / Cookie / 代理
3. 分音源独立覆盖配置（设置 -> 请求覆盖）

自定义请求头 (JSON)
-------------------
必须是字符串键值对 JSON 对象：
   {\"Referer\": \"https://music.163.com/\", \"X-Custom\": \"1\"}
";

    pub fn show(&self, ctx: &egui::Context) -> bool {
        let mut open = true;
        let mut closed = false;

        egui::Window::new("Cookie 与请求头格式帮助")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .frame(glass_elevated_frame())
            .default_size([540.0, 400.0])
            .min_size([440.0, 320.0])
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                let h = (ui.available_height() - 38.0).max(200.0);
                glass_card_frame()
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical().max_height(h).show(ui, |ui| {
                            let mut text: &str = Self::HELP_TEXT;
                            ui.add(
                                egui::TextEdit::multiline(&mut text)
                                    .font(egui::TextStyle::Monospace)
                                    .desired_width(f32::INFINITY),
                            );
                        });
                    });

                ui.add_space(6.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("关闭").clicked() {
                        closed = true;
                    }
                });
            });

        closed || !open
    }
}

#[derive(Debug, Clone, Default)]
pub struct StartupPrepState {
    pub checking: bool,
    pub stage: String,
    pub completed: usize,
    pub total: usize,
    pub message: String,
}

#[derive(Debug, Clone, Default)]
pub struct EnvInstallViewState {
    pub installing: bool,
    pub stage: String,
    pub progress_pct: f32,
    pub bytes_downloaded: u64,
    pub total_bytes: u64,
    pub error: Option<String>,
    pub success_message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvCheckDialogAction {
    None,
    Close,
    Recheck,
    InstallFfmpeg,
    CancelInstall,
}

pub struct EnvCheckDialog;

impl EnvCheckDialog {
    pub fn show(
        ctx: &egui::Context,
        report: Option<&EnvironmentReport>,
        install_state: &EnvInstallViewState,
    ) -> EnvCheckDialogAction {
        Self::show_with_prep(ctx, report, install_state, &StartupPrepState::default())
    }

    pub fn show_with_prep(
        ctx: &egui::Context,
        report: Option<&EnvironmentReport>,
        install_state: &EnvInstallViewState,
        startup_prep: &StartupPrepState,
    ) -> EnvCheckDialogAction {
        let mut open = true;
        let mut action = EnvCheckDialogAction::None;

        egui::Window::new("运行环境与依赖检测")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .frame(glass_elevated_frame())
            .default_size([620.0, 420.0])
            .min_size([520.0, 320.0])
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(
                    "Zusic 在启动时会自动检测本地运行环境与依赖；若缺少 FFmpeg，将自动从国内镜像源下载安装至用户本地目录。",
                );
                ui.add_space(6.0);

                let avail_h = (ui.available_height() - 108.0).max(160.0);
                glass_card_frame()
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_min_height(avail_h - 8.0);
                        if let Some(rep) = report {
                            egui::ScrollArea::vertical()
                                .id_salt("env_check_dialog_scroll")
                                .max_height(avail_h - 16.0)
                                .show(ui, |ui| {
                                    for item in &rep.items {
                                        let effective_status = if install_state.installing
                                            && item.id == "ffmpeg"
                                        {
                                            DependencyStatus::Installing
                                        } else {
                                            item.status
                                        };
                                        let t = active_theme();
                                        let status_color = match effective_status {
                                            DependencyStatus::Ready => t.success,
                                            DependencyStatus::Installing => t.accent,
                                            DependencyStatus::Warning => t.warning,
                                            DependencyStatus::Missing | DependencyStatus::Failed => {
                                                t.danger
                                            }
                                        };

                                        ui.horizontal(|ui| {
                                            ui.strong(&item.name);
                                            if let Some(ref ver) = item.version {
                                                ui.colored_label(
                                                    t.text_secondary,
                                                    format!("({ver})"),
                                                );
                                            }
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    ui.colored_label(
                                                        status_color,
                                                        effective_status.label(),
                                                    );
                                                },
                                            );
                                        });
                                        ui.colored_label(t.text_secondary, &item.detail);
                                        if let Some(ref p) = item.path {
                                            ui.label(
                                                egui::RichText::new(p)
                                                    .monospace()
                                                    .size(11.0)
                                                    .color(t.text_secondary),
                                            );
                                        }
                                        ui.add_space(4.0);
                                        ui.separator();
                                        ui.add_space(2.0);
                                    }
                                });
                        } else {
                            ui.centered_and_justified(|ui| {
                                let (frac, msg) = if startup_prep.total > 0 {
                                    (
                                        (startup_prep.completed as f32 / startup_prep.total as f32)
                                            .clamp(0.0, 1.0),
                                        if startup_prep.message.trim().is_empty() {
                                            "正在检测本地运行环境...".to_string()
                                        } else {
                                            startup_prep.message.clone()
                                        },
                                    )
                                } else {
                                    let t = ui.input(|i| i.time) as f32;
                                    (
                                        0.25 + 0.15 * (t * 4.0).sin(),
                                        if startup_prep.message.trim().is_empty() {
                                            "正在检测本地运行环境...".to_string()
                                        } else {
                                            startup_prep.message.clone()
                                        },
                                    )
                                };
                                glass_progress_bar(ui, frac, &msg, 340.0, 20.0);
                            });
                        }
                    });

                ui.add_space(6.0);

                if install_state.installing {
                    let frac = (install_state.progress_pct / 100.0).clamp(0.0, 1.0);
                    let stage_zh = env_stage_zh(&install_state.stage);
                    let bar_text = if install_state.total_bytes > 0 {
                        format!(
                            "{}: {:.1}% ({:.2} / {:.2} MB)",
                            stage_zh,
                            install_state.progress_pct,
                            install_state.bytes_downloaded as f64 / (1024.0 * 1024.0),
                            install_state.total_bytes as f64 / (1024.0 * 1024.0),
                        )
                    } else if install_state.bytes_downloaded > 0 {
                        format!(
                            "{}: 已下载 {:.2} MB",
                            stage_zh,
                            install_state.bytes_downloaded as f64 / (1024.0 * 1024.0),
                        )
                    } else {
                        format!("{} FFmpeg...", stage_zh)
                    };
                    let bar_w = ui.available_width().max(200.0);
                    glass_progress_bar(ui, frac, &bar_text, bar_w, 20.0);
                } else if startup_prep.checking && report.is_some() {
                    let (frac, msg) = if startup_prep.total > 0 {
                        (
                            (startup_prep.completed as f32 / startup_prep.total as f32)
                                .clamp(0.0, 1.0),
                            if startup_prep.message.trim().is_empty() {
                                "正在重新检测运行环境...".to_string()
                            } else {
                                startup_prep.message.clone()
                            },
                        )
                    } else {
                        let t = ui.input(|i| i.time) as f32;
                        (0.25 + 0.15 * (t * 4.0).sin(), "正在重新检测运行环境...".to_string())
                    };
                    let bar_w = ui.available_width().max(200.0);
                    glass_progress_bar(ui, frac, &msg, bar_w, 20.0);
                } else if let Some(ref err) = install_state.error {
                    ui.colored_label(active_theme().danger, format!("安装失败: {err}"));
                } else if let Some(ref ok_msg) = install_state.success_message {
                    ui.colored_label(active_theme().success, ok_msg);
                }

                ui.add_space(6.0);
                let has_missing_ffmpeg = report
                    .map(|r| r.missing_installable_ids.iter().any(|id| id == "ffmpeg"))
                    .unwrap_or(false);

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("关闭").clicked() {
                        action = EnvCheckDialogAction::Close;
                    }
                    if ui
                        .add_enabled(!install_state.installing, egui::Button::new("重新检测"))
                        .clicked()
                    {
                        action = EnvCheckDialogAction::Recheck;
                    }
                    if install_state.installing {
                        if ui.button("取消下载").clicked() {
                            action = EnvCheckDialogAction::CancelInstall;
                        }
                    } else if has_missing_ffmpeg {
                        let t = active_theme();
                        let btn = egui::Button::new(
                            egui::RichText::new("安装 FFmpeg").color(t.accent_text),
                        )
                        .fill(t.accent);
                        if ui.add(btn).clicked() {
                            action = EnvCheckDialogAction::InstallFfmpeg;
                        }
                    }
                });
            });

        if !open && action == EnvCheckDialogAction::None {
            action = EnvCheckDialogAction::Close;
        }
        action
    }
}

pub(crate) fn format_song_size(song: &SongInfo) -> String {
    if let Some(ref fs) = song.file_size {
        let t = fs.trim();
        if !t.is_empty() && !t.eq_ignore_ascii_case("NULL") && !t.eq_ignore_ascii_case("NONE") {
            return t.to_string();
        }
    }
    if let Some(bytes) = song.file_size_bytes {
        if bytes > 0 {
            return format!("{:.2} MB", (bytes as f64) / (1024.0 * 1024.0));
        }
    }
    String::new()
}
