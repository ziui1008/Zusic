//! Downloads tab displaying active/completed queue tasks and management actions.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use egui::{vec2, Color32, CornerRadius, RichText, Sense};
use zusic_app::ZusicAppService;
use zusic_core::{AppEvent, DownloadTask, SongInfo, TaskStatus};

use crate::icons::{icon_button, paint_icon, Icon};
use crate::table_utils::format_song_copy_text;
use crate::theme::{
    active_theme, glass_pill_badge, micro_badge, open_folder_in_explorer, reveal_file_in_explorer,
    source_short_name_zh, task_status_zh, thin_progress_bar,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum DownloadFilter {
    #[default]
    All,
    Active,
    Completed,
    Failed,
}

pub fn format_bytes(num: u64) -> String {
    if num == 0 {
        return "0 B".to_string();
    }
    if num < 1024 {
        return format!("{num} B");
    }
    if num < 1024 * 1024 {
        return format!("{:.1} KB", (num as f64) / 1024.0);
    }
    format!("{:.2} MB", (num as f64) / (1024.0 * 1024.0))
}

pub fn format_speed(bps: f64) -> String {
    if bps <= 0.0 {
        return "-".to_string();
    }
    if bps < 1024.0 {
        return format!("{bps:.0} B/s");
    }
    if bps < 1024.0 * 1024.0 {
        return format!("{:.1} KB/s", bps / 1024.0);
    }
    format!("{:.2} MB/s", bps / (1024.0 * 1024.0))
}

pub struct DownloadsTab {
    pub tasks: BTreeMap<String, DownloadTask>,
    pub task_order: Vec<String>,
    pub selected_task_ids: HashSet<String>,
    pub warnings: HashMap<String, String>,
    pub last_error: Option<String>,
    pub history_count: usize,
    pub history_dirty: bool,
    pub pending_preview: Option<(SongInfo, PathBuf)>,
    filter: DownloadFilter,
}

impl Default for DownloadsTab {
    fn default() -> Self {
        Self::new()
    }
}

impl DownloadsTab {
    pub fn new() -> Self {
        Self {
            tasks: BTreeMap::new(),
            task_order: Vec::new(),
            selected_task_ids: HashSet::new(),
            warnings: HashMap::new(),
            last_error: None,
            history_count: 0,
            history_dirty: false,
            pending_preview: None,
            filter: DownloadFilter::All,
        }
    }

    pub fn take_pending_preview(&mut self) -> Option<(SongInfo, PathBuf)> {
        self.pending_preview.take()
    }

    pub fn select_all(&mut self) {
        self.selected_task_ids = self.task_order.iter().cloned().collect();
    }

    pub fn upsert_task(&mut self, task: DownloadTask) {
        if !self.tasks.contains_key(&task.task_id) {
            self.task_order.push(task.task_id.clone());
        }
        if let Some(ref w) = task.warning_message {
            if !w.is_empty() {
                self.warnings.insert(task.task_id.clone(), w.clone());
            }
        }
        self.tasks.insert(task.task_id.clone(), task);
    }

    pub fn add_tasks(&mut self, tasks: Vec<DownloadTask>) {
        for task in tasks {
            self.upsert_task(task);
        }
    }

    pub fn handle_event(&mut self, event: &AppEvent, service: &ZusicAppService) -> Option<String> {
        match event {
            AppEvent::DownloadStateChanged {
                task_id,
                status,
                output_path,
                error_message,
                warning_message,
                song_info,
                ..
            } => {
                let mut task = service.get_download_task(task_id).or_else(|| {
                    song_info.as_ref().map(|si| {
                        let mut t = DownloadTask::new(task_id.clone(), (**si).clone());
                        t.status = *status;
                        t.output_path = output_path.clone();
                        t.error_message = error_message.clone();
                        t.warning_message = warning_message.clone();
                        t
                    })
                });
                if let Some(ref mut t) = task {
                    // Ensure event's status/output_path are reflected even if service query races
                    t.status = *status;
                    if output_path.is_some() {
                        t.output_path = output_path.clone();
                    }
                    if error_message.is_some() {
                        t.error_message = error_message.clone();
                    }
                    if let Some(ref w) = warning_message {
                        self.warnings.insert(task_id.clone(), w.clone());
                        t.warning_message = Some(w.clone());
                    }
                    if *status == TaskStatus::Completed && t.progress_pct < 100.0 {
                        t.progress_pct = 100.0;
                    }
                    let title = t
                        .song_info
                        .song_name
                        .as_deref()
                        .unwrap_or(task_id.as_str())
                        .to_string();
                    self.upsert_task(t.clone());
                    return Some(format!("下载 [{}]: {title}", task_status_zh(*status)));
                }
                None
            }
            AppEvent::DownloadProgress {
                task_id,
                bytes_downloaded,
                total_bytes,
                speed_bps,
                progress_pct,
                ..
            } => {
                if let Some(mut task) = service
                    .get_download_task(task_id)
                    .or_else(|| self.tasks.get(task_id).cloned())
                {
                    // Guard against stale late DownloadProgress overwriting terminal state
                    if matches!(
                        task.status,
                        TaskStatus::Queued | TaskStatus::Downloading | TaskStatus::Tagging
                    ) {
                        task.bytes_downloaded = *bytes_downloaded;
                        task.total_bytes = *total_bytes;
                        task.speed_bps = *speed_bps;
                        task.progress_pct = *progress_pct;
                    }
                    self.upsert_task(task);
                }
                None
            }
            _ => None,
        }
    }

    /// Returns true if any download task is currently queued, downloading, or tagging.
    pub fn has_active_tasks(&self) -> bool {
        self.tasks.values().any(|t| {
            matches!(
                t.status,
                TaskStatus::Queued | TaskStatus::Downloading | TaskStatus::Tagging
            )
        })
    }

    /// Returns `(active_count, total_count, overall_pct)`.
    pub fn summary(&self) -> (usize, usize, f64) {
        let total = self.tasks.len();
        let active = self
            .tasks
            .values()
            .filter(|t| {
                matches!(
                    t.status,
                    TaskStatus::Queued | TaskStatus::Downloading | TaskStatus::Tagging
                )
            })
            .count();

        if total == 0 {
            return (0, 0, 0.0);
        }

        let sum: f64 = self
            .tasks
            .values()
            .map(|t| {
                if t.status == TaskStatus::Completed {
                    100.0
                } else {
                    t.progress_pct.clamp(0.0, 100.0)
                }
            })
            .sum();
        (active, total, sum / (total as f64))
    }

    pub fn pause_selected(&self, service: &ZusicAppService) -> usize {
        let mut count = 0;
        for tid in &self.selected_task_ids {
            if service.pause_download(tid) {
                count += 1;
            }
        }
        count
    }

    pub fn resume_selected(&mut self, service: &ZusicAppService) -> usize {
        let mut count = 0;
        let ids: Vec<String> = self.selected_task_ids.iter().cloned().collect();
        for tid in ids {
            if let Some(task) = service.resume_download(&tid) {
                self.upsert_task(task);
                count += 1;
            }
        }
        count
    }

    pub fn pause_all(&self, service: &ZusicAppService) -> usize {
        service.pause_all_downloads()
    }

    pub fn cancel_selected(&self, service: &ZusicAppService) -> usize {
        let mut count = 0;
        for tid in &self.selected_task_ids {
            if service.cancel_download(tid) {
                count += 1;
            }
        }
        count
    }

    pub fn cancel_all(&self, service: &ZusicAppService) -> usize {
        service.cancel_all_downloads()
    }

    pub fn retry_failed(&mut self, service: &ZusicAppService) -> Vec<DownloadTask> {
        let retried = service.retry_failed_downloads();
        for task in &retried {
            self.warnings.remove(&task.task_id);
            self.upsert_task(task.clone());
        }
        retried
    }

    pub fn clear_completed(&mut self, service: &ZusicAppService) -> usize {
        let removed = service.clear_completed_downloads(false);
        let active_ids: HashSet<String> = service
            .list_download_tasks()
            .into_iter()
            .map(|t| t.task_id)
            .collect();
        self.task_order.retain(|tid| active_ids.contains(tid));
        self.tasks.retain(|tid, _| active_ids.contains(tid));
        self.warnings.retain(|tid, _| active_ids.contains(tid));
        self.selected_task_ids
            .retain(|tid| active_ids.contains(tid));
        removed
    }

    pub fn open_output_folder(&mut self, service: &ZusicAppService) -> Result<(), String> {
        let dir = service.config().work_dir;
        let res = open_folder_in_explorer(Path::new(&dir));
        if let Err(ref err) = res {
            self.last_error = Some(err.clone());
        } else {
            self.last_error = None;
        }
        res
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, service: &ZusicAppService) {
        let t = active_theme();
        let (active, total, overall_pct) = self.summary();
        let completed_cnt = self
            .tasks
            .values()
            .filter(|tk| tk.status == TaskStatus::Completed)
            .count();
        let failed_cnt = self
            .tasks
            .values()
            .filter(|tk| matches!(tk.status, TaskStatus::Failed | TaskStatus::Cancelled))
            .count();
        let has_any_pausable = self
            .tasks
            .values()
            .any(|tk| matches!(tk.status, TaskStatus::Queued | TaskStatus::Downloading));

        // 1. Clean Header: Title + Segmented Status Filter Pills + Compact Actions
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            for (flt, label) in [
                (DownloadFilter::All, format!("全部 {total}")),
                (DownloadFilter::Active, format!("进行中 {active}")),
                (DownloadFilter::Completed, format!("已完成 {completed_cnt}")),
                (DownloadFilter::Failed, format!("失败/取消 {failed_cnt}")),
            ] {
                let sel = self.filter == flt;
                let btn = egui::Button::new(RichText::new(label).size(12.5).color(if sel {
                    t.accent
                } else {
                    t.text_secondary
                }))
                .fill(if sel {
                    t.accent_soft
                } else {
                    Color32::TRANSPARENT
                })
                .corner_radius(CornerRadius::same(14));
                if ui
                    .add(btn)
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    self.filter = flt;
                }
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new("打开目录").size(12.0).color(t.text_primary),
                        )
                        .fill(t.input_bg)
                        .corner_radius(CornerRadius::same(14)),
                    )
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked()
                {
                    let _ = self.open_output_folder(service);
                }
                if self.history_count > 0
                    && ui
                        .add(
                            egui::Button::new(
                                RichText::new(format!("清空历史 ({})", self.history_count))
                                    .size(12.0)
                                    .color(t.text_secondary),
                            )
                            .fill(Color32::TRANSPARENT),
                        )
                        .clicked()
                {
                    match service.clear_download_history() {
                        Ok(()) => {
                            self.history_count = 0;
                            self.history_dirty = true;
                            self.last_error = None;
                        }
                        Err(err) => {
                            self.last_error = Some(format!("清空下载历史失败: {err}"));
                        }
                    }
                }
                if completed_cnt > 0
                    && ui
                        .add(
                            egui::Button::new(
                                RichText::new("清除已完成")
                                    .size(12.0)
                                    .color(t.text_secondary),
                            )
                            .fill(Color32::TRANSPARENT),
                        )
                        .clicked()
                {
                    self.clear_completed(service);
                }
                if failed_cnt > 0
                    && ui
                        .add(
                            egui::Button::new(RichText::new("重试失败").size(12.0).color(t.accent))
                                .fill(t.accent_soft)
                                .corner_radius(CornerRadius::same(14)),
                        )
                        .clicked()
                {
                    self.retry_failed(service);
                }
                if has_any_pausable
                    && ui
                        .add(
                            egui::Button::new(
                                RichText::new("全部暂停").size(12.0).color(t.text_primary),
                            )
                            .fill(t.input_bg)
                            .corner_radius(CornerRadius::same(14)),
                        )
                        .clicked()
                {
                    self.pause_all(service);
                }
            });
        });

        if active > 0 {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("总进度 {overall_pct:.0}%"))
                        .size(11.5)
                        .color(t.text_secondary),
                );
                ui.add_space(8.0);
                thin_progress_bar(
                    ui,
                    (overall_pct / 100.0).clamp(0.0, 1.0) as f32,
                    ui.available_width().max(120.0),
                    4.0,
                    t.accent,
                );
            });
        }

        if let Some(ref err) = self.last_error {
            ui.add_space(4.0);
            ui.colored_label(t.danger, err);
        }

        ui.add_space(8.0);
        let (sep_rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
        ui.painter()
            .rect_filled(sep_rect, CornerRadius::ZERO, t.divider);
        ui.add_space(6.0);

        let filtered_ids: Vec<String> = self
            .task_order
            .iter()
            .filter(|tid| {
                let Some(task) = self.tasks.get(*tid) else {
                    return false;
                };
                match self.filter {
                    DownloadFilter::All => true,
                    DownloadFilter::Active => matches!(
                        task.status,
                        TaskStatus::Queued
                            | TaskStatus::Downloading
                            | TaskStatus::Paused
                            | TaskStatus::Tagging
                    ),
                    DownloadFilter::Completed => task.status == TaskStatus::Completed,
                    DownloadFilter::Failed => {
                        matches!(task.status, TaskStatus::Failed | TaskStatus::Cancelled)
                    }
                }
            })
            .cloned()
            .collect();

        if filtered_ids.is_empty() {
            let avail_h = ui.available_height().max(180.0);
            ui.vertical_centered(|ui| {
                ui.add_space((avail_h * 0.28).max(24.0));
                let (icon_rect, _) = ui.allocate_exact_size(vec2(48.0, 48.0), Sense::hover());
                ui.painter()
                    .rect_filled(icon_rect, CornerRadius::same(14), t.input_bg);
                paint_icon(
                    ui.painter(),
                    egui::Rect::from_center_size(icon_rect.center(), vec2(24.0, 24.0)),
                    Icon::Download,
                    t.text_muted,
                );
                ui.add_space(12.0);
                ui.label(
                    RichText::new("当前没有下载任务")
                        .size(15.5)
                        .strong()
                        .color(t.text_primary),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new("在搜索结果或歌单页点击下载图标，任务会在此显示并支持断点续传")
                        .size(12.0)
                        .color(t.text_muted),
                );
            });
            return;
        }

        let ctrl_held = ui.input(|i| i.modifiers.ctrl || i.modifiers.command);
        let mut clicked_id: Option<String> = None;
        let mut reveal_path: Option<String> = None;
        let mut ctx_pause_id: Option<String> = None;
        let mut ctx_resume_id: Option<String> = None;
        let mut ctx_cancel_id: Option<String> = None;
        let mut ctx_retry_failed = false;
        let mut ctx_preview: Option<(SongInfo, PathBuf)> = None;

        let row_h = 58.0_f32;
        egui::ScrollArea::vertical()
            .id_salt("modern_downloads_task_list")
            .show_rows(ui, row_h, filtered_ids.len(), |ui, range| {
                ui.set_width(ui.available_width());
                for pos in range {
                    let tid = &filtered_ids[pos];
                    let Some(task) = self.tasks.get(tid) else {
                        continue;
                    };
                    let is_sel = self.selected_task_ids.contains(tid);
                    let song = &task.song_info;
                    ui.push_id(("download_row", tid.as_str()), |ui| {
                        let (row_rect, row_resp) = ui
                            .allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
                        let hovered = ui.rect_contains_pointer(row_rect);

                        if ui.is_rect_visible(row_rect) {
                            let bg = if is_sel {
                                t.selected_bg
                            } else if hovered {
                                t.row_hover
                            } else {
                                Color32::TRANSPARENT
                            };
                            if bg != Color32::TRANSPARENT {
                                ui.painter()
                                    .rect_filled(row_rect, CornerRadius::same(10), bg);
                            }

                            let inner = row_rect.shrink2(vec2(12.0, 6.0));
                            let total_w = inner.width().max(420.0);
                            let left_w = (total_w * 0.44).clamp(180.0, 380.0);
                            let actions_w = 136.0_f32;
                            let mid_w = (total_w - left_w - actions_w - 16.0).max(140.0);

                            let mut rui = ui.new_child(
                                egui::UiBuilder::new()
                                    .id_salt(("download_row_inner", tid.as_str()))
                                    .max_rect(inner)
                                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
                            );
                            rui.spacing_mut().item_spacing.x = 8.0;

                            // Left: Title + Format/Source + Artist & Path/Message
                            rui.allocate_ui_with_layout(
                                vec2(left_w, inner.height()),
                                egui::Layout::top_down(egui::Align::LEFT),
                                |ui| {
                                    ui.spacing_mut().item_spacing.y = 3.0;
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0;
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(
                                                    song.song_name.as_deref().unwrap_or("未知歌曲"),
                                                )
                                                .size(13.5)
                                                .strong()
                                                .color(t.text_primary),
                                            )
                                            .truncate(),
                                        );
                                        if let Some(ext) =
                                            song.ext.as_deref().filter(|e| !e.trim().is_empty())
                                        {
                                            micro_badge(
                                                ui,
                                                &ext.to_ascii_uppercase(),
                                                t.text_secondary,
                                                t.input_bg,
                                            );
                                        }
                                        if let Some(sid) = song.source.as_deref() {
                                            micro_badge(
                                                ui,
                                                source_short_name_zh(sid, sid),
                                                t.accent,
                                                t.accent_soft,
                                            );
                                        }
                                    });

                                    let msg = task
                                        .error_message
                                        .as_deref()
                                        .or_else(|| self.warnings.get(tid).map(String::as_str))
                                        .filter(|m| !m.trim().is_empty());
                                    let sub = if let Some(m) = msg {
                                        format!("{} · {m}", song.singers.as_deref().unwrap_or("—"))
                                    } else {
                                        song.singers.as_deref().unwrap_or("—").to_string()
                                    };
                                    let sub_col = if task.status == TaskStatus::Failed {
                                        t.danger
                                    } else {
                                        t.text_muted
                                    };
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(sub).size(11.5).color(sub_col),
                                        )
                                        .truncate(),
                                    );
                                },
                            );

                            // Middle: Sleek progress bar + size / speed / status
                            rui.allocate_ui_with_layout(
                                vec2(mid_w, inner.height()),
                                egui::Layout::top_down(egui::Align::LEFT),
                                |ui| {
                                    ui.spacing_mut().item_spacing.y = 5.0;
                                    ui.add_space(4.0);
                                    let (frac, bar_col) = match task.status {
                                        TaskStatus::Queued => (0.0, t.accent),
                                        TaskStatus::Downloading => (
                                            (task.progress_pct / 100.0).clamp(0.0, 1.0) as f32,
                                            t.accent,
                                        ),
                                        TaskStatus::Paused => (
                                            (task.progress_pct / 100.0).clamp(0.0, 1.0) as f32,
                                            t.warning,
                                        ),
                                        TaskStatus::Tagging => (0.98, t.accent),
                                        TaskStatus::Completed => (1.0, t.success),
                                        TaskStatus::Failed => (
                                            (task.progress_pct / 100.0).clamp(0.0, 1.0) as f32,
                                            t.danger,
                                        ),
                                        TaskStatus::Cancelled => (
                                            (task.progress_pct / 100.0).clamp(0.0, 1.0) as f32,
                                            t.text_muted,
                                        ),
                                    };
                                    thin_progress_bar(ui, frac, mid_w, 5.0, bar_col);

                                    let size_str = if task.total_bytes > 0 {
                                        format!(
                                            "{} / {}",
                                            format_bytes(task.bytes_downloaded),
                                            format_bytes(task.total_bytes)
                                        )
                                    } else {
                                        format_bytes(task.bytes_downloaded)
                                    };
                                    let detail = if task.status == TaskStatus::Downloading {
                                        format!(
                                            "{:.0}% · {} · {}",
                                            task.progress_pct.clamp(0.0, 100.0),
                                            size_str,
                                            format_speed(task.speed_bps)
                                        )
                                    } else {
                                        format!("{} · {size_str}", task_status_zh(task.status))
                                    };
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(detail)
                                                .monospace()
                                                .size(11.0)
                                                .color(t.text_secondary),
                                        )
                                        .truncate(),
                                    );
                                },
                            );

                            // Right: Status badge & inline vector controls
                            rui.allocate_ui_with_layout(
                                vec2(actions_w, inner.height()),
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    match task.status {
                                        TaskStatus::Completed => {
                                            if let Some(ref p) = task.output_path {
                                                if !p.is_empty()
                                                    && icon_button(
                                                        ui,
                                                        Icon::Folder,
                                                        28.0,
                                                        14.0,
                                                        false,
                                                        "在资源管理器中定位文件",
                                                    )
                                                    .clicked()
                                                {
                                                    reveal_path = Some(p.clone());
                                                }
                                                let pb = PathBuf::from(p);
                                                if pb.is_file()
                                                    && icon_button(
                                                        ui,
                                                        Icon::Play,
                                                        28.0,
                                                        13.0,
                                                        false,
                                                        "试听本地文件",
                                                    )
                                                    .clicked()
                                                {
                                                    ctx_preview = Some((song.clone(), pb));
                                                }
                                            }
                                            glass_pill_badge(
                                                ui,
                                                "已完成",
                                                t.success,
                                                t.success_soft,
                                            );
                                        }
                                        TaskStatus::Queued | TaskStatus::Downloading => {
                                            if icon_button(
                                                ui,
                                                Icon::Close,
                                                26.0,
                                                12.0,
                                                false,
                                                "取消下载",
                                            )
                                            .clicked()
                                            {
                                                ctx_cancel_id = Some(tid.clone());
                                            }
                                            if icon_button(
                                                ui,
                                                Icon::Pause,
                                                28.0,
                                                13.0,
                                                false,
                                                "暂停下载",
                                            )
                                            .clicked()
                                            {
                                                ctx_pause_id = Some(tid.clone());
                                            }
                                        }
                                        TaskStatus::Paused => {
                                            if icon_button(
                                                ui,
                                                Icon::Close,
                                                26.0,
                                                12.0,
                                                false,
                                                "取消下载",
                                            )
                                            .clicked()
                                            {
                                                ctx_cancel_id = Some(tid.clone());
                                            }
                                            if icon_button(
                                                ui,
                                                Icon::Play,
                                                28.0,
                                                13.0,
                                                true,
                                                "继续下载",
                                            )
                                            .clicked()
                                            {
                                                ctx_resume_id = Some(tid.clone());
                                            }
                                        }
                                        TaskStatus::Failed => {
                                            if icon_button(
                                                ui,
                                                Icon::Retry,
                                                28.0,
                                                14.0,
                                                false,
                                                "重试失败项",
                                            )
                                            .clicked()
                                            {
                                                ctx_retry_failed = true;
                                            }
                                            glass_pill_badge(ui, "失败", t.danger, t.danger_soft);
                                        }
                                        TaskStatus::Tagging => {
                                            glass_pill_badge(
                                                ui,
                                                "写入标签",
                                                t.accent,
                                                t.accent_soft,
                                            );
                                        }
                                        TaskStatus::Cancelled => {
                                            glass_pill_badge(
                                                ui,
                                                "已取消",
                                                t.text_muted,
                                                t.input_bg,
                                            );
                                        }
                                    }
                                },
                            );
                        }

                        if row_resp.clicked() {
                            clicked_id = Some(tid.clone());
                        }
                        if row_resp.double_clicked() && task.status == TaskStatus::Completed {
                            if let Some(ref p) = task.output_path {
                                let pb = PathBuf::from(p);
                                if pb.is_file() {
                                    ctx_preview = Some((song.clone(), pb));
                                } else if !p.is_empty() {
                                    reveal_path = Some(p.clone());
                                }
                            }
                        }

                        let row_tid = tid.clone();
                        let row_status = task.status;
                        let row_path = task.output_path.clone();
                        let row_song = song.clone();
                        row_resp.context_menu(|ui| {
                            if row_status == TaskStatus::Completed {
                                if let Some(ref p) = row_path {
                                    let pb = PathBuf::from(p);
                                    if pb.is_file() && ui.button("试听本地").clicked() {
                                        ctx_preview = Some((row_song.clone(), pb));
                                        ui.close_menu();
                                    }
                                    if !p.is_empty() && ui.button("在资源管理器中定位").clicked()
                                    {
                                        reveal_path = Some(p.clone());
                                        ui.close_menu();
                                    }
                                }
                            }
                            if matches!(row_status, TaskStatus::Queued | TaskStatus::Downloading)
                                && ui.button("暂停任务").clicked()
                            {
                                ctx_pause_id = Some(row_tid.clone());
                                ui.close_menu();
                            }
                            if row_status == TaskStatus::Paused && ui.button("继续任务").clicked()
                            {
                                ctx_resume_id = Some(row_tid.clone());
                                ui.close_menu();
                            }
                            if row_status == TaskStatus::Failed && ui.button("重试失败项").clicked()
                            {
                                ctx_retry_failed = true;
                                ui.close_menu();
                            }
                            if !row_status.is_terminal() && ui.button("取消任务").clicked() {
                                ctx_cancel_id = Some(row_tid.clone());
                                ui.close_menu();
                            }
                            ui.separator();
                            if ui.button("复制歌名与歌手").clicked() {
                                ui.ctx().copy_text(format_song_copy_text(&row_song));
                                ui.close_menu();
                            }
                        });
                    });
                }
            });

        if let Some(tid) = clicked_id {
            if ctrl_held {
                if !self.selected_task_ids.remove(&tid) {
                    self.selected_task_ids.insert(tid);
                }
            } else if self.selected_task_ids.contains(&tid) && self.selected_task_ids.len() == 1 {
                self.selected_task_ids.remove(&tid);
            } else {
                self.selected_task_ids.clear();
                self.selected_task_ids.insert(tid);
            }
        }
        if let Some(tid) = ctx_pause_id {
            let _ = service.pause_download(&tid);
        }
        if let Some(tid) = ctx_resume_id {
            if let Some(updated) = service.resume_download(&tid) {
                self.upsert_task(updated);
            }
        }
        if let Some(tid) = ctx_cancel_id {
            let _ = service.cancel_download(&tid);
        }
        if ctx_retry_failed {
            self.retry_failed(service);
        }
        if let Some(preview) = ctx_preview {
            self.pending_preview = Some(preview);
        }
        if let Some(path_str) = reveal_path {
            if let Err(err) = reveal_file_in_explorer(Path::new(&path_str)) {
                self.last_error = Some(err);
            }
        }
    }
}
