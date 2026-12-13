//! Declarative JSON-template custom audio resolver engine (Phase 3 / v0.8.0).
//!
//! Lets users plug in custom HTTP JSON resolver endpoints without writing code or scripts:
//! - URL & optional POST body templates with `{source}`, `{source_short}`, `{id}`, `{title}`,
//!   `{artist}`, `{quality}` placeholders
//! - Dot-path JSON extraction (`data.url`, `data.0.url`, `url`, etc.)
//! - Integrated with `HttpClient::health_tracker()` for latency & circuit-breaker observability
//! - Strict cookie isolation (`isolate_cookies = true`) so user platform cookies never leak

use std::collections::BTreeMap;

use serde_json::Value;
use tokio_util::sync::CancellationToken;
use zusic_core::{normalize_ext, CustomResolverConfig, QualityPreference, RequestPhase, SongInfo};
use zusic_net::{clean_lrc, resp2json, HttpClient, HttpRequestOptions};

fn source_short_code(source: &str) -> &'static str {
    match source {
        "NeteaseMusicClient" => "wy",
        "QQMusicClient" => "tx",
        "KuwoMusicClient" => "kw",
        "KugouMusicClient" => "kg",
        "MiguMusicClient" => "mg",
        "BilibiliMusicClient" => "bili",
        "QianqianMusicClient" => "qianqian",
        "XimalayaMusicClient" => "ximalaya",
        _ => "other",
    }
}

fn quality_code(quality: QualityPreference) -> &'static str {
    match quality {
        QualityPreference::LosslessFirst => "flac",
        QualityPreference::High320k => "320k",
        QualityPreference::Standard => "128k",
    }
}

fn percent_encode_component(raw: &str) -> String {
    url::form_urlencoded::byte_serialize(raw.as_bytes()).collect()
}

/// Render a URL or body template using song metadata placeholders.
pub fn render_resolver_template(
    template: &str,
    song: &SongInfo,
    quality: QualityPreference,
    url_encode_values: bool,
) -> String {
    let src = song.source.as_deref().unwrap_or("");
    let src_short = source_short_code(src);
    let id = song.identifier.as_deref().unwrap_or("");
    let title = song.song_name.as_deref().unwrap_or("");
    let artist = song.singers.as_deref().unwrap_or("");
    let qual = quality_code(quality);

    let enc = |v: &str| {
        if url_encode_values {
            percent_encode_component(v)
        } else {
            v.to_string()
        }
    };

    template
        .replace("{source}", &enc(src))
        .replace("{source_short}", &enc(src_short))
        .replace("{id}", &enc(id))
        .replace("{title}", &enc(title))
        .replace("{artist}", &enc(artist))
        .replace("{quality}", &enc(qual))
}

/// Extract a nested JSON value using a dot-separated path (supports array indices like `data.0.url`).
pub fn extract_json_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let trimmed = path.trim().trim_start_matches("$.");
    if trimmed.is_empty() {
        return Some(root);
    }
    let mut cur = root;
    for seg in trimmed.split('.') {
        let key = seg.trim();
        if key.is_empty() {
            continue;
        }
        if let Some(obj) = cur.as_object() {
            cur = obj.get(key)?;
        } else {
            let arr = cur.as_array()?;
            let idx: usize = key.parse().ok()?;
            cur = arr.get(idx)?;
        }
    }
    Some(cur)
}

