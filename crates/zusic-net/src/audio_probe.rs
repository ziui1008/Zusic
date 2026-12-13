//! Async audio link probing routing all requests through `HttpClient`.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;
use url::Url;

use zusic_core::{
    is_valid_audio_ext, normalize_ext, AppError, AudioProbeResult, CookieInput, ErrorCode,
    RequestOverrides, RequestPhase,
};

use crate::http_client::{HttpClient, HttpRequestOptions, DEFAULT_USER_AGENT};
use crate::text::byte2mb;

const AUDIO_MIME_EXTRA: &[&str] = &[
    "application/octet-stream",
    "application/flac",
    "application/ogg",
    "application/vnd.apple.mpegurl",
    "application/x-flac",
    "application/x-mpegurl",
    "video/mp4",
];

pub fn mime_to_preferred_ext(mime: &str) -> Option<&'static str> {
    match mime {
        "audio/mpeg" | "audio/mp3" => Some("mp3"),
        "audio/wav" | "audio/wave" | "audio/x-wav" => Some("wav"),
        "audio/flac" | "audio/x-flac" | "application/flac" | "application/x-flac" => Some("flac"),
        "audio/aac" | "audio/x-aac" => Some("aac"),
        "audio/ogg" | "audio/x-ogg" | "application/ogg" => Some("ogg"),
        "audio/opus" => Some("opus"),
        "audio/mp4" | "audio/x-m4a" | "audio/x-m4p" | "video/mp4" => Some("m4a"),
        "application/x-mpegurl" | "application/vnd.apple.mpegurl" => Some("m3u8"),
        _ => None,
    }
}

pub struct AudioProbe {
    pub http_client: Arc<HttpClient>,
    pub default_headers: BTreeMap<String, String>,
    pub default_cookies: BTreeMap<String, String>,
}

impl AudioProbe {
    pub fn new(http_client: Arc<HttpClient>) -> Self {
        let mut default_headers = BTreeMap::new();
        default_headers.insert("Accept".to_string(), "*/*".to_string());
        default_headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
        Self {
            http_client,
            default_headers,
            default_cookies: BTreeMap::new(),
        }
    }

    pub fn normalize_ctype(content_type: Option<&str>) -> Option<String> {
        let raw = content_type?;
        let part = raw.split(';').next()?.trim().to_ascii_lowercase();
        if part.is_empty() {
            None
        } else {
            Some(part)
        }
    }

    pub fn is_audio_mime(content_type: Option<&str>) -> bool {
        let Some(ctype) = Self::normalize_ctype(content_type) else {
            return false;
        };
        ctype.starts_with("audio/") || AUDIO_MIME_EXTRA.contains(&ctype.as_str())
    }

    pub fn parse_size_from_headers(headers: &BTreeMap<String, String>) -> Option<u64> {
        Self::parse_size_from_headers_with_status(headers, 200)
    }

    pub fn parse_size_from_headers_with_status(
        headers: &BTreeMap<String, String>,
        status_code: u16,
    ) -> Option<u64> {
        if let Some((_, cr)) = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-range"))
        {
            if let Some((_, total)) = cr.rsplit_once('/') {
                if let Ok(n) = total.trim().parse::<u64>() {
                    return Some(n);
                }
            }
        }
        // On HTTP 206 Partial Content with unknown total (`Content-Range: bytes .../*`),
        // `Content-Length` is only the slice size (e.g. 8192 bytes), never the full file size.
        if status_code == 206 {
            return None;
        }
        if let Some((_, cl)) = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        {
            if let Ok(n) = cl.trim().parse::<u64>() {
                return Some(n);
            }
        }
        None
    }

    pub fn extract_suffix_from_url(raw_url: Option<&str>) -> Option<String> {
        let u = raw_url?.trim();
        if u.is_empty() {
            return None;
        }
        let parsed = Url::parse(u).ok()?;
        let path = parsed.path();
        let last_seg = path.rsplit('/').next()?;
        let decoded = percent_decode(last_seg);
        let ext = Path::new(&decoded).extension()?.to_str()?;
        let lower = ext.to_ascii_lowercase();
        if lower.is_empty() {
            None
        } else {
            Some(lower)
        }
    }

