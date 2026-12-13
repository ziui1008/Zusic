//! Reusable track table sorting, live keyword filtering, clipboard helpers, and playlist URL detection.

use std::cmp::Ordering;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use zusic_app::ZusicAppService;
use zusic_core::SongInfo;

use crate::theme::source_display_name_zh;

/// Compute a fast zero-allocation digest of track metadata relevant to filtering and ranking.
/// Used by table caches to skip re-scoring/re-sorting on 30 FPS playback frames when nothing changed.
pub fn songs_fingerprint(songs: &[SongInfo]) -> u64 {
    let mut hasher = DefaultHasher::new();
    songs.len().hash(&mut hasher);
    for song in songs {
        song.source.hash(&mut hasher);
        song.identifier.hash(&mut hasher);
        song.song_name.hash(&mut hasher);
        song.singers.hash(&mut hasher);
        song.album.hash(&mut hasher);
        song.duration_s.hash(&mut hasher);
        song.duration.hash(&mut hasher);
        song.ext.hash(&mut hasher);
        song.file_size_bytes.hash(&mut hasher);
        song.with_valid_download_url().hash(&mut hasher);
        song.cover_url.is_some().hash(&mut hasher);
        song.lyric.is_some().hash(&mut hasher);
        extract_native_popularity_score(song)
            .to_bits()
            .hash(&mut hasher);
    }
    hasher.finish()
}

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