fn value_as_non_empty_str(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => {
            let t = s.trim();
            (!t.is_empty() && !t.eq_ignore_ascii_case("null")).then(|| t.to_string())
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn resolver_matches_source(cfg: &CustomResolverConfig, source: Option<&str>) -> bool {
    if cfg.target_sources.is_empty() {
        return true;
    }
    let Some(src) = source else {
        return false;
    };
    let short = source_short_code(src);
    cfg.target_sources.iter().any(|t| {
        let tl = t.trim();
        tl.eq_ignore_ascii_case(src) || tl.eq_ignore_ascii_case(short) || tl == "*"
    })
}

/// Attempt to resolve a playable audio URL via configured declarative custom resolvers.
pub async fn resolve_with_custom_resolvers(
    http_client: &HttpClient,
    resolvers: &[CustomResolverConfig],
    song: &SongInfo,
    quality: QualityPreference,
    cancel: &CancellationToken,
) -> Option<SongInfo> {
    for resolver in resolvers {
        if !resolver.enabled || resolver.url_template.trim().is_empty() {
            continue;
        }
        if !resolver_matches_source(resolver, song.source.as_deref()) {
            continue;
        }
        if cancel.is_cancelled() {
            return None;
        }
        if let Ok(resolved) =
            execute_single_custom_resolver(http_client, resolver, song, quality, cancel).await
        {
            return Some(resolved);
        }
    }
    None
}

/// Execute a single custom resolver and return a resolved `SongInfo` or a descriptive error string.
pub async fn execute_single_custom_resolver(
    http_client: &HttpClient,
    resolver: &CustomResolverConfig,
    song: &SongInfo,
    quality: QualityPreference,
    cancel: &CancellationToken,
) -> Result<SongInfo, String> {
    let url = render_resolver_template(&resolver.url_template, song, quality, true);
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("URL 模板渲染后必须以 http:// 或 https:// 开头。".to_string());
    }

    let endpoint_key = format!("custom:{}", resolver.name.trim());
    let Some(permit) = http_client.health_tracker().acquire_attempt(&endpoint_key) else {
        return Err(format!("端点「{}」处于熔断冷却中。", resolver.name));
    };

    let mut headers: BTreeMap<String, String> = resolver.headers.clone();
    let method_upper = resolver.method.trim().to_ascii_uppercase();
    let body = resolver
        .body_template
        .as_deref()
        .filter(|b| !b.trim().is_empty())
        .map(|b| render_resolver_template(b, song, quality, false).into_bytes());
    if method_upper == "POST" && body.is_some() && !headers.contains_key("Content-Type") {
        headers.insert("Content-Type".to_string(), "application/json".to_string());
    }

    let opts = HttpRequestOptions {
        source_id: song.source.clone(),
        phase: RequestPhase::Parse,
        base_headers: headers,
        body,
        timeout_read_s: Some(resolver.timeout_s.clamp(1.0, 60.0)),
        max_retries: Some(0),
        isolate_cookies: true,
        ..Default::default()
    };

    let resp_res = if method_upper == "POST" {
        http_client.post(&url, opts, cancel.clone()).await
    } else {
        http_client.get(&url, opts, cancel.clone()).await
    };

    let resp = match resp_res {
        Ok(r) => r,
        Err(err) => {
            permit.record_failure();
            return Err(format!("请求失败: {}", err.message));
        }
    };

    let bytes = match resp.bytes().await {
        Ok(b) => b,
        Err(err) => {
            permit.record_failure();
            return Err(format!("读取响应失败: {err}"));
        }
    };

    let payload = resp2json(&bytes);
    let url_path = if resolver.url_json_path.trim().is_empty() {
        "data.url"
    } else {
        resolver.url_json_path.trim()
    };
    let Some(audio_url) = extract_json_path(&payload, url_path)
        .and_then(value_as_non_empty_str)
        .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
    else {
        permit.record_no_hit();
        return Err(format!("未在路径 `{url_path}` 提取到有效音频直链。"));
    };

    permit.record_success();

    let mut out = song.clone();
    out.download_url = Some(audio_url.clone());

    if let Some(ext_path) = resolver
        .ext_json_path
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        if let Some(ext) = extract_json_path(&payload, ext_path)
            .and_then(value_as_non_empty_str)
            .and_then(|e| normalize_ext(Some(&e)))
        {
            out.ext = Some(ext);
        }
    }
    if out.ext.is_none() {
        let lower = audio_url.to_ascii_lowercase();
        let guessed = if lower.contains(".flac") {
            "flac"
        } else if lower.contains(".m4a") {
            "m4a"
        } else if lower.contains(".wav") {
            "wav"
        } else {
            "mp3"
        };
        out.ext = Some(guessed.to_string());
    }

    if let Some(br_path) = resolver
        .bitrate_json_path
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        if let Some(br) = extract_json_path(&payload, br_path).and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        }) {
            out.bitrate = Some(br as u32);
        }
    }

    if let Some(lrc_path) = resolver
        .lyric_json_path
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        if let Some(raw_lrc) =
            extract_json_path(&payload, lrc_path).and_then(value_as_non_empty_str)
        {
            let cleaned = clean_lrc(Some(&raw_lrc));
            if !cleaned.is_empty() && cleaned != "NULL" {
                out.lyric = Some(cleaned);
            }
        }
    }

    if let Some(obj) = out.raw_data.as_object_mut() {
        obj.insert(
            "zusic_custom_resolver".to_string(),
            Value::String(resolver.name.clone()),
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;
    use zusic_core::AppConfig;
    use zusic_net::{MockTransport, TransportResponse};

    use super::*;

    #[tokio::test]
    async fn test_custom_resolver_template_json_path_and_health_tracking() {
        let payload = json!({
            "code": 200,
            "data": [{
                "url": "https://cdn.custom.test/audio/186016.flac",
                "type": "flac",
                "br": 999,
                "lrc": "[00:01.00]自定义歌词"
            }]
        });
        let transport = Arc::new(MockTransport::from_responses(vec![Ok(
            TransportResponse::from_bytes(
                200,
                "https://resolver.test/api?src=wy&id=186016&q=flac",
                BTreeMap::new(),
                payload.to_string().into_bytes(),
            ),
        )]));
        let client = HttpClient::with_transport(AppConfig::default(), transport);

        let resolver = CustomResolverConfig {
            id: "r1".to_string(),
            name: "MyResolver".to_string(),
            enabled: true,
            target_sources: vec!["NeteaseMusicClient".to_string()],
            method: "GET".to_string(),
            url_template: "https://resolver.test/api?src={source_short}&id={id}&q={quality}"
                .to_string(),
            url_json_path: "data.0.url".to_string(),
            ext_json_path: Some("data.0.type".to_string()),
            bitrate_json_path: Some("data.0.br".to_string()),
            lyric_json_path: Some("data.0.lrc".to_string()),
            ..Default::default()
        };
        let song = SongInfo {
            source: Some("NeteaseMusicClient".to_string()),
            identifier: Some("186016".to_string()),
            song_name: Some("晴天".to_string()),
            singers: Some("周杰伦".to_string()),
            ..Default::default()
        };

        let resolved = resolve_with_custom_resolvers(
            &client,
            &[resolver],
            &song,
            QualityPreference::LosslessFirst,
            &CancellationToken::new(),
        )
        .await
        .expect("custom resolver should succeed");

        assert_eq!(
            resolved.download_url.as_deref(),
            Some("https://cdn.custom.test/audio/186016.flac")
        );
        assert_eq!(resolved.ext.as_deref(), Some("flac"));
        assert_eq!(resolved.bitrate, Some(999));
        assert!(resolved.lyric.as_deref().unwrap().contains("自定义歌词"));

        let snap = client.health_tracker().snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].endpoint, "custom:MyResolver");
        assert_eq!(snap[0].success_count, 1);
        assert!(!snap[0].circuit_open);
    }
}