    pub fn extract_filename_from_cd(content_disposition: Option<&str>) -> Option<String> {
        let cd = content_disposition?;
        let mut fallback: Option<String> = None;
        for part in cd.split(';').map(str::trim) {
            let lower = part.to_ascii_lowercase();
            if lower.starts_with("filename*=") {
                if let Some((_, val)) = part.split_once('=') {
                    let cleaned = val
                        .split_once("''")
                        .map(|(_, after)| after)
                        .unwrap_or(val)
                        .trim_matches('"');
                    return Some(percent_decode(cleaned));
                }
            } else if lower.starts_with("filename=") && fallback.is_none() {
                if let Some((_, val)) = part.split_once('=') {
                    fallback = Some(val.trim().trim_matches('"').to_string());
                }
            }
        }
        fallback
    }

    fn is_explicitly_non_audio_ctype(normalized_ctype: Option<&str>) -> bool {
        let Some(ct) = normalized_ctype else {
            return false;
        };
        if ct.contains("mpegurl") {
            return false;
        }
        ct.starts_with("text/")
            || ct.starts_with("image/")
            || matches!(
                ct,
                "application/json"
                    | "application/xml"
                    | "application/xhtml+xml"
                    | "application/javascript"
            )
    }

    fn sample_looks_like_text_or_html(sample_bytes: &[u8]) -> bool {
        let trimmed = sample_bytes
            .iter()
            .copied()
            .skip_while(|b| b.is_ascii_whitespace())
            .take(32)
            .collect::<Vec<u8>>();
        if trimmed.is_empty() {
            return false;
        }
        let lower = String::from_utf8_lossy(&trimmed).to_ascii_lowercase();
        lower.starts_with("<!doctype")
            || lower.starts_with("<html")
            || lower.starts_with("<?xml")
            || lower.starts_with("{\"")
            || lower.starts_with("[{\"")
    }

    pub fn infer_ext(
        &self,
        original_url: &str,
        final_url: Option<&str>,
        content_type: Option<&str>,
        content_disposition: Option<&str>,
        sample_bytes: &[u8],
        reason: &mut Vec<String>,
    ) -> Option<(String, &'static str)> {
        let normalized_ctype = Self::normalize_ctype(content_type);
        let url_is_m3u8 = Self::extract_suffix_from_url(Some(original_url)).as_deref()
            == Some("m3u8")
            || Self::extract_suffix_from_url(final_url).as_deref() == Some("m3u8");
        if !url_is_m3u8 {
            if Self::sample_looks_like_text_or_html(sample_bytes) {
                reason.push("sample_bytes looks like HTML/JSON/XML error payload".to_string());
                return None;
            }
            if Self::is_explicitly_non_audio_ctype(normalized_ctype.as_deref()) {
                if let Some(kind) = infer::get(sample_bytes) {
                    let ext = normalize_ext(Some(kind.extension()));
                    if is_valid_audio_ext(ext.as_deref()) {
                        return ext.map(|e| (e, "infer::get(bytes)"));
                    }
                }
                reason.push(format!(
                    "rejected non-audio content_type {:?}",
                    normalized_ctype
                ));
                return None;
            }
        }

        let mut candidates: Vec<(&'static str, Option<String>)> = vec![
            (
                "url(original_url_suffix)",
                Self::extract_suffix_from_url(Some(original_url)),
            ),
            (
                "url(final_url_suffix)",
                Self::extract_suffix_from_url(final_url),
            ),
        ];

        if let Some(cd_name) = Self::extract_filename_from_cd(content_disposition) {
            let ext = Path::new(&cd_name)
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_string);
            candidates.push(("url(content_disposition_filename)", ext));
        }

        let orig_mime =
            mime_guess::from_path(original_url.split('?').next().unwrap_or(original_url))
                .first_raw()
                .map(|m| m.to_ascii_lowercase())
                .unwrap_or_default();
        let final_mime = final_url
            .and_then(|u| {
                mime_guess::from_path(u.split('?').next().unwrap_or(u))
                    .first_raw()
                    .map(|m| m.to_ascii_lowercase())
            })
            .unwrap_or_default();

        candidates.push((
            "mime_guess(original_url)",
            mime_to_preferred_ext(&orig_mime).map(str::to_string),
        ));
        candidates.push((
            "mime_guess(final_url)",
            mime_to_preferred_ext(&final_mime).map(str::to_string),
        ));
        candidates.push((
            "mime_to_preferred_ext(content_type)",
            normalized_ctype
                .as_deref()
                .and_then(mime_to_preferred_ext)
                .map(str::to_string),
        ));

