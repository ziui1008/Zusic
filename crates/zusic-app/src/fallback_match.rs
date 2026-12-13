//! Lightweight cross-source track matcher used for automatic silent fallback when a track
//! fails to resolve/play on its original platform.

use zusic_core::SongInfo;

const DERIVATIVE_TAGS: &[&str] = &[
    "伴奏",
    "纯音乐",
    "instrumental",
    "karaoke",
    "dj",
    "remix",
    "翻唱",
    "cover",
    "女声版",
    "男声版",
    "吉他版",
    "钢琴版",
    "降调",
    "加速",
    "变速",
    "live",
    "现场",
];

fn compact_text(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn strip_brackets(raw: &str) -> (String, String) {
    let mut base = String::new();
    let mut suffix = String::new();
    let mut depth = 0usize;
    for ch in raw.chars() {
        match ch {
            '(' | '（' | '[' | '【' => {
                depth += 1;
                suffix.push(' ');
            }
            ')' | '）' | ']' | '】' => {
                depth = depth.saturating_sub(1);
                suffix.push(' ');
            }
            _ => {
                if depth == 0 {
                    base.push(ch);
                } else {
                    suffix.push(ch);
                }
            }
        }
    }
    (base.trim().to_string(), suffix.trim().to_ascii_lowercase())
}

fn has_derivative_tag(lower: &str) -> bool {
    DERIVATIVE_TAGS.iter().any(|tag| lower.contains(tag))
}

fn artist_tokens(raw: &str) -> Vec<String> {
    raw.split([',', '/', '、', '&', ';', '，', '|'])
        .map(compact_text)
        .filter(|s| !s.is_empty())
        .collect()
}

/// Rank cross-source candidate tracks for silent playback substitution of `target`.
/// Returns indices into `candidates` ordered best-first, excluding clearly unrelated tracks.
pub fn rank_cross_source_candidates(target: &SongInfo, candidates: &[SongInfo]) -> Vec<usize> {
    let target_title_raw = target.song_name.as_deref().unwrap_or("").trim();
    if target_title_raw.is_empty() {
        return Vec::new();
    }
    let (target_base, target_suffix) = strip_brackets(target_title_raw);
    let target_base_c = compact_text(&target_base);
    let target_full_c = compact_text(target_title_raw);
    let target_wants_derivative = has_derivative_tag(&target_title_raw.to_ascii_lowercase())
        || has_derivative_tag(&target_suffix);
    let target_artists = artist_tokens(target.singers.as_deref().unwrap_or(""));
    let target_dur = target.duration_s.unwrap_or(0);

    let mut scored: Vec<(usize, f64)> = candidates
        .iter()
        .enumerate()
        .filter_map(|(idx, cand)| {
            let cand_title_raw = cand.song_name.as_deref().unwrap_or("").trim();
            if cand_title_raw.is_empty() {
                return None;
            }
            let (cand_base, cand_suffix) = strip_brackets(cand_title_raw);
            let cand_base_c = compact_text(&cand_base);
            let cand_full_c = compact_text(cand_title_raw);

            let mut score = 0.0_f64;
            if cand_full_c == target_full_c {
                score += 65.0;
            } else if !target_base_c.is_empty() && cand_base_c == target_base_c {
                score += 55.0;
            } else if !target_base_c.is_empty()
                && (cand_base_c.contains(&target_base_c) || target_base_c.contains(&cand_base_c))
            {
                score += 24.0;
            } else {
                // Unrelated title — reject completely so silent fallback never plays the wrong song.
                return None;
            }

            let cand_artists = artist_tokens(cand.singers.as_deref().unwrap_or(""));
            if !target_artists.is_empty() && !cand_artists.is_empty() {
                let exact_artist = target_artists
                    .iter()
                    .any(|ta| cand_artists.iter().any(|ca| ca == ta));
                let partial_artist = !exact_artist
                    && target_artists.iter().any(|ta| {
                        cand_artists
                            .iter()
                            .any(|ca| ca.contains(ta) || ta.contains(ca))
                    });
                if exact_artist {
                    score += 45.0;
                } else if partial_artist {
                    score += 20.0;
                } else {
                    score -= 35.0;
                }
            }

            let cand_is_derivative = has_derivative_tag(&cand_title_raw.to_ascii_lowercase())
                || has_derivative_tag(&cand_suffix);
            if cand_is_derivative && !target_wants_derivative {
                score -= 45.0;
            } else if !cand_is_derivative && cand_suffix.is_empty() && !target_wants_derivative {
                score += 10.0;
            }

            let cand_dur = cand.duration_s.unwrap_or(0);
            if (1..=45).contains(&cand_dur) && target_dur > 60 {
                // Skip 30s VIP clips when looking for a full song substitute.
                score -= 60.0;
            } else if target_dur > 0 && cand_dur > 0 {
                let diff = target_dur.abs_diff(cand_dur);
                if diff <= 6 {
                    score += 14.0;
                } else if diff <= 15 {
                    score += 6.0;
                } else if diff > 45 {
                    score -= 18.0;
                }
            }

            // Require a minimum quality threshold so we never silently play an unrelated cover.
            if score >= 30.0 {
                Some((idx, score))
            } else {
                None
            }
        })
        .collect();

    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored.into_iter().map(|(idx, _)| idx).collect()
}
