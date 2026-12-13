//! Shared text, LRC, JSON recovery, size/duration formatting, and atomic write utilities.

use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::Path;

use encoding_rs::GB18030;
use once_cell::sync::Lazy;
use regex::Regex;
use scraper::node::Node;
use scraper::{ElementRef, Html};
use unicode_normalization::UnicodeNormalization;

use zusic_core::sanitize_filename_windows;

static RE_TIMESTAMP_ONLY_LINE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\[(\d{2}:)?\d{2}:\d{2}(?:\.\d{1,3})?\]$").unwrap());

static RE_LRC_TIMESTAMP: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\[(?:(\d{1,2}):)?(\d{1,2}):(\d{2})(?:\.(\d{1,3}))?\]").unwrap());

static RE_CRLF: Lazy<Regex> = Lazy::new(|| Regex::new(r"\r\n?").unwrap());
static RE_UNICODE_ESC: Lazy<Regex> = Lazy::new(|| Regex::new(r"\\u([0-9a-fA-F]{4})").unwrap());
static RE_MULTI_SPACE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\s+").unwrap());
static RE_TRAILING_COMMA: Lazy<Regex> = Lazy::new(|| Regex::new(r",(\s*[}\]])").unwrap());
static RE_UNQUOTED_KEY: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"([{,]\s*)([A-Za-z_][A-Za-z0-9_]*)(\s*:)").unwrap());

/// Clean and normalize LRC lyric lines, stripping empty timestamp-only lines.
pub fn clean_lrc(text: Option<&str>) -> String {
    let Some(raw) = text else {
        return String::new();
    };
    let normalized = RE_CRLF.replace_all(raw, "\n");
    let mut lines = Vec::new();
    for raw_line in normalized.split('\n') {
        let stripped = raw_line
            .trim_matches(|c: char| {
                c.is_whitespace()
                    || matches!(
                        c,
                        '\u{feff}' | '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{2060}' | '\u{00a0}'
                    )
            })
            .trim();
        if !stripped.is_empty() && !RE_TIMESTAMP_ONLY_LINE.is_match(stripped) {
            lines.push(stripped.to_string());
        }
    }
    lines.join("\n")
}

fn frac_to_seconds(frac: Option<&str>) -> f64 {
    let Some(f) = frac else {
        return 0.0;
    };
    if f.is_empty() {
        return 0.0;
    }
    let num: f64 = f.parse().unwrap_or(0.0);
    num / 10f64.powi(f.len() as i32)
}

fn is_instrumental_or_credit_lrc_text(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(lower.as_str(), "instrumental" | "pure music" | "纯音乐")
        || trimmed.contains("纯音乐，请欣赏")
        || trimmed.contains("纯音乐,请欣赏")
        || trimmed.contains("纯音乐，请您欣赏")
        || trimmed.contains("纯音乐,请您欣赏")
        || trimmed.contains("没有填词")
        || trimmed.contains("暂无歌词")
        || trimmed.contains("无歌词")
        || (trimmed.contains("纯音乐") && trimmed.contains("欣赏"))
    {
        return true;
    }
    const CREDIT_PREFIXES: &[&str] = &[
        "作词",
        "作曲",
        "编曲",
        "制作人",
        "制作",
        "歌词",
        "演唱",
        "歌手",
        "原唱",
        "混音",
        "母带",
        "录音",
        "企划",
        "监制",
        "统筹",
        "出品",
        "发行",
        "和声",
        "吉他",
        "钢琴",
        "弦乐",
        "词",
        "曲",
        "op",
        "sp",
    ];
    if let Some(colon_idx) = trimmed.find([':', '：']) {
        let key = trimmed[..colon_idx].trim().to_ascii_lowercase();
        if CREDIT_PREFIXES.iter().any(|&p| p == key) {
            return true;
        }
    }
    false
}

