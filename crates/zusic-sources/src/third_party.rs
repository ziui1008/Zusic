//! Shared third-party fallback API helpers (`lzmhhh`, `qqovo`, `chksz`, `haitangw`) and duration parsing.

use std::collections::BTreeMap;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use hmac::{Hmac, Mac};
use once_cell::sync::Lazy;
use regex::Regex;
use sha2::Sha256;
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

use zusic_core::{AppError, AudioProbeResult, CookieInput, ErrorCode, RequestOverrides, RequestPhase};
use zusic_net::{resp2json, safe_extract_from_dict, HttpRequestOptions, DEFAULT_USER_AGENT};

use crate::base::{encode_form_pairs, json_as_string, AdapterContext, BaseAdapterHelper};

type HmacSha256 = Hmac<Sha256>;

static RE_DIGITS: Lazy<Regex> = Lazy::new(|| Regex::new(r"\d+").unwrap());
static RE_HOUR: Lazy<Regex> = Lazy::new(|| Regex::new(r"(\d+)\s*(?:小时|时|h|hr)").unwrap());
static RE_MIN: Lazy<Regex> = Lazy::new(|| Regex::new(r"(\d+)\s*(?:分钟|分|m|min)").unwrap());
static RE_SEC: Lazy<Regex> = Lazy::new(|| Regex::new(r"(\d+)\s*(?:秒|s|sec)").unwrap());
static RE_SEC_AFTER_MIN: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?:分钟|分|m|min)\s*(\d+)\b").unwrap());

/// Parse human-readable duration text (`"03:45"`, `"3分20秒"`, `"215"`, etc.) to seconds.
pub fn parse_duration_text_to_seconds(value: &str) -> u64 {
    let s = value.trim().to_ascii_lowercase();
    if s.is_empty() {
        return 0;
    }
    if s.contains(':') || s.contains('：') {
        let norm = s.replace('：', ":");
        let parts: Vec<u64> = RE_DIGITS
            .find_iter(&norm)
            .filter_map(|m| m.as_str().parse::<u64>().ok())
            .collect();
        if parts.len() >= 3 {
            return parts[parts.len() - 3] * 3600
                + parts[parts.len() - 2] * 60
                + parts[parts.len() - 1];
        }
        if parts.len() == 2 {
            return parts[0] * 60 + parts[1];
        }
        if parts.len() == 1 {
            return parts[0];
        }
        return 0;
    }

    let h: u64 = RE_HOUR
        .captures(&s)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse().ok())
        .unwrap_or(0);
    let m: u64 = RE_MIN
        .captures(&s)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse().ok())
        .unwrap_or(0);
    let sec: u64 = RE_SEC
        .captures(&s)
        .or_else(|| RE_SEC_AFTER_MIN.captures(&s))
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse().ok())
        .unwrap_or(0);

    let tot = h * 3600 + m * 60 + sec;
    if tot > 0 {
        return tot;
    }
    RE_DIGITS
        .find(&s)
        .and_then(|m| m.as_str().parse::<u64>().ok())
        .unwrap_or(0)
}

/// Sign a `qqovo.top` API request with HMAC-SHA256 (`X-OM-Sign`).
/// Returns `(payload, urlsafe_b64_unpadded_signature)`.
pub fn sign_qqovo_request(
    api_sign_key: &str,
    url: &str,
    timestamp: &str,
    nonce: &str,
) -> (String, String) {
    let parsed = Url::parse(url).ok();
    let path = parsed
        .as_ref()
        .map(|u| u.path().to_string())
        .unwrap_or_default();
    let mut query_pairs: Vec<(String, String)> = parsed
        .as_ref()
        .map(|u| {
            u.query_pairs()
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect()
        })
        .unwrap_or_default();
    query_pairs.sort_by(|a, b| a.0.cmp(&b.0));
    let query = query_pairs
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");

    let payload = format!("GET\n{path}\n{query}\n\n{timestamp}\n{nonce}");
    let mut mac = HmacSha256::new_from_slice(api_sign_key.as_bytes())
        .expect("HMAC accepts any key length");
    mac.update(payload.as_bytes());
    let sig = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    (payload, sig)
}

