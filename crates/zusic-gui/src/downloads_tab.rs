//! Downloads tab displaying active/completed queue tasks and management actions.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use egui_extras::{Column, TableBuilder};
use zusic_app::ZusicAppService;
use zusic_core::{AppEvent, DownloadTask, SongInfo, TaskStatus};

use crate::search_tab::source_display_name;
use crate::table_utils::format_song_copy_text;
use crate::theme::{
    active_theme, glass_card_frame, glass_progress_bar, glass_progress_bar_colored,
    glass_toolbar_frame, open_folder_in_explorer, reveal_file_in_explorer, task_status_zh,
};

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
        let (active, total, overall_pct) = self.summary();

        // Summary bar
        glass_toolbar_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                let summary_label = format!("{active} 进行中 / 共 {total} 项 · {overall_pct:.0}%");
                ui.colored_label(active_theme().text_secondary, &summary_label);
                ui.add_space(8.0);
                let bar_w = ui.available_width().max(120.0);
                glass_progress_bar(
                    ui,
                    (overall_pct / 100.0).clamp(0.0, 1.0) as f32,
                    &format!("{overall_pct:.0}%"),
                    bar_w,
                    18.0,
                );
            });
        });

        ui.add_space(6.0);

        // Action bar
        let has_pausable_sel = self.selected_task_ids.iter().any(|tid| {
            self.tasks
                .get(tid)
                .is_some_and(|t| matches!(t.status, TaskStatus::Queued | TaskStatus::Downloading))
        });
        let has_resumable_sel = self.selected_task_ids.iter().any(|tid| {
            self.tasks
                .get(tid)
                .is_some_and(|t| t.status == TaskStatus::Paused)
        });
        let has_any_pausable = self
            .tasks
            .values()
            .any(|t| matches!(t.status, TaskStatus::Queued | TaskStatus::Downloading));
        let completed_preview_target = self.selected_task_ids.iter().find_map(|tid| {
            let t = self.tasks.get(tid)?;
            if t.status != TaskStatus::Completed {
                return None;
            }
            let p = t.output_path.as_deref().map(PathBuf::from)?;
            p.is_file().then(|| (t.song_info.clone(), p))
        });

        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    completed_preview_target.is_some(),
                    egui::Button::new("▶ 试听本地"),
                )
                .clicked()
            {
                if let Some(target) = completed_preview_target {
                    self.pending_preview = Some(target);
                }
            }
            ui.separator();
            if ui
                .add_enabled(has_pausable_sel, egui::Button::new("暂停所选"))
                .clicked()
            {
                self.pause_selected(service);
            }
            if ui
                .add_enabled(has_resumable_sel, egui::Button::new("继续所选"))
                .clicked()
            {
                self.resume_selected(service);
            }
            if ui
                .add_enabled(has_any_pausable, egui::Button::new("全部暂停"))
                .clicked()
            {
                self.pause_all(service);
            }
            ui.separator();
            if ui.button("取消所选").clicked() {
                self.cancel_selected(service);
            }
            if ui.button("全部取消").clicked() {
                self.cancel_all(service);
            }
            if ui.button("重试失败项").clicked() {
                self.retry_failed(service);
            }
            if ui.button("清除已完成").clicked() {
                self.clear_completed(service);
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("打开输出目录").clicked() {
                    let _ = self.open_output_folder(service);
                }
                if self.history_count > 0 {
                    if ui.button("清空历史").clicked() {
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
                    ui.colored_label(
                        active_theme().text_secondary,
                        format!("历史记录：{} 条", self.history_count),
                    );
                }
            });
        });

        if let Some(ref err) = self.last_error {
            ui.colored_label(active_theme().danger, err);
        }

        ui.add_space(6.0);

        // 10-column live table
        let avail_h = ui.available_height().max(180.0);
        let row_count = self.task_order.len();
        let ctrl_held = ui.input(|i| i.modifiers.ctrl || i.modifiers.command);
        let mut clicked_id: Option<String> = None;
        let mut reveal_path: Option<String> = None;
        let mut ctx_pause_id: Option<String> = None;
        let mut ctx_resume_id: Option<String> = None;
        let mut ctx_cancel_id: Option<String> = None;
        let mut ctx_retry_failed = false;
        let mut ctx_preview: Option<(SongInfo, PathBuf)> = None;
        let t = active_theme();

        glass_card_frame()
            .inner_margin(egui::Margin::same(8))
            .show(ui, |ui| {
                ui.set_min_height(avail_h - 16.0);
                TableBuilder::new(ui)
                    .striped(true)
                    .resizable(true)
                    .sense(egui::Sense::click())
                    .max_scroll_height(avail_h - 24.0)
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(
                        Column::initial(130.0)
                            .at_least(75.0)
                            .resizable(true)
                            .clip(true),
                    ) // Title
                    .column(
                        Column::initial(92.0)
                            .at_least(60.0)
                            .resizable(true)
                            .clip(true),
                    ) // Artists
                    .column(Column::initial(78.0).at_least(56.0).clip(true)) // Source
                    .column(Column::initial(48.0).at_least(38.0).clip(true)) // Format
                    .column(Column::initial(104.0).at_least(86.0).clip(true)) // Progress
                    .column(Column::initial(102.0).at_least(72.0).clip(true)) // Size
                    .column(Column::initial(72.0).at_least(54.0).clip(true)) // Speed
                    .column(Column::initial(66.0).at_least(54.0).clip(true)) // Status
                    .column(
                        Column::initial(150.0)
                            .at_least(90.0)
                            .resizable(true)
                            .clip(true),
                    ) // Save Path
                    .column(Column::remainder().at_least(75.0).clip(true)) // Message
                    .header(24.0, |mut header| {
                        for title in [
                            "歌曲名",
                            "歌手",
                            "来源",
                            "格式",
                            "进度",
                            "大小",
                            "速度",
                            "状态",
                            "保存路径",
                            "说明",
                        ] {
                            header.col(|ui| {
                                ui.strong(title);
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(24.0, row_count, |mut row| {
                            let idx = row.index();
                            let tid = &self.task_order[idx];
                            let Some(task) = self.tasks.get(tid) else {
                                return;
                            };

                            let is_sel = self.selected_task_ids.contains(tid);
                            row.set_selected(is_sel);

                            let song = &task.song_info;
                            let size_str = if task.total_bytes > 0 {
                                format!(
                                    "{} / {}",
                                    format_bytes(task.bytes_downloaded),
                                    format_bytes(task.total_bytes)
                                )
                            } else {
                                format_bytes(task.bytes_downloaded)
                            };
                            let msg = task
                                .error_message
                                .as_deref()
                                .or_else(|| self.warnings.get(tid).map(String::as_str))
                                .unwrap_or("");
                            let status_color = match task.status {
                                TaskStatus::Completed => t.success,
                                TaskStatus::Failed => t.danger,
                                TaskStatus::Paused | TaskStatus::Cancelled => t.warning,
                                _ => t.text_primary,
                            };

                            row.col(|ui| {
                                ui.add(
                                    egui::Label::new(song.song_name.as_deref().unwrap_or("未知"))
                                        .truncate(),
                                );
                            });
                            row.col(|ui| {
                                ui.add(
                                    egui::Label::new(song.singers.as_deref().unwrap_or(""))
                                        .truncate(),
                                );
                            });
                            row.col(|ui| {
                                ui.add(
                                    egui::Label::new(source_display_name(
                                        service,
                                        song.source.as_deref(),
                                    ))
                                    .truncate(),
                                );
                            });
                            row.col(|ui| {
                                ui.add(
                                    egui::Label::new(
                                        song.ext.as_deref().unwrap_or("").to_ascii_uppercase(),
                                    )
                                    .truncate(),
                                );
                            });
                            row.col(|ui| {
                                let bar_w = ui.available_width().max(86.0);
                                match task.status {
                                    TaskStatus::Queued => {
                                        glass_progress_bar(ui, 0.0, "排队中", bar_w, 16.0);
                                    }
                                    TaskStatus::Downloading => {
                                        let pct = task.progress_pct.clamp(0.0, 100.0);
                                        glass_progress_bar(
                                            ui,
                                            (pct / 100.0) as f32,
                                            &format!("{pct:.1}%"),
                                            bar_w,
                                            16.0,
                                        );
                                    }
                                    TaskStatus::Paused => {
                                        let pct = task.progress_pct.clamp(0.0, 100.0);
                                        glass_progress_bar_colored(
                                            ui,
                                            (pct / 100.0) as f32,
                                            &format!("已暂停 {pct:.0}%"),
                                            bar_w,
                                            16.0,
                                            t.warning,
                                        );
                                    }
                                    TaskStatus::Tagging => {
                                        glass_progress_bar(ui, 0.98, "写入标签", bar_w, 16.0);
                                    }
                                    TaskStatus::Completed => {
                                        glass_progress_bar_colored(
                                            ui, 1.0, "100%", bar_w, 16.0, t.success,
                                        );
                                    }
                                    TaskStatus::Failed => {
                                        glass_progress_bar_colored(
                                            ui,
                                            (task.progress_pct.clamp(0.0, 100.0) / 100.0) as f32,
                                            "失败",
                                            bar_w,
                                            16.0,
                                            t.danger,
                                        );
                                    }
                                    TaskStatus::Cancelled => {
                                        glass_progress_bar_colored(
                                            ui,
                                            (task.progress_pct.clamp(0.0, 100.0) / 100.0) as f32,
                                            "已取消",
                                            bar_w,
                                            16.0,
                                            t.text_secondary,
                                        );
                                    }
                                }
                            });
                            row.col(|ui| {
                                ui.add(egui::Label::new(size_str).truncate());
                            });
                            row.col(|ui| {
                                ui.add(egui::Label::new(format_speed(task.speed_bps)).truncate());
                            });
                            row.col(|ui| {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(task_status_zh(task.status))
                                            .color(status_color),
                                    )
                                    .truncate(),
                                );
                            });
                            row.col(|ui| {
                                ui.add(
                                    egui::Label::new(task.output_path.as_deref().unwrap_or(""))
                                        .truncate(),
                                );
                            });
                            row.col(|ui| {
                                ui.add(egui::Label::new(msg).truncate());
                            });

                            let resp = row.response();
                            if resp.clicked() {
                                clicked_id = Some(tid.clone());
                            }
                            if resp.double_clicked() && task.status == TaskStatus::Completed {
                                if let Some(ref p) = task.output_path {
                                    if !p.is_empty() {
                                        reveal_path = Some(p.clone());
                                    }
                                }
                            }
                            let row_tid = tid.clone();
                            let row_status = task.status;
                            let row_path = task.output_path.clone();
                            let row_song = song.clone();
                            resp.context_menu(|ui| {
                                if row_status == TaskStatus::Completed {
                                    if let Some(ref p) = row_path {
                                        let pb = PathBuf::from(p);
                                        if pb.is_file() && ui.button("▶ 试听本地").clicked() {
                                            ctx_preview = Some((row_song.clone(), pb));
                                            ui.close_menu();
                                        }
                                        if !p.is_empty()
                                            && ui.button("📂 在资源管理器中定位").clicked()
                                        {
                                            reveal_path = Some(p.clone());
                                            ui.close_menu();
                                        }
                                    }
                                }
                                if matches!(
                                    row_status,
                                    TaskStatus::Queued | TaskStatus::Downloading
                                ) && ui.button("⏸ 暂停任务").clicked()
                                {
                                    ctx_pause_id = Some(row_tid.clone());
                                    ui.close_menu();
                                }
                                if row_status == TaskStatus::Paused
                                    && ui.button("▶ 继续任务").clicked()
                                {
                                    ctx_resume_id = Some(row_tid.clone());
                                    ui.close_menu();
                                }
                                if row_status == TaskStatus::Failed
                                    && ui.button("🔄 重试失败项").clicked()
                                {
                                    ctx_retry_failed = true;
                                    ui.close_menu();
                                }
                                if !row_status.is_terminal() && ui.button("⏹ 取消任务").clicked()
                                {
                                    ctx_cancel_id = Some(row_tid.clone());
                                    ui.close_menu();
                                }
                                ui.separator();
                                if ui.button("📋 复制歌名与歌手").clicked() {
                                    ui.ctx().copy_text(format_song_copy_text(&row_song));
                                    ui.close_menu();
                                }
                            });
                        });
                    });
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
