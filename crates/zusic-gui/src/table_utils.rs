//! Reusable track table sorting, live keyword filtering, clipboard helpers, and playlist URL detection.

use std::cmp::Ordering;

use zusic_app::ZusicAppService;
use zusic_core::SongInfo;

use crate::theme::source_display_name_zh;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TrackSortColumn {
    #[default]
    Default,
    Title,
    Artist,
    Album,
    Duration,
    Size,
    Format,
    Source,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortOrder {
    #[default]
    Asc,
    Desc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TableSortState {
    pub column: TrackSortColumn,
    pub order: SortOrder,
}

impl TableSortState {
    /// Cycle a column click: Default/other -> Asc -> Desc -> Default.
    pub fn toggle(&mut self, col: TrackSortColumn) {
        if self.column != col {
            self.column = col;
            self.order = SortOrder::Asc;
        } else if self.order == SortOrder::Asc {
            self.order = SortOrder::Desc;
        } else {
            self.column = TrackSortColumn::Default;
            self.order = SortOrder::Asc;
        }
    }

    pub fn header_label(&self, col: TrackSortColumn, title: &str) -> String {
        if self.column == col && col != TrackSortColumn::Default {
            match self.order {
                SortOrder::Asc => format!("{title} ▲"),
                SortOrder::Desc => format!("{title} ▼"),
            }
        } else {
            title.to_string()
        }
    }
}

/// Parse `"MM:SS"` or `"HH:MM:SS"` fallback duration into seconds when `duration_s` is absent.
fn song_duration_secs(song: &SongInfo) -> u64 {
    if let Some(secs) = song.duration_s {
        return secs;
    }
    let Some(raw) = song.duration.as_deref() else {
        return 0;
    };
    let parts: Vec<u64> = raw
        .trim()
        .split(':')
        .filter_map(|p| p.trim().parse::<u64>().ok())
        .collect();
    match parts.as_slice() {
        [m, s] => m.saturating_mul(60).saturating_add(*s),
        [h, m, s] => h
            .saturating_mul(3600)
            .saturating_add(m.saturating_mul(60))
            .saturating_add(*s),
        _ => 0,
    }
}

/// Filter and sort track indices without mutating underlying track vectors or selection bitmaps.
pub fn compute_visible_track_indices(
    songs: &[SongInfo],
    filter_text: &str,
    sort: TableSortState,
) -> Vec<usize> {
    let needle = filter_text.trim().to_ascii_lowercase();
    let mut indices: Vec<usize> = songs
        .iter()
        .enumerate()
        .filter(|(_, song)| {
            if needle.is_empty() {
                return true;
            }
            let src_id = song.source.as_deref().unwrap_or("");
            let src_zh = source_display_name_zh(src_id, src_id);
            [
                song.song_name.as_deref().unwrap_or(""),
                song.singers.as_deref().unwrap_or(""),
                song.album.as_deref().unwrap_or(""),
                song.ext.as_deref().unwrap_or(""),
                src_id,
                src_zh,
            ]
            .iter()
            .any(|field| field.to_ascii_lowercase().contains(&needle))
        })
        .map(|(idx, _)| idx)
        .collect();

    if sort.column == TrackSortColumn::Default {
        return indices;
    }

    indices.sort_by(|&a_idx, &b_idx| {
        let a = &songs[a_idx];
        let b = &songs[b_idx];
        let ord = match sort.column {
            TrackSortColumn::Default => a_idx.cmp(&b_idx),
            TrackSortColumn::Title => cmp_str_ci(a.song_name.as_deref(), b.song_name.as_deref()),
            TrackSortColumn::Artist => cmp_str_ci(a.singers.as_deref(), b.singers.as_deref()),
            TrackSortColumn::Album => cmp_str_ci(a.album.as_deref(), b.album.as_deref()),
            TrackSortColumn::Duration => song_duration_secs(a).cmp(&song_duration_secs(b)),
            TrackSortColumn::Size => a
                .file_size_bytes
                .unwrap_or(0)
                .cmp(&b.file_size_bytes.unwrap_or(0)),
            TrackSortColumn::Format => cmp_str_ci(a.ext.as_deref(), b.ext.as_deref()),
            TrackSortColumn::Source => {
                let sa = a.source.as_deref().map(|s| source_display_name_zh(s, s));
                let sb = b.source.as_deref().map(|s| source_display_name_zh(s, s));
                cmp_str_ci(sa, sb)
            }
        };
        let ordered = match sort.order {
            SortOrder::Asc => ord,
            SortOrder::Desc => ord.reverse(),
        };
        ordered.then_with(|| a_idx.cmp(&b_idx))
    });

    indices
}

fn cmp_str_ci(a: Option<&str>, b: Option<&str>) -> Ordering {
    let a_low = a.unwrap_or("").trim().to_ascii_lowercase();
    let b_low = b.unwrap_or("").trim().to_ascii_lowercase();
    a_low.cmp(&b_low)
}

/// Format a clean `"Song - Artist"` string for clipboard copying.
pub fn format_song_copy_text(song: &SongInfo) -> String {
    let title = song.song_name.as_deref().unwrap_or("未知歌曲").trim();
    let artist = song.singers.as_deref().unwrap_or("").trim();
    if artist.is_empty() {
        title.to_string()
    } else {
        format!("{title} - {artist}")
    }
}

/// Extract the first plausible playlist URL from pasted/shared text (including Chinese share blurbs
/// such as `"分享歌单 https://music.163.com/playlist?id=12345 (@网易云音乐)"`) and verify whether
/// any registered adapter can handle it (or if it is a known shortlink like `163cn.tv`).
pub fn detect_supported_playlist_url(raw: &str, service: &ZusicAppService) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut candidates: Vec<String> = Vec::new();
    for token in trimmed.split_whitespace() {
        let cleaned = token
            .trim_matches(|c: char| {
                matches!(
                    c,
                    '"' | '\''
                        | '('
                        | ')'
                        | '['
                        | ']'
                        | '<'
                        | '>'
                        | ','
                        | ';'
                        | '，'
                        | '。'
                        | '（'
                        | '）'
                )
            })
            .trim();
        if cleaned.is_empty() {
            continue;
        }
        if let Some(pos) = cleaned.find("https://").or_else(|| cleaned.find("http://")) {
            candidates.push(cleaned[pos..].to_string());
        } else if cleaned.contains("music.163.com/")
            || cleaned.contains("y.qq.com/")
            || cleaned.contains("163cn.tv/")
            || cleaned.contains("kugou.com/")
            || cleaned.contains("kuwo.cn/")
        {
            candidates.push(format!("https://{cleaned}"));
        }
    }

    let registry = service.registry();
    let source_ids = service.available_source_ids();
    for cand in candidates {
        let lower = cand.to_ascii_lowercase();
        if lower.contains("163cn.tv/") {
            return Some(cand);
        }
        for sid in &source_ids {
            if let Ok(adapter) = registry.create(sid) {
                if adapter.can_handle_playlist(&cand) {
                    return Some(cand);
                }
            }
        }
    }
    None
}
