//! NetEase Cloud Music adapter matching `musicdl 2.14.2`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes128Gcm, Aes256Gcm, Nonce};
use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use hmac::{Hmac, Mac};
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Value};
use sha2::Sha256;
use tokio_util::sync::CancellationToken;
use url::Url;

use zusic_core::{
    is_valid_audio_ext, normalize_ext, AppError, AudioProbeResult, ErrorCode, PlaylistResult,
    QualityPreference, RequestOverrides, RequestPhase, SongInfo,
};
use zusic_net::{
    byte2mb, clean_lrc, extract_duration_seconds_from_lrc, host_matches_suffix, legalize_string,
    obtain_hostname, resp2json, safe_extract_from_dict, DEFAULT_USER_AGENT, NETEASE_MUSIC_HOSTS,
};

use crate::base::{
    build_metadata_song_info, build_song_info, encode_form_pairs, is_meta_checked, json_as_f64,
    json_as_string, mark_meta_checked, merge_resolved_playable, AdapterContext, BaseAdapterHelper,
    ProgressCallback, SearchOptions, SourceAdapter, SourceMetadata, BOOTSTRAP_CACHE_TTL,
};
use crate::crypto_netease::{
    EapiCryptoUtils, DEFAULT_COOKIES, HIGH320K_QUALITIES, MUSIC_QUALITIES, STANDARD_QUALITIES,
};

fn netease_qualities_for_preference(quality: QualityPreference) -> &'static [&'static str] {
    match quality {
        QualityPreference::LosslessFirst => MUSIC_QUALITIES,
        QualityPreference::High320k => HIGH320K_QUALITIES,
        QualityPreference::Standard => STANDARD_QUALITIES,
    }
}
use crate::third_party::{
    fetch_lzmhhh_raw, parse_duration_text_to_seconds, parse_json_payload, run_endpoint_attempt,
    third_party_request_options, EndpointAttempt,
};

type HmacSha256 = Hmac<Sha256>;

const NON_PLAYLIST_SEGMENTS: &[&str] = &[
    "song", "album", "artist", "mv", "dj", "program", "radio", "user",
];

static RE_OUTER_URL: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^https://music\.163\.com/song/media/outer/url\?id=").unwrap());