        if let Some(ref ctype) = normalized_ctype {
            if let Some(exts) = mime_guess::get_mime_extensions_str(ctype) {
                for &raw in exts {
                    let mapped =
                        if raw == "mp4" && matches!(ctype.as_str(), "audio/mp4" | "video/mp4") {
                            "m4a"
                        } else {
                            raw
                        };
                    candidates.push((
                        "mime_guess::get_mime_extensions(content_type)",
                        Some(mapped.to_string()),
                    ));
                }
            }
        }

        for (strategy, raw_ext) in candidates {
            let norm = normalize_ext(raw_ext.as_deref());
            if is_valid_audio_ext(norm.as_deref()) {
                return norm.map(|e| (e, strategy));
            }
            reason.push(format!(
                "{strategy} -> {:?} (invalid or non-audio ext)",
                raw_ext
            ));
        }

        if sample_bytes.is_empty() {
            reason.push("byte sniff skipped: empty sample bytes".to_string());
            return None;
        }

        if let Some(kind) = infer::get(sample_bytes) {
            let mut ext = normalize_ext(Some(kind.extension()));
            if ext.as_deref() == Some("mp4") {
                let norm_ct = Self::normalize_ctype(content_type);
                let is_generic_or_audio = norm_ct.is_none()
                    || Self::is_audio_mime(content_type)
                    || matches!(
                        norm_ct.as_deref(),
                        Some("application/octet-stream" | "binary/octet-stream")
                    );
                if is_generic_or_audio {
                    ext = Some("m4a".to_string());
                }
            }
            if is_valid_audio_ext(ext.as_deref()) {
                return ext.map(|e| (e, "infer::get(bytes)"));
            }
            reason.push(format!(
                "infer::get(bytes) -> {:?} (invalid or non-audio ext)",
                ext
            ));
        } else {
            reason.push("infer::get(bytes) -> None".to_string());
        }

