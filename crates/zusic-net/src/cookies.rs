//! Cookie conversion utilities matching `musicdl 2.14.2` / `SimpleCookie` behavior.

use std::collections::BTreeMap;

use zusic_core::{parse_cookies_str_to_map, AppError, CookieInput, ErrorCode};

/// Convert a `CookieInput` (`Map` or `Raw`) into a `BTreeMap<String, String>`.
pub fn cookies2dict(cookies: Option<&CookieInput>) -> BTreeMap<String, String> {
    match cookies {
        None => BTreeMap::new(),
        Some(c) => c.to_map(),
    }
}

/// Parse a raw cookie string (`k=v; ...` or JSON object) into a `BTreeMap<String, String>`.
pub fn cookies_str_to_dict(raw: &str) -> BTreeMap<String, String> {
    parse_cookies_str_to_map(raw)
}

fn is_python_cookie_legal_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric()
        || matches!(
            ch,
            '!' | '#'
                | '$'
                | '%'
                | '&'
                | '\''
                | '*'
                | '+'
                | '-'
                | '.'
                | '^'
                | '_'
                | '`'
                | '|'
                | '~'
                | ':'
        )
}

/// Format a single `key=value` cookie pair matching Python `http.cookies.SimpleCookie._quote`.
pub fn format_cookie_pair(key: &str, value: &str) -> String {
    if !value.is_empty() && value.chars().all(is_python_cookie_legal_char) {
        format!("{key}={value}")
    } else {
        let mut escaped = String::with_capacity(value.len() + 2);
        escaped.push('"');
        for ch in value.chars() {
            match ch {
                '\\' => escaped.push_str("\\\\"),
                '"' => escaped.push_str("\\\""),
                c if (c as u32) < 0x20 || (c as u32) == 0x7f => {
                    escaped.push_str(&format!("\\{:03o}", c as u32));
                }
                c => escaped.push(c),
            }
        }
        escaped.push('"');
        format!("{key}={escaped}")
    }
}

/// Convert a `CookieInput` into an HTTP `Cookie` header string.
pub fn cookies2string(cookies: Option<&CookieInput>) -> Result<String, AppError> {
    let Some(ck) = cookies else {
        return Ok(String::new());
    };
    match ck {
        CookieInput::Raw(raw) => {
            let text = raw.trim();
            if text.is_empty() {
                return Ok(String::new());
            }
            if text.starts_with('{') {
                if let Ok(serde_json::Value::Object(obj)) =
                    serde_json::from_str::<serde_json::Value>(text)
                {
                    let pairs: Vec<String> = obj
                        .into_iter()
                        .map(|(k, v)| {
                            let val = match v {
                                serde_json::Value::Null => String::new(),
                                serde_json::Value::String(s) => s,
                                other => other.to_string(),
                            };
                            format_cookie_pair(&k, &val)
                        })
                        .collect();
                    return Ok(pairs.join("; "));
                }
            }
            Ok(raw.clone())
        }
        CookieInput::Map(map) => Ok(cookies_map_to_string(map)),
    }
}

pub fn cookies_map_to_string(map: &BTreeMap<String, String>) -> String {
    map.iter()
        .map(|(k, v)| format_cookie_pair(k, v))
        .collect::<Vec<_>>()
        .join("; ")
}

pub fn cookies_pairs_to_string(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format_cookie_pair(k, v))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Convenience parser returning `Result` for callers validating explicit inputs.
pub fn try_cookies_from_json_value(
    val: &serde_json::Value,
) -> Result<BTreeMap<String, String>, AppError> {
    match val {
        serde_json::Value::Null => Ok(BTreeMap::new()),
        serde_json::Value::String(s) => Ok(parse_cookies_str_to_map(s)),
        serde_json::Value::Object(obj) => {
            let mut out = BTreeMap::new();
            for (k, v) in obj {
                let s = match v {
                    serde_json::Value::Null => String::new(),
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                out.insert(k.clone(), s);
            }
            Ok(out)
        }
        _ => Err(AppError::new(
            ErrorCode::InvalidInput,
            "cookies must be string, object, or null",
        )),
    }
}