/// Extract maximum timestamp in seconds from LRC lyrics, ignoring instrumental
/// placeholders (e.g. `[00:05.00]纯音乐，请欣赏`), credit-only headers, and
/// `[99:xx.xx]` sentinel timestamps.
pub fn extract_duration_seconds_from_lrc(lrc: Option<&str>) -> Option<f64> {
    let text = lrc?;
    if text.is_empty() || matches!(text, "NULL" | "None" | "none") {
        return None;
    }
    let mut max_t: Option<f64> = None;
    for raw_line in RE_CRLF.replace_all(text, "\n").split('\n') {
        let body = RE_LRC_TIMESTAMP.replace_all(raw_line, "");
        if is_instrumental_or_credit_lrc_text(&body) {
            continue;
        }
        for caps in RE_LRC_TIMESTAMP.captures_iter(raw_line) {
            let hh: f64 = caps
                .get(1)
                .and_then(|m| m.as_str().parse().ok())
                .unwrap_or(0.0);
            let mm: f64 = caps
                .get(2)
                .and_then(|m| m.as_str().parse().ok())
                .unwrap_or(0.0);
            let ss: f64 = caps
                .get(3)
                .and_then(|m| m.as_str().parse().ok())
                .unwrap_or(0.0);
            if hh == 0.0 && mm >= 99.0 {
                continue;
            }
            let frac = frac_to_seconds(caps.get(4).map(|m| m.as_str()));
            let t = hh * 3600.0 + mm * 60.0 + ss + frac;
            max_t = Some(match max_t {
                Some(prev) if prev > t => prev,
                _ => t,
            });
        }
    }
    max_t.filter(|&t| t > 0.0)
}

/// Format seconds as `HH:MM:SS` or `"-:-:-"` if `<= 0`.
pub fn seconds_to_hms(seconds: f64) -> String {
    if !seconds.is_finite() {
        return "-:-:-".to_string();
    }
    let t = seconds as i64;
    if t <= 0 {
        return "-:-:-".to_string();
    }
    format!("{:02}:{:02}:{:02}", t / 3600, (t / 60) % 60, t % 60)
}

/// Convert bytes to `"X.Y MB"` matching Python `round(bytes / 1024 / 1024, 2)` formatting.
pub fn byte2mb(size: u64) -> String {
    if size == 0 {
        return "NULL".to_string();
    }
    let mb = ((size as f64) / (1024.0 * 1024.0) * 100.0).round() / 100.0;
    if mb == 0.0 {
        "NULL".to_string()
    } else if (mb - mb.trunc()).abs() < 1e-9 {
        format!("{mb:.1} MB")
    } else {
        format!("{mb} MB")
    }
}

/// Convert `"X.Y MB"` string to bytes.
pub fn mb2byte(size: &str) -> u64 {
    let trimmed = size.trim();
    if trimmed.is_empty() || trimmed == "NULL" {
        return 0;
    }
    let num_str = trimmed.strip_suffix("MB").unwrap_or(trimmed).trim();
    match num_str.parse::<f64>() {
        Ok(val) if val.is_finite() && val > 0.0 => (val * 1024.0 * 1024.0) as u64,
        _ => 0,
    }
}

/// Format byte size into human-readable `B` / `KB` / `MB` / `GB`.
pub fn format_size(size_bytes: u64) -> String {
    if size_bytes == 0 {
        return "NULL".to_string();
    }
    if size_bytes < 1024 {
        return format!("{size_bytes} B");
    }
    if size_bytes < 1024 * 1024 {
        return format!("{:.2} KB", (size_bytes as f64) / 1024.0);
    }
    if size_bytes < 1024 * 1024 * 1024 {
        return format!("{:.2} MB", (size_bytes as f64) / (1024.0 * 1024.0));
    }
    format!("{:.2} GB", (size_bytes as f64) / (1024.0 * 1024.0 * 1024.0))
}