/// Normalize a song/query string to lowercase space-separated words for matching.
fn normalize_match_words(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in raw.chars() {
        let lower = ch.to_ascii_lowercase();
        let is_sep = ch.is_whitespace()
            || matches!(
                ch,
                '-' | '_'
                    | '('
                    | ')'
                    | '（'
                    | '）'
                    | '['
                    | ']'
                    | '【'
                    | '】'
                    | '/'
                    | '\\'
                    | ','
                    | '，'
                    | '、'
                    | '·'
                    | '•'
                    | '.'
                    | ':'
                    | '：'
                    | '|'
                    | '&'
            );
        if is_sep {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(lower);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn compact_match_text(raw: &str) -> String {
    normalize_match_words(raw).concat()
}

/// Split `"晴天 (Live)"` or `"晴天（伴奏）"` into `(base_title, suffix_tags)`.
fn split_title_and_suffix(title: &str) -> (String, String) {
    let trimmed = title.trim();
    for (open, close) in [('(', ')'), ('（', '）'), ('[', ']'), ('【', '】')] {
        if let Some(start) = trimmed.find(open) {
            if start > 0 {
                let base = trimmed[..start].trim();
                let rest = trimmed[start..]
                    .trim_matches(|c| c == open || c == close)
                    .trim();
                if !base.is_empty() {
                    return (base.to_string(), rest.to_string());
                }
            }
        }
    }
    if let Some((base, rest)) = trimmed.split_once(" - ") {
        if !base.trim().is_empty() {
            return (base.trim().to_string(), rest.trim().to_string());
        }
    }
    (trimmed.to_string(), String::new())
}

fn primary_artist_compact(singers: &str) -> String {
    let first = singers
        .split([',', '，', '/', '、', '&'])
        .next()
        .unwrap_or(singers);
    compact_match_text(first)
}

fn contains_any_keyword(haystack_lower: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack_lower.contains(n))
}

fn json_number_at(val: &serde_json::Value, path: &[&str]) -> Option<f64> {
    let mut cur = val;
    for key in path {
        cur = cur.get(*key)?;
    }
    if let Some(n) = cur.as_f64() {
        return n.is_finite().then_some(n);
    }
    cur.as_str()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|n| n.is_finite())
}

/// Extract the named original artist from cover markers such as
/// `"晴天 (原唱 周杰伦)"`, `"晴天（原唱：周杰伦）"`, or `"晴天 (翻自 周杰伦)"`.
fn extract_mentioned_original_artist(title: &str) -> Option<String> {
    let (_, suffix) = split_title_and_suffix(title);
    for text in [suffix.as_str(), title] {
        for marker in ["原唱：", "原唱:", "原唱 ", "翻自：", "翻自:", "翻自 "] {
            if let Some(pos) = text.find(marker) {
                let after = text[pos + marker.len()..].trim();
                let candidate = after
                    .split([')', '）', ']', '】', '/', '|', '·', '(', '（'])
                    .next()
                    .unwrap_or("")
                    .trim();
                let compact = primary_artist_compact(candidate);
                if compact.chars().count() >= 2 {
                    return Some(compact);
                }
            }
        }
    }
    None
}

/// Extract balanced cross-platform popularity/heat signals (0.0 ..= 8.0) from `song.raw_data`.
/// Kept intentionally bounded so one platform's `pop=100` (often assigned to viral covers)
/// never overwhelms another platform's studio lossless original.
fn extract_native_popularity_score(song: &SongInfo) -> f64 {
    let raw = &song.raw_data;
    // NetEase `pop` (0..=100) -> 0..=8.0
    if let Some(pop) = json_number_at(raw, &["search", "pop"])
        .or_else(|| json_number_at(raw, &["search_result", "pop"]))
        .or_else(|| json_number_at(raw, &["pop"]))
    {
        return (pop.clamp(0.0, 100.0) / 100.0) * 8.0;
    }

    // Kuwo `SCORE100` / `HOT` / `HASMV` -> 0..=8.0
    if let Some(score100) =
        json_number_at(raw, &["search", "SCORE100"]).or_else(|| json_number_at(raw, &["SCORE100"]))
    {
        return (score100.clamp(0.0, 100.0) / 100.0) * 8.0;
    }
    if let Some(hot) = json_number_at(raw, &["search", "HOT"])
        .or_else(|| json_number_at(raw, &["HOT"]))
        .or_else(|| json_number_at(raw, &["search", "hot"]))
        .or_else(|| json_number_at(raw, &["hot"]))
    {
        if hot > 0.0 {
            return ((hot + 1.0).log10() * 1.8).clamp(0.0, 8.0);
        }
    }
    let has_kuwo_mv = raw
        .get("search")
        .and_then(|s| s.get("HASMV").or_else(|| s.get("MVFLAG")))
        .or_else(|| raw.get("HASMV").or_else(|| raw.get("MVFLAG")))
        .and_then(|v| {
            v.as_str()
                .map(|s| s.trim() == "1")
                .or_else(|| v.as_i64().map(|n| n > 0))
        })
        .unwrap_or(false);
    if has_kuwo_mv {
        return 6.0;
    }

    // QQ Music signals: official MV vid / album pay flag -> 0..=8.0
    let mut qq_heat = 0.0_f64;
    let mv_vid = raw
        .get("search")
        .and_then(|s| s.get("mv"))
        .and_then(|m| m.get("vid"))
        .and_then(|v| v.as_str())
        .or_else(|| {
            raw.get("mv")
                .and_then(|m| m.get("vid"))
                .and_then(|v| v.as_str())
        })
        .unwrap_or("");
    if !mv_vid.trim().is_empty() {
        qq_heat += 6.0;
    }
    if let Some(payplay) = json_number_at(raw, &["search", "pay", "pay_play"])
        .or_else(|| json_number_at(raw, &["pay", "pay_play"]))
    {
        if payplay > 0.0 {
            qq_heat += 2.0;
        }
    }
    qq_heat.clamp(0.0, 8.0)
}

/// Compute a composite smart-ranking score combining keyword relevance, original-version boost,
/// platform popularity / native rank, cross-source consensus, and stream/metadata quality.
pub fn smart_rank_score(
    song: &SongInfo,
    query: &str,
    source_rank_pos: usize,
    cross_source_hits: usize,
) -> f64 {
    smart_rank_score_with_context(song, query, source_rank_pos, cross_source_hits, false)
}

fn smart_rank_score_with_context(
    song: &SongInfo,
    query: &str,
    source_rank_pos: usize,
    cross_source_hits: usize,
    is_inferred_original_artist: bool,
) -> f64 {
    let raw_title = song.song_name.as_deref().unwrap_or("").trim();
    let raw_artist = song.singers.as_deref().unwrap_or("").trim();
    let cleaned_album = clean_album_display(song.album.as_deref());
    let raw_album = if cleaned_album == "—" {
        ""
    } else {
        cleaned_album
    };

    let (base_title, title_suffix) = split_title_and_suffix(raw_title);
    let title_compact = compact_match_text(raw_title);
    let base_compact = compact_match_text(&base_title);
    let artist_compact = compact_match_text(raw_artist);
    let album_compact = compact_match_text(raw_album);
    let combined_compact = format!("{title_compact}{artist_compact}");

    let query_words = normalize_match_words(query);
    let query_compact = query_words.concat();
    let query_lower = query.to_ascii_lowercase();

    let mut score = 0.0_f64;

    // 1. Keyword relevance (up to ~125 pts)
    if !query_compact.is_empty() {
        if title_compact == query_compact {
            score += 112.0;
        } else if base_compact == query_compact {
            score += 88.0;
        } else if artist_compact == query_compact
            || primary_artist_compact(raw_artist) == query_compact
        {
            score += 92.0;
        } else if title_compact.starts_with(&query_compact)
            || base_compact.starts_with(&query_compact)
        {
            score += 76.0;
        } else if title_compact.contains(&query_compact) {
            score += 64.0;
        } else if artist_compact.contains(&query_compact) {
            score += 54.0;
        } else if query_words.len() >= 2 {
            let mut matched = 0usize;
            let mut hit_title = false;
            let mut hit_artist = false;
            for w in &query_words {
                let in_t = title_compact.contains(w.as_str());
                let in_a = artist_compact.contains(w.as_str());
                let in_al = album_compact.contains(w.as_str());
                if in_t || in_a || in_al {
                    matched += 1;
                }
                if in_t {
                    hit_title = true;
                }
                if in_a {
                    hit_artist = true;
                }
            }
            if matched == query_words.len() {
                score += 104.0;
                if hit_title && hit_artist {
                    score += 18.0;
                }
            } else if matched > 0 {
                score += 56.0 * (matched as f64 / query_words.len() as f64);
            }
        } else if album_compact.contains(&query_compact) {
            score += 24.0;
        } else {
            // Character coverage fallback for partial queries
            let q_chars: Vec<char> = query_compact.chars().collect();
            if !q_chars.is_empty() {
                let hits = q_chars
                    .iter()
                    .filter(|&&c| combined_compact.contains(c))
                    .count();
                score += 18.0 * (hits as f64 / q_chars.len() as f64);
            }
        }
    }

    // 2. Original version boost vs伴奏/DJ/翻唱/Live penalty (skipped if user explicitly asked for them)
    let title_lower = raw_title.to_ascii_lowercase();
    let suffix_lower = title_suffix.to_ascii_lowercase();
    let meta_lower = format!("{title_lower} {}", raw_artist.to_ascii_lowercase());

    const INST_TAGS: &[&str] = &[
        "伴奏",
        "消音",
        "卡拉ok",
        "karaoke",
        "instrumental",
        "backing track",
        "纯伴奏",
    ];
    const DJ_TAGS: &[&str] = &[
        "dj",
        "慢摇",
        "劲爆",
        "串烧",
        "喊麦",
        "铃声",
        "片段",
        "变速",
        "加速版",
        "0.8x",
        "1.2x",
        "remix",
    ];
    const COVER_TAGS: &[&str] = &[
        "原唱",
        "翻唱",
        "cover",
        "吉他弹唱",
        "钢琴版",
        "翻弹",
        "翻自",
        "尤克里里",
        "网友",
        "女声版",
        "男声版",
        "女生版",
        "男生版",
        "深情版",
        "温柔版",
        "烟嗓版",
        "治愈版",
        "燃版",
        "戏腔版",
        "改编版",
        "吉他版",
        "合唱版",
        "翻唱版",
    ];
    const LIVE_TAGS: &[&str] = &["live", "现场", "演唱会", "巡演"];

    let mut has_variant_tag = false;
    let mut is_cover_or_derivative = false;
    if !contains_any_keyword(&query_lower, INST_TAGS)
        && contains_any_keyword(&meta_lower, INST_TAGS)
    {
        score -= 55.0;
        has_variant_tag = true;
        is_cover_or_derivative = true;
    } else if !contains_any_keyword(&query_lower, DJ_TAGS)
        && contains_any_keyword(&meta_lower, DJ_TAGS)
    {
        score -= 48.0;
        has_variant_tag = true;
        is_cover_or_derivative = true;
    } else if !contains_any_keyword(&query_lower, COVER_TAGS)
        && contains_any_keyword(&meta_lower, COVER_TAGS)
    {
        score -= 42.0;
        has_variant_tag = true;
        is_cover_or_derivative = true;
    } else if !contains_any_keyword(&query_lower, LIVE_TAGS)
        && (contains_any_keyword(&title_lower, LIVE_TAGS)
            || contains_any_keyword(&suffix_lower, LIVE_TAGS))
    {
        score -= 14.0;
        has_variant_tag = true;
    }

    let dur_s = song_duration_secs(song);
    let is_short_preview_clip = (1..=45).contains(&dur_s);
    if !has_variant_tag
        && !is_short_preview_clip
        && suffix_lower.is_empty()
        && !raw_title.is_empty()
    {
        score += 12.0;
    }

    // Strong original-artist boost when other covers/albums in the result set point to this artist
    // (e.g. `(原唱 周杰伦)` or multiple official versions by the same artist).
    if is_inferred_original_artist && !is_cover_or_derivative && !is_short_preview_clip {
        score += 28.0;
    }

    // Studio album distinction: a real non-eponymous album (e.g. `叶惠美` for `晴天`) is a strong
    // authenticity signal vs. viral cover singles whose album simply repeats the song title or is NULL.
    if !is_cover_or_derivative && !raw_album.is_empty() && !base_compact.is_empty() {
        let is_distinct_album = album_compact != base_compact && album_compact != title_compact;
        if is_distinct_album {
            score += 12.0;
        }
    }

    // 3. Popularity, platform native search rank & cross-source consensus
    score += 26.0 / (1.0 + 0.45 * source_rank_pos as f64);
    score += extract_native_popularity_score(song);
    if cross_source_hits >= 3 {
        score += 24.0;
    } else if cross_source_hits == 2 {
        score += 14.0;
    }

    // 4. Playability, full duration & audio/metadata completeness
    let is_resolvable_metadata = song.source.as_deref().is_some_and(|s| !s.trim().is_empty())
        && song
            .identifier
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
    if song.with_valid_download_url() || is_resolvable_metadata {
        score += 14.0;
    } else {
        score -= 18.0;
    }

    if dur_s >= 60 {
        score += 6.0;
    } else if is_short_preview_clip {
        // Penalize typical 30s VIP preview clips heavily so full official versions always lead
        score -= 52.0;
    }

    match song
        .ext
        .as_deref()
        .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
        .as_deref()
    {
        Some("flac" | "wav" | "ape" | "alac") => score += 4.0,
        Some("mp3" | "m4a" | "ogg") if song.file_size_bytes.is_some_and(|b| b >= 6_500_000) => {
            score += 2.0
        }
        _ => {}
    }
    if song
        .cover_url
        .as_deref()
        .is_some_and(|u| u.starts_with("http"))
    {
        score += 1.5;
    }
    if song.lyric.as_deref().is_some_and(|l| !l.trim().is_empty()) {
        score += 1.5;
    }
    if !raw_album.is_empty() {
        score += 1.0;
    }

    score
}

/// Filter and smart-rank search results when `sort.column == TrackSortColumn::Default`,
/// falling back to explicit column sorting whenever the user clicks a table header.
pub fn compute_smart_ranked_indices(
    songs: &[SongInfo],
    query: &str,
    filter_text: &str,
    sort: TableSortState,
) -> Vec<usize> {
    let mut indices = compute_visible_track_indices(songs, filter_text, sort);
    if sort.column != TrackSortColumn::Default || indices.len() <= 1 {
        return indices;
    }

    // Compute per-source original rank position (0, 1, 2...) across the full search list,
    // cross-source track consensus, and crowd-inferred original artists from cover markers.
    let mut per_source_seen: HashMap<&str, usize> = HashMap::new();
    let mut source_ranks = vec![0usize; songs.len()];
    let mut consensus_sources: HashMap<(String, String), HashSet<&str>> = HashMap::new();
    let mut inferred_original_artists: HashSet<String> = HashSet::new();

    for (idx, song) in songs.iter().enumerate() {
        let src = song.source.as_deref().unwrap_or("");
        let pos = per_source_seen.entry(src).or_insert(0);
        source_ranks[idx] = *pos;
        *pos += 1;

        let raw_title = song.song_name.as_deref().unwrap_or("");
        if let Some(orig_artist) = extract_mentioned_original_artist(raw_title) {
            inferred_original_artists.insert(orig_artist);
        }

        let (base_title, _) = split_title_and_suffix(raw_title);
        let title_key = compact_match_text(&base_title);
        let artist_key = primary_artist_compact(song.singers.as_deref().unwrap_or(""));
        if !title_key.is_empty() {
            consensus_sources
                .entry((title_key, artist_key))
                .or_default()
                .insert(src);
        }
    }

    let scores: Vec<f64> = songs
        .iter()
        .enumerate()
        .map(|(idx, song)| {
            let (base_title, _) = split_title_and_suffix(song.song_name.as_deref().unwrap_or(""));
            let artist_key = primary_artist_compact(song.singers.as_deref().unwrap_or(""));
            let key = (compact_match_text(&base_title), artist_key.clone());
            let hits = consensus_sources.get(&key).map_or(1, HashSet::len);
            let is_inferred_orig =
                !artist_key.is_empty() && inferred_original_artists.contains(&artist_key);
            smart_rank_score_with_context(song, query, source_ranks[idx], hits, is_inferred_orig)
        })
        .collect();

    indices.sort_by(|&a_idx, &b_idx| {
        scores[b_idx]
            .total_cmp(&scores[a_idx])
            .then_with(|| a_idx.cmp(&b_idx))
    });

    indices
}

fn cmp_str_ci(a: Option<&str>, b: Option<&str>) -> Ordering {
    let a_low = a.unwrap_or("").trim().to_ascii_lowercase();
    let b_low = b.unwrap_or("").trim().to_ascii_lowercase();
    a_low.cmp(&b_low)
}

/// Clean dirty placeholder album names (e.g. Kuwo `"NULL"`) for display and scoring.
pub fn clean_album_display(album: Option<&str>) -> &str {
    let trimmed = album.unwrap_or("").trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("null")
        || trimmed.eq_ignore_ascii_case("none")
        || trimmed.eq_ignore_ascii_case("n/a")
        || trimmed == "未知"
        || trimmed == "未知专辑"
    {
        "—"
    } else {
        trimmed
    }
}

/// Allocate an exact fixed-width table cell clipped cleanly to `width x height` so header
/// columns and virtualized track rows align vertically regardless of content length.
pub fn fixed_column_cell(
    ui: &mut egui::Ui,
    width: f32,
    height: f32,
    layout: egui::Layout,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    let mut cell_ui = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(layout));
    cell_ui.set_clip_rect(rect.intersect(ui.clip_rect()));
    add_contents(&mut cell_ui);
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