/// Shared `music.lzmhhh.com` fallback (`provider_type` = `"wy"` | `"qq"` | `"kg"`).
pub async fn fetch_lzmhhh(
    helper: &BaseAdapterHelper,
    ctx: &AdapterContext,
    song_id: &str,
    provider_type: &str,
    request_overrides: Option<&RequestOverrides>,
    cancel: &CancellationToken,
) -> Result<Option<(serde_json::Value, AudioProbeResult)>, AppError> {
    helper.check_cancelled(cancel)?;
    let mut headers = BTreeMap::new();
    headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
    headers.insert("Referer".to_string(), "https://music.lzmhhh.com/".to_string());
    headers.insert("Origin".to_string(), "https://music.lzmhhh.com".to_string());
    headers.insert(
        "Content-Type".to_string(),
        "application/x-www-form-urlencoded".to_string(),
    );
    let body = encode_form_pairs([("id", song_id), ("type", provider_type)]).into_bytes();

    let resp = ctx
        .http_client
        .post(
            "https://music.lzmhhh.com/api/music/url",
            HttpRequestOptions {
                source_id: Some(helper.source_id.clone()),
                phase: RequestPhase::Parse,
                base_headers: headers,
                request_overrides: request_overrides.cloned(),
                body: Some(body),
                ..Default::default()
            },
            cancel.clone(),
        )
        .await?;

    let download_result = resp2json(&resp.bytes().await?);
    let download_url = json_as_string(safe_extract_from_dict(&download_result, &["data"]));
    let Some(url) = download_url.filter(|u| u.starts_with("http")) else {
        return Ok(None);
    };
    let probe = helper
        .probe_audio(&ctx, &url, RequestPhase::Parse, request_overrides, cancel)
        .await?;
    Ok(Some((download_result, probe)))
}

/// Shared `qqovo.top` fallback (`server` = `"tencent"` | `"kugou"`).
pub async fn fetch_qqovo(
    helper: &BaseAdapterHelper,
    ctx: &AdapterContext,
    song_id: &str,
    server: &str,
    request_overrides: Option<&RequestOverrides>,
    cancel: &CancellationToken,
) -> Result<Option<(serde_json::Value, AudioProbeResult)>, AppError> {
    helper.check_cancelled(cancel)?;
    let mut headers = BTreeMap::new();
    headers.insert("Accept".to_string(), "*/*".to_string());
    headers.insert("Cache-Control".to_string(), "no-cache".to_string());
    headers.insert("Pragma".to_string(), "no-cache".to_string());
    headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
    headers.insert("Referer".to_string(), "https://qqovo.top/room/4SVWQK".to_string());
    headers.insert("Origin".to_string(), "https://qqovo.top".to_string());

    let mut boot_headers = headers.clone();
    boot_headers.insert("Content-Type".to_string(), "application/json".to_string());
    let boot_body = format!("{{\"deviceId\":\"{}\"}}", Uuid::new_v4()).into_bytes();

    let boot_resp = ctx
        .http_client
        .post(
            "https://qqovo.top/api/session/bootstrap",
            HttpRequestOptions {
                source_id: Some(helper.source_id.clone()),
                phase: RequestPhase::Parse,
                base_headers: boot_headers,
                request_overrides: request_overrides.cloned(),
                body: Some(boot_body),
                ..Default::default()
            },
            cancel.clone(),
        )
        .await?;

    let boot_cookies: BTreeMap<String, String> = boot_resp.set_cookies.iter().cloned().collect();
    let boot_json = resp2json(&boot_resp.bytes().await?);
    let api_sign_key = json_as_string(safe_extract_from_dict(&boot_json, &["apiSignKey"]))
        .unwrap_or_default();

    let track_url = format!(
        "https://qqovo.top/api/meting?server={server}&type=url&id={song_id}&quality=lossless"
    );
    let ts = chrono::Utc::now().timestamp().to_string();
    let nonce = Uuid::new_v4().to_string();
    let (_payload, sig) = sign_qqovo_request(&api_sign_key, &track_url, &ts, &nonce);

    let mut signed_headers = headers;
    signed_headers.insert("X-OM-Ts".to_string(), ts);
    signed_headers.insert("X-OM-Nonce".to_string(), nonce);
    signed_headers.insert("X-OM-Sign".to_string(), sig);

    helper.check_cancelled(cancel)?;
    let track_resp = ctx
        .http_client
        .get(
            &track_url,
            HttpRequestOptions {
                source_id: Some(helper.source_id.clone()),
                phase: RequestPhase::Parse,
                base_headers: signed_headers,
                base_cookies: Some(CookieInput::Map(boot_cookies)),
                request_overrides: request_overrides.cloned(),
                ..Default::default()
            },
            cancel.clone(),
        )
        .await?;

    let download_result = resp2json(&track_resp.bytes().await?);
    let download_url = json_as_string(safe_extract_from_dict(&download_result, &["url"]));
    let Some(url) = download_url.filter(|u| u.starts_with("http")) else {
        return Ok(None);
    };
    let probe = helper
        .probe_audio(ctx, &url, RequestPhase::Parse, request_overrides, cancel)
        .await?;
    Ok(Some((download_result, probe)))
}