fn collect_html_text_excluding_scripts(el: ElementRef<'_>, out: &mut String) {
    let tag = el.value().name();
    if tag.eq_ignore_ascii_case("script") || tag.eq_ignore_ascii_case("style") {
        return;
    }
    for child in el.children() {
        if let Some(child_el) = ElementRef::wrap(child) {
            collect_html_text_excluding_scripts(child_el, out);
        } else if let Node::Text(t) = child.value() {
            out.push_str(t);
        }
    }
}

const BMP_EMOJIS: &[u32] = &[
    0x00A9, 0x00AE, 0x203C, 0x2049, 0x2122, 0x2139, 0x2194, 0x2195, 0x2196, 0x2197, 0x2198, 0x2199,
    0x21A9, 0x21AA, 0x231A, 0x231B, 0x2328, 0x23CF, 0x23E9, 0x23EA, 0x23EB, 0x23EC, 0x23ED, 0x23EE,
    0x23EF, 0x23F0, 0x23F1, 0x23F2, 0x23F3, 0x23F8, 0x23F9, 0x23FA, 0x24C2, 0x25AA, 0x25AB, 0x25B6,
    0x25C0, 0x25FB, 0x25FC, 0x25FD, 0x25FE, 0x2600, 0x2601, 0x2602, 0x2603, 0x2604, 0x260E, 0x2611,
    0x2614, 0x2615, 0x2618, 0x261D, 0x2620, 0x2622, 0x2623, 0x2626, 0x262A, 0x262E, 0x262F, 0x2638,
    0x2639, 0x263A, 0x2640, 0x2642, 0x2648, 0x2649, 0x264A, 0x264B, 0x264C, 0x264D, 0x264E, 0x264F,
    0x2650, 0x2651, 0x2652, 0x2653, 0x265F, 0x2660, 0x2663, 0x2665, 0x2666, 0x2668, 0x267B, 0x267E,
    0x267F, 0x2692, 0x2693, 0x2694, 0x2695, 0x2696, 0x2697, 0x2699, 0x269B, 0x269C, 0x26A0, 0x26A1,
    0x26A7, 0x26AA, 0x26AB, 0x26B0, 0x26B1, 0x26BD, 0x26BE, 0x26C4, 0x26C5, 0x26C8, 0x26CE, 0x26CF,
    0x26D1, 0x26D3, 0x26D4, 0x26E9, 0x26EA, 0x26F0, 0x26F1, 0x26F2, 0x26F3, 0x26F4, 0x26F5, 0x26F7,
    0x26F8, 0x26F9, 0x26FA, 0x26FD, 0x2702, 0x2705, 0x2708, 0x2709, 0x270A, 0x270B, 0x270C, 0x270D,
    0x270F, 0x2712, 0x2714, 0x2716, 0x271D, 0x2721, 0x2728, 0x2733, 0x2734, 0x2744, 0x2747, 0x274C,
    0x274E, 0x2753, 0x2754, 0x2755, 0x2757, 0x2763, 0x2764, 0x2795, 0x2796, 0x2797, 0x27A1, 0x27B0,
    0x27BF, 0x2934, 0x2935, 0x2B05, 0x2B06, 0x2B07, 0x2B1B, 0x2B1C, 0x2B50, 0x2B55, 0x3030, 0x303D,
    0x3297, 0x3299,
];

fn is_emoji_or_control(ch: char) -> bool {
    if ch.is_control() {
        return true;
    }
    let code = ch as u32;
    if BMP_EMOJIS.binary_search(&code).is_ok() {
        return true;
    }
    matches!(
        code,
        0x200B..=0x200F
            | 0x2028..=0x202F
            | 0x2060..=0x206F
            | 0xFEFF
            | 0xFE00..=0xFE0F
            | 0x20E3
            | 0x1F000..=0x1FAFF
            | 0xE0020..=0xE007F
    )
}

