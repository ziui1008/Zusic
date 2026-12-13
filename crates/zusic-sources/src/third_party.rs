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

use zusic_core::{
    AppError, AudioProbeResult, CookieInput, ErrorCode, RequestOverrides, RequestPhase,
};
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
    let mut mac =
        HmacSha256::new_from_slice(api_sign_key.as_bytes()).expect("HMAC accepts any key length");
    mac.update(payload.as_bytes());
    let sig = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    (payload, sig)
}

/// Builds fast-fail `HttpRequestOptions` (`2.0s` connect / `3.5s` read / `0` retries) for
/// third-party fallback endpoints while honoring non-sensitive caller `request_overrides`
/// (stripping cookies and `Authorization` headers to prevent credential leakage).
/// The outer endpoint chain already provides multi-provider fallback, so retrying a dead
/// endpoint in-place would only double tail latency.
pub fn third_party_request_options(
    source_id: &str,
    base_headers: BTreeMap<String, String>,
    request_overrides: Option<&RequestOverrides>,
) -> HttpRequestOptions {
    let sanitized_overrides = request_overrides.map(|ro| {
        let mut clean = ro.clone();
        clean.cookies = None;
        clean.headers.retain(|k, _| {
            !k.eq_ignore_ascii_case("cookie") && !k.eq_ignore_ascii_case("authorization")
        });
        clean
    });
    HttpRequestOptions {
        source_id: Some(source_id.to_string()),
        phase: RequestPhase::Parse,
        base_headers,
        request_overrides: sanitized_overrides,
        max_retries: Some(0),
        timeout_connect_s: Some(2.0),
        timeout_read_s: Some(3.5),
        isolate_cookies: true,
        ..Default::default()
    }
}

/// Parses an HTTP payload with `resp2json`, rejecting empty/HTML/non-JSON payloads.
pub fn parse_json_payload(bytes: &[u8]) -> Result<serde_json::Value, AppError> {
    let val = resp2json(bytes);
    if val.as_object().is_some_and(|m| m.is_empty()) {
        let trimmed = String::from_utf8_lossy(bytes);
        let t = trimmed.trim().trim_start_matches('\u{feff}').trim();
        if t != "{}" {
            return Err(AppError::new(
                ErrorCode::ParseFailed,
                "Endpoint returned empty or non-JSON payload",
            ));
        }
    }
    Ok(val)
}

/// Classifies whether an error from an endpoint warrants recording a circuit-breaker failure.
///
/// Only transport/network/timeout errors, HTTP `>= 500`, `403`, `429`, and corrupt/non-JSON
/// payload errors count as endpoint failures.
pub fn is_endpoint_failure_error(err: &AppError) -> bool {
    if err.code == ErrorCode::Cancelled {
        return false;
    }
    let msg = err.message.as_str();
    let mut search_from = 0usize;
    while let Some(rel) = msg[search_from..].find("HTTP ") {
        let code_start = search_from + rel + 5;
        let rest = &msg[code_start..];
        if let Some(token) = rest.split_whitespace().next() {
            if token.len() == 3 && token.bytes().all(|b| b.is_ascii_digit()) {
                if let Ok(code) = token.parse::<u16>() {
                    if (400..500).contains(&code) {
                        return code == 403 || code == 429;
                    }
                    return code >= 500;
                }
            }
        }
        search_from = code_start;
    }
    true
}

#[derive(Debug)]
pub enum EndpointAttempt<T> {
    Skipped,
    Hit(T),
    NoHit(T),
    Failed,
}

/// Executes a third-party endpoint attempt guarded by `EndpointHealthTracker`.
pub async fn run_endpoint_attempt<T, F, Fut>(
    ctx: &AdapterContext,
    key: &str,
    bypass_circuit: bool,
    is_hit: impl Fn(&T) -> bool,
    op: F,
) -> Result<EndpointAttempt<T>, AppError>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<T, AppError>>,
{
    let tracker = ctx.http_client.health_tracker();
    let permit = if bypass_circuit {
        None
    } else {
        match tracker.acquire_attempt(key) {
            Some(p) => Some(p),
            None => return Ok(EndpointAttempt::Skipped),
        }
    };

    match op().await {
        Ok(val) => {
            if is_hit(&val) {
                if let Some(p) = permit {
                    p.record_success();
                } else {
                    tracker.record_success(key);
                }
                Ok(EndpointAttempt::Hit(val))
            } else {
                if let Some(p) = permit {
                    p.record_no_hit();
                }
                Ok(EndpointAttempt::NoHit(val))
            }
        }
        Err(err) if err.code == ErrorCode::Cancelled => {
            // Dropping `permit` releases ONLY its own half-open probe generation; bypass_circuit
            // does not touch other callers' active probes.
            drop(permit);
            Err(err)
        }
        Err(err) => {
            if is_endpoint_failure_error(&err) {
                if let Some(p) = permit {
                    p.record_failure();
                } else {
                    tracker.record_failure(key);
                }
            } else {
                drop(permit);
            }
            Ok(EndpointAttempt::Failed)
        }
    }
}

