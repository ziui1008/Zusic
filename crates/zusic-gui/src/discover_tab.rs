//! "发现 / 排行榜" tab displaying official Soaring / Hot / New Songs charts from
//! NetEase Cloud Music, QQ Music, and Kuwo Music with one-click play-all and save-to-playlist.

use std::collections::HashSet;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::Arc;

use egui::{vec2, Color32, CornerRadius, RichText, Sense, Stroke};
use zusic_app::ZusicAppService;
use zusic_core::{song_history_key, ChartKind, PlaybackStatus, SongInfo};

use crate::icons::{icon_button, icon_button_colored, paint_icon, Icon};
use crate::motion::paint_dancing_eq_bars;
use crate::player_bar::PlayerBar;
use crate::table_utils::{clean_album_display, fixed_column_cell};
use crate::theme::{active_theme, micro_badge, section_card_frame, source_display_name_zh};

pub const DISCOVER_SOURCES: [&str; 3] = ["NeteaseMusicClient", "QQMusicClient", "KuwoMusicClient"];

#[derive(Debug, Clone)]
pub enum DiscoverTabAction {
    None,
    PlayFromQueue {
        queue: Vec<SongInfo>,
        song: SongInfo,
    },
    PreviewTogglePause,
    PlayNext(SongInfo),
    DownloadSongs {
        songs: Vec<SongInfo>,
        label: String,
    },
    ToggleFavorite(SongInfo),
    SaveAsLocalPlaylist {
        name: String,
        songs: Vec<SongInfo>,
    },
    Status(String),
}

pub struct DiscoverTab {
    pub selected_source: String,
    pub selected_kind: ChartKind,
    pub tracks: Vec<SongInfo>,
    pub loading: bool,
    pub error_message: Option<String>,
    pub loaded_key: Option<(String, ChartKind)>,
    pending_rx: Option<Receiver<Result<Vec<SongInfo>, String>>>,
}

impl Default for DiscoverTab {
    fn default() -> Self {
        Self::new()
    }
}

impl DiscoverTab {
    pub fn new() -> Self {
        Self {
            selected_source: "NeteaseMusicClient".to_string(),
            selected_kind: ChartKind::Soaring,
            tracks: Vec::new(),
            loading: false,
            error_message: None,
            loaded_key: None,
            pending_rx: None,
        }
    }

    pub fn is_loading(&self) -> bool {
        self.loading && self.pending_rx.is_some()
    }

    pub fn current_chart_title(&self) -> String {
        let src_zh = source_display_name_zh(&self.selected_source, &self.selected_source);
        format!("{src_zh} · {}", self.selected_kind.label_zh())
    }

    pub fn trigger_load(
        &mut self,
        ctx: &egui::Context,
        service: &ZusicAppService,
        force_refresh: bool,
    ) {
        let key = (self.selected_source.clone(), self.selected_kind);
        if !force_refresh && self.loaded_key.as_ref() == Some(&key) && !self.tracks.is_empty() {
            return;
        }
        if self.loaded_key.as_ref() != Some(&key) {
            self.tracks.clear();
            self.loaded_key = None;
        }
        self.loading = true;
        self.error_message = None;
        let ctx_c = ctx.clone();
        let rx = service.start_fetch_chart(
            self.selected_source.clone(),
            self.selected_kind,
            50,
            force_refresh,
            Some(Arc::new(move || ctx_c.request_repaint())),
        );
        self.pending_rx = Some(rx);
        self.poll_pending();
    }

