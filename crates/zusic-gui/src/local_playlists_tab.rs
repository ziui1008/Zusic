//! LX Music style "我的列表" local playlist & favorites view.
//!
//! Renders either the built-in "我喜欢的音乐" favorites list or any user-created custom
//! playlist with breathable 44px rows, dancing equalizer indicator, double-click play-all,
//! inline rename/delete, Play Next, cross-source search, and on-demand lossless downloads.

use std::collections::HashSet;

use egui::{pos2, vec2, Color32, CornerRadius, Rect, RichText, Sense};
use zusic_core::{song_history_key, LocalPlaylist, PlaybackStatus, SongInfo};

use crate::icons::{icon_button, icon_button_colored, paint_icon, Icon};
use crate::motion::paint_dancing_eq_bars;
use crate::player_bar::PlayerBar;
use crate::table_utils::{clean_album_display, fixed_column_cell, format_song_copy_text};
use crate::theme::{active_theme, micro_badge, source_short_name_zh};

#[derive(Debug, Clone)]
pub enum LocalPlaylistTabAction {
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
    CrossSourceSearch(String),
    ToggleFavorite(SongInfo),
    AddSongToPlaylist {
        playlist_id: String,
        song: SongInfo,
    },
    RemoveTrack {
        playlist_id: String,
        track_key: String,
    },
    RenamePlaylist {
        playlist_id: String,
        new_name: String,
    },
    DeletePlaylist(String),
    ImportPlaylist,
    ExportPlaylist {
        playlist_id: String,
        playlist_name: String,
    },
    Status(String),
}

#[derive(Default)]
pub struct LocalPlaylistTab {
    pub filter_text: String,
    renaming_id: Option<String>,
    rename_buf: String,
    confirm_delete_id: Option<String>,
}

impl LocalPlaylistTab {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear_transient_state(&mut self) {
        self.renaming_id = None;
        self.rename_buf.clear();
        self.confirm_delete_id = None;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        playlist: &LocalPlaylist,
        all_playlists: &[LocalPlaylist],
        favorite_keys: &HashSet<String>,
        downloaded_keys: &HashSet<String>,
        player: Option<&PlayerBar>,
    ) -> LocalPlaylistTabAction {
        let mut action = LocalPlaylistTabAction::None;
        let t = active_theme();
        let is_fav_pl = playlist.is_favorites();

        // 1. Sleek Header Card
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            let (badge_rect, _) = ui.allocate_exact_size(vec2(48.0, 48.0), Sense::hover());
            let badge_bg = if is_fav_pl {
                Color32::from_rgba_unmultiplied(244, 63, 94, 34)
            } else {
                t.accent_soft
            };
            let badge_fg = if is_fav_pl {
                Color32::from_rgb(244, 63, 94)
            } else {
                t.accent
            };
            ui.painter()
                .rect_filled(badge_rect, CornerRadius::same(12), badge_bg);
            paint_icon(
                ui.painter(),
                Rect::from_center_size(badge_rect.center(), vec2(22.0, 22.0)),
                if is_fav_pl {
                    Icon::HeartFilled
                } else {
                    Icon::Playlist
                },
                badge_fg,
            );

            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.horizontal(|ui| {
                    if self.renaming_id.as_deref() == Some(playlist.id.as_str()) {
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.rename_buf)
                                .desired_width(180.0)
                                .hint_text("输入新歌单名称"),
                        );
                        if (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                            || ui.small_button("保存").clicked()
                        {
                            let trimmed = self.rename_buf.trim().to_string();
                            if !trimmed.is_empty() {
                                action = LocalPlaylistTabAction::RenamePlaylist {
                                    playlist_id: playlist.id.clone(),
                                    new_name: trimmed,
                                };
                            }
                            self.renaming_id = None;
                        }
                        if ui.small_button("取消").clicked() {
                            self.renaming_id = None;
                        }
                    } else {
                        ui.label(
                            RichText::new(&playlist.name)
                                .size(19.0)
                                .strong()
                                .color(t.text_primary),
                        );
                        micro_badge(
                            ui,
                            &format!("{} 首", playlist.tracks.len()),
                            t.accent,
                            t.accent_soft,
                        );
                    }
                });

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    if !playlist.tracks.is_empty() {
                        let play_all_btn = egui::Button::new(
                            RichText::new("▶ 播放全部")
                                .size(12.0)
                                .strong()
                                .color(t.accent_text),
                        )
                        .fill(t.accent)
                        .corner_radius(CornerRadius::same(14));
                        if ui
                            .add(play_all_btn)
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            let queue: Vec<SongInfo> =
                                playlist.tracks.iter().map(|e| e.to_song_info()).collect();
                            if let Some(first) = queue.first().cloned() {
                                action =
                                    LocalPlaylistTabAction::PlayFromQueue { queue, song: first };
                            }
                        }