/// Shared `api.chksz.com` fallback.
pub async fn fetch_chksz(
    helper: &BaseAdapterHelper,
    ctx: &AdapterContext,
    endpoint_url: &str,
    request_overrides: Option<&RequestOverrides>,
    cancel: &CancellationToken,
) -> Result<Option<(serde_json::Value, AudioProbeResult)>, AppError> {
    helper.check_cancelled(cancel)?;
    let mut headers = BTreeMap::new();
    headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
    headers.insert("Referer".to_string(), "https://cp.chksz.top/".to_string());
    headers.insert("Origin".to_string(), "https://cp.chksz.top".to_string());
    headers.insert("Accept".to_string(), "*/*".to_string());

    let resp = ctx
        .http_client
        .get(
            endpoint_url,
            HttpRequestOptions {
                source_id: Some(helper.source_id.clone()),
                phase: RequestPhase::Parse,
                base_headers: headers,
                request_overrides: request_overrides.cloned(),
                ..Default::default()
            },
            cancel.clone(),
        )
        .await?;

    let download_result = resp2json(&resp.bytes().await?);
    let download_url = json_as_string(safe_extract_from_dict(&download_result, &["url"]));
    let Some(url) = download_url.filter(|u| u.starts_with("http")) else {
        return Ok(None);
    };
    let probe = helper
        .probe_audio(ctx, &url, RequestPhase::Parse, request_overrides, cancel)
        .await?;
    Ok(Some((download_result, probe)))
}

/// Shared `haitangw` single-URL query helper (`["data", "url"]`).
pub async fn fetch_haitangw_json(
    helper: &BaseAdapterHelper,
    ctx: &AdapterContext,
    urls: &[String],
    request_overrides: Option<&RequestOverrides>,
    cancel: &CancellationToken,
) -> Result<Option<(serde_json::Value, AudioProbeResult)>, AppError> {
    let mut headers = BTreeMap::new();
    headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());

    for url in urls {
        helper.check_cancelled(cancel)?;
        let resp = match ctx
            .http_client
            .get(
                url,
                HttpRequestOptions {
                    source_id: Some(helper.source_id.clone()),
                    phase: RequestPhase::Parse,
                    base_headers: headers.clone(),
                    request_overrides: request_overrides.cloned(),
                    ..Default::default()
                },
                cancel.clone(),
            )
            .await
        {
            Ok(r) => r,
            Err(err) if err.code == ErrorCode::Cancelled => return Err(err),
            Err(_) => continue,
        };
        let download_result = resp2json(&resp.bytes().await?);
        if let Some(dl_url) =
            json_as_string(safe_extract_from_dict(&download_result, &["data", "url"]))
                .filter(|u| u.starts_with("http"))
        {
            let probe = helper
                .probe_audio(ctx, &dl_url, RequestPhase::Parse, request_overrides, cancel)
                .await?;
            return Ok(Some((download_result, probe)));
        }
    }
    Ok(None)
}