    pub fn poll_pending(&mut self) -> bool {
        let Some(ref rx) = self.pending_rx else {
            return false;
        };
        match rx.try_recv() {
            Ok(Ok(tracks)) => {
                self.tracks = tracks;
                self.loading = false;
                self.error_message = None;
                self.loaded_key = Some((self.selected_source.clone(), self.selected_kind));
                self.pending_rx = None;
                true
            }
            Ok(Err(err)) => {
                self.loading = false;
                self.error_message = Some(err);
                self.pending_rx = None;
                true
            }
            Err(TryRecvError::Disconnected) => {
                self.loading = false;
                self.pending_rx = None;
                false
            }
            Err(TryRecvError::Empty) => false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        service: &ZusicAppService,
        favorite_keys: &HashSet<String>,
        downloaded_keys: &HashSet<String>,
        player: Option<&PlayerBar>,
    ) -> DiscoverTabAction {
        self.poll_pending();
        let mut action = DiscoverTabAction::None;
        let t = active_theme();

        // Top chart switcher card
        section_card_frame().show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.label(
                    RichText::new("发现榜单")
                        .size(15.5)
                        .strong()
                        .color(t.text_primary),
                );
                ui.label(
                    RichText::new("三大音源官方实时榜单 · 点击即可免搜畅听")
                        .size(12.0)
                        .color(t.text_muted),
                );

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if ui
                        .add_enabled(
                            !self.loading,
                            egui::Button::new(if self.loading {
                                "加载中..."
                            } else {
                                "刷新榜单"
                            })
                            .corner_radius(CornerRadius::same(14)),
                        )
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        self.trigger_load(ui.ctx(), service, true);
                    }
                    if !self.tracks.is_empty() {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("收藏为本地歌单")
                                        .size(12.0)
                                        .color(t.text_primary),
                                )
                                .fill(t.input_bg)
                                .corner_radius(CornerRadius::same(14)),
                            )
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            action = DiscoverTabAction::SaveAsLocalPlaylist {
                                name: self.current_chart_title(),
                                songs: self.tracks.clone(),
                            };
                        }
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("▶ 播放全部")
                                        .size(12.0)
                                        .strong()
                                        .color(t.accent_text),
                                )
                                .fill(t.accent)
                                .corner_radius(CornerRadius::same(14)),
                            )
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            if let Some(first) = self.tracks.first().cloned() {
                                action = DiscoverTabAction::PlayFromQueue {
                                    queue: self.tracks.clone(),
                                    song: first,
                                };
                            }
                        }
                    }
                });
            });

            ui.add_space(10.0);

            let mut need_reload = false;
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.label(RichText::new("音源：").size(12.0).color(t.text_secondary));
                for src in DISCOVER_SOURCES {
                    let selected = self.selected_source == src;
                    let label = source_display_name_zh(src, src);
                    let btn =
                        egui::Button::new(RichText::new(label).size(12.0).color(if selected {
                            t.accent_text
                        } else {
                            t.text_primary
                        }))
                        .fill(if selected { t.accent } else { t.bg })
                        .stroke(if selected {
                            Stroke::NONE
                        } else {
                            Stroke::new(1.0_f32, t.divider)
                        })
                        .corner_radius(CornerRadius::same(14));
                    if ui
                        .add(btn)
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                        && !selected
                    {
                        self.selected_source = src.to_string();
                        need_reload = true;
                    }
                }

                ui.add_space(14.0);
                ui.label(RichText::new("榜单：").size(12.0).color(t.text_secondary));
                for kind in ChartKind::ALL {
                    let selected = self.selected_kind == kind;
                    let btn = egui::Button::new(
                        RichText::new(kind.label_zh())
                            .size(12.0)
                            .color(if selected { t.accent } else { t.text_primary }),
                    )
                    .fill(if selected { t.accent_soft } else { t.bg })
                    .stroke(if selected {
                        Stroke::new(1.0_f32, t.accent)
                    } else {
                        Stroke::new(1.0_f32, t.divider)
                    })
                    .corner_radius(CornerRadius::same(14));
                    if ui
                        .add(btn)
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                        && !selected
                    {
                        self.selected_kind = kind;
                        need_reload = true;
                    }
                }
            });

            if need_reload {
                self.trigger_load(ui.ctx(), service, false);
            }
        });

        ui.add_space(10.0);

        if let Some(err) = self.error_message.clone() {
            let mut retry_clicked = false;
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("加载榜单失败：{err}"))
                        .size(12.5)
                        .color(t.danger),
                );
                if ui.small_button("重试").clicked() {
                    retry_clicked = true;
                }
            });
            if retry_clicked {
                self.trigger_load(ui.ctx(), service, true);
            }
            ui.add_space(6.0);
        }

        if self.tracks.is_empty() {
            let avail_h = ui.available_height().max(180.0);
            ui.vertical_centered(|ui| {
                ui.add_space((avail_h * 0.26).max(24.0));
                let (icon_rect, _) = ui.allocate_exact_size(vec2(48.0, 48.0), Sense::hover());
                ui.painter()
                    .rect_filled(icon_rect, CornerRadius::same(14), t.accent_soft);
                paint_icon(
                    ui.painter(),
                    egui::Rect::from_center_size(icon_rect.center(), vec2(22.0, 22.0)),
                    Icon::MusicNote,
                    t.accent,
                );
                ui.add_space(10.0);
                let msg = if self.loading {
                    format!("正在拉取「{}」...", self.current_chart_title())
                } else {
                    "点击「刷新榜单」获取最新热门音乐排行".to_string()
                };
                ui.label(RichText::new(msg).size(14.5).color(t.text_secondary));
            });
            return action;
        }

        // Column header (exact fixed-width zero-gap columns aligned with virtualized rows)
        let total_w = ui.available_width().max(520.0);
        let rank_w = 44.0_f32;
        let dur_w = 72.0_f32;
        let ops_w = 132.0_f32;
        let rem_w = (total_w - rank_w - dur_w - ops_w - 12.0).max(240.0);
        let title_w = (rem_w * 0.44).max(120.0);
        let artist_w = (rem_w * 0.28).max(80.0);
        let album_w = (rem_w - title_w - artist_w).max(80.0);

        let cell_layout = egui::Layout::left_to_right(egui::Align::Center);
        let rank_layout = egui::Layout::centered_and_justified(egui::Direction::LeftToRight);
        let hdr_h = 24.0_f32;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            fixed_column_cell(ui, rank_w, hdr_h, rank_layout, |ui| {
                ui.label(RichText::new("#").size(11.5).color(t.text_muted));
            });
            fixed_column_cell(ui, title_w, hdr_h, cell_layout, |ui| {
                ui.add_space(6.0);
                ui.label(RichText::new("歌曲").size(11.5).color(t.text_muted));
            });
            fixed_column_cell(ui, artist_w, hdr_h, cell_layout, |ui| {
                ui.add_space(6.0);
                ui.label(RichText::new("歌手").size(11.5).color(t.text_muted));
            });
            fixed_column_cell(ui, album_w, hdr_h, cell_layout, |ui| {
                ui.add_space(6.0);
                ui.label(RichText::new("专辑").size(11.5).color(t.text_muted));
            });
            fixed_column_cell(ui, dur_w, hdr_h, cell_layout, |ui| {
                ui.add_space(6.0);
                ui.label(RichText::new("时长").size(11.5).color(t.text_muted));
            });
            fixed_column_cell(ui, ops_w, hdr_h, cell_layout, |ui| {
                ui.add_space(6.0);
                ui.label(RichText::new("操作").size(11.5).color(t.text_muted));
            });
        });
        let (sep_rect, _) = ui.allocate_exact_size(vec2(total_w, 1.0), Sense::hover());
        ui.painter()
            .rect_filled(sep_rect, CornerRadius::ZERO, t.divider);
        ui.add_space(4.0);

        let row_h = 44.0_f32;
        let list_h = ui.available_height().max(140.0);
        let spectrum_bands = player.map(|p| p.snapshot.spectrum).unwrap_or([0.0; 16]);
        egui::ScrollArea::vertical()
            .id_salt((
                "discover_chart_tracks_scroll",
                self.selected_source.as_str(),
                self.selected_kind,
            ))
            .max_height(list_h)
            .auto_shrink([false, false])
            .show_rows(ui, row_h, self.tracks.len(), |ui, row_range| {
                ui.set_width(ui.available_width());
                for idx in row_range {
                    let Some(song) = self.tracks.get(idx) else {
                        continue;
                    };
                    let key = song_history_key(song);
                    let is_fav = key.as_ref().is_some_and(|k| favorite_keys.contains(k));
                    let is_dl = key.as_ref().is_some_and(|k| downloaded_keys.contains(k));
                    let is_same = player.is_some_and(|p| p.is_same_song(song));
                    let is_playing = player.is_some_and(|p| p.is_song_playing(song));
                    let is_loading_song = is_same
                        && player.is_some_and(|p| p.snapshot.status == PlaybackStatus::Loading);

                    ui.push_id(("disc_row", idx), |ui| {
                        let (row_rect, row_resp) = ui
                            .allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
                        let hovered = ui.rect_contains_pointer(row_rect);

                        if ui.is_rect_visible(row_rect) {
                            let row_bg = if is_same {
                                t.accent_soft
                            } else if hovered {
                                t.row_hover
                            } else if idx % 2 == 1 {
                                t.row_alt
                            } else {
                                Color32::TRANSPARENT
                            };
                            if row_bg != Color32::TRANSPARENT {
                                ui.painter()
                                    .rect_filled(row_rect, CornerRadius::same(8), row_bg);
                            }

                            let mut rui = ui.new_child(
                                egui::UiBuilder::new()
                                    .id_salt(("disc_row_inner", idx))
                                    .max_rect(row_rect)
                                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
                            );
                            rui.spacing_mut().item_spacing.x = 0.0;

                            fixed_column_cell(&mut rui, rank_w, row_h, rank_layout, |ui| {
                                if is_same {
                                    let (eq_r, _) =
                                        ui.allocate_exact_size(vec2(18.0, 16.0), Sense::hover());
                                    paint_dancing_eq_bars(
                                        ui.painter(),
                                        eq_r,
                                        &spectrum_bands,
                                        t.accent,
                                        is_playing,
                                    );
                                } else {
                                    let rank_color = match idx {
                                        0 => Color32::from_rgb(239, 68, 68),
                                        1 => Color32::from_rgb(245, 158, 11),
                                        2 => Color32::from_rgb(59, 130, 246),
                                        _ => t.text_muted,
                                    };
                                    ui.label(
                                        RichText::new(format!("{:02}", idx + 1))
                                            .monospace()
                                            .size(12.5)
                                            .strong()
                                            .color(rank_color),
                                    );
                                }
                            });

                            fixed_column_cell(&mut rui, title_w, row_h, cell_layout, |ui| {
                                ui.add_space(6.0);
                                ui.spacing_mut().item_spacing.x = 6.0;
                                let name = song.song_name.as_deref().unwrap_or("未知歌曲");
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(name).size(13.0).strong().color(if is_same {
                                            t.accent
                                        } else {
                                            t.text_primary
                                        }),
                                    )
                                    .truncate(),
                                );
                                if is_dl {
                                    micro_badge(ui, "已下载", t.success, t.success_soft);
                                }
                            });

                            fixed_column_cell(&mut rui, artist_w, row_h, cell_layout, |ui| {
                                ui.add_space(6.0);
                                let artist = song.singers.as_deref().unwrap_or("未知歌手");
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(artist).size(12.0).color(t.text_secondary),
                                    )
                                    .truncate(),
                                );
                            });

                            fixed_column_cell(&mut rui, album_w, row_h, cell_layout, |ui| {
                                ui.add_space(6.0);
                                let album = clean_album_display(song.album.as_deref());
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(album).size(12.0).color(t.text_muted),
                                    )
                                    .truncate(),
                                );
                            });

                            fixed_column_cell(&mut rui, dur_w, row_h, cell_layout, |ui| {
                                ui.add_space(6.0);
                                let dur = song.duration.as_deref().unwrap_or("--:--");
                                ui.label(
                                    RichText::new(dur)
                                        .monospace()
                                        .size(11.5)
                                        .color(t.text_muted),
                                );
                            });

                            fixed_column_cell(&mut rui, ops_w, row_h, cell_layout, |ui| {
                                ui.add_space(4.0);
                                ui.spacing_mut().item_spacing.x = 4.0;
                                let play_icon = if is_playing { Icon::Pause } else { Icon::Play };
                                if icon_button(
                                    ui,
                                    play_icon,
                                    26.0,
                                    13.0,
                                    is_same,
                                    if is_loading_song {
                                        "正在缓冲..."
                                    } else if is_playing {
                                        "暂停"
                                    } else {
                                        "试听"
                                    },
                                )
                                .clicked()
                                {
                                    if is_same {
                                        action = DiscoverTabAction::PreviewTogglePause;
                                    } else {
                                        action = DiscoverTabAction::PlayFromQueue {
                                            queue: self.tracks.clone(),
                                            song: song.clone(),
                                        };
                                    }
                                }
                                if icon_button(ui, Icon::PlayNext, 26.0, 13.0, false, "下一首播放")
                                    .clicked()
                                {
                                    action = DiscoverTabAction::PlayNext(song.clone());
                                }
                                let heart_col = if is_fav {
                                    Some(Color32::from_rgb(244, 63, 94))
                                } else {
                                    None
                                };
                                if icon_button_colored(
                                    ui,
                                    if is_fav {
                                        Icon::HeartFilled
                                    } else {
                                        Icon::HeartOutline
                                    },
                                    26.0,
                                    13.0,
                                    heart_col,
                                    false,
                                    if is_fav { "取消喜欢" } else { "喜欢" },
                                )
                                .clicked()
                                {
                                    action = DiscoverTabAction::ToggleFavorite(song.clone());
                                }
                                if icon_button(ui, Icon::Download, 26.0, 13.0, false, "下载")
                                    .clicked()
                                {
                                    action = DiscoverTabAction::DownloadSongs {
                                        songs: vec![song.clone()],
                                        label: self.current_chart_title(),
                                    };
                                }
                            });
                        }

                        if row_resp.double_clicked() {
                            action = DiscoverTabAction::PlayFromQueue {
                                queue: self.tracks.clone(),
                                song: song.clone(),
                            };
                        }
                    });
                }
            });

        action
    }
}