/// Shared `music.lzmhhh.com` fallback (`provider_type` = `"wy"` | `"qq"` | `"kg"`).
pub(crate) async fn fetch_lzmhhh_raw(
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
    headers.insert(
        "Referer".to_string(),
        "https://music.lzmhhh.com/".to_string(),
    );
    headers.insert("Origin".to_string(), "https://music.lzmhhh.com".to_string());
    headers.insert(
        "Content-Type".to_string(),
        "application/x-www-form-urlencoded".to_string(),
    );
    let body = encode_form_pairs([("id", song_id), ("type", provider_type)]).into_bytes();

    let mut opts = third_party_request_options(&helper.source_id, headers, request_overrides);
    opts.body = Some(body);

    let resp = ctx
        .http_client
        .post(
            "https://music.lzmhhh.com/api/music/url",
            opts,
            cancel.clone(),
        )
        .await?;

    let download_result = parse_json_payload(&resp.bytes().await?)?;
    let download_url = json_as_string(safe_extract_from_dict(&download_result, &["data"]));
    let Some(url) = download_url.filter(|u| u.starts_with("http")) else {
        return Ok(None);
    };
    let probe = helper
        .probe_audio(ctx, &url, RequestPhase::Parse, request_overrides, cancel)
        .await?;
    Ok(Some((download_result, probe)))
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
    match run_endpoint_attempt(
        ctx,
        "third_party:lzmhhh",
        false,
        |opt: &Option<(serde_json::Value, AudioProbeResult)>| {
            opt.as_ref().is_some_and(|(_, probe)| probe.ok)
        },
        || {
            fetch_lzmhhh_raw(
                helper,
                ctx,
                song_id,
                provider_type,
                request_overrides,
                cancel,
            )
        },
    )
    .await?
    {
        EndpointAttempt::Hit(v) => Ok(v),
        EndpointAttempt::NoHit(_) | EndpointAttempt::Skipped | EndpointAttempt::Failed => Ok(None),
    }
}