                        let dl_all_btn = egui::Button::new(
                            RichText::new("全部下载").size(12.0).color(t.text_primary),
                        )
                        .fill(t.input_bg)
                        .corner_radius(CornerRadius::same(14));
                        if ui
                            .add(dl_all_btn)
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            let songs: Vec<SongInfo> =
                                playlist.tracks.iter().map(|e| e.to_song_info()).collect();
                            action = LocalPlaylistTabAction::DownloadSongs {
                                songs,
                                label: playlist.name.clone(),
                            };
                        }

                        let exp_btn = egui::Button::new(
                            RichText::new("导出歌单").size(12.0).color(t.text_primary),
                        )
                        .fill(t.input_bg)
                        .corner_radius(CornerRadius::same(14));
                        if ui
                            .add(exp_btn)
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text("导出为 JSON / M3U / LX Music (.lxmc)")
                            .clicked()
                        {
                            action = LocalPlaylistTabAction::ExportPlaylist {
                                playlist_id: playlist.id.clone(),
                                playlist_name: playlist.name.clone(),
                            };
                        }
                    }

                    let imp_btn = egui::Button::new(
                        RichText::new("导入歌单").size(12.0).color(t.text_primary),
                    )
                    .fill(t.input_bg)
                    .corner_radius(CornerRadius::same(14));
                    if ui
                        .add(imp_btn)
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text("导入 JSON / M3U / LX Music (.lxmc) 歌单")
                        .clicked()
                    {
                        action = LocalPlaylistTabAction::ImportPlaylist;
                    }

                    if !is_fav_pl {
                        if icon_button(ui, Icon::Edit, 26.0, 13.0, false, "重命名歌单").clicked()
                        {
                            self.renaming_id = Some(playlist.id.clone());
                            self.rename_buf = playlist.name.clone();
                        }
                        if self.confirm_delete_id.as_deref() == Some(playlist.id.as_str()) {
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("确认删除").size(11.5).color(t.danger),
                                    )
                                    .fill(t.danger_soft)
                                    .corner_radius(CornerRadius::same(12)),
                                )
                                .clicked()
                            {
                                action =
                                    LocalPlaylistTabAction::DeletePlaylist(playlist.id.clone());
                                self.confirm_delete_id = None;
                            }
                            if ui.small_button("取消").clicked() {
                                self.confirm_delete_id = None;
                            }
                        } else if icon_button(ui, Icon::Trash, 26.0, 13.0, false, "删除此歌单")
                            .clicked()
                        {
                            self.confirm_delete_id = Some(playlist.id.clone());
                        }
                    }
                });
            });

            // Inline filter on the right
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                egui::Frame::NONE
                    .fill(t.input_bg)
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(egui::Margin::symmetric(10, 4))
                    .show(ui, |ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.filter_text)
                                .frame(false)
                                .desired_width(150.0)
                                .hint_text("筛选歌单内歌曲..."),
                        );
                    });
            });
        });

        ui.add_space(10.0);
        let (sep, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
        ui.painter().rect_filled(sep, CornerRadius::ZERO, t.divider);
        ui.add_space(6.0);

        let needle = self.filter_text.trim().to_ascii_lowercase();
        let songs: Vec<SongInfo> = playlist
            .tracks
            .iter()
            .map(|e| e.to_song_info())
            .filter(|s| {
                if needle.is_empty() {
                    return true;
                }
                s.song_name
                    .as_deref()
                    .unwrap_or("")
                    .to_ascii_lowercase()
                    .contains(&needle)
                    || s.singers
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains(&needle)
                    || s.album
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains(&needle)
            })
            .collect();

        if songs.is_empty() {
            let avail_h = ui.available_height().max(200.0);
            ui.vertical_centered(|ui| {
                ui.add_space((avail_h * 0.25).max(28.0));
                ui.label(
                    RichText::new(if playlist.tracks.is_empty() {
                        if is_fav_pl {
                            "还没有收藏歌曲"
                        } else {
                            "歌单里还没有歌曲"
                        }
                    } else {
                        "未找到匹配的歌曲"
                    })
                    .size(16.0)
                    .strong()
                    .color(t.text_secondary),
                );
                ui.add_space(6.0);
                ui.label(
                    RichText::new("在搜索结果或歌单解析页点击红心，或右键「添加到歌单」即可收藏")
                        .size(12.0)
                        .color(t.text_muted),
                );
            });
            return action;
        }

        let total_w = ui.available_width().max(500.0);
        let col_idx_w = 44.0_f32;
        let col_artist_w = (total_w * 0.20).clamp(100.0, 200.0);
        let col_album_w = (total_w * 0.19).clamp(100.0, 200.0);
        let col_right_w = 152.0_f32;
        let col_title_w =
            (total_w - col_idx_w - col_artist_w - col_album_w - col_right_w - 16.0).max(160.0);

        let row_h = 44.0_f32;
        let list_h = ui.available_height().max(160.0);
        let spectrum = player.map(|p| p.snapshot.spectrum).unwrap_or([0.0; 16]);

        egui::ScrollArea::vertical()
            .id_salt(("local_pl_scroll", &playlist.id))
            .max_height(list_h)
            .show_rows(ui, row_h, songs.len(), |ui, range| {
                ui.set_width(ui.available_width());
                for idx in range {
                    let song = &songs[idx];
                    let is_same = player.is_some_and(|p| p.is_same_song(song));
                    let is_playing = player.is_some_and(|p| p.is_song_playing(song));
                    let is_paused = is_same
                        && player.is_some_and(|p| p.snapshot.status == PlaybackStatus::Paused);
                    let song_key = song_history_key(song);
                    let is_dl = song_key
                        .as_deref()
                        .is_some_and(|k| downloaded_keys.contains(k));
                    let is_fav = song_key
                        .as_deref()
                        .is_some_and(|k| favorite_keys.contains(k));

                    ui.push_id(("local_pl_row", idx), |ui| {
                        let (row_rect, row_resp) = ui
                            .allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
                        let hovered = ui.rect_contains_pointer(row_rect);
                        let show_actions = hovered || is_same;

                        if ui.is_rect_visible(row_rect) {
                            let bg = if is_same {
                                t.accent_soft
                            } else if hovered {
                                t.row_hover
                            } else {
                                Color32::TRANSPARENT
                            };
                            if bg != Color32::TRANSPARENT {
                                ui.painter()
                                    .rect_filled(row_rect, CornerRadius::same(8), bg);
                            }

                            let mut rui = ui.new_child(
                                egui::UiBuilder::new()
                                    .id_salt(("local_pl_inner", idx))
                                    .max_rect(row_rect)
                                    .layout(egui::Layout::left_to_right(egui::Align::Center)),
                            );
                            rui.spacing_mut().item_spacing.x = 0.0;

                            // Col 1: Index or Dancing EQ
                            fixed_column_cell(
                                &mut rui,
                                col_idx_w,
                                row_h,
                                egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
                                |ui| {
                                    if is_same {
                                        let (r, _) = ui
                                            .allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                                        paint_dancing_eq_bars(
                                            ui.painter(),
                                            r,
                                            &spectrum,
                                            t.accent,
                                            is_playing,
                                        );
                                    } else {
                                        ui.label(
                                            RichText::new(format!("{:02}", idx + 1))
                                                .monospace()
                                                .size(11.5)
                                                .color(t.text_muted),
                                        );
                                    }
                                },
                            );

                            // Col 2: Title + badges
                            fixed_column_cell(
                                &mut rui,
                                col_title_w,
                                row_h,
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.add_space(6.0);
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    let title = song.song_name.as_deref().unwrap_or("未知歌曲");
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(title).size(13.5).strong().color(
                                                if is_same { t.accent } else { t.text_primary },
                                            ),
                                        )
                                        .truncate(),
                                    );
                                    if is_dl {
                                        micro_badge(ui, "已下载", t.success, t.success_soft);
                                    }
                                    if let Some(sid) = song.source.as_deref() {
                                        micro_badge(
                                            ui,
                                            source_short_name_zh(sid, sid),
                                            t.text_secondary,
                                            t.input_bg,
                                        );
                                    }
                                },
                            );

                            // Col 3: Artist
                            fixed_column_cell(
                                &mut rui,
                                col_artist_w,
                                row_h,
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.add_space(6.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(song.singers.as_deref().unwrap_or("—"))
                                                .size(12.5)
                                                .color(t.text_secondary),
                                        )
                                        .truncate(),
                                    );
                                },
                            );

                            // Col 4: Album
                            fixed_column_cell(
                                &mut rui,
                                col_album_w,
                                row_h,
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.add_space(6.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(clean_album_display(
                                                song.album.as_deref(),
                                            ))
                                            .size(12.0)
                                            .color(t.text_muted),
                                        )
                                        .truncate(),
                                    );
                                },
                            );

                            // Col 5: Actions or duration
                            fixed_column_cell(
                                &mut rui,
                                col_right_w,
                                row_h,
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.add_space(8.0);
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    if show_actions {
                                        if let Some(ref key) = song_key {
                                            if icon_button(
                                                ui,
                                                Icon::Trash,
                                                26.0,
                                                13.0,
                                                false,
                                                "移出歌单",
                                            )
                                            .clicked()
                                            {
                                                action = LocalPlaylistTabAction::RemoveTrack {
                                                    playlist_id: playlist.id.clone(),
                                                    track_key: key.clone(),
                                                };
                                            }
                                        }
                                        if icon_button(
                                            ui,
                                            Icon::Download,
                                            26.0,
                                            13.0,
                                            false,
                                            "下载此曲",
                                        )
                                        .clicked()
                                        {
                                            action = LocalPlaylistTabAction::DownloadSongs {
                                                songs: vec![song.clone()],
                                                label: playlist.name.clone(),
                                            };
                                        }
                                        if icon_button(
                                            ui,
                                            Icon::PlayNext,
                                            26.0,
                                            13.0,
                                            false,
                                            "下一首播放",
                                        )
                                        .clicked()
                                        {
                                            action = LocalPlaylistTabAction::PlayNext(song.clone());
                                        }
                                        if icon_button(
                                            ui,
                                            if is_playing { Icon::Pause } else { Icon::Play },
                                            26.0,
                                            13.0,
                                            is_playing,
                                            if is_playing {
                                                "暂停"
                                            } else if is_paused {
                                                "继续"
                                            } else {
                                                "播放"
                                            },
                                        )
                                        .clicked()
                                        {
                                            if is_playing || is_paused {
                                                action = LocalPlaylistTabAction::PreviewTogglePause;
                                            } else {
                                                action = LocalPlaylistTabAction::PlayFromQueue {
                                                    queue: songs.clone(),
                                                    song: song.clone(),
                                                };
                                            }
                                        }
                                    } else {
                                        if is_fav && !is_fav_pl {
                                            let _ = icon_button_colored(
                                                ui,
                                                Icon::HeartFilled,
                                                22.0,
                                                12.0,
                                                Some(Color32::from_rgb(244, 63, 94)),
                                                false,
                                                "已喜欢",
                                            );
                                        }
                                        ui.label(
                                            RichText::new(
                                                song.duration.as_deref().unwrap_or("--:--"),
                                            )
                                            .monospace()
                                            .size(11.5)
                                            .color(t.text_muted),
                                        );
                                    }
                                },
                            );
                        }

                        if row_resp.double_clicked() {
                            if is_playing || is_paused {
                                action = LocalPlaylistTabAction::PreviewTogglePause;
                            } else {
                                action = LocalPlaylistTabAction::PlayFromQueue {
                                    queue: songs.clone(),
                                    song: song.clone(),
                                };
                            }
                        }

                        let row_song = song.clone();
                        let row_key = song_key.clone();
                        row_resp.context_menu(|ui| {
                            if ui.button("立即试听").clicked() {
                                action = LocalPlaylistTabAction::PlayFromQueue {
                                    queue: songs.clone(),
                                    song: row_song.clone(),
                                };
                                ui.close_menu();
                            }
                            if ui.button("下一首播放（稍后播放）").clicked() {
                                action = LocalPlaylistTabAction::PlayNext(row_song.clone());
                                ui.close_menu();
                            }
                            if ui.button("下载此曲").clicked() {
                                action = LocalPlaylistTabAction::DownloadSongs {
                                    songs: vec![row_song.clone()],
                                    label: playlist.name.clone(),
                                };
                                ui.close_menu();
                            }
                            if ui.button("跨源换源搜索").clicked() {
                                let q = format_song_copy_text(&row_song);
                                action = LocalPlaylistTabAction::CrossSourceSearch(q);
                                ui.close_menu();
                            }
                            if !is_fav_pl {
                                let fav_lbl = if is_fav {
                                    "取消喜欢"
                                } else {
                                    "收藏到我喜欢的音乐"
                                };
                                if ui.button(fav_lbl).clicked() {
                                    action =
                                        LocalPlaylistTabAction::ToggleFavorite(row_song.clone());
                                    ui.close_menu();
                                }
                            }
                            if all_playlists.len() > 1 {
                                ui.menu_button("添加到其他歌单", |ui| {
                                    for pl in all_playlists {
                                        if pl.id != playlist.id && ui.button(&pl.name).clicked() {
                                            action = LocalPlaylistTabAction::AddSongToPlaylist {
                                                playlist_id: pl.id.clone(),
                                                song: row_song.clone(),
                                            };
                                            ui.close_menu();
                                        }
                                    }
                                });
                            }
                            ui.separator();
                            if ui.button("复制歌名与歌手").clicked() {
                                let txt = format_song_copy_text(&row_song);
                                ui.ctx().copy_text(txt.clone());
                                action = LocalPlaylistTabAction::Status(format!("已复制: {txt}"));
                                ui.close_menu();
                            }
                            if let Some(ref k) = row_key {
                                if ui.button("从当前歌单移出").clicked() {
                                    action = LocalPlaylistTabAction::RemoveTrack {
                                        playlist_id: playlist.id.clone(),
                                        track_key: k.clone(),
                                    };
                                    ui.close_menu();
                                }
                            }
                        });
                    });
                }
            });

        let _ = pos2(0.0, 0.0);
        action
    }
}