/// Compute HMAC-SHA256 signature for `music.znnu.com`.
pub fn znnu_sign_params(
    hmac_secret: &[u8],
    params: &BTreeMap<String, String>,
    ts: i64,
    domain: &str,
) -> String {
    let mut msg = format!("{ts}{domain}");
    for (k, v) in params {
        if !matches!(k.as_str(), "signature" | "timestamp" | "domain" | "ver") {
            msg.push_str(k);
            msg.push('=');
            msg.push_str(v);
        }
    }
    let mut mac =
        <HmacSha256 as Mac>::new_from_slice(hmac_secret).expect("HMAC accepts any key length");
    mac.update(msg.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// Decrypt AES-GCM payload returned by `music.znnu.com`.
pub fn znnu_aes_gcm_decrypt(
    key: &[u8],
    iv: &[u8],
    ciphertext: &[u8],
    tag: &[u8],
) -> Result<Vec<u8>, AppError> {
    if iv.len() != 12 {
        return Err(AppError::new(
            ErrorCode::ParseFailed,
            "Invalid AES-GCM IV length",
        ));
    }
    let mut combined = Vec::with_capacity(ciphertext.len() + tag.len());
    combined.extend_from_slice(ciphertext);
    combined.extend_from_slice(tag);
    let nonce = Nonce::from_slice(iv);

    match key.len() {
        16 => {
            let cipher = Aes128Gcm::new_from_slice(key).map_err(|e| {
                AppError::new(ErrorCode::ParseFailed, format!("Invalid AES-128 key: {e}"))
            })?;
            cipher.decrypt(nonce, combined.as_slice()).map_err(|e| {
                AppError::new(
                    ErrorCode::ParseFailed,
                    format!("AES-GCM decrypt failed: {e}"),
                )
            })
        }
        32 => {
            let cipher = Aes256Gcm::new_from_slice(key).map_err(|e| {
                AppError::new(ErrorCode::ParseFailed, format!("Invalid AES-256 key: {e}"))
            })?;
            cipher.decrypt(nonce, combined.as_slice()).map_err(|e| {
                AppError::new(
                    ErrorCode::ParseFailed,
                    format!("AES-GCM decrypt failed: {e}"),
                )
            })
        }
        _ => Err(AppError::new(
            ErrorCode::ParseFailed,
            "Unsupported AES-GCM key length",
        )),
    }
}

fn guess_ext_from_bytes(data: &[u8]) -> String {
    if data.is_empty() {
        return "mp3".to_string();
    }
    if let Some(kind) = infer::get(data) {
        if let Some(ext) = normalize_ext(Some(kind.extension())) {
            if is_valid_audio_ext(Some(&ext)) {
                return ext;
            }
        }
    }
    "mp3".to_string()
}

pub struct NeteaseAdapter {
    metadata: SourceMetadata,
    pub helper: BaseAdapterHelper,
}

impl Default for NeteaseAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl NeteaseAdapter {
    pub fn new() -> Self {
        let metadata = SourceMetadata {
            source_id: "NeteaseMusicClient".to_string(),
            display_name: "NetEase Cloud Music".to_string(),
            supports_search: true,
            supports_playlist: true,
            supports_episodes: false,
            default_search_size: 5,
            default_threads: 5,
        };
        let mut helper = BaseAdapterHelper::new(&metadata.source_id);
        helper
            .default_search_headers
            .insert("Referer".to_string(), "https://music.163.com/".to_string());
        helper
            .default_parse_headers
            .insert("Referer".to_string(), "https://music.163.com/".to_string());
        helper.default_download_headers.clear();
        helper.default_search_cookies = DEFAULT_COOKIES.clone();
        helper.default_parse_cookies = DEFAULT_COOKIES.clone();
        helper.default_download_cookies = DEFAULT_COOKIES.clone();
        Self { metadata, helper }
    }

    pub fn third_party_allowed(
        &self,
        ctx: &AdapterContext,
        phase: RequestPhase,
        request_overrides: Option<&RequestOverrides>,
    ) -> bool {
        self.helper
            .get_user_cookies(ctx, phase, request_overrides)
            .is_empty()
    }

    fn construct_search_pages(
        &self,
        keyword: &str,
        rule: &BTreeMap<String, Value>,
        limit: usize,
        page_size: usize,
    ) -> Vec<Value> {
        let mut pages = Vec::new();
        let mut count = 0usize;
        while limit > count {
            let mut obj = serde_json::Map::new();
            obj.insert("s".to_string(), json!(keyword));
            obj.insert("type".to_string(), json!(1));
            obj.insert("limit".to_string(), json!(page_size));
            obj.insert("offset".to_string(), json!((count / page_size) * page_size));
            for (k, v) in rule {
                obj.insert(k.clone(), v.clone());
            }
            obj.insert("limit".to_string(), json!(page_size));
            obj.insert("offset".to_string(), json!((count / page_size) * page_size));
            pages.push(Value::Object(obj));
            count += page_size;
        }
        pages
    }

    fn extract_duration_seconds(search_result: &Value) -> u64 {
        if let Some(ms) = json_as_f64(search_result.get("dt")) {
            if ms.is_finite() && ms > 0.0 {
                return (ms / 1000.0).round() as u64;
            }
        }
        if let Some(d) = json_as_f64(search_result.get("duration")) {
            if d.is_finite() && d > 0.0 {
                return if d >= 10_000.0 {
                    (d / 1000.0).round() as u64
                } else {
                    d.round() as u64
                };
            }
        }
        0
    }

    async fn fetch_songs_meta_batch(
        &self,
        ctx: &AdapterContext,
        song_ids: &[String],
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<HashMap<String, Value>, AppError> {
        let mut fetched = HashMap::new();
        if song_ids.is_empty() {
            return Ok(fetched);
        }
        let mut extra_headers = BTreeMap::new();
        extra_headers.insert(
            "Content-Type".to_string(),
            "application/x-www-form-urlencoded".to_string(),
        );
        for chunk in song_ids.chunks(200) {
            self.helper.check_cancelled(cancel)?;
            let items: Vec<Value> = chunk
                .iter()
                .map(|id| {
                    let id_val = id
                        .parse::<i64>()
                        .map(Value::from)
                        .unwrap_or_else(|_| Value::String(id.clone()));
                    json!({"id": id_val, "v": 0})
                })
                .collect();
            if items.is_empty() {
                continue;
            }
            let c_val = serde_json::to_string(&items).unwrap_or_else(|_| "[]".to_string());
            let body = encode_form_pairs([("c", c_val.as_str())]).into_bytes();
            match self
                .helper
                .post(
                    ctx,
                    "https://interface3.music.163.com/api/v3/song/detail",
                    RequestPhase::Parse,
                    Some(&extra_headers),
                    None,
                    request_overrides,
                    Some(body),
                    cancel,
                )
                .await
            {
                Ok(resp) => {
                    let json_val = resp2json(&resp.bytes().await?);
                    if let Some(songs) = json_val.get("songs").and_then(|v| v.as_array()) {
                        for song in songs {
                            if let Some(sid) = json_as_string(song.get("id")) {
                                fetched.insert(sid, song.clone());
                            }
                        }
                    }
                }
                Err(err) if err.code == ErrorCode::Cancelled => return Err(err),
                Err(_) => {}
            }
        }
        Ok(fetched)
    }

    async fn get_song_meta_info(
        &self,
        ctx: &AdapterContext,
        song_id: &str,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<Value, AppError> {
        self.helper.check_cancelled(cancel)?;
        let c_val = format!("[{{\"id\":{song_id},\"v\":0}}]");
        let body = encode_form_pairs([("c", c_val.as_str())]).into_bytes();
        let mut extra_headers = BTreeMap::new();
        extra_headers.insert(
            "Content-Type".to_string(),
            "application/x-www-form-urlencoded".to_string(),
        );
        match self
            .helper
            .post(
                ctx,
                "https://interface3.music.163.com/api/v3/song/detail",
                RequestPhase::Parse,
                Some(&extra_headers),
                None,
                request_overrides,
                Some(body),
                cancel,
            )
            .await
        {
            Ok(resp) => {
                let json_val = resp2json(&resp.bytes().await?);
                Ok(safe_extract_from_dict(&json_val, &["songs", "0"])
                    .cloned()
                    .unwrap_or_else(|| json!({})))
            }
            Err(err) if err.code == ErrorCode::Cancelled => Err(err),
            Err(_) => Ok(json!({})),
        }
    }

    async fn ensure_song_meta(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<Value, AppError> {
        if is_meta_checked(search_result) || json_as_string(search_result.get("name")).is_some() {
            return Ok(search_result.clone());
        }
        let Some(song_id) = json_as_string(search_result.get("id")) else {
            return Ok(search_result.clone());
        };
        let meta = self
            .get_song_meta_info(ctx, &song_id, request_overrides, cancel)
            .await?;
        let Some(meta_obj) = meta.as_object() else {
            return Ok(search_result.clone());
        };
        let mut merged = search_result.as_object().cloned().unwrap_or_default();
        for (k, v) in meta_obj {
            let missing = match merged.get(k) {
                None | Some(Value::Null) => true,
                Some(Value::String(s)) if s.is_empty() => true,
                Some(Value::Array(a)) if a.is_empty() => true,
                _ => false,
            };
            if missing {
                merged.insert(k.clone(), v.clone());
            }
        }
        Ok(Value::Object(merged))
    }

    #[allow(clippy::too_many_arguments)]
    fn build_song_from_meta(
        &self,
        search_result: &Value,
        download_result: Value,
        probe: AudioProbeResult,
        song_id: &str,
        quality: &str,
        duration_s_override: Option<u64>,
        lyric: Option<String>,
        song_name_override: Option<String>,
        singers_override: Option<String>,
        album_override: Option<String>,
        cover_url_override: Option<String>,
        downloaded_contents: Option<Vec<u8>>,
    ) -> SongInfo {
        let duration_s = duration_s_override
            .filter(|&d| d > 0)
            .unwrap_or_else(|| Self::extract_duration_seconds(search_result));
        let song_name = song_name_override.or_else(|| json_as_string(search_result.get("name")));
        let singers = singers_override.or_else(|| {
            search_result
                .get("ar")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|s| json_as_string(s.get("name")))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
        });
        let album = album_override
            .or_else(|| json_as_string(safe_extract_from_dict(search_result, &["al", "name"])));
        let cover_url = cover_url_override
            .or_else(|| json_as_string(safe_extract_from_dict(search_result, &["al", "picUrl"])));

        build_song_info(
            &self.metadata.source_id,
            json!({
                "search": search_result,
                "download": download_result,
                "lyric": {},
                "quality": quality,
            }),
            song_name.as_deref(),
            singers.as_deref(),
            album.as_deref(),
            probe,
            song_id,
            duration_s,
            lyric,
            cover_url,
            downloaded_contents,
        )
    }

    fn apply_lossless_guard(&self, song: SongInfo) -> SongInfo {
        if song.with_valid_download_url()
            && BaseAdapterHelper::is_below_320kbps(
                song.file_size_bytes.unwrap_or(0),
                song.duration_s.unwrap_or(0) as f64,
            )
        {
            return SongInfo {
                source: Some(self.metadata.source_id.clone()),
                raw_data: json!({"quality": MUSIC_QUALITIES.last().copied().unwrap_or("standard")}),
                ..Default::default()
            };
        }
        song
    }

    fn empty_song(&self) -> SongInfo {
        SongInfo {
            source: Some(self.metadata.source_id.clone()),
            raw_data: json!({"quality": MUSIC_QUALITIES.last().copied().unwrap_or("standard")}),
            ..Default::default()
        }
    }

    async fn parse_with_xiaoqin_api(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        quality: QualityPreference,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        let Some(song_id) = json_as_string(search_result.get("id")) else {
            return Ok(self.empty_song());
        };
        let mut headers = BTreeMap::new();
        headers.insert("Accept".to_string(), "*/*".to_string());
        headers.insert("Origin".to_string(), "https://wyapi.toubiec.cn".to_string());
        headers.insert(
            "Referer".to_string(),
            "https://wyapi.toubiec.cn/".to_string(),
        );
        headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
        headers.insert("Content-Type".to_string(), "application/json".to_string());

        self.helper.check_cancelled(cancel)?;
        const XIAOQIN_IP_CACHE_KEY: &str = "bootstrap:netease:xiaoqin:ip";
        let ip_address =
            if let Some(cached) = ctx.http_client.get_cached_value(XIAOQIN_IP_CACHE_KEY) {
                json_as_string(Some(&cached)).unwrap_or_default()
            } else {
                let ts_ms = chrono::Utc::now().timestamp_millis();
                let mut ip_opts = third_party_request_options(
                    &self.metadata.source_id,
                    headers.clone(),
                    request_overrides,
                );
                ip_opts.body = Some(serde_json::to_vec(&json!({"timestamp": ts_ms})).unwrap());
                ip_opts.tls_fallback = true;
                let ip_resp = ctx
                    .http_client
                    .post(
                        "https://nextmusic.toubiec.cn/api/ip",
                        ip_opts,
                        cancel.clone(),
                    )
                    .await?;
                let ip_json = parse_json_payload(&ip_resp.bytes().await?)?;
                let ip = json_as_string(safe_extract_from_dict(&ip_json, &["data", "ip"]))
                    .unwrap_or_default();
                if !ip.is_empty() {
                    ctx.http_client.set_cached_value(
                        XIAOQIN_IP_CACHE_KEY,
                        Value::String(ip.clone()),
                        BOOTSTRAP_CACHE_TTL,
                    );
                }
                ip
            };

        let mut song_info = self.empty_song();
        for &music_quality in netease_qualities_for_preference(quality) {
            self.helper.check_cancelled(cancel)?;
            let payload = json!({
                "id": song_id,
                "level": music_quality,
                "timestamp": chrono::Utc::now().timestamp_millis(),
                "ip": ip_address,
            });
            let body = serde_json::to_vec(&payload).unwrap();
            let mut url_opts = third_party_request_options(
                &self.metadata.source_id,
                headers.clone(),
                request_overrides,
            );
            url_opts.body = Some(body.clone());
            url_opts.tls_fallback = true;
            let url_r = ctx
                .http_client
                .post(
                    "https://nextmusic.toubiec.cn/api/getSongUrl",
                    url_opts,
                    cancel.clone(),
                )
                .await?;
            let mut download_result = parse_json_payload(&url_r.bytes().await?)?;

            let matched_level =
                json_as_string(safe_extract_from_dict(&download_result, &["data", "level"]))
                    .as_deref()
                    == Some(music_quality)
                    && json_as_string(safe_extract_from_dict(&download_result, &["data", "url"]))
                        .is_some_and(|u| u.starts_with("http"));
            if !matched_level {
                let mut m_opts = third_party_request_options(
                    &self.metadata.source_id,
                    headers.clone(),
                    request_overrides,
                );
                m_opts.body = Some(body);
                m_opts.tls_fallback = true;
                let r = ctx
                    .http_client
                    .post(
                        "https://nextmusic.toubiec.cn/api/getMusicUrl",
                        m_opts,
                        cancel.clone(),
                    )
                    .await?;
                download_result = parse_json_payload(&r.bytes().await?)?;
            }

            let Some(dl_url) =
                json_as_string(safe_extract_from_dict(&download_result, &["data", "url"]))
                    .filter(|u| u.starts_with("http"))
            else {
                continue;
            };

            let info_body = serde_json::to_vec(&json!({
                "id": song_id,
                "timestamp": chrono::Utc::now().timestamp_millis(),
                "ip": ip_address,
            }))
            .unwrap();
            let mut info_opts = third_party_request_options(
                &self.metadata.source_id,
                headers.clone(),
                request_overrides,
            );
            info_opts.body = Some(info_body);
            info_opts.tls_fallback = true;
            let info_resp = ctx
                .http_client
                .post(
                    "https://nextmusic.toubiec.cn/api/getSongInfo",
                    info_opts,
                    cancel.clone(),
                )
                .await?;
            let info_json = parse_json_payload(&info_resp.bytes().await?)?;
            if let Some(obj) = download_result.as_object_mut() {
                obj.insert("song_info".to_string(), info_json);
            }
            let probe = self
                .helper
                .probe_audio(ctx, &dl_url, RequestPhase::Parse, request_overrides, cancel)
                .await?;
            let dur_str = json_as_string(safe_extract_from_dict(
                &download_result,
                &["song_info", "data", "duration"],
            ))
            .unwrap_or_default();
            let dur_s = parse_duration_text_to_seconds(&dur_str);
            song_info = self.build_song_from_meta(
                search_result,
                download_result.clone(),
                probe,
                &song_id,
                music_quality,
                Some(dur_s),
                None,
                json_as_string(safe_extract_from_dict(
                    &download_result,
                    &["song_info", "data", "name"],
                )),
                json_as_string(safe_extract_from_dict(
                    &download_result,
                    &["song_info", "data", "singer"],
                ))
                .map(|s| s.replace('/', ",")),
                json_as_string(safe_extract_from_dict(
                    &download_result,
                    &["song_info", "data", "album"],
                )),
                json_as_string(safe_extract_from_dict(
                    &download_result,
                    &["song_info", "data", "picimg"],
                )),
                None,
            );
            if BaseAdapterHelper::is_valid_song(&song_info) {
                break;
            }
        }
        song_info = self.apply_lossless_guard(song_info);
        if !BaseAdapterHelper::is_valid_song(&song_info) {
            return Ok(song_info);
        }

        let mut lrc_opts =
            third_party_request_options(&self.metadata.source_id, headers, request_overrides);
        lrc_opts.body = Some(
            serde_json::to_vec(&json!({
                "id": song_id,
                "timestamp": chrono::Utc::now().timestamp_millis(),
                "ip": ip_address,
            }))
            .unwrap(),
        );
        lrc_opts.tls_fallback = true;
        if let Ok(lrc_resp) = ctx
            .http_client
            .post(
                "https://nextmusic.toubiec.cn/api/getSongLyric",
                lrc_opts,
                cancel.clone(),
            )
            .await
        {
            let lrc_json = resp2json(&lrc_resp.bytes().await?);
            let lrc_txt = clean_lrc(
                json_as_string(safe_extract_from_dict(&lrc_json, &["data", "lrc"])).as_deref(),
            );
            let trans_txt = clean_lrc(
                json_as_string(safe_extract_from_dict(&lrc_json, &["data", "trans"])).as_deref(),
            );
            if let Some(obj) = song_info.raw_data.as_object_mut() {
                obj.insert("lyric".to_string(), lrc_json);
            }
            if !lrc_txt.is_empty() && lrc_txt != "NULL" {
                song_info.lyric = Some(lrc_txt);
            }
            if !trans_txt.is_empty() && trans_txt != "NULL" {
                song_info.lyric_translation = Some(trans_txt);
            }
        }
        Ok(song_info)
    }

    async fn parse_with_xuanluoge_api(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        quality: QualityPreference,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        let Some(song_id) = json_as_string(search_result.get("id")) else {
            return Ok(self.empty_song());
        };
        let mut headers = BTreeMap::new();
        headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
        let mut song_info = self.empty_song();

        for &music_quality in netease_qualities_for_preference(quality) {
            self.helper.check_cancelled(cancel)?;
            let url = format!(
                "https://music.qinglvai.top/api/index.php?route=%2Fmusic%2Furl&id={song_id}&level={music_quality}&use=play&source=netease"
            );
            let mut opts = third_party_request_options(
                &self.metadata.source_id,
                headers.clone(),
                request_overrides,
            );
            opts.tls_fallback = true;
            let resp = ctx.http_client.get(&url, opts, cancel.clone()).await?;
            let mut download_result = parse_json_payload(&resp.bytes().await?)?;
            let Some(dl_url) = json_as_string(safe_extract_from_dict(
                &download_result,
                &["data", "song", "url"],
            ))
            .filter(|u| u.starts_with("http")) else {
                continue;
            };

            let detail_url = format!(
                "https://music.qinglvai.top/api/index.php?route=%2Fmusic%2Fdetail&id={song_id}&source=netease"
            );
            let mut detail_opts = third_party_request_options(
                &self.metadata.source_id,
                headers.clone(),
                request_overrides,
            );
            detail_opts.tls_fallback = true;
            if let Ok(detail_resp) = ctx
                .http_client
                .get(&detail_url, detail_opts, cancel.clone())
                .await
            {
                let detail_json = resp2json(&detail_resp.bytes().await?);
                if let Some(obj) = download_result.as_object_mut() {
                    obj.insert("songDetail".to_string(), detail_json);
                }
            }

            let probe = self
                .helper
                .probe_audio(ctx, &dl_url, RequestPhase::Parse, request_overrides, cancel)
                .await?;
            let dur_s = json_as_f64(safe_extract_from_dict(
                &download_result,
                &["songDetail", "data", "dt"],
            ))
            .map(|ms| (ms / 1000.0) as u64)
            .unwrap_or(0);
            let singers = safe_extract_from_dict(&download_result, &["songDetail", "data", "ar"])
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|s| json_as_string(s.get("name")))
                        .collect::<Vec<_>>()
                        .join(", ")
                });

            song_info = self.build_song_from_meta(
                search_result,
                download_result.clone(),
                probe,
                &song_id,
                music_quality,
                Some(dur_s),
                None,
                json_as_string(safe_extract_from_dict(
                    &download_result,
                    &["songDetail", "data", "name"],
                )),
                singers,
                json_as_string(safe_extract_from_dict(
                    &download_result,
                    &["songDetail", "data", "al", "name"],
                )),
                json_as_string(safe_extract_from_dict(
                    &download_result,
                    &["songDetail", "data", "al", "picUrl"],
                )),
                None,
            );
            if BaseAdapterHelper::is_valid_song(&song_info) {
                break;
            }
        }
        song_info = self.apply_lossless_guard(song_info);
        if !BaseAdapterHelper::is_valid_song(&song_info) {
            return Ok(song_info);
        }

        let lrc_url = format!(
            "https://music.qinglvai.top/api/index.php?route=%2Fmusic%2Flyric&id={song_id}&source=netease"
        );
        let mut lrc_opts =
            third_party_request_options(&self.metadata.source_id, headers, request_overrides);
        lrc_opts.tls_fallback = true;
        if let Ok(lrc_resp) = ctx
            .http_client
            .get(&lrc_url, lrc_opts, cancel.clone())
            .await
        {
            let lrc_json = resp2json(&lrc_resp.bytes().await?);
            let lrc_txt = clean_lrc(
                json_as_string(safe_extract_from_dict(&lrc_json, &["data", "lrc"])).as_deref(),
            );
            let trans_txt = clean_lrc(
                json_as_string(safe_extract_from_dict(&lrc_json, &["data", "trans"])).as_deref(),
            );
            if let Some(obj) = song_info.raw_data.as_object_mut() {
                obj.insert("lyric".to_string(), lrc_json);
            }
            if !lrc_txt.is_empty() && lrc_txt != "NULL" {
                song_info.lyric = Some(lrc_txt);
            }
            if !trans_txt.is_empty() && trans_txt != "NULL" {
                song_info.lyric_translation = Some(trans_txt);
            }
        }
        Ok(song_info)
    }

    pub async fn parse_with_znnu_api(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        self.parse_with_znnu_api_for_quality(
            ctx,
            search_result,
            QualityPreference::LosslessFirst,
            request_overrides,
            cancel,
        )
        .await
    }

    async fn parse_with_znnu_api_for_quality(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        quality: QualityPreference,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        const HMAC_SECRET: &[u8] =
            b"a09d0f3700a279584e1515354fbe08a7ee1c617f919543142fa625b82f1b5ad0";
        const BASE_URL: &str = "https://music.znnu.com";
        let Some(song_id) = json_as_string(search_result.get("id")) else {
            return Ok(self.empty_song());
        };
        let random_ip = format!(
            "{}.{}.{}.{}",
            fastrand::u8(1..=254),
            fastrand::u8(0..=254),
            fastrand::u8(0..=254),
            fastrand::u8(1..=254)
        );

        self.helper.check_cancelled(cancel)?;
        const ZNNU_KEY_CACHE_KEY: &str = "bootstrap:netease:znnu:key";
        let (key_token, b64_key) = if let Some(cached) =
            ctx.http_client.get_cached_value(ZNNU_KEY_CACHE_KEY)
        {
            let tok = json_as_string(cached.get("keyToken"));
            let key = json_as_string(cached.get("key"));
            match (tok, key) {
                (Some(t), Some(k)) => (t, k),
                _ => {
                    ctx.http_client.invalidate_cached_value(ZNNU_KEY_CACHE_KEY);
                    return Ok(self.empty_song());
                }
            }
        } else {
            let mut key_headers = BTreeMap::new();
            key_headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
            let key_opts = third_party_request_options(
                &self.metadata.source_id,
                key_headers,
                request_overrides,
            );
            let key_resp = ctx
                .http_client
                .get(&format!("{BASE_URL}/api/key"), key_opts, cancel.clone())
                .await?;
            let key_data = parse_json_payload(&key_resp.bytes().await?)?;
            let Some(key_token) =
                json_as_string(safe_extract_from_dict(&key_data, &["data", "keyToken"]))
            else {
                return Ok(self.empty_song());
            };
            let Some(b64_key) = json_as_string(safe_extract_from_dict(&key_data, &["data", "key"]))
            else {
                return Ok(self.empty_song());
            };
            ctx.http_client.set_cached_value(
                ZNNU_KEY_CACHE_KEY,
                json!({ "keyToken": key_token, "key": b64_key }),
                BOOTSTRAP_CACHE_TTL,
            );
            (key_token, b64_key)
        };
        let Ok(aes_key) = BASE64_STANDARD.decode(b64_key.trim()) else {
            ctx.http_client.invalidate_cached_value(ZNNU_KEY_CACHE_KEY);
            return Ok(self.empty_song());
        };

        let mut headers = BTreeMap::new();
        headers.insert("X-Key-Token".to_string(), key_token);
        headers.insert("X-Referer".to_string(), "musicParser".to_string());
        headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
        headers.insert("Referer".to_string(), format!("{BASE_URL}/"));
        headers.insert("Origin".to_string(), BASE_URL.to_string());
        headers.insert(
            "Content-Type".to_string(),
            "application/x-www-form-urlencoded".to_string(),
        );

        let mut song_info = self.empty_song();
        for &music_quality in netease_qualities_for_preference(quality) {
            self.helper.check_cancelled(cancel)?;
            let ts = chrono::Utc::now().timestamp();
            let domain = "music.znnu.com";
            let mut params = BTreeMap::new();
            params.insert("act".to_string(), "song".to_string());
            params.insert("id".to_string(), song_id.clone());
            params.insert("level".to_string(), music_quality.to_string());
            params.insert(
                "rawInput".to_string(),
                format!("https://music.163.com/#/song?id={song_id}"),
            );
            params.insert("ip".to_string(), random_ip.clone());

            let sig = znnu_sign_params(HMAC_SECRET, &params, ts, domain);
            let ts_str = ts.to_string();
            let mut form_pairs: Vec<(&str, &str)> = params
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            form_pairs.push(("timestamp", &ts_str));
            form_pairs.push(("domain", domain));
            form_pairs.push(("signature", &sig));
            let body = encode_form_pairs(form_pairs).into_bytes();

            let mut song_opts = third_party_request_options(
                &self.metadata.source_id,
                headers.clone(),
                request_overrides,
            );
            song_opts.body = Some(body);
            let resp = ctx
                .http_client
                .post(&format!("{BASE_URL}/api/song"), song_opts, cancel.clone())
                .await?;
            let resp_json = parse_json_payload(&resp.bytes().await?)?;
            let Some(enc_data) = safe_extract_from_dict(&resp_json, &["data"]) else {
                continue;
            };
            let (Some(iv_b64), Some(ct_b64), Some(tag_b64)) = (
                json_as_string(enc_data.get("iv")),
                json_as_string(enc_data.get("ciphertext")),
                json_as_string(enc_data.get("tag")),
            ) else {
                continue;
            };
            let (Ok(iv), Ok(ct), Ok(tag)) = (
                BASE64_STANDARD.decode(iv_b64.trim()),
                BASE64_STANDARD.decode(ct_b64.trim()),
                BASE64_STANDARD.decode(tag_b64.trim()),
            ) else {
                continue;
            };
            let decrypted = znnu_aes_gcm_decrypt(&aes_key, &iv, &ct, &tag)?;
            let download_result = resp2json(&decrypted);
            let Some(dl_url) =
                json_as_string(download_result.get("url")).filter(|u| u.starts_with("http"))
            else {
                continue;
            };
            let probe = self
                .helper
                .probe_audio(ctx, &dl_url, RequestPhase::Parse, request_overrides, cancel)
                .await?;
            let lyric = clean_lrc(json_as_string(download_result.get("lrc")).as_deref());
            let meta_dur_s = Self::extract_duration_seconds(search_result);
            let dur_override = if meta_dur_s > 0 {
                Some(meta_dur_s)
            } else {
                extract_duration_seconds_from_lrc(Some(&lyric))
                    .map(|d| d as u64)
                    .filter(|&d| d > 0)
            };
            song_info = self.build_song_from_meta(
                search_result,
                download_result.clone(),
                probe,
                &song_id,
                music_quality,
                dur_override,
                if lyric.is_empty() { None } else { Some(lyric) },
                json_as_string(download_result.get("name")),
                json_as_string(download_result.get("artist")).map(|s| s.replace('/', ", ")),
                json_as_string(download_result.get("album")),
                json_as_string(download_result.get("cover")),
                None,
            );
            if BaseAdapterHelper::is_valid_song(&song_info) {
                break;
            }
        }
        Ok(self.apply_lossless_guard(song_info))
    }

    async fn parse_with_bugpk_api(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        quality: QualityPreference,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        let Some(song_id) = json_as_string(search_result.get("id")) else {
            return Ok(self.empty_song());
        };
        let mut headers = BTreeMap::new();
        headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
        let mut song_info = self.empty_song();

        // Prioritize high-hit, low-latency levels on BugPk (`lossless` resolves ~3x faster than
        // `jymaster` and still returns full FLAC when available).
        let bugpk_qualities: &[&str] = match quality {
            QualityPreference::LosslessFirst => &["lossless", "hires", "exhigh", "standard"],
            QualityPreference::High320k => &["exhigh", "standard"],
            QualityPreference::Standard => &["standard"],
        };
        for &music_quality in bugpk_qualities {
            self.helper.check_cancelled(cancel)?;
            let mut opts = third_party_request_options(
                &self.metadata.source_id,
                headers.clone(),
                request_overrides,
            );
            opts.tls_fallback = true;
            let resp = ctx
                .http_client
                .get(
                    &format!("https://api.bugpk.com/api/163_music?ids={song_id}&level={music_quality}&type=json"),
                    opts,
                    cancel.clone(),
                )
                .await?;
            let download_result = parse_json_payload(&resp.bytes().await?)?;
            let raw_url = json_as_string(download_result.get("url"));
            if raw_url.as_deref().is_some_and(|u| RE_OUTER_URL.is_match(u))
                && json_as_string(download_result.get("size")).as_deref() == Some("0B")
            {
                // Track has no playable stream on BugPk (outer placeholder); stop probing lower tiers.
                break;
            }
            let Some(dl_url) =
                raw_url.filter(|u| u.starts_with("http") && !RE_OUTER_URL.is_match(u))
            else {
                continue;
            };
            let probe = self
                .helper
                .probe_audio(ctx, &dl_url, RequestPhase::Parse, request_overrides, cancel)
                .await?;
            let lyric = clean_lrc(json_as_string(download_result.get("lyric")).as_deref());
            let meta_dur_s = Self::extract_duration_seconds(search_result);
            let dur_override = if meta_dur_s > 0 {
                Some(meta_dur_s)
            } else {
                extract_duration_seconds_from_lrc(Some(&lyric))
                    .map(|d| d as u64)
                    .filter(|&d| d > 0)
            };
            song_info = self.build_song_from_meta(
                search_result,
                download_result.clone(),
                probe,
                &song_id,
                music_quality,
                dur_override,
                if lyric.is_empty() { None } else { Some(lyric) },
                json_as_string(download_result.get("name")),
                json_as_string(download_result.get("ar_name")).map(|s| s.replace('/', ", ")),
                json_as_string(download_result.get("al_name")),
                json_as_string(download_result.get("pic")),
                None,
            );
            if BaseAdapterHelper::is_valid_song(&song_info) {
                break;
            }
        }
        Ok(self.apply_lossless_guard(song_info))
    }

    async fn parse_with_tmetu_api(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        quality: QualityPreference,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        let Some(song_id) = json_as_string(search_result.get("id")) else {
            return Ok(self.empty_song());
        };
        let mut headers = BTreeMap::new();
        headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
        headers.insert("Referer".to_string(), "https://music.tmetu.cn/".to_string());
        let mut song_info = self.empty_song();

        for &music_quality in netease_qualities_for_preference(quality) {
            self.helper.check_cancelled(cancel)?;
            let opts = third_party_request_options(
                &self.metadata.source_id,
                headers.clone(),
                request_overrides,
            );
            let resp = ctx
                .http_client
                .get(
                    &format!("https://music.tmetu.cn/api/?miss=songAll&id={song_id}&level={music_quality}&withLyric=true"),
                    opts,
                    cancel.clone(),
                )
                .await?;
            let download_result = parse_json_payload(&resp.bytes().await?)?;
            let Some(dl_url) = json_as_string(safe_extract_from_dict(
                &download_result,
                &["data", "audioUrl"],
            ))
            .filter(|u| u.starts_with("http")) else {
                continue;
            };
            let probe = self
                .helper
                .probe_audio(ctx, &dl_url, RequestPhase::Parse, request_overrides, cancel)
                .await?;
            let dur_s = json_as_f64(safe_extract_from_dict(
                &download_result,
                &["data", "duration"],
            ))
            .map(|ms| (ms / 1000.0) as u64)
            .unwrap_or(0);
            let lyric = clean_lrc(
                json_as_string(safe_extract_from_dict(&download_result, &["data", "lyric"]))
                    .as_deref(),
            );
            song_info = self.build_song_from_meta(
                search_result,
                download_result.clone(),
                probe,
                &song_id,
                music_quality,
                Some(dur_s),
                if lyric.is_empty() { None } else { Some(lyric) },
                json_as_string(safe_extract_from_dict(&download_result, &["data", "name"])),
                json_as_string(safe_extract_from_dict(
                    &download_result,
                    &["data", "artists"],
                ))
                .map(|s| s.replace('/', ",")),
                json_as_string(safe_extract_from_dict(&download_result, &["data", "album"])),
                json_as_string(safe_extract_from_dict(
                    &download_result,
                    &["data", "picUrl"],
                )),
                None,
            );
            if BaseAdapterHelper::is_valid_song(&song_info) {
                break;
            }
        }
        Ok(self.apply_lossless_guard(song_info))
    }

    async fn parse_with_gdstudio_api(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        quality: QualityPreference,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        let search_result = self
            .ensure_song_meta(ctx, search_result, request_overrides, cancel)
            .await?;
        let Some(song_id) = json_as_string(search_result.get("id")) else {
            return Ok(self.empty_song());
        };
        let (br, quality_label) = match quality {
            QualityPreference::LosslessFirst => ("999", "hires"),
            QualityPreference::High320k => ("320", "exhigh"),
            QualityPreference::Standard => ("128", "standard"),
        };
        let mut headers = BTreeMap::new();
        headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
        self.helper.check_cancelled(cancel)?;
        let opts =
            third_party_request_options(&self.metadata.source_id, headers, request_overrides);
        let resp = ctx
            .http_client
            .get(
                &format!("https://music-api.gdstudio.xyz/api.php?types=url&id={song_id}&source=netease&br={br}"),
                opts,
                cancel.clone(),
            )
            .await?;
        let download_result = parse_json_payload(&resp.bytes().await?)?;
        let Some(dl_url) =
            json_as_string(download_result.get("url")).filter(|u| u.starts_with("http"))
        else {
            return Ok(self.empty_song());
        };
        let probe = self
            .helper
            .probe_audio(ctx, &dl_url, RequestPhase::Parse, request_overrides, cancel)
            .await?;
        Ok(self.build_song_from_meta(
            &search_result,
            download_result,
            probe,
            &song_id,
            quality_label,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        ))
    }

    async fn parse_with_byfuns_api(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        quality: QualityPreference,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        let search_result = self
            .ensure_song_meta(ctx, search_result, request_overrides, cancel)
            .await?;
        let Some(song_id) = json_as_string(search_result.get("id")) else {
            return Ok(self.empty_song());
        };
        let level = match quality {
            QualityPreference::LosslessFirst => "hires",
            QualityPreference::High320k => "exhigh",
            QualityPreference::Standard => "standard",
        };
        let mut headers = BTreeMap::new();
        headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
        self.helper.check_cancelled(cancel)?;
        let opts =
            third_party_request_options(&self.metadata.source_id, headers, request_overrides);
        let resp = ctx
            .http_client
            .get(
                &format!("https://api.byfuns.top/1/?id={song_id}&level={level}"),
                opts,
                cancel.clone(),
            )
            .await?;
        let raw_text = resp.text().await?;
        let dl_url = raw_text.trim().to_string();
        if dl_url.starts_with('<') {
            return Err(AppError::new(
                ErrorCode::ParseFailed,
                "byfuns endpoint returned HTML payload",
            ));
        }
        if !dl_url.starts_with("http") {
            return Ok(self.empty_song());
        }
        let probe = self
            .helper
            .probe_audio(ctx, &dl_url, RequestPhase::Parse, request_overrides, cancel)
            .await?;
        Ok(self.build_song_from_meta(
            &search_result,
            json!({}),
            probe,
            &song_id,
            level,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        ))
    }

    async fn parse_with_lzmhhh_api(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        let search_result = self
            .ensure_song_meta(ctx, search_result, request_overrides, cancel)
            .await?;
        let Some(song_id) = json_as_string(search_result.get("id")) else {
            return Ok(self.empty_song());
        };
        let Some((download_result, probe)) =
            fetch_lzmhhh_raw(&self.helper, ctx, &song_id, "wy", request_overrides, cancel).await?
        else {
            return Ok(self.empty_song());
        };
        Ok(self.build_song_from_meta(
            &search_result,
            download_result,
            probe,
            &song_id,
            "exhigh",
            None,
            None,
            None,
            None,
            None,
            None,
            None,
        ))
    }

    async fn parse_with_manshuo_api(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        quality: QualityPreference,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        let search_result = self
            .ensure_song_meta(ctx, search_result, request_overrides, cancel)
            .await?;
        let Some(song_id) = json_as_string(search_result.get("id")) else {
            return Ok(self.empty_song());
        };
        let req_quality = netease_qualities_for_preference(quality)[0];
        let mut headers = BTreeMap::new();
        headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
        headers.insert("Accept".to_string(), "*/*".to_string());
        headers.insert("Origin".to_string(), "https://api.manshuo.ink".to_string());
        headers.insert(
            "Referer".to_string(),
            "https://api.manshuo.ink/wyy".to_string(),
        );
        headers.insert(
            "Content-Type".to_string(),
            "application/x-www-form-urlencoded".to_string(),
        );
        let body =
            encode_form_pairs([("id", song_id.as_str()), ("quality", req_quality)]).into_bytes();

        self.helper.check_cancelled(cancel)?;
        let mut opts =
            third_party_request_options(&self.metadata.source_id, headers, request_overrides);
        opts.body = Some(body);
        let resp = ctx
            .http_client
            .post("https://api.manshuo.ink/wyy/Download", opts, cancel.clone())
            .await?;
        let content_type = resp
            .header("content-type")
            .unwrap_or("")
            .to_ascii_lowercase();
        if !content_type.contains("audio") && !content_type.contains("octet-stream") {
            if content_type.contains("html") {
                return Err(AppError::new(
                    ErrorCode::ParseFailed,
                    "manshuo endpoint returned HTML payload",
                ));
            }
            return Ok(self.empty_song());
        }
        const MAX_MANSHUO_INLINE_BYTES: u64 = 16 * 1024 * 1024;
        if let Some(cl) = resp
            .header("content-length")
            .and_then(|v| v.trim().parse::<u64>().ok())
        {
            if cl > MAX_MANSHUO_INLINE_BYTES {
                tracing::debug!(
                    "Skipping manshuo inline audio ({} bytes > {} cap) during parse",
                    cl,
                    MAX_MANSHUO_INLINE_BYTES
                );
                return Ok(self.empty_song());
            }
        }
        let raw_bytes = resp.bytes().await?;
        let size_bytes = raw_bytes.len() as u64;
        if size_bytes > MAX_MANSHUO_INLINE_BYTES {
            return Ok(self.empty_song());
        }
        let probe = AudioProbeResult {
            ok: true,
            ctype: content_type,
            ext: guess_ext_from_bytes(&raw_bytes),
            original_download_url: "https://api.manshuo.ink/wyy/Download".to_string(),
            download_url: "https://api.manshuo.ink/wyy/Download".to_string(),
            file_size: byte2mb(size_bytes),
            file_size_bytes: size_bytes,
            method: "manshuo".to_string(),
            status_code: 200,
            reason: Vec::new(),
        };
        let song = self.build_song_from_meta(
            &search_result,
            json!({}),
            probe,
            &song_id,
            "hires",
            None,
            None,
            None,
            None,
            None,
            None,
            Some(raw_bytes),
        );
        Ok(self.apply_lossless_guard(song))
    }

    pub async fn parse_with_third_party_apis(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        self.parse_with_third_party_apis_for_quality(
            ctx,
            search_result,
            QualityPreference::LosslessFirst,
            request_overrides,
            cancel,
        )
        .await
    }

    async fn parse_with_third_party_apis_for_quality(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        quality: QualityPreference,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        self.helper.check_cancelled(cancel)?;
        if !self.third_party_allowed(ctx, RequestPhase::Parse, request_overrides) {
            return Ok(self.empty_song());
        }

        // Ordered by live availability & latency: BugPk first (fast, healthy, returns audio+lyric+cover).
        const ENDPOINTS: &[(&str, usize)] = &[
            ("netease:bugpk", 4),
            ("netease:tmetu", 0),
            ("netease:xuanluoge", 1),
            ("netease:znnu", 2),
            ("netease:xiaoqin", 3),
            ("netease:gdstudio", 5),
            ("netease:byfuns", 6),
            ("third_party:lzmhhh", 7),
            ("netease:manshuo", 8),
        ];

        let mut attempted_any = false;
        let chain_started = std::time::Instant::now();
        // Keep per-track third-party fallback bounded so dead/slow fallback mirrors cannot
        // stall a whole search batch for 10+ seconds on copyright-restricted tracks.
        const FALLBACK_CHAIN_BUDGET: std::time::Duration = std::time::Duration::from_millis(2600);
        for (pos, &(key, idx)) in ENDPOINTS.iter().enumerate() {
            if pos > 0 && chain_started.elapsed() >= FALLBACK_CHAIN_BUDGET {
                break;
            }
            self.helper.check_cancelled(cancel)?;
            let outcome = run_endpoint_attempt(
                ctx,
                key,
                false,
                BaseAdapterHelper::is_valid_song,
                || async move {
                    match idx {
                        0 => {
                            self.parse_with_tmetu_api(
                                ctx,
                                search_result,
                                quality,
                                request_overrides,
                                cancel,
                            )
                            .await
                        }
                        1 => {
                            self.parse_with_xuanluoge_api(
                                ctx,
                                search_result,
                                quality,
                                request_overrides,
                                cancel,
                            )
                            .await
                        }
                        2 => {
                            self.parse_with_znnu_api_for_quality(
                                ctx,
                                search_result,
                                quality,
                                request_overrides,
                                cancel,
                            )
                            .await
                        }
                        3 => {
                            self.parse_with_xiaoqin_api(
                                ctx,
                                search_result,
                                quality,
                                request_overrides,
                                cancel,
                            )
                            .await
                        }
                        4 => {
                            self.parse_with_bugpk_api(
                                ctx,
                                search_result,
                                quality,
                                request_overrides,
                                cancel,
                            )
                            .await
                        }
                        5 => {
                            self.parse_with_gdstudio_api(
                                ctx,
                                search_result,
                                quality,
                                request_overrides,
                                cancel,
                            )
                            .await
                        }
                        6 => {
                            self.parse_with_byfuns_api(
                                ctx,
                                search_result,
                                quality,
                                request_overrides,
                                cancel,
                            )
                            .await
                        }
                        7 => {
                            self.parse_with_lzmhhh_api(
                                ctx,
                                search_result,
                                request_overrides,
                                cancel,
                            )
                            .await
                        }
                        _ => {
                            self.parse_with_manshuo_api(
                                ctx,
                                search_result,
                                quality,
                                request_overrides,
                                cancel,
                            )
                            .await
                        }
                    }
                },
            )
            .await?;

            match outcome {
                EndpointAttempt::Skipped => continue,
                EndpointAttempt::Hit(cand) => return Ok(cand),
                EndpointAttempt::NoHit(_) | EndpointAttempt::Failed => {
                    attempted_any = true;
                }
            }
        }

        if !attempted_any {
            if let EndpointAttempt::Hit(cand) = run_endpoint_attempt(
                ctx,
                ENDPOINTS[0].0,
                true,
                BaseAdapterHelper::is_valid_song,
                || {
                    self.parse_with_bugpk_api(
                        ctx,
                        search_result,
                        quality,
                        request_overrides,
                        cancel,
                    )
                },
            )
            .await?
            {
                return Ok(cand);
            }
        }
        Ok(self.empty_song())
    }

    async fn parse_with_official_api(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        song_info_flac: SongInfo,
        lossless_quality_is_sufficient: bool,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        self.parse_with_official_api_for_quality(
            ctx,
            search_result,
            song_info_flac,
            lossless_quality_is_sufficient,
            QualityPreference::LosslessFirst,
            request_overrides,
            cancel,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn parse_with_official_api_for_quality(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        song_info_flac: SongInfo,
        lossless_quality_is_sufficient: bool,
        quality: QualityPreference,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        self.helper.check_cancelled(cancel)?;
        let Some(song_id) = json_as_string(search_result.get("id")) else {
            return Ok(self.empty_song());
        };
        let mut song_info = self.empty_song();

        let flac_ext_ok = matches!(
            song_info_flac.ext.as_deref(),
            Some("flac" | "m4a" | "ogg" | "wav" | "mp3")
        );
        if lossless_quality_is_sufficient && song_info_flac.with_valid_download_url() && flac_ext_ok
        {
            song_info = song_info_flac.clone();
        } else {
            let search_result = self
                .ensure_song_meta(ctx, search_result, request_overrides, cancel)
                .await?;
            let flac_quality = song_info_flac
                .raw_data
                .get("quality")
                .and_then(|v| v.as_str())
                .unwrap_or("standard");
            let qualities = netease_qualities_for_preference(quality);
            let flac_idx = qualities.iter().position(|&q| q == flac_quality);

            let mut extra_cookies = BTreeMap::new();
            extra_cookies.insert("os".to_string(), "pc".to_string());
            extra_cookies.insert("appver".to_string(), String::new());
            extra_cookies.insert("osver".to_string(), String::new());
            extra_cookies.insert("deviceId".to_string(), "pyncm!".to_string());
            let mut extra_headers = BTreeMap::new();
            extra_headers.insert(
                "Content-Type".to_string(),
                "application/x-www-form-urlencoded".to_string(),
            );

            for (q_idx, &music_quality) in qualities.iter().enumerate() {
                self.helper.check_cancelled(cancel)?;
                if song_info_flac.with_valid_download_url() {
                    if let Some(fi) = flac_idx {
                        if q_idx >= fi {
                            song_info = song_info_flac.clone();
                            break;
                        }
                    }
                }

                let req_id = fastrand::u32(20_000_000..30_000_000).to_string();
                let header_json = serde_json::to_string(&json!({
                    "os": "pc",
                    "appver": "",
                    "osver": "",
                    "deviceId": "pyncm!",
                    "requestId": req_id,
                }))
                .unwrap();

                let mut payload_obj = serde_json::Map::new();
                let id_val = song_id
                    .parse::<i64>()
                    .map(Value::from)
                    .unwrap_or_else(|_| Value::String(song_id.clone()));
                payload_obj.insert("ids".to_string(), Value::Array(vec![id_val]));
                payload_obj.insert("level".to_string(), json!(music_quality));
                payload_obj.insert(
                    "encodeType".to_string(),
                    json!(if music_quality == "dolby" {
                        "mp4"
                    } else {
                        "flac"
                    }),
                );
                payload_obj.insert("header".to_string(), json!(header_json));
                if music_quality == "sky" {
                    payload_obj.insert("immerseType".to_string(), json!("c51"));
                }

                let encrypted_params = EapiCryptoUtils::encrypt_params(
                    "https://interface3.music.163.com/eapi/song/enhance/player/url/v1",
                    &Value::Object(payload_obj),
                );
                let body = encode_form_pairs([("params", encrypted_params.as_str())]).into_bytes();

                let resp = match self
                    .helper
                    .request_with_retry_cap(
                        ctx,
                        true,
                        "https://interface3.music.163.com/eapi/song/enhance/player/url/v1",
                        RequestPhase::Parse,
                        Some(&extra_headers),
                        Some(&extra_cookies),
                        request_overrides,
                        Some(body),
                        Some(1),
                        cancel,
                    )
                    .await
                {
                    Ok(r) => r,
                    Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
                    Err(_) => continue,
                };

                let download_result = resp2json(&resp.bytes().await?);
                let Some(dl_url) = json_as_string(safe_extract_from_dict(
                    &download_result,
                    &["data", "0", "url"],
                ))
                .filter(|u| u.starts_with("http")) else {
                    continue;
                };

                let probe = self
                    .helper
                    .probe_audio(ctx, &dl_url, RequestPhase::Parse, request_overrides, cancel)
                    .await?;
                song_info = self.build_song_from_meta(
                    &search_result,
                    download_result,
                    probe,
                    &song_id,
                    music_quality,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                );
                if song_info_flac.with_valid_download_url()
                    && song_info_flac.larger_than(&song_info)
                {
                    song_info = song_info_flac.clone();
                }
                if BaseAdapterHelper::is_valid_song(&song_info) {
                    break;
                }
            }
        }

        let mut chosen = if song_info.with_valid_download_url() {
            song_info
        } else {
            song_info_flac
        };
        if !BaseAdapterHelper::is_valid_song(&chosen) {
            return Ok(chosen);
        }

        // Supplement lyric
        let mut lrc_headers = BTreeMap::new();
        lrc_headers.insert(
            "Content-Type".to_string(),
            "application/x-www-form-urlencoded".to_string(),
        );
        let lrc_body = encode_form_pairs([
            ("id", song_id.as_str()),
            ("cp", "false"),
            ("tv", "0"),
            ("lv", "0"),
            ("rv", "0"),
            ("kv", "0"),
            ("yv", "0"),
            ("ytv", "0"),
            ("yrv", "0"),
        ])
        .into_bytes();

        if chosen.lyric.is_none() {
            match self
                .helper
                .post(
                    ctx,
                    "https://interface3.music.163.com/api/song/lyric",
                    RequestPhase::Parse,
                    Some(&lrc_headers),
                    None,
                    request_overrides,
                    Some(lrc_body),
                    cancel,
                )
                .await
            {
                Ok(lrc_resp) => match lrc_resp.bytes().await {
                    Ok(bytes) => {
                        let lrc_json = resp2json(&bytes);
                        let lrc_txt = clean_lrc(
                            json_as_string(safe_extract_from_dict(&lrc_json, &["lrc", "lyric"]))
                                .as_deref(),
                        );
                        let trans_txt = clean_lrc(
                            json_as_string(safe_extract_from_dict(&lrc_json, &["tlyric", "lyric"]))
                                .as_deref(),
                        );
                        if let Some(obj) = chosen.raw_data.as_object_mut() {
                            obj.insert("lyric".to_string(), lrc_json);
                        }
                        if !lrc_txt.is_empty() && lrc_txt != "NULL" {
                            chosen.lyric = Some(lrc_txt);
                        }
                        if !trans_txt.is_empty() && trans_txt != "NULL" {
                            chosen.lyric_translation = Some(trans_txt);
                        }
                    }
                    Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
                    Err(_) => {}
                },
                Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
                Err(_) => {}
            }
        }

        if chosen.duration_s.unwrap_or(0) == 0
            || chosen
                .duration
                .as_deref()
                .is_none_or(|d| d.is_empty() || d == "-:-:-")
        {
            let mut dur_u = Self::extract_duration_seconds(search_result);
            if dur_u == 0 {
                let meta = self
                    .get_song_meta_info(ctx, &song_id, request_overrides, cancel)
                    .await?;
                dur_u = Self::extract_duration_seconds(&meta);
            }
            if dur_u == 0 {
                if let Some(dur) = extract_duration_seconds_from_lrc(chosen.lyric.as_deref()) {
                    dur_u = dur as u64;
                }
            }
            if dur_u > 0 {
                chosen.duration_s = Some(dur_u);
                chosen.duration = Some(zusic_net::seconds_to_hms(dur_u as f64));
            }
        }

        Ok(chosen)
    }

    async fn parse_single_track(
        &self,
        ctx: &AdapterContext,
        track_meta: &Value,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        self.helper.check_cancelled(cancel)?;
        let mut enriched = match self
            .ensure_song_meta(ctx, track_meta, request_overrides, cancel)
            .await
        {
            Ok(v) => v,
            Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
            Err(_) => track_meta.clone(),
        };
        mark_meta_checked(&mut enriched);
        let lossless_is_sufficient =
            self.third_party_allowed(ctx, RequestPhase::Parse, request_overrides);
        let song_info_flac = self
            .parse_with_third_party_apis(ctx, &enriched, request_overrides, cancel)
            .await?;
        let song_info = match self
            .parse_with_official_api(
                ctx,
                &enriched,
                song_info_flac.clone(),
                lossless_is_sufficient,
                request_overrides,
                cancel,
            )
            .await
        {
            Ok(s) => s,
            Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
            Err(_) => song_info_flac.clone(),
        };
        if song_info.with_valid_download_url() {
            Ok(song_info)
        } else {
            Ok(song_info_flac)
        }
    }

    fn build_resolve_meta(song: &SongInfo) -> Value {
        let base = song
            .raw_data
            .get("search")
            .or_else(|| song.raw_data.get("search_result"))
            .filter(|v| v.is_object())
            .cloned()
            .or_else(|| song.raw_data.is_object().then(|| song.raw_data.clone()))
            .unwrap_or_else(|| json!({}));
        let mut map = base.as_object().cloned().unwrap_or_default();
        if !map.contains_key("id") {
            if let Some(ref ident) = song.identifier {
                if !ident.trim().is_empty() {
                    map.insert("id".to_string(), Value::String(ident.trim().to_string()));
                }
            }
        }
        if !map.contains_key("name") {
            if let Some(ref name) = song.song_name {
                if !name.trim().is_empty() {
                    map.insert("name".to_string(), Value::String(name.clone()));
                }
            }
        }
        if !map.contains_key("dt") {
            if let Some(dur_s) = song.duration_s.filter(|&d| d > 0) {
                map.insert("dt".to_string(), json!(dur_s.saturating_mul(1000)));
            }
        }
        Value::Object(map)
    }

    pub fn extract_playlist_id(url: &str) -> Option<String> {
        let normalized = BaseAdapterHelper::normalize_url(url);
        if normalized.is_empty() {
            return None;
        }
        let hostname = obtain_hostname(&normalized)?;
        if !host_matches_suffix(Some(&hostname), NETEASE_MUSIC_HOSTS) {
            return None;
        }
        let parsed = Url::parse(&normalized).ok()?;
        let frag_parsed = parsed.fragment().and_then(|f| {
            let fake = if f.starts_with('/') {
                format!("https://dummy.local{f}")
            } else {
                format!("https://dummy.local/{f}")
            };
            Url::parse(&fake).ok()
        });

        let combined_path = format!(
            "{}/{}",
            parsed.path(),
            frag_parsed.as_ref().map(|u| u.path()).unwrap_or("")
        )
        .to_ascii_lowercase();
        let path_segments: Vec<&str> = combined_path.split('/').filter(|s| !s.is_empty()).collect();
        if path_segments
            .iter()
            .any(|seg| NON_PLAYLIST_SEGMENTS.contains(seg))
            && !path_segments.contains(&"playlist")
        {
            return None;
        }

        for (k, v) in parsed.query_pairs() {
            if k == "id" && !v.trim().is_empty() {
                return Some(v.trim().to_string());
            }
        }
        if let Some(ref fp) = frag_parsed {
            for (k, v) in fp.query_pairs() {
                if k == "id" && !v.trim().is_empty() {
                    return Some(v.trim().to_string());
                }
            }
        }

        let segs_list = [
            parsed
                .path()
                .trim_matches('/')
                .split('/')
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>(),
            frag_parsed
                .as_ref()
                .map(|u| {
                    u.path()
                        .trim_matches('/')
                        .split('/')
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default(),
        ];
        for segs in segs_list {
            if let Some(pos) = segs.iter().position(|&s| s == "playlist") {
                if pos + 1 < segs.len() {
                    let cand = segs[pos + 1]
                        .trim_end_matches(".html")
                        .trim_end_matches(".htm")
                        .trim();
                    if !cand.is_empty() {
                        return Some(cand.to_string());
                    }
                }
            } else if let Some(&last) = segs.last() {
                let cand = last
                    .trim_end_matches(".html")
                    .trim_end_matches(".htm")
                    .trim();
                if !cand.is_empty()
                    && !matches!(
                        cand.to_ascii_lowercase().as_str(),
                        "playlist" | "discover" | "m"
                    )
                    && hostname != "163cn.tv"
                {
                    return Some(cand.to_string());
                }
            }
        }
        None
    }
}

#[async_trait]
impl SourceAdapter for NeteaseAdapter {
    fn metadata(&self) -> &SourceMetadata {
        &self.metadata
    }

    async fn search(
        &self,
        ctx: &AdapterContext,
        keyword: &str,
        opts: SearchOptions,
        cancel: CancellationToken,
        on_progress: Option<ProgressCallback>,
    ) -> Result<Vec<SongInfo>, AppError> {
        let (total_limit, page_size) = self.helper.effective_search_limits(ctx, opts.limit);
        let pages = self.construct_search_pages(keyword.trim(), &opts.rule, total_limit, page_size);
        let helper = self.helper.clone();
        let metadata_only = opts.metadata_only;

        self.helper
            .run_paginated_search_with_progress(
                ctx,
                keyword,
                &opts,
                &cancel,
                on_progress.as_ref(),
                pages,
                move |ctx, _kw, page_data, page_size, req_ov, cancel, sub_prog| {
                    let helper = helper.clone();
                    async move {
                        helper.check_cancelled(&cancel)?;
                        let adapter = Arc::new(NeteaseAdapter::new());
                        let mut form_pairs: Vec<(String, String)> = Vec::new();
                        if let Some(obj) = page_data.as_object() {
                            for (k, v) in obj {
                                let vs = match v {
                                    Value::String(s) => s.clone(),
                                    Value::Number(n) => n.to_string(),
                                    Value::Bool(b) => b.to_string(),
                                    _ => serde_json::to_string(v).unwrap_or_default(),
                                };
                                form_pairs.push((k.clone(), vs));
                            }
                        }
                        let refs: Vec<(&str, &str)> = form_pairs
                            .iter()
                            .map(|(k, v)| (k.as_str(), v.as_str()))
                            .collect();
                        let body = encode_form_pairs(refs).into_bytes();
                        let mut extra_headers = BTreeMap::new();
                        extra_headers.insert(
                            "Content-Type".to_string(),
                            "application/x-www-form-urlencoded".to_string(),
                        );

                        let resp = helper
                            .post(
                                &ctx,
                                "https://music.163.com/api/cloudsearch/pc",
                                RequestPhase::Search,
                                Some(&extra_headers),
                                None,
                                req_ov.as_ref(),
                                Some(body),
                                &cancel,
                            )
                            .await?;

                        let json_val = resp2json(&resp.bytes().await?);
                        let songs = safe_extract_from_dict(&json_val, &["result", "songs"])
                            .and_then(|v| v.as_array())
                            .cloned()
                            .unwrap_or_default();

                        let mut candidates = Vec::new();
                        let mut cand_ids = HashSet::new();
                        for item in songs {
                            if !item.is_object() {
                                continue;
                            }
                            if let Some(id) = json_as_string(item.get("id")) {
                                if !cand_ids.insert(id) {
                                    continue;
                                }
                            }
                            candidates.push(item);
                        }

                        if metadata_only {
                            let mut results = Vec::new();
                            for item in candidates {
                                let Some(song_id) = json_as_string(item.get("id")) else {
                                    continue;
                                };
                                let song_name = json_as_string(item.get("name"));
                                let singers =
                                    item.get("ar").and_then(|v| v.as_array()).map(|arr| {
                                        arr.iter()
                                            .filter_map(|s| json_as_string(s.get("name")))
                                            .collect::<Vec<_>>()
                                            .join(", ")
                                    });
                                let album =
                                    json_as_string(safe_extract_from_dict(&item, &["al", "name"]));
                                let cover_url = json_as_string(safe_extract_from_dict(
                                    &item,
                                    &["al", "picUrl"],
                                ));
                                let dur_s = NeteaseAdapter::extract_duration_seconds(&item);
                                let ext_hint = if item.get("sq").is_some_and(|v| v.is_object()) {
                                    Some("flac")
                                } else {
                                    Some("mp3")
                                };
                                let song = build_metadata_song_info(
                                    &helper.source_id,
                                    json!({"search": item, "download": {}, "lyric": {}}),
                                    song_name.as_deref(),
                                    singers.as_deref(),
                                    album.as_deref(),
                                    ext_hint,
                                    &song_id,
                                    dur_s,
                                    cover_url,
                                );
                                if BaseAdapterHelper::is_valid_metadata_song(&song) {
                                    results.push(song);
                                    if ctx.config.strict_limit_search_size_per_page
                                        && results.len() >= page_size
                                    {
                                        break;
                                    }
                                }
                            }
                            return Ok(results);
                        }

                        let concurrency = ctx
                            .config
                            .effective_threads(Some(&helper.source_id))
                            .clamp(4, 6);
                        let ctx_c = ctx.clone();
                        let ro_c = req_ov.clone();
                        let target_valid = ctx
                            .config
                            .strict_limit_search_size_per_page
                            .then_some(page_size);
                        let resolved = helper
                            .resolve_items_concurrently_with_early_stop(
                                candidates,
                                concurrency,
                                target_valid,
                                &cancel,
                                sub_prog.as_ref(),
                                move |item, cancel| {
                                    let adapter = Arc::clone(&adapter);
                                    let ctx = ctx_c.clone();
                                    let ro = ro_c.clone();
                                    async move {
                                        adapter
                                            .parse_single_track(&ctx, &item, ro.as_ref(), &cancel)
                                            .await
                                    }
                                },
                                BaseAdapterHelper::is_valid_song,
                            )
                            .await?;

                        let mut results = Vec::new();
                        let mut seen_ids = HashSet::new();
                        for song in resolved {
                            if !BaseAdapterHelper::is_valid_song(&song) {
                                continue;
                            }
                            if let Some(ref ident) = song.identifier {
                                if !seen_ids.insert(ident.clone()) {
                                    continue;
                                }
                            }
                            results.push(song);
                            if ctx.config.strict_limit_search_size_per_page
                                && results.len() >= page_size
                            {
                                break;
                            }
                        }
                        Ok(results)
                    }
                },
            )
            .await
    }

    fn can_handle_playlist(&self, playlist_url: &str) -> bool {
        Self::extract_playlist_id(playlist_url).is_some()
    }

    async fn can_handle_playlist_async(
        &self,
        ctx: &AdapterContext,
        playlist_url: &str,
        cancel: CancellationToken,
    ) -> Result<bool, AppError> {
        self.helper.check_cancelled(&cancel)?;
        let normalized = BaseAdapterHelper::normalize_url(playlist_url);
        if normalized.is_empty() {
            return Ok(false);
        }
        let Some(hostname) = obtain_hostname(&normalized) else {
            return Ok(false);
        };
        if !host_matches_suffix(Some(&hostname), NETEASE_MUSIC_HOSTS) {
            return Ok(false);
        }
        if hostname == "163cn.tv" {
            let resolved = match self
                .helper
                .resolve_playlist_url(ctx, &normalized, None, &cancel)
                .await
            {
                Ok(u) => u,
                Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
                Err(_) => return Ok(false),
            };
            return Ok(Self::extract_playlist_id(&resolved).is_some());
        }
        Ok(Self::extract_playlist_id(&normalized).is_some())
    }

    async fn parse_playlist(
        &self,
        ctx: &AdapterContext,
        playlist_url: &str,
        opts: RequestOverrides,
        cancel: CancellationToken,
        on_progress: Option<ProgressCallback>,
    ) -> Result<PlaylistResult, AppError> {
        self.helper.check_cancelled(&cancel)?;
        let resolved_url = self
            .helper
            .resolve_playlist_url(ctx, playlist_url, Some(&opts), &cancel)
            .await?;
        let Some(playlist_id) = Self::extract_playlist_id(&resolved_url) else {
            return Err(AppError::with_source(
                ErrorCode::UnsupportedUrl,
                format!("Unsupported NetEase playlist URL: {playlist_url}"),
                Some(&self.metadata.source_id),
            ));
        };

        let mut extra_headers = BTreeMap::new();
        extra_headers.insert(
            "Content-Type".to_string(),
            "application/x-www-form-urlencoded".to_string(),
        );
        let body = encode_form_pairs([("id", playlist_id.as_str())]).into_bytes();
        let resp = self
            .helper
            .post(
                ctx,
                "https://music.163.com/api/v6/playlist/detail",
                RequestPhase::Parse,
                Some(&extra_headers),
                None,
                Some(&opts),
                Some(body),
                &cancel,
            )
            .await?;
        let playlist_result = resp2json(&resp.bytes().await?);
        let raw_track_ids = safe_extract_from_dict(&playlist_result, &["playlist", "trackIds"])
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let raw_tracks = safe_extract_from_dict(&playlist_result, &["playlist", "tracks"])
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        let mut tracks_by_id: HashMap<String, Value> = HashMap::new();
        for t in raw_tracks {
            if let Some(tid) = json_as_string(t.get("id")) {
                tracks_by_id.insert(tid, t);
            }
        }

        // NetEase `/api/v6/playlist/detail` only embeds full track metadata (`dt`, `name`,
        // `ar`, `al`) for a leading subset of tracks when unauthenticated; batch-fetch
        // missing track details so every track has authoritative duration & metadata.
        let missing_ids: Vec<String> = raw_track_ids
            .iter()
            .filter_map(|entry| json_as_string(entry.get("id")))
            .filter(|tid| {
                tracks_by_id.get(tid).is_none_or(|v| {
                    json_as_string(v.get("name")).is_none()
                        || Self::extract_duration_seconds(v) == 0
                })
            })
            .collect();
        if !missing_ids.is_empty() {
            let batch_meta = self
                .fetch_songs_meta_batch(ctx, &missing_ids, Some(&opts), &cancel)
                .await?;
            for (tid, meta) in batch_meta {
                tracks_by_id.insert(tid, meta);
            }
        }

        let mut tracks_to_parse = Vec::new();
        for entry in raw_track_ids {
            let Some(tid) = json_as_string(entry.get("id")) else {
                continue;
            };
            let mut merged = entry.as_object().cloned().unwrap_or_default();
            if let Some(full) = tracks_by_id.get(&tid).and_then(|v| v.as_object()) {
                for (k, v) in full {
                    merged.insert(k.clone(), v.clone());
                }
            }
            tracks_to_parse.push(Value::Object(merged));
        }

        let raw_pl_name = json_as_string(safe_extract_from_dict(
            &playlist_result,
            &["playlist", "name"],
        ))
        .unwrap_or_else(|| format!("playlist-{playlist_id}"));
        let playlist_name = legalize_string(&raw_pl_name, true, 255, true, "NULL");

        let opts_arc = Arc::new(opts);
        self.helper
            .resolve_playlist_tracks(
                ctx,
                tracks_to_parse,
                &playlist_id,
                &playlist_name,
                &resolved_url,
                &cancel,
                on_progress.as_ref(),
                move |ctx, track, cancel| {
                    let opts_clone = (*opts_arc).clone();
                    async move {
                        let adapter = NeteaseAdapter::new();
                        adapter
                            .parse_single_track(&ctx, &track, Some(&opts_clone), &cancel)
                            .await
                    }
                },
            )
            .await
    }

    async fn resolve_playable(
        &self,
        ctx: &AdapterContext,
        song: &SongInfo,
        quality: QualityPreference,
        request_overrides: Option<&RequestOverrides>,
        cancel: CancellationToken,
    ) -> Result<SongInfo, AppError> {
        self.helper.check_cancelled(&cancel)?;
        let meta = Self::build_resolve_meta(song);
        let resolved = match quality {
            QualityPreference::LosslessFirst => {
                self.parse_single_track(ctx, &meta, request_overrides, &cancel)
                    .await?
            }
            QualityPreference::High320k | QualityPreference::Standard => {
                let mut enriched = match self
                    .ensure_song_meta(ctx, &meta, request_overrides, &cancel)
                    .await
                {
                    Ok(v) => v,
                    Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
                    Err(_) => meta.clone(),
                };
                mark_meta_checked(&mut enriched);
                let official = match self
                    .parse_with_official_api_for_quality(
                        ctx,
                        &enriched,
                        self.empty_song(),
                        false,
                        quality,
                        request_overrides,
                        &cancel,
                    )
                    .await
                {
                    Ok(s) if s.with_valid_download_url() => Some(s),
                    Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
                    _ => None,
                };
                match official {
                    Some(s) => s,
                    None => {
                        self.parse_with_third_party_apis_for_quality(
                            ctx,
                            &enriched,
                            quality,
                            request_overrides,
                            &cancel,
                        )
                        .await?
                    }
                }
            }
        };
        if resolved.with_valid_download_url() {
            Ok(merge_resolved_playable(song, resolved))
        } else {
            Err(AppError::with_source(
                ErrorCode::ParseFailed,
                "NeteaseAdapter failed to resolve a playable URL.",
                Some(&self.metadata.source_id),
            ))
        }
    }
}
