//! Downloads tab displaying active/completed queue tasks and management actions.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use egui_extras::{Column, TableBuilder};
use zusic_app::ZusicAppService;
use zusic_core::{AppEvent, DownloadTask, TaskStatus};

use crate::search_tab::source_display_name;
use crate::theme::{open_folder_in_explorer, reveal_file_in_explorer, Palette};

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
        }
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
                        let mut t = DownloadTask::new(task_id.clone(), si.clone());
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
                    return Some(format!("Download [{}]: {title}", status.as_str()));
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
        self.selected_task_ids.retain(|tid| active_ids.contains(tid));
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
        egui::Frame::NONE
            .fill(Palette::SURFACE_ALT)
            .inner_margin(egui::Margin::symmetric(8, 6))
            .corner_radius(4.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.colored_label(
                        Palette::TEXT_SECONDARY,
                        format!("{active} Active / {total} Total"),
                    );
                    ui.add_space(8.0);
                    let bar_w = (ui.available_width() - 60.0).max(120.0);
                    ui.add_sized(
                        [bar_w, 16.0],
                        egui::ProgressBar::new((overall_pct / 100.0) as f32).show_percentage(),
                    );
                    ui.colored_label(Palette::TEXT_SECONDARY, format!("{overall_pct:.0}%"));
                });
            });

        ui.add_space(6.0);

        // Action bar
        ui.horizontal(|ui| {
            if ui.button("Cancel Selected").clicked() {
                self.cancel_selected(service);
            }
            if ui.button("Cancel All").clicked() {
                self.cancel_all(service);
            }
            if ui.button("Retry Failed").clicked() {
                self.retry_failed(service);
            }
            if ui.button("Clear Completed").clicked() {
                self.clear_completed(service);
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Open Output Folder").clicked() {
                    let _ = self.open_output_folder(service);
                }
            });
        });

        if let Some(ref err) = self.last_error {
            ui.colored_label(Palette::DANGER, err);
        }

        ui.add_space(6.0);

        // 10-column live table
        let avail_h = ui.available_height().max(180.0);
        let ordered_ids = self.task_order.clone();
        let mut clicked_id: Option<String> = None;
        let mut reveal_path: Option<String> = None;

        egui::Frame::group(ui.style())
            .fill(Palette::SURFACE)
            .show(ui, |ui| {
                ui.set_min_height(avail_h - 6.0);
                TableBuilder::new(ui)
                    .striped(true)
                    .resizable(true)
                    .sense(egui::Sense::click())
                    .max_scroll_height(avail_h - 14.0)
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .column(Column::initial(160.0).at_least(90.0).resizable(true)) // Title
                    .column(Column::initial(110.0).at_least(70.0).resizable(true)) // Artists
                    .column(Column::initial(100.0).at_least(70.0)) // Source
                    .column(Column::initial(54.0).at_least(42.0)) // Format
                    .column(Column::initial(70.0).at_least(54.0)) // Progress
                    .column(Column::initial(120.0).at_least(80.0)) // Size
                    .column(Column::initial(80.0).at_least(60.0)) // Speed
                    .column(Column::initial(88.0).at_least(68.0)) // Status
                    .column(Column::initial(220.0).at_least(120.0).resizable(true)) // Save Path
                    .column(Column::remainder().at_least(100.0)) // Message
                    .header(24.0, |mut header| {
                        for title in [
                            "Title",
                            "Artists",
                            "Source",
                            "Format",
                            "Progress",
                            "Size",
                            "Speed",
                            "Status",
                            "Save Path",
                            "Message",
                        ] {
                            header.col(|ui| {
                                ui.strong(title);
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(24.0, ordered_ids.len(), |mut row| {
                            let idx = row.index();
                            let tid = &ordered_ids[idx];
                            let Some(task) = self.tasks.get(tid) else {
                                return;
                            };

                            let is_sel = self.selected_task_ids.contains(tid);
                            row.set_selected(is_sel);

                            let song = &task.song_info;
                            let pct = format!("{:.1}%", task.progress_pct);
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
                                TaskStatus::Completed => Palette::SUCCESS,
                                TaskStatus::Failed => Palette::DANGER,
                                TaskStatus::Cancelled => Palette::WARNING,
                                _ => Palette::TEXT_PRIMARY,
                            };

                            row.col(|ui| {
                                ui.label(song.song_name.as_deref().unwrap_or("Unknown"));
                            });
                            row.col(|ui| {
                                ui.label(song.singers.as_deref().unwrap_or(""));
                            });
                            row.col(|ui| {
                                ui.label(source_display_name(service, song.source.as_deref()));
                            });
                            row.col(|ui| {
                                ui.label(song.ext.as_deref().unwrap_or("").to_ascii_uppercase());
                            });
                            row.col(|ui| {
                                ui.label(pct);
                            });
                            row.col(|ui| {
                                ui.label(size_str);
                            });
                            row.col(|ui| {
                                ui.label(format_speed(task.speed_bps));
                            });
                            row.col(|ui| {
                                ui.colored_label(status_color, task.status.as_str());
                            });
                            row.col(|ui| {
                                ui.label(task.output_path.as_deref().unwrap_or(""));
                            });
                            row.col(|ui| {
                                ui.label(msg);
                            });

                            let resp = row.response();
                            if resp.clicked() {
                                clicked_id = Some(tid.clone());
                            }
                            if resp.double_clicked() {
                                if let Some(ref p) = task.output_path {
                                    if !p.is_empty() {
                                        reveal_path = Some(p.clone());
                                    }
                                }
                            }
                        });
                    });
            });

        if let Some(tid) = clicked_id {
            if self.selected_task_ids.contains(&tid) {
                self.selected_task_ids.remove(&tid);
            } else {
                self.selected_task_ids.clear();
                self.selected_task_ids.insert(tid);
            }
        }
        if let Some(path_str) = reveal_path {
            let _ = reveal_file_in_explorer(Path::new(&path_str));
        }
    }
}