/// Shared `qqovo.top` fallback (`server` = `"tencent"` | `"kugou"`).
pub(crate) async fn fetch_qqovo_raw(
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
    headers.insert(
        "Referer".to_string(),
        "https://qqovo.top/room/4SVWQK".to_string(),
    );
    headers.insert("Origin".to_string(), "https://qqovo.top".to_string());

    const QQOVO_BOOTSTRAP_CACHE_KEY: &str = "bootstrap:qqovo";
    let (api_sign_key, boot_cookies, used_cache) =
        if let Some(cached) = ctx.http_client.get_cached_value(QQOVO_BOOTSTRAP_CACHE_KEY) {
            let key = json_as_string(cached.get("apiSignKey")).unwrap_or_default();
            let cookies: BTreeMap<String, String> = cached
                .get("cookies")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            (key, cookies, true)
        } else {
            let mut boot_headers = headers.clone();
            boot_headers.insert("Content-Type".to_string(), "application/json".to_string());
            let boot_body = format!("{{\"deviceId\":\"{}\"}}", Uuid::new_v4()).into_bytes();

            let mut boot_opts =
                third_party_request_options(&helper.source_id, boot_headers, request_overrides);
            boot_opts.body = Some(boot_body);

            let boot_resp = ctx
                .http_client
                .post(
                    "https://qqovo.top/api/session/bootstrap",
                    boot_opts,
                    cancel.clone(),
                )
                .await?;

            let boot_cookies: BTreeMap<String, String> =
                boot_resp.set_cookies.iter().cloned().collect();
            let boot_json = parse_json_payload(&boot_resp.bytes().await?)?;
            let api_sign_key = json_as_string(safe_extract_from_dict(&boot_json, &["apiSignKey"]))
                .unwrap_or_default();

            if !api_sign_key.is_empty() || !boot_cookies.is_empty() {
                ctx.http_client.set_cached_value(
                    QQOVO_BOOTSTRAP_CACHE_KEY,
                    serde_json::json!({
                        "apiSignKey": api_sign_key,
                        "cookies": boot_cookies,
                    }),
                    crate::base::BOOTSTRAP_CACHE_TTL,
                );
            }
            (api_sign_key, boot_cookies, false)
        };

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
    let mut track_opts =
        third_party_request_options(&helper.source_id, signed_headers, request_overrides);
    track_opts.base_cookies = Some(CookieInput::Map(boot_cookies));

    let track_resp = match ctx
        .http_client
        .get(&track_url, track_opts, cancel.clone())
        .await
    {
        Ok(r) => r,
        Err(err) => {
            if used_cache {
                ctx.http_client
                    .invalidate_cached_value(QQOVO_BOOTSTRAP_CACHE_KEY);
            }
            return Err(err);
        }
    };

    let download_result = parse_json_payload(&track_resp.bytes().await?)?;
    let download_url = json_as_string(safe_extract_from_dict(&download_result, &["url"]));
    let Some(url) = download_url.filter(|u| u.starts_with("http")) else {
        if used_cache {
            ctx.http_client
                .invalidate_cached_value(QQOVO_BOOTSTRAP_CACHE_KEY);
        }
        return Ok(None);
    };
    let probe = helper
        .probe_audio(ctx, &url, RequestPhase::Parse, request_overrides, cancel)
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
    match run_endpoint_attempt(
        ctx,
        "third_party:qqovo",
        false,
        |opt: &Option<(serde_json::Value, AudioProbeResult)>| {
            opt.as_ref().is_some_and(|(_, probe)| probe.ok)
        },
        || fetch_qqovo_raw(helper, ctx, song_id, server, request_overrides, cancel),
    )
    .await?
    {
        EndpointAttempt::Hit(v) => Ok(v),
        EndpointAttempt::NoHit(_) | EndpointAttempt::Skipped | EndpointAttempt::Failed => Ok(None),
    }
}

/// Shared `api.chksz.com` fallback.
pub(crate) async fn fetch_chksz_raw(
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

    let opts = third_party_request_options(&helper.source_id, headers, request_overrides);
    let resp = ctx
        .http_client
        .get(endpoint_url, opts, cancel.clone())
        .await?;

    let download_result = parse_json_payload(&resp.bytes().await?)?;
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
    match run_endpoint_attempt(
        ctx,
        "third_party:chksz",
        false,
        |opt: &Option<(serde_json::Value, AudioProbeResult)>| {
            opt.as_ref().is_some_and(|(_, probe)| probe.ok)
        },
        || fetch_chksz_raw(helper, ctx, endpoint_url, request_overrides, cancel),
    )
    .await?
    {
        EndpointAttempt::Hit(v) => Ok(v),
        EndpointAttempt::NoHit(_) | EndpointAttempt::Skipped | EndpointAttempt::Failed => Ok(None),
    }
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
    let mut last_err: Option<AppError> = None;
    let mut had_valid_json = false;

    for url in urls {
        helper.check_cancelled(cancel)?;
        let opts =
            third_party_request_options(&helper.source_id, headers.clone(), request_overrides);
        let resp = match ctx.http_client.get(url, opts, cancel.clone()).await {
            Ok(r) => r,
            Err(err) if err.code == ErrorCode::Cancelled => return Err(err),
            Err(err) => {
                last_err = Some(err);
                continue;
            }
        };
        let bytes = match resp.bytes().await {
            Ok(b) => b,
            Err(err) if err.code == ErrorCode::Cancelled => return Err(err),
            Err(err) => {
                last_err = Some(err);
                continue;
            }
        };
        let download_result = match parse_json_payload(&bytes) {
            Ok(v) => v,
            Err(err) => {
                last_err = Some(err);
                continue;
            }
        };
        had_valid_json = true;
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
    if !had_valid_json {
        if let Some(err) = last_err {
            return Err(err);
        }
    }
    Ok(None)
}