/// Sanitize metadata / display text for Windows filenames and GB18030 compatibility.
pub fn legalize_string(
    input: &str,
    fit_gbk: bool,
    max_len: usize,
    fit_utf8: bool,
    replace_null_string: &str,
) -> String {
    if input.is_empty() {
        return replace_null_string.to_string();
    }

    let s = input
        .replace(r#"\""#, "\"")
        .replace(r"<\/", "</")
        .replace(r"\/>", "/>");

    let s = RE_UNICODE_ESC.replace_all(&s, |caps: &regex::Captures| {
        u32::from_str_radix(&caps[1], 16)
            .ok()
            .and_then(char::from_u32)
            .map(|c| c.to_string())
            .unwrap_or_else(|| caps[0].to_string())
    });

    let n1 = html_escape::decode_html_entities(&s).into_owned();
    let decoded = if n1 != s.as_ref() {
        html_escape::decode_html_entities(&n1).into_owned()
    } else {
        n1
    };

    let doc = Html::parse_fragment(&decoded);
    let mut stripped_html = String::with_capacity(decoded.len());
    collect_html_text_excluding_scripts(doc.root_element(), &mut stripped_html);

    let normalized: String = stripped_html.nfc().collect();
    let no_emoji: String = normalized
        .chars()
        .filter(|&ch| !is_emoji_or_control(ch))
        .collect();

    let mut sanitized = sanitize_filename_windows(&no_emoji, "_", Some(max_len));

    if fit_gbk {
        let (encoded, _, _) = GB18030.encode(&sanitized);
        let (decoded_gbk, _, _) = GB18030.decode(&encoded);
        sanitized = decoded_gbk.into_owned();
    }
    if fit_utf8 {
        sanitized = String::from_utf8_lossy(sanitized.as_bytes()).into_owned();
    }

    let collapsed = RE_MULTI_SPACE.replace_all(&sanitized, " ");
    let cleaned = collapsed.trim();
    if cleaned.is_empty() {
        replace_null_string.to_string()
    } else {
        cleaned.to_string()
    }
}

/// Convert single-quoted JS strings to JSON double-quoted strings safely.
fn convert_single_quotes_to_double(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    let mut in_double = false;
    let mut in_single = false;

    while i < chars.len() {
        let ch = chars[i];
        if in_double {
            out.push(ch);
            if ch == '\\' && i + 1 < chars.len() {
                i += 1;
                out.push(chars[i]);
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\\' && i + 1 < chars.len() {
                let next = chars[i + 1];
                if next == '\'' {
                    out.push('\'');
                } else {
                    out.push('\\');
                    out.push(next);
                }
                i += 1;
            } else if ch == '"' {
                out.push_str("\\\"");
            } else if ch == '\'' {
                out.push('"');
                in_single = false;
            } else {
                out.push(ch);
            }
        } else if ch == '"' {
            in_double = true;
            out.push(ch);
        } else if ch == '\'' {
            in_single = true;
            out.push('"');
        } else {
            out.push(ch);
        }
        i += 1;
    }
    out
}

/// Parse HTTP response bytes to `serde_json::Value`, with lenient JS/JSON recovery fallback.
pub fn resp2json(bytes: &[u8]) -> serde_json::Value {
    if bytes.is_empty() {
        return serde_json::Value::Object(Default::default());
    }
    if let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) {
        if !val.is_null() {
            return val;
        }
    }

    let raw = String::from_utf8_lossy(bytes);
    let mut text = raw.trim().trim_start_matches('\u{feff}').trim();

    // Strip JS variable assignment like `var specialInfo = {...};`
    if !text.starts_with('{') && !text.starts_with('[') {
        if let Some(eq_idx) = text.find('=') {
            let rhs = text[eq_idx + 1..].trim();
            if rhs.starts_with('{') || rhs.starts_with('[') {
                text = rhs.trim_end_matches(';').trim();
            }
        }
    }

    // Strip JSONP callback wrapper `cb({...});`
    if !text.starts_with('{') && !text.starts_with('[') {
        if let (Some(open), Some(close)) = (text.find('('), text.rfind(')')) {
            if open < close {
                let inner = text[open + 1..close].trim();
                if inner.starts_with('{') || inner.starts_with('[') {
                    text = inner;
                }
            }
        }
    }

    if let Ok(val) = serde_json::from_str::<serde_json::Value>(text) {
        if !val.is_null() {
            return val;
        }
    }

    let quoted = convert_single_quotes_to_double(text);
    let no_trailing = RE_TRAILING_COMMA.replace_all(&quoted, "$1");
    let with_keys = RE_UNQUOTED_KEY.replace_all(&no_trailing, "$1\"$2\"$3");

    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&with_keys) {
        if !val.is_null() {
            return val;
        }
    }

    serde_json::Value::Object(Default::default())
}

