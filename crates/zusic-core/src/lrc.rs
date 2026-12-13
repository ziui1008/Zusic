//! LRC synchronized lyrics parser, active-line lookup, and duration formatting.

use serde::{Deserialize, Serialize};

/// A single timestamped lyric line in an LRC document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LrcLine {
    pub time_ms: u64,
    pub text: String,
}

/// Format milliseconds as `MM:SS` (or `H:MM:SS` when >= 1 hour).
pub fn format_duration_ms(ms: u64) -> String {
    let total_secs = ms / 1000;
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins:02}:{secs:02}")
    }
}

/// Parse an LRC tag like `01:23.45`, `01:23.456`, `01:23:45`, or `01:23` into milliseconds.
fn parse_timestamp_ms(tag: &str) -> Option<u64> {
    let trimmed = tag.trim();
    let (min_part, rest) = trimmed.split_once(':')?;
    if min_part.is_empty() || !min_part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let minutes: u64 = min_part.parse().ok()?;

    let (sec_part, frac_part) = if let Some((s, f)) = rest.split_once('.') {
        (s, Some(f))
    } else if let Some((s, f)) = rest.split_once(':') {
        (s, Some(f))
    } else {
        (rest, None)
    };

    if sec_part.is_empty() || !sec_part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let seconds: u64 = sec_part.parse().ok()?;
    let millis: u64 = match frac_part {
        None => 0,
        Some(frac) => {
            if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            match frac.len() {
                1 => frac.parse::<u64>().ok()? * 100,
                2 => frac.parse::<u64>().ok()? * 10,
                3 => frac.parse::<u64>().ok()?,
                _ => frac[..3].parse::<u64>().ok()?,
            }
        }
    };

    Some(
        minutes
            .saturating_mul(60_000)
            .saturating_add(seconds.saturating_mul(1_000))
            .saturating_add(millis),
    )
}

/// Parse `[offset:±ms]` header tag if present.
fn parse_offset_tag(tag: &str) -> Option<i64> {
    let trimmed = tag.trim();
    let (key, val) = trimmed.split_once(':')?;
    if key.trim().eq_ignore_ascii_case("offset") {
        val.trim().parse::<i64>().ok()
    } else {
        None
    }
}

/// Parse raw LRC text into chronologically sorted [`LrcLine`] entries.
///
/// - Supports `[mm:ss.xx]`, `[mm:ss.xxx]`, `[mm:ss:xx]`, and `[mm:ss]`.
/// - Supports multiple timestamps per line (e.g. `[00:12.00][01:20.50]Chorus`).
/// - Honors `[offset:±ms]` metadata tags (positive offset shifts lyrics earlier per LRC spec).
/// - Skips metadata header tags (`[ti:...]`, `[ar:...]`, `[al:...]`, etc.) and blank lyric texts.
/// - Returns an empty `Vec` for plain untimestamped lyrics so callers can fall back cleanly.
pub fn parse_lrc(raw: &str) -> Vec<LrcLine> {
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut offset_ms: i64 = 0;
    let mut parsed: Vec<(u64, usize, String)> = Vec::new();
    let mut seq: usize = 0;

    let normalized_raw = raw.replace("\r\n", "\n");
    for raw_line in normalized_raw.split(['\n', '\r']) {
        let line = raw_line.trim().trim_start_matches('\u{feff}').trim();
        if line.is_empty() {
            continue;
        }

        let mut timestamps: Vec<u64> = Vec::new();
        let mut cursor = line;
        while let Some(after_open) = cursor.strip_prefix('[') {
            let Some(close_idx) = after_open.find(']') else {
                break;
            };
            let tag = &after_open[..close_idx];
            if let Some(ts) = parse_timestamp_ms(tag) {
                timestamps.push(ts);
                cursor = after_open[close_idx + 1..].trim_start_matches([' ', '\t']);
            } else if let Some(off) = parse_offset_tag(tag) {
                offset_ms = off;
                cursor = after_open[close_idx + 1..].trim_start_matches([' ', '\t']);
            } else if timestamps.is_empty()
                && tag.split_once(':').is_some_and(|(k, _)| {
                    !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphabetic())
                })
            {
                // Non-timestamp metadata header tag like [ti:...], [ar:...], [al:...], [by:...]
                cursor = after_open[close_idx + 1..].trim_start_matches([' ', '\t']);
            } else {
                // Preserve bracketed lyric text like [男]你好 or [Chorus] after timestamps.
                break;
            }
        }

        if timestamps.is_empty() {
            continue;
        }

        let text = cursor.trim();
        if text.is_empty() {
            continue;
        }

        for ts in timestamps {
            parsed.push((ts, seq, text.to_string()));
            seq += 1;
        }
    }

    let mut lines: Vec<(u64, usize, String)> = parsed
        .into_iter()
        .map(|(ts, order, text)| {
            // Standard LRC offset: positive shifts lyrics earlier, negative delays them.
            let adjusted = (ts as i128 - offset_ms as i128).clamp(0, u64::MAX as i128) as u64;
            (adjusted, order, text)
        })
        .collect();

    lines.sort_by_key(|(ts, order, _)| (*ts, *order));
    lines
        .into_iter()
        .map(|(time_ms, _, text)| LrcLine { time_ms, text })
        .collect()
}

/// Find the active LRC line index for the given playback position in milliseconds.
///
/// Returns `None` if `lines` is empty or `position_ms` is before the first timestamp.
pub fn active_lrc_index(lines: &[LrcLine], position_ms: u64) -> Option<usize> {
    if lines.is_empty() {
        return None;
    }
    let idx = lines.partition_point(|line| line.time_ms <= position_ms);
    idx.checked_sub(1)
}