        None
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn probe(
        &self,
        url: &str,
        source_id: Option<&str>,
        phase: RequestPhase,
        base_headers: Option<&BTreeMap<String, String>>,
        base_cookies: Option<&BTreeMap<String, String>>,
        request_overrides: Option<&RequestOverrides>,
        cancel: CancellationToken,
    ) -> Result<AudioProbeResult, AppError> {
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("AudioProbe cancelled.", source_id));
        }

        let mut result = AudioProbeResult {
            original_download_url: url.to_string(),
            download_url: url.to_string(),
            ..Default::default()
        };
        let mut reason = Vec::new();

        let mut eff_headers = self.default_headers.clone();
        if let Some(bh) = base_headers {
            for (k, v) in bh {
                eff_headers.insert(k.clone(), v.clone());
            }
        }
        let mut eff_cookies = self.default_cookies.clone();
        if let Some(bc) = base_cookies {
            for (k, v) in bc {
                eff_cookies.insert(k.clone(), v.clone());
            }
        }

        let (probe_connect_cap, probe_read_cap) = if phase != RequestPhase::Download {
            (Some(3.0), Some(5.0))
        } else {
            (None, None)
        };

        // 1) HEAD probe
        let head_opts = HttpRequestOptions {
            source_id: source_id.map(str::to_string),
            phase,
            base_headers: eff_headers.clone(),
            base_cookies: if eff_cookies.is_empty() {
                None
            } else {
                Some(CookieInput::Map(eff_cookies.clone()))
            },
            request_overrides: request_overrides.cloned(),
            allow_redirects: true,
            raise_for_status: false,
            max_retries: Some(1),
            timeout_connect_s: probe_connect_cap,
            timeout_read_s: probe_read_cap,
            isolate_cookies: true,
            ..Default::default()
        };

        let mut head_not_found = false;
        match self.http_client.head(url, head_opts, cancel.clone()).await {
            Ok(resp) => {
                let status_code = resp.status_code;
                let final_url = if resp.url.is_empty() {
                    url.to_string()
                } else {
                    resp.url.clone()
                };
                let ctype = resp.header("content-type").map(str::to_string);
                let cd = resp.header("content-disposition").map(str::to_string);
                let size_bytes =
                    Self::parse_size_from_headers_with_status(&resp.headers, status_code)
                        .unwrap_or(0);

                result.status_code = status_code;
                result.download_url = final_url.clone();
                result.ctype = ctype.clone().unwrap_or_else(|| "NULL".to_string());
                result.file_size_bytes = size_bytes;
                result.file_size = byte2mb(size_bytes);

                if !(200..300).contains(&status_code) {
                    reason.push(format!("HEAD returned non-2xx status: {status_code}"));
                    result.method = "reqwest.head".to_string();
                    if matches!(status_code, 404 | 410) {
                        head_not_found = true;
                    }
                } else {
                    reason.push(format!(
                        "HEAD success: status={status_code}, ctype={:?}, final_url={:?}",
                        ctype, final_url
                    ));
                    if let Some((ext, ext_method)) = self.infer_ext(
                        url,
                        Some(&final_url),
                        ctype.as_deref(),
                        cd.as_deref(),
                        &[],
                        &mut reason,
                    ) {
                        result.ext = ext;
                        result.ok = true;
                        result.method = format!("requests.head + {ext_method}");
                        result.reason = reason;
                        return Ok(result);
                    }
                    reason.push(
                        "HEAD succeeded but could not infer a valid audio ext; fallback to GET."
                            .to_string(),
                    );
                }
            }
            Err(err) if err.code == ErrorCode::Cancelled => return Err(err),
            Err(err) => reason.push(format!("HEAD error: {err}")),
        }

        if head_not_found {
            result.reason = reason;
            return Ok(result);
        }

        if cancel.is_cancelled() {
            return Err(AppError::cancelled("AudioProbe cancelled.", source_id));
        }

        // 2) GET stream fallback (read up to 8192 bytes using Range to preserve keep-alive)
        if !eff_headers.keys().any(|k| k.eq_ignore_ascii_case("range")) {
            eff_headers.insert("Range".to_string(), "bytes=0-8191".to_string());
        }
        let get_opts = HttpRequestOptions {
            source_id: source_id.map(str::to_string),
            phase,
            base_headers: eff_headers,
            base_cookies: if eff_cookies.is_empty() {
                None
            } else {
                Some(CookieInput::Map(eff_cookies))
            },
            request_overrides: request_overrides.cloned(),
            allow_redirects: true,
            stream: true,
            raise_for_status: false,
            max_retries: Some(1),
            timeout_connect_s: probe_connect_cap,
            timeout_read_s: probe_read_cap,
            isolate_cookies: true,
            ..Default::default()
        };

        match self
            .http_client
            .get_stream(url, get_opts, cancel.clone())
            .await
        {
            Ok(mut resp) => {
                let status_code = resp.status_code;
                let final_url = if resp.url.is_empty() {
                    url.to_string()
                } else {
                    resp.url.clone()
                };
                let ctype = resp.header("content-type").map(str::to_string);
                let cd = resp.header("content-disposition").map(str::to_string);
                let size_bytes =
                    Self::parse_size_from_headers_with_status(&resp.headers, status_code)
                        .unwrap_or(0);

                result.status_code = status_code;
                result.download_url = final_url.clone();
                result.ctype = ctype.clone().unwrap_or_else(|| "NULL".to_string());
                result.file_size_bytes = size_bytes;
                result.file_size = byte2mb(size_bytes);

                if !(200..300).contains(&status_code) {
                    reason.push(format!("GET returned non-2xx status: {status_code}"));
                    result.method = "requests.get".to_string();
                } else {
                    reason.push(format!(
                        "GET success: status={status_code}, ctype={:?}, final_url={:?}",
                        ctype, final_url
                    ));
                    match resp.sample_bytes(8192, &cancel).await {
                        Ok(sample_bytes) => {
                            if let Some((ext, ext_method)) = self.infer_ext(
                                url,
                                Some(&final_url),
                                ctype.as_deref(),
                                cd.as_deref(),
                                &sample_bytes,
                                &mut reason,
                            ) {
                                result.ext = ext;
                                result.ok = true;
                                result.method = format!("requests.get(stream) + {ext_method}");
                            } else {
                                reason.push(
                                    "GET succeeded but still could not infer a valid audio ext."
                                        .to_string(),
                                );
                                result.method =
                                    "requests.get(stream) + ext_inference_failed".to_string();
                            }
                        }
                        Err(err) if err.code == ErrorCode::Cancelled => return Err(err),
                        Err(err) => {
                            reason.push(format!("GET error: {}", err.message));
                        }
                    }
                }
            }
            Err(err) if err.code == ErrorCode::Cancelled => return Err(err),
            Err(err) => reason.push(format!("GET error: {err}")),
        }

        result.reason = reason;
        if result.method.is_empty() {
            result.method = "HEAD -> GET".to_string();
        }
        Ok(result)
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