pub fn is_valid_status(status_code: u16) -> bool {
    matches!(status_code, 200 | 206)
}

/// Navigate nested `serde_json::Value` by string/index keys.
pub fn safe_extract_from_dict<'a>(
    data: &'a serde_json::Value,
    progressive_keys: &[&str],
) -> Option<&'a serde_json::Value> {
    let mut cur = data;
    for key in progressive_keys {
        cur = match cur {
            serde_json::Value::Object(map) => map.get(*key)?,
            serde_json::Value::Array(arr) => {
                let idx: usize = key.parse().ok()?;
                arr.get(idx)?
            }
            _ => return None,
        };
    }
    Some(cur)
}

pub fn dedup_keep_order<T: Eq + std::hash::Hash + Clone>(seq: Vec<T>) -> Vec<T> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(seq.len());
    for item in seq {
        if seen.insert(item.clone()) {
            out.push(item);
        }
    }
    out
}

pub fn dedup_json_keep_order(seq: Vec<serde_json::Value>) -> Vec<serde_json::Value> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(seq.len());
    for item in seq {
        let key = serde_json::to_string(&item).unwrap_or_default();
        if seen.insert(key) {
            out.push(item);
        }
    }
    out
}

/// Recursively search a `serde_json::Value` for all values associated with any key in `target_keys`.
pub fn search_dict_by_key(obj: &serde_json::Value, target_keys: &[&str]) -> Vec<serde_json::Value> {
    fn walk(val: &serde_json::Value, target_keys: &[&str], results: &mut Vec<serde_json::Value>) {
        match val {
            serde_json::Value::Object(map) => {
                for (k, v) in map {
                    if target_keys.contains(&k.as_str()) {
                        results.push(v.clone());
                    }
                    walk(v, target_keys, results);
                }
            }
            serde_json::Value::Array(arr) => {
                for item in arr {
                    walk(item, target_keys, results);
                }
            }
            _ => {}
        }
    }

    let mut raw = Vec::new();
    walk(obj, target_keys, &mut raw);
    dedup_json_keep_order(raw)
}

/// Atomically write UTF-8 text to `path` via temp file + `sync_all` + `rename`.
pub fn atomic_write_text(path: &Path, text: &str) -> bool {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && fs::create_dir_all(parent).is_err() {
            return false;
        }
    }
    let tmp_name = format!(
        ".{}.{:016x}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
        fastrand::u64(..)
    );
    let tmp_path = path.with_file_name(tmp_name);
    let write_res = (|| -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp_path)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
        return false;
    }
    if fs::rename(&tmp_path, path).is_err() {
        let _ = fs::remove_file(&tmp_path);
        return false;
    }
    true
}

pub fn choose_audio_ext_from_ffprobe_output(codec_name: Option<&str>) -> &'static str {
    let Some(codec) = codec_name else {
        return ".mka";
    };
    let norm = codec.to_ascii_lowercase();
    match norm.as_str() {
        "aac" | "alac" => ".m4a",
        "mp3" => ".mp3",
        "flac" => ".flac",
        "opus" => ".opus",
        "vorbis" => ".ogg",
        "ac3" => ".ac3",
        "eac3" => ".eac3",
        "wavpack" => ".wv",
        _ if norm.starts_with("pcm_") => ".wav",
        _ => ".mka",
    }
}
