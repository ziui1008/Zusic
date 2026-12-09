//! Modal dialogs: EpisodePickerDialog, TrackDetailDialog, and CookieHelpDialog.

use egui_extras::{Column, TableBuilder};
use zusic_core::{DependencyStatus, EnvironmentReport, SongInfo};

use crate::theme::Palette;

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
            let sanitized_folder = SongInfo::sanitize_component(Some(raw_folder), &self.parent_folder);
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
        let title_name = self.parent_song.song_name.as_deref().unwrap_or("Episodes");

        egui::Window::new(format!("Episodes - {title_name}"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([740.0, 480.0])
            .min_size([600.0, 380.0])
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let header_title = format!(
                        "{} — {} ({} episodes)",
                        self.parent_song.song_name.as_deref().unwrap_or("Album"),
                        self.parent_song.singers.as_deref().unwrap_or("Unknown"),
                        self.episodes.len()
                    );
                    ui.strong(header_title);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.colored_label(
                            Palette::TEXT_SECONDARY,
                            format!("Subfolder: {}", self.parent_folder),
                        );
                    });
                });
                ui.add_space(6.0);

                ui.horizontal(|ui| {
                    if ui.button("Select All").clicked() {
                        self.select_all();
                    }
                    if ui.button("Invert").clicked() {
                        self.invert_selection();
                    }
                    if ui.button("Clear").clicked() {
                        self.clear_selection();
                    }
                });
                ui.add_space(6.0);

                let avail_h = (ui.available_height() - 42.0).max(160.0);
                egui::Frame::group(ui.style())
                    .fill(Palette::SURFACE)
                    .show(ui, |ui| {
                        ui.set_min_height(avail_h);
                        TableBuilder::new(ui)
                            .striped(true)
                            .resizable(true)
                            .max_scroll_height(avail_h)
                            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                            .column(Column::initial(46.0).at_least(36.0))
                            .column(Column::initial(44.0).at_least(36.0))
                            .column(Column::remainder().at_least(200.0))
                            .column(Column::initial(85.0).at_least(60.0))
                            .column(Column::initial(85.0).at_least(60.0))
                            .column(Column::initial(65.0).at_least(50.0))
                            .header(24.0, |mut header| {
                                for h in ["Pick", "#", "Episode Title", "Duration", "Size", "Format"] {
                                    header.col(|ui| {
                                        ui.strong(h);
                                    });
                                }
                            })
                            .body(|body| {
                                body.rows(24.0, self.episodes.len(), |mut row| {
                                    let idx = row.index();
                                    let ep = &self.episodes[idx];
                                    let checked = self.checked.get_mut(idx);
                                    row.col(|ui| {
                                        if let Some(flag) = checked {
                                            ui.checkbox(flag, "");
                                        }
                                    });
                                    row.col(|ui| {
                                        ui.label((idx + 1).to_string());
                                    });
                                    row.col(|ui| {
                                        let fallback = format!("Episode {}", idx + 1);
                                        ui.label(ep.song_name.as_deref().unwrap_or(&fallback));
                                    });
                                    row.col(|ui| {
                                        ui.label(ep.duration.as_deref().unwrap_or("-:-:-"));
                                    });
                                    row.col(|ui| {
                                        let size_str = format_song_size(ep);
                                        ui.label(size_str);
                                    });
                                    row.col(|ui| {
                                        ui.label(
                                            ep.ext.as_deref().unwrap_or("").to_ascii_uppercase(),
                                        );
                                    });
                                });
                            });
                    });

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.colored_label(
                        Palette::TEXT_SECONDARY,
                        format!("{} / {} selected", self.selected_count(), self.episodes.len()),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Cancel").clicked() {
                            action = Some(false);
                        }
                        let dl_btn = egui::Button::new(
                            egui::RichText::new("Download Selected").color(Palette::ACCENT_TEXT),
                        )
                        .fill(Palette::ACCENT);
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
        let size_str = self
            .song
            .file_size
            .clone()
            .filter(|s| !s.trim().is_empty() && !s.eq_ignore_ascii_case("NULL"))
            .unwrap_or_else(|| {
                self.song
                    .file_size_bytes
                    .filter(|&b| b > 0)
                    .map(|b| format!("{b} B"))
                    .unwrap_or_default()
            });
        vec![
            ("Title", self.song.song_name.clone().unwrap_or_default()),
            ("Artists", self.song.singers.clone().unwrap_or_default()),
            ("Album", self.song.album.clone().unwrap_or_default()),
            ("Source", self.song.source.clone().unwrap_or_default()),
            ("Identifier", self.song.identifier.clone().unwrap_or_default()),
            (
                "Format",
                self.song
                    .ext
                    .as_deref()
                    .unwrap_or("")
                    .to_ascii_uppercase(),
            ),
            (
                "Duration",
                self.song
                    .duration
                    .clone()
                    .unwrap_or_else(|| "-:-:-".to_string()),
            ),
            ("Size", size_str),
            (
                "Bitrate / Codec",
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
                "Sample Rate / Ch",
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
            ("Protocol", self.song.protocol.clone()),
            ("Cover URL", self.song.cover_url.clone().unwrap_or_default()),
            (
                "Download URL",
                self.song.download_url.clone().unwrap_or_default(),
            ),
            (
                "Parent Folder",
                self.song.parent_folder.clone().unwrap_or_default(),
            ),
        ]
    }

    /// Render modal. Returns `true` when user closes it.
    pub fn show(&self, ctx: &egui::Context) -> bool {
        let mut open = true;
        let mut closed = false;
        let title_name = self.song.song_name.as_deref().unwrap_or("Unknown");
        let rows = self.metadata_rows();

        egui::Window::new(format!("Track Details - {title_name}"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([620.0, 520.0])
            .min_size([520.0, 420.0])
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                egui::Frame::group(ui.style())
                    .fill(Palette::SURFACE)
                    .show(ui, |ui| {
                        ui.strong("Metadata");
                        ui.add_space(4.0);
                        egui::Grid::new("track_detail_meta_grid")
                            .num_columns(2)
                            .spacing([12.0, 4.0])
                            .show(ui, |ui| {
                                for (label, val) in &rows {
                                    ui.label(format!("{label}:"));
                                    let mut readonly_val = val.clone();
                                    ui.add(
                                        egui::TextEdit::singleline(&mut readonly_val)
                                            .desired_width(f32::INFINITY)
                                            .interactive(true),
                                    );
                                    ui.end_row();
                                }
                            });
                    });

                ui.add_space(6.0);
                ui.strong("Lyrics");
                let lyric_h = (ui.available_height() - 38.0).max(100.0);
                egui::Frame::group(ui.style())
                    .fill(Palette::SURFACE)
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .max_height(lyric_h)
                            .show(ui, |ui| {
                                let mut lyric_buf = self
                                    .song
                                    .lyric
                                    .as_deref()
                                    .filter(|s| !s.trim().is_empty())
                                    .unwrap_or("(No lyrics available)")
                                    .to_string();
                                ui.add(
                                    egui::TextEdit::multiline(&mut lyric_buf)
                                        .desired_width(f32::INFINITY)
                                        .interactive(true),
                                );
                            });
                    });

                ui.add_space(6.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Close").clicked() {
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
Accepted Cookie Formats
-----------------------
1. Semicolon-separated browser Cookie header string:
   MUSIC_U=abc123; __csrf=xyz789

2. JSON object string:
   {\"MUSIC_U\": \"abc123\", \"__csrf\": \"xyz789\"}

Request Phases
--------------
- Search Cookies: sent during keyword search API calls.
- Parse Cookies: sent during track/playlist URL resolution.
- Download Cookies: sent when streaming audio & fetching covers.

Override Precedence
-------------------
1. Built-in source adapter defaults
2. Global headers / cookies / proxy
3. Per-source overrides (Settings -> Request Overrides)

Custom Headers (JSON)
---------------------
Must be a JSON object mapping string header names to values:
   {\"Referer\": \"https://music.163.com/\", \"X-Custom\": \"1\"}
";

    pub fn show(&self, ctx: &egui::Context) -> bool {
        let mut open = true;
        let mut closed = false;

        egui::Window::new("Cookies & Headers Override Help")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([540.0, 400.0])
            .min_size([440.0, 320.0])
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                let h = (ui.available_height() - 38.0).max(200.0);
                egui::Frame::group(ui.style())
                    .fill(Palette::SURFACE)
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical().max_height(h).show(ui, |ui| {
                            let mut text = Self::HELP_TEXT.to_string();
                            ui.add(
                                egui::TextEdit::multiline(&mut text)
                                    .font(egui::TextStyle::Monospace)
                                    .desired_width(f32::INFINITY)
                                    .interactive(true),
                            );
                        });
                    });

                ui.add_space(6.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Close").clicked() {
                        closed = true;
                    }
                });
            });

        closed || !open
    }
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
        let mut open = true;
        let mut action = EnvCheckDialogAction::None;

        egui::Window::new("Environment & Dependencies")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([620.0, 400.0])
            .min_size([520.0, 320.0])
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(
                    "Zusic checks local runtime dependencies at startup. If FFmpeg is missing, it can be automatically downloaded to your local user folder.",
                );
                ui.add_space(6.0);

                let avail_h = (ui.available_height() - 108.0).max(160.0);
                egui::Frame::group(ui.style())
                    .fill(Palette::SURFACE)
                    .inner_margin(8.0)
                    .show(ui, |ui| {
                        ui.set_min_height(avail_h);
                        if let Some(rep) = report {
                            egui::ScrollArea::vertical()
                                .id_salt("env_check_dialog_scroll")
                                .max_height(avail_h)
                                .show(ui, |ui| {
                                    for item in &rep.items {
                                        let effective_status = if install_state.installing
                                            && item.id == "ffmpeg"
                                        {
                                            DependencyStatus::Installing
                                        } else {
                                            item.status
                                        };
                                        let status_color = match effective_status {
                                            DependencyStatus::Ready => Palette::SUCCESS,
                                            DependencyStatus::Installing => Palette::ACCENT,
                                            DependencyStatus::Warning => Palette::WARNING,
                                            DependencyStatus::Missing | DependencyStatus::Failed => {
                                                Palette::DANGER
                                            }
                                        };

                                        ui.horizontal(|ui| {
                                            ui.strong(&item.name);
                                            if let Some(ref ver) = item.version {
                                                ui.colored_label(
                                                    Palette::TEXT_SECONDARY,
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
                                        ui.colored_label(Palette::TEXT_SECONDARY, &item.detail);
                                        if let Some(ref p) = item.path {
                                            ui.label(
                                                egui::RichText::new(p)
                                                    .monospace()
                                                    .size(11.0)
                                                    .color(Palette::TEXT_SECONDARY),
                                            );
                                        }
                                        ui.add_space(4.0);
                                        ui.separator();
                                        ui.add_space(2.0);
                                    }
                                });
                        } else {
                            ui.centered_and_justified(|ui| {
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.label("Checking runtime environment...");
                                });
                            });
                        }
                    });

                ui.add_space(6.0);

                if install_state.installing {
                    let frac = (install_state.progress_pct / 100.0).clamp(0.0, 1.0);
                    let bar_text = if install_state.total_bytes > 0 {
                        format!(
                            "{}: {:.1}% ({:.2} / {:.2} MB)",
                            install_state.stage,
                            install_state.progress_pct,
                            install_state.bytes_downloaded as f64 / (1024.0 * 1024.0),
                            install_state.total_bytes as f64 / (1024.0 * 1024.0),
                        )
                    } else if install_state.bytes_downloaded > 0 {
                        format!(
                            "{}: {:.2} MB downloaded",
                            install_state.stage,
                            install_state.bytes_downloaded as f64 / (1024.0 * 1024.0),
                        )
                    } else {
                        format!("{} FFmpeg...", install_state.stage)
                    };
                    ui.add(egui::ProgressBar::new(frac).text(bar_text).animate(true));
                } else if let Some(ref err) = install_state.error {
                    ui.colored_label(Palette::DANGER, format!("Install failed: {err}"));
                } else if let Some(ref ok_msg) = install_state.success_message {
                    ui.colored_label(Palette::SUCCESS, ok_msg);
                }

                ui.add_space(6.0);
                let has_missing_ffmpeg = report
                    .map(|r| r.missing_installable_ids.iter().any(|id| id == "ffmpeg"))
                    .unwrap_or(false);

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Close").clicked() {
                        action = EnvCheckDialogAction::Close;
                    }
                    if ui
                        .add_enabled(!install_state.installing, egui::Button::new("Re-check"))
                        .clicked()
                    {
                        action = EnvCheckDialogAction::Recheck;
                    }
                    if install_state.installing {
                        if ui.button("Cancel Download").clicked() {
                            action = EnvCheckDialogAction::CancelInstall;
                        }
                    } else if has_missing_ffmpeg {
                        let btn = egui::Button::new(
                            egui::RichText::new("Install FFmpeg").color(Palette::ACCENT_TEXT),
                        )
                        .fill(Palette::ACCENT);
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
