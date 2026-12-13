//! Ximalaya audiobook adapter with multi-episode support matching `musicdl 2.14.2`.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use aes::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyIvInit};
use async_trait::async_trait;
use base64::engine::general_purpose::{STANDARD as BASE64_STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use crc32fast::Hasher as Crc32Hasher;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use url::Url;

use zusic_core::{
    AppError, ErrorCode, QualityPreference, RequestOverrides, RequestPhase, SongInfo,
};
use zusic_net::{
    byte2mb, legalize_string, resp2json, safe_extract_from_dict, seconds_to_hms, DEFAULT_USER_AGENT,
};

use crate::base::{
    build_metadata_song_info, build_song_info, build_url_with_query, json_as_f64, json_as_string,
    merge_resolved_playable, AdapterContext, BaseAdapterHelper, ProgressCallback, SearchOptions,
    SourceAdapter, SourceMetadata,
};
use crate::third_party::{
    parse_json_payload, run_endpoint_attempt, third_party_request_options, EndpointAttempt,
};

type Aes128CbcEnc = cbc::Encryptor<aes::Aes128>;

pub const KEY_A: [u8; 32] = [
    204, 53, 135, 197, 39, 73, 58, 160, 79, 24, 12, 83, 180, 250, 101, 60, 206, 30, 10, 227, 36,
    95, 161, 16, 135, 150, 235, 116, 242, 116, 165, 171,
];

pub const SBOX_O: [u8; 256] = [
    183, 174, 108, 16, 131, 159, 250, 5, 239, 110, 193, 202, 153, 137, 251, 176, 119, 150, 47, 204,
    97, 237, 1, 71, 177, 42, 88, 218, 166, 82, 87, 94, 14, 195, 69, 127, 215, 240, 225, 197, 238,
    142, 123, 44, 219, 50, 190, 29, 181, 186, 169, 98, 139, 185, 152, 13, 141, 76, 6, 157, 200,
    132, 182, 49, 20, 116, 136, 43, 155, 194, 101, 231, 162, 242, 151, 213, 53, 60, 26, 134, 211,
    56, 28, 223, 107, 161, 199, 15, 229, 61, 96, 41, 66, 158, 254, 21, 165, 253, 103, 89, 3, 168,
    40, 246, 81, 95, 58, 31, 172, 78, 99, 45, 148, 187, 222, 124, 55, 203, 235, 64, 68, 149, 180,
    35, 113, 207, 118, 111, 91, 38, 247, 214, 7, 212, 209, 189, 241, 18, 115, 173, 25, 236, 121,
    249, 75, 57, 216, 10, 175, 112, 234, 164, 70, 206, 198, 255, 140, 230, 12, 32, 83, 46, 245, 0,
    62, 227, 72, 191, 156, 138, 248, 114, 220, 90, 84, 170, 128, 19, 24, 122, 146, 80, 39, 37, 8,
    34, 22, 11, 93, 130, 63, 154, 244, 160, 144, 79, 23, 133, 92, 54, 102, 210, 65, 67, 27, 196,
    201, 106, 143, 52, 74, 100, 217, 179, 48, 233, 126, 117, 184, 226, 85, 171, 167, 86, 2, 147,
    17, 135, 228, 252, 105, 30, 192, 129, 178, 120, 36, 145, 51, 163, 77, 205, 73, 4, 188, 125,
    232, 33, 243, 109, 224, 104, 208, 221, 59, 9,
];

const QUALITY_ORDER: &[&str] = &["M4A_128", "MP3_64", "MP3_32"];
const QUALITY_ORDER_STANDARD: &[&str] = &["MP3_64", "M4A_128", "MP3_32"];
const ALLOWED_SEARCH_TYPES: &[&str] = &["album", "track"];

pub struct XimalayaAdapter {
    metadata: SourceMetadata,
    pub helper: BaseAdapterHelper,
    pub allowed_search_types: Vec<String>,
}

impl Default for XimalayaAdapter {
    fn default() -> Self {
        Self::new(None)
    }
}

impl XimalayaAdapter {
    pub fn new(allowed_search_types: Option<&[&str]>) -> Self {
        let metadata = SourceMetadata {
            source_id: "XimalayaMusicClient".to_string(),
            display_name: "Ximalaya".to_string(),
            supports_search: true,
            supports_playlist: false,
            supports_episodes: true,
            default_search_size: 5,
            default_threads: 5,
        };
        let mut helper = BaseAdapterHelper::new(&metadata.source_id);
        helper
            .default_search_headers
            .insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
        helper.default_search_headers.insert(
            "Accept".to_string(),
            "application/json, text/plain, */*".to_string(),
        );
        helper.default_parse_headers = helper.default_search_headers.clone();

        let types = match allowed_search_types {
            Some(ts) => ALLOWED_SEARCH_TYPES
                .iter()
                .filter(|t| ts.contains(t))
                .map(|s| s.to_string())
                .collect(),
            None => ALLOWED_SEARCH_TYPES.iter().map(|s| s.to_string()).collect(),
        };

        Self {
            metadata,
            helper,
            allowed_search_types: types,
        }
    }

    pub fn base62(mut n: u64) -> String {
        const CHARS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
        let mut digits = Vec::new();
        loop {
            digits.push(CHARS[(n % 62) as usize] as char);
            n /= 62;
            if n == 0 {
                break;
            }
        }
        digits.reverse();
        let s: String = digits.into_iter().collect();
        format!("{s:0>8}")
    }

    pub fn get_xm_sign_with_random(now_ms: u64, random_hex: &str) -> String {
        let head = format!("{random_hex}{}0202", Self::base62(now_ms));
        let mut crc_hasher = Crc32Hasher::new();
        crc_hasher.update(head.as_bytes());
        let crc = format!("{:08x}", crc_hasher.finalize());
        let key = b"y3hbnr8d4s2ztjbc";
        let raw = format!("{head}{crc}").into_bytes();
        let mut buf = vec![0u8; raw.len() + 16];
        buf[..raw.len()].copy_from_slice(&raw);
        let cipher = Aes128CbcEnc::new_from_slices(key, key).expect("16-byte key and IV");
        let enc = cipher
            .encrypt_padded_mut::<Pkcs7>(&mut buf, raw.len())
            .expect("PKCS7 buffer large enough");
        let sid = URL_SAFE_NO_PAD.encode(enc);
        format!("&&{sid}_2")
    }

    pub fn get_xm_sign(now_ms: Option<u64>) -> String {
        let ts = now_ms.unwrap_or_else(|| chrono::Utc::now().timestamp_millis() as u64);
        let mut rbytes = [0u8; 6];
        for b in &mut rbytes {
            *b = fastrand::u8(..);
        }
        Self::get_xm_sign_with_random(ts, &hex::encode(rbytes))
    }

    pub fn decrypt_play_url(encrypted_url: &str) -> String {
        if encrypted_url.is_empty() {
            return String::new();
        }
        let mut b64_fixed = encrypted_url.replace('_', "/").replace('-', "+");
        let rem = b64_fixed.len() % 4;
        if rem != 0 {
            for _ in 0..(4 - rem) {
                b64_fixed.push('=');
            }
        }
        let Ok(encrypted_data) = BASE64_STANDARD.decode(b64_fixed) else {
            return encrypted_url.to_string();
        };
        if encrypted_data.len() < 16 {
            return encrypted_url.to_string();
        }
        let split = encrypted_data.len() - 16;
        let data = &encrypted_data[..split];
        let iv = &encrypted_data[split..];
        let mut out: Vec<u8> = data.iter().map(|&x| SBOX_O[x as usize]).collect();
        for i in 0..out.len() {
            out[i] ^= iv[i % 16];
        }
        for i in 0..out.len() {
            out[i] ^= KEY_A[i % 32];
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    fn construct_search_urls(
        &self,
        keyword: &str,
        rule: &BTreeMap<String, Value>,
        limit: usize,
        page_size: usize,
    ) -> Vec<String> {
        let explicit_core = rule
            .get("core")
            .and_then(|v| v.as_str())
            .filter(|c| ALLOWED_SEARCH_TYPES.contains(c))
            .map(|c| vec![c.to_string()]);
        let search_types = explicit_core.unwrap_or_else(|| self.allowed_search_types.clone());

        let mut urls = Vec::new();
        for search_type in search_types {
            let mut count = 0usize;
            while limit > count {
                let mut params = BTreeMap::new();
                params.insert("core".to_string(), search_type.clone());
                params.insert("kw".to_string(), keyword.to_string());
                params.insert("page".to_string(), ((count / page_size) + 1).to_string());
                params.insert("rows".to_string(), page_size.to_string());
                params.insert("spellchecker".to_string(), "true".to_string());
                params.insert("condition".to_string(), "relation".to_string());
                params.insert("device".to_string(), "web".to_string());
                for (k, v) in rule {
                    if k == "core" {
                        continue;
                    }
                    let vs = match v {
                        Value::String(s) => s.clone(),
                        Value::Number(n) => n.to_string(),
                        Value::Bool(b) => b.to_string(),
                        _ => serde_json::to_string(v).unwrap_or_default(),
                    };
                    params.insert(k.clone(), vs);
                }
                params.insert("rows".to_string(), page_size.to_string());
                params.insert("page".to_string(), ((count / page_size) + 1).to_string());

                let refs: Vec<(&str, &str)> = params
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();
                urls.push(build_url_with_query(
                    "https://www.ximalaya.com/revision/search",
                    refs,
                ));
                count += page_size;
            }
        }
        urls
    }

    fn extract_track_cover(search_result: &Value, fallback: Option<String>) -> Option<String> {
        for key in [
            "cover_path",
            "coverMiddle",
            "coverLarge",
            "coverSmall",
            "trackCoverPath",
        ] {
            if let Some(val) = json_as_string(search_result.get(key)) {
                return Some(val);
            }
        }
        fallback
    }

    async fn parse_with_telecom_api(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        self.helper.check_cancelled(cancel)?;
        let empty = SongInfo {
            source: Some(self.metadata.source_id.clone()),
            ..Default::default()
        };
        let Some(song_id) = json_as_string(search_result.get("id"))
            .or_else(|| json_as_string(search_result.get("trackId")))
        else {
            return Ok(empty);
        };

        let mut headers = BTreeMap::new();
        headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
        let opts =
            third_party_request_options(&self.metadata.source_id, headers, request_overrides);
        let resp = ctx
            .http_client
            .get(
                &format!("https://api.telecom.ac.cn/ximalaya?all=0&trackid={song_id}"),
                opts,
                cancel.clone(),
            )
            .await?;
        let download_result = parse_json_payload(&resp.bytes().await?)?;
        let candidates = safe_extract_from_dict(&download_result, &["AudioUrls"])
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        let mut song_info = empty;
        for cand in candidates {
            self.helper.check_cancelled(cancel)?;
            if !cand.is_object() {
                continue;
            }
            let Some(cand_url) = json_as_string(cand.get("url")).filter(|u| u.starts_with("http"))
            else {
                continue;
            };
            let probe = self
                .helper
                .probe_audio(
                    ctx,
                    &cand_url,
                    RequestPhase::Parse,
                    request_overrides,
                    cancel,
                )
                .await?;
            let dur_s = json_as_f64(download_result.get("AudioLen"))
                .or_else(|| json_as_f64(search_result.get("duration")))
                .unwrap_or(0.0) as u64;
            let song_name = json_as_string(download_result.get("AudioName"))
                .or_else(|| json_as_string(search_result.get("title")))
                .or_else(|| json_as_string(search_result.get("trackName")));
            let singers = json_as_string(search_result.get("nickname"))
                .or_else(|| json_as_string(search_result.get("anchorName")));
            let album = json_as_string(search_result.get("album_title"))
                .or_else(|| json_as_string(search_result.get("albumTitle")))
                .or_else(|| json_as_string(search_result.get("albumName")));

            song_info = build_song_info(
                &self.metadata.source_id,
                json!({"search": search_result, "download": download_result, "lyric": {}}),
                song_name.as_deref(),
                singers.as_deref(),
                album.as_deref(),
                probe,
                &song_id,
                dur_s,
                None,
                Self::extract_track_cover(search_result, None),
                None,
            );
            if BaseAdapterHelper::is_valid_song(&song_info) {
                break;
            }
        }
        Ok(song_info)
    }

    async fn parse_with_official_api_v1(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        quality: QualityPreference,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        self.helper.check_cancelled(cancel)?;
        let empty = SongInfo {
            source: Some(self.metadata.source_id.clone()),
            ..Default::default()
        };
        let Some(song_id) = json_as_string(search_result.get("id"))
            .or_else(|| json_as_string(search_result.get("trackId")))
        else {
            return Ok(empty);
        };

        let mut extra_headers = BTreeMap::new();
        extra_headers.insert(
            "User-Agent".to_string(),
            "ting_6.7.9(GM1900,Android29)".to_string(),
        );
        extra_headers.insert(
            "Referer".to_string(),
            format!("https://www.ximalaya.com/sound/{song_id}"),
        );
        extra_headers.insert("xm-sign".to_string(), Self::get_xm_sign(None));

        let ts_ms = chrono::Utc::now().timestamp_millis();
        let url = format!(
            "https://www.ximalaya.com/mobile-playpage/track/v3/baseInfo/{ts_ms}?device=www2&trackQualityLevel=2&trackId={song_id}"
        );
        let resp = self
            .helper
            .get(
                ctx,
                &url,
                RequestPhase::Parse,
                Some(&extra_headers),
                None,
                request_overrides,
                cancel,
            )
            .await?;
        let download_result = resp2json(&resp.bytes().await?);
        let ret_ok = download_result.get("ret").and_then(|v| v.as_i64()) == Some(0);
        let Some(track_info) = download_result.get("trackInfo").filter(|v| v.is_object()) else {
            return Ok(empty);
        };
        let is_auth = track_info
            .get("isAuthorized")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if !ret_ok || !is_auth {
            return Ok(empty);
        }

        let mut play_url_list: Vec<Value> = track_info
            .get("playUrlList")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter(|item| item.is_object() && json_as_string(item.get("url")).is_some())
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let quality_order = match quality {
            QualityPreference::Standard => QUALITY_ORDER_STANDARD,
            QualityPreference::LosslessFirst | QualityPreference::High320k => QUALITY_ORDER,
        };
        play_url_list.sort_by_key(|item| {
            let t = json_as_string(item.get("type")).unwrap_or_default();
            quality_order
                .iter()
                .position(|&q| q == t)
                .unwrap_or(quality_order.len())
        });

        let mut song_info = empty;
        for item in play_url_list {
            self.helper.check_cancelled(cancel)?;
            let enc = json_as_string(item.get("url")).unwrap_or_default();
            let dl_url = Self::decrypt_play_url(&enc);
            if !dl_url.starts_with("http") {
                continue;
            }
            let probe = self
                .helper
                .probe_audio(ctx, &dl_url, RequestPhase::Parse, request_overrides, cancel)
                .await?;
            let dur_s = json_as_f64(search_result.get("duration"))
                .or_else(|| json_as_f64(track_info.get("duration")))
                .unwrap_or(0.0) as u64;
            let song_name = json_as_string(search_result.get("title"))
                .or_else(|| json_as_string(search_result.get("trackName")))
                .or_else(|| json_as_string(track_info.get("title")));
            let singers = json_as_string(search_result.get("nickname"))
                .or_else(|| json_as_string(search_result.get("anchorName")));
            let album = json_as_string(search_result.get("album_title"))
                .or_else(|| json_as_string(search_result.get("albumTitle")))
                .or_else(|| json_as_string(search_result.get("albumName")));

            song_info = build_song_info(
                &self.metadata.source_id,
                json!({"search": search_result, "download": download_result, "lyric": {}}),
                song_name.as_deref(),
                singers.as_deref(),
                album.as_deref(),
                probe,
                &song_id,
                dur_s,
                None,
                Self::extract_track_cover(search_result, None),
                None,
            );
            if BaseAdapterHelper::is_valid_song(&song_info) {
                break;
            }
        }
        Ok(song_info)
    }

    async fn parse_with_official_api_v2(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        self.helper.check_cancelled(cancel)?;
        let empty = SongInfo {
            source: Some(self.metadata.source_id.clone()),
            ..Default::default()
        };
        let Some(song_id) = json_as_string(search_result.get("id"))
            .or_else(|| json_as_string(search_result.get("trackId")))
        else {
            return Ok(empty);
        };
        let mut extra_headers = BTreeMap::new();
        extra_headers.insert(
            "Referer".to_string(),
            format!("https://m.ximalaya.com/sound/{song_id}"),
        );
        extra_headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
        let resp = self
            .helper
            .get(
                ctx,
                &format!("https://m.ximalaya.com/tracks/{song_id}.json"),
                RequestPhase::Parse,
                Some(&extra_headers),
                None,
                request_overrides,
                cancel,
            )
            .await?;
        let download_result = resp2json(&resp.bytes().await?);
        if let Some(ret) = download_result.get("ret").and_then(|v| v.as_i64()) {
            if ret != 0 && ret != 200 {
                return Ok(empty);
            }
        }
        let dl_url = ["play_path_64", "play_path_32", "play_path"]
            .iter()
            .find_map(|k| json_as_string(download_result.get(*k)))
            .filter(|u| u.starts_with("http"));
        let Some(dl_url) = dl_url else {
            return Ok(empty);
        };
        let probe = self
            .helper
            .probe_audio(ctx, &dl_url, RequestPhase::Parse, request_overrides, cancel)
            .await?;
        let dur_s = json_as_f64(search_result.get("duration"))
            .or_else(|| json_as_f64(download_result.get("duration")))
            .unwrap_or(0.0) as u64;
        let fallback_cover = json_as_string(download_result.get("coverLarge"))
            .or_else(|| json_as_string(download_result.get("coverMiddle")));

        let song_name = json_as_string(search_result.get("title"))
            .or_else(|| json_as_string(search_result.get("trackName")))
            .or_else(|| json_as_string(download_result.get("title")));
        let singers = json_as_string(search_result.get("nickname"))
            .or_else(|| json_as_string(search_result.get("anchorName")))
            .or_else(|| json_as_string(download_result.get("nickname")));
        let album = json_as_string(search_result.get("album_title"))
            .or_else(|| json_as_string(search_result.get("albumTitle")))
            .or_else(|| json_as_string(search_result.get("albumName")))
            .or_else(|| json_as_string(download_result.get("album_title")))
            .or_else(|| json_as_string(download_result.get("albumTitle")));

        Ok(build_song_info(
            &self.metadata.source_id,
            json!({"search": search_result, "download": download_result, "lyric": {}}),
            song_name.as_deref(),
            singers.as_deref(),
            album.as_deref(),
            probe,
            &song_id,
            dur_s,
            None,
            Self::extract_track_cover(search_result, fallback_cover),
            None,
        ))
    }

    async fn parse_single_track_item(
        &self,
        ctx: &AdapterContext,
        track_meta: &Value,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        self.parse_single_track_item_for_quality(
            ctx,
            track_meta,
            ctx.config.quality_preference,
            request_overrides,
            cancel,
        )
        .await
    }

    async fn parse_single_track_item_for_quality(
        &self,
        ctx: &AdapterContext,
        track_meta: &Value,
        quality: QualityPreference,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        let has_cookies = self
            .helper
            .has_user_cookies(ctx, RequestPhase::Parse, request_overrides);
        // Official v1 tries user cookies first; fallback to telecom (0) is cookie-isolated via
        // third_party_request_options + isolate_cookies: true (all cookies & Authorization stripped).
        let order: &[u8] = if has_cookies { &[1, 0, 2] } else { &[0, 2] };

        for &kind in order {
            self.helper.check_cancelled(cancel)?;
            let res = match kind {
                1 => {
                    self.parse_with_official_api_v1(
                        ctx,
                        track_meta,
                        quality,
                        request_overrides,
                        cancel,
                    )
                    .await
                }
                0 => {
                    match run_endpoint_attempt(
                        ctx,
                        "ximalaya:telecom",
                        false,
                        BaseAdapterHelper::is_valid_song,
                        || self.parse_with_telecom_api(ctx, track_meta, request_overrides, cancel),
                    )
                    .await?
                    {
                        EndpointAttempt::Hit(cand) => return Ok(cand),
                        EndpointAttempt::NoHit(_)
                        | EndpointAttempt::Skipped
                        | EndpointAttempt::Failed => continue,
                    }
                }
                _ => {
                    self.parse_with_official_api_v2(ctx, track_meta, request_overrides, cancel)
                        .await
                }
            };
            match res {
                Ok(cand) if BaseAdapterHelper::is_valid_song(&cand) => return Ok(cand),
                Ok(_) => continue,
                Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
                Err(_) => continue,
            }
        }
        Ok(SongInfo {
            source: Some(self.metadata.source_id.clone()),
            ..Default::default()
        })
    }

    async fn parse_by_track(
        &self,
        ctx: &AdapterContext,
        search_results: &Value,
        page_size: usize,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
        sub_prog: Option<&ProgressCallback>,
    ) -> Result<Vec<SongInfo>, AppError> {
        let docs: Vec<Value> = search_results
            .get("docs")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter(|item| {
                        item.is_object()
                            && json_as_string(item.get("id"))
                                .or_else(|| json_as_string(item.get("trackId")))
                                .is_some()
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        let adapter = Arc::new(XimalayaAdapter::new(Some(
            &self
                .allowed_search_types
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
        )));
        let ctx_c = ctx.clone();
        let ro_c = request_overrides.cloned();
        let concurrency = ctx
            .config
            .effective_threads(Some(&self.metadata.source_id))
            .clamp(4, 6);

        let resolved = self
            .helper
            .resolve_items_concurrently_with_progress(
                docs,
                concurrency,
                cancel,
                sub_prog,
                move |item, cancel| {
                    let adapter = Arc::clone(&adapter);
                    let ctx = ctx_c.clone();
                    let ro = ro_c.clone();
                    async move {
                        adapter
                            .parse_single_track_item(&ctx, &item, ro.as_ref(), &cancel)
                            .await
                    }
                },
            )
            .await?;

        let mut results: Vec<SongInfo> = resolved
            .into_iter()
            .filter(BaseAdapterHelper::is_valid_song)
            .collect();
        if ctx.config.strict_limit_search_size_per_page && results.len() > page_size {
            results.truncate(page_size);
        }
        Ok(results)
    }

    async fn resolve_single_album_doc(
        &self,
        ctx: &AdapterContext,
        album_doc: &Value,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<Option<SongInfo>, AppError> {
        self.helper.check_cancelled(cancel)?;
        let Some(album_id) = json_as_string(album_doc.get("id")) else {
            return Ok(None);
        };

        const ALBUM_PAGE_SIZE: usize = 50;
        const MAX_SEARCH_EPISODES_PER_ALBUM: usize = 20;
        let page_num = 1usize;

        let parent_name = legalize_string(
            json_as_string(album_doc.get("title"))
                .as_deref()
                .unwrap_or(""),
            true,
            255,
            true,
            "NULL",
        );
        let parent_singers = legalize_string(
            json_as_string(album_doc.get("nickname"))
                .as_deref()
                .unwrap_or(""),
            true,
            255,
            true,
            "NULL",
        );
        let parent_folder = SongInfo::sanitize_component(
            Some(&format!("{parent_name} - {parent_singers}")),
            "episodes",
        );

        let mut download_result = Value::Null;
        let mut page_tracks: Vec<Value> = Vec::new();

        let mut v1_headers = BTreeMap::new();
        v1_headers.insert(
            "Referer".to_string(),
            format!("https://www.ximalaya.com/album/{album_id}"),
        );
        let v1_url = format!(
            "https://mobile.ximalaya.com/mobile/v1/album/track/?albumId={album_id}&pageSize={ALBUM_PAGE_SIZE}&pageId={page_num}"
        );
        match self
            .helper
            .get(
                ctx,
                &v1_url,
                RequestPhase::Parse,
                Some(&v1_headers),
                None,
                request_overrides,
                cancel,
            )
            .await
        {
            Ok(resp) => {
                let pj = resp2json(&resp.bytes().await?);
                if pj.get("ret").and_then(|v| v.as_i64()) == Some(0) {
                    if let Some(data) = pj.get("data").filter(|v| v.is_object()) {
                        if let Some(arr) = data.get("list").and_then(|v| v.as_array()) {
                            download_result = pj.clone();
                            page_tracks = arr.clone();
                        }
                    }
                }
            }
            Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
            Err(_) => {}
        }

        if page_tracks.is_empty() {
            self.helper.check_cancelled(cancel)?;
            let mut show_headers = BTreeMap::new();
            show_headers.insert(
                "Referer".to_string(),
                format!("https://www.ximalaya.com/album/{album_id}"),
            );
            show_headers.insert("xm-sign".to_string(), Self::get_xm_sign(None));
            let show_url = format!(
                "https://www.ximalaya.com/revision/play/v1/show?id={album_id}&num={page_num}&sort=0&size={ALBUM_PAGE_SIZE}&ptype=0"
            );
            match self
                .helper
                .get(
                    ctx,
                    &show_url,
                    RequestPhase::Parse,
                    Some(&show_headers),
                    None,
                    request_overrides,
                    cancel,
                )
                .await
            {
                Ok(resp) => {
                    let pj = resp2json(&resp.bytes().await?);
                    if pj.get("ret").and_then(|v| v.as_i64()) == Some(200) {
                        if let Some(data) = pj.get("data").filter(|v| v.is_object()) {
                            if let Some(arr) =
                                data.get("tracksAudioPlay").and_then(|v| v.as_array())
                            {
                                download_result = pj.clone();
                                page_tracks = arr.clone();
                            }
                        }
                    }
                }
                Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
                Err(_) => {}
            }
        }

        if page_tracks.is_empty() {
            return Ok(None);
        }

        let mut unique_track_ids = HashSet::new();
        let mut tracks = Vec::new();
        for track in page_tracks {
            if !track.is_object() {
                continue;
            }
            let Some(tid) =
                json_as_string(track.get("trackId")).or_else(|| json_as_string(track.get("id")))
            else {
                continue;
            };
            if unique_track_ids.insert(tid) {
                tracks.push(track);
                if tracks.len() >= MAX_SEARCH_EPISODES_PER_ALBUM {
                    break;
                }
            }
        }
        if tracks.is_empty() {
            return Ok(None);
        }

        let adapter = Arc::new(XimalayaAdapter::new(Some(
            &self
                .allowed_search_types
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
        )));
        let ctx_c = ctx.clone();
        let ro_c = request_overrides.cloned();
        let parent_folder_c = parent_folder.clone();

        let resolved_eps = self
            .helper
            .resolve_items_concurrently(tracks, 5, cancel, move |track, cancel| {
                let adapter = Arc::clone(&adapter);
                let ctx = ctx_c.clone();
                let ro = ro_c.clone();
                let parent_folder = parent_folder_c.clone();
                async move {
                    let mut ep = adapter
                        .parse_single_track_item(&ctx, &track, ro.as_ref(), &cancel)
                        .await?;
                    if BaseAdapterHelper::is_valid_song(&ep) {
                        ep.parent_folder = Some(parent_folder);
                        Ok(Some(ep))
                    } else {
                        Ok(None)
                    }
                }
            })
            .await?;

        let episodes: Vec<SongInfo> = resolved_eps.into_iter().flatten().collect();
        if episodes.is_empty() {
            return Ok(None);
        }

        let total_dur_s: u64 = episodes.iter().filter_map(|e| e.duration_s).sum();
        let total_size_bytes: u64 = episodes.iter().filter_map(|e| e.file_size_bytes).sum();
        let ep_count = episodes.len();

        let song_info = SongInfo {
            raw_data: json!({"search": album_doc, "download": [download_result], "lyric": {}}),
            source: Some(self.metadata.source_id.clone()),
            song_name: Some(parent_name),
            singers: Some(parent_singers),
            album: Some(format!("{ep_count} Episodes")),
            duration_s: Some(total_dur_s),
            duration: Some(seconds_to_hms(total_dur_s as f64)),
            file_size_bytes: Some(total_size_bytes),
            file_size: Some(byte2mb(total_size_bytes)),
            identifier: Some(album_id),
            cover_url: json_as_string(album_doc.get("cover_path")),
            episodes: Some(episodes),
            ..Default::default()
        };

        if BaseAdapterHelper::is_valid_song(&song_info) {
            Ok(Some(song_info))
        } else {
            Ok(None)
        }
    }

    async fn parse_by_album(
        &self,
        ctx: &AdapterContext,
        search_results: &Value,
        page_size: usize,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
        sub_prog: Option<&ProgressCallback>,
    ) -> Result<Vec<SongInfo>, AppError> {
        let docs: Vec<Value> = search_results
            .get("docs")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter(|d| d.is_object() && json_as_string(d.get("id")).is_some())
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        let adapter = Arc::new(XimalayaAdapter::new(Some(
            &self
                .allowed_search_types
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
        )));
        let ctx_c = ctx.clone();
        let ro_c = request_overrides.cloned();
        let concurrency = ctx
            .config
            .effective_threads(Some(&self.metadata.source_id))
            .clamp(4, 6);

        let resolved = self
            .helper
            .resolve_items_concurrently_with_progress(
                docs,
                concurrency,
                cancel,
                sub_prog,
                move |album_doc, cancel| {
                    let adapter = Arc::clone(&adapter);
                    let ctx = ctx_c.clone();
                    let ro = ro_c.clone();
                    async move {
                        adapter
                            .resolve_single_album_doc(&ctx, &album_doc, ro.as_ref(), &cancel)
                            .await
                    }
                },
            )
            .await?;

        let mut results: Vec<SongInfo> = resolved.into_iter().flatten().collect();
        if ctx.config.strict_limit_search_size_per_page && results.len() > page_size {
            results.truncate(page_size);
        }
        Ok(results)
    }
}

#[async_trait]
impl SourceAdapter for XimalayaAdapter {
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
        let urls = self.construct_search_urls(keyword.trim(), &opts.rule, total_limit, page_size);
        let helper = self.helper.clone();
        let allowed_types: Vec<String> = self.allowed_search_types.clone();
        let metadata_only = opts.metadata_only;

        self.helper
            .run_paginated_search_with_progress(
                ctx,
                keyword,
                &opts,
                &cancel,
                on_progress.as_ref(),
                urls,
                move |ctx, _kw, search_url, page_size, req_ov, cancel, sub_prog| {
                    let helper = helper.clone();
                    let allowed_types = allowed_types.clone();
                    async move {
                        helper.check_cancelled(&cancel)?;
                        let refs: Vec<&str> = allowed_types.iter().map(String::as_str).collect();
                        let adapter = XimalayaAdapter::new(Some(&refs));

                        let search_type = Url::parse(&search_url)
                            .ok()
                            .and_then(|u| {
                                u.query_pairs()
                                    .find(|(k, _)| k == "core")
                                    .map(|(_, v)| v.into_owned())
                            })
                            .unwrap_or_else(|| "track".to_string());

                        let resp = helper
                            .get(
                                &ctx,
                                &search_url,
                                RequestPhase::Search,
                                None,
                                None,
                                req_ov.as_ref(),
                                &cancel,
                            )
                            .await?;
                        let json_val = resp2json(&resp.bytes().await?);
                        let search_results =
                            safe_extract_from_dict(&json_val, &["data", "result", "response"])
                                .cloned()
                                .unwrap_or_else(|| json!({}));
                        if !search_results.is_object() {
                            return Ok(Vec::new());
                        }
                        if search_type == "album" {
                            if metadata_only {
                                let docs: Vec<Value> = search_results
                                    .get("docs")
                                    .and_then(|v| v.as_array())
                                    .map(|arr| {
                                        arr.iter()
                                            .filter(|item| item.is_object())
                                            .cloned()
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                let mut results = Vec::new();
                                for album_doc in docs {
                                    let Some(album_id) = json_as_string(album_doc.get("id"))
                                        .or_else(|| json_as_string(album_doc.get("albumId")))
                                    else {
                                        continue;
                                    };
                                    let song = build_metadata_song_info(
                                        &helper.source_id,
                                        json!({"search": album_doc, "download": [], "lyric": {}}),
                                        json_as_string(album_doc.get("title")).as_deref(),
                                        json_as_string(album_doc.get("nickname")).as_deref(),
                                        json_as_string(album_doc.get("category_title")).as_deref(),
                                        Some("m4a"),
                                        &album_id,
                                        json_as_f64(album_doc.get("duration")).unwrap_or(0.0)
                                            as u64,
                                        json_as_string(album_doc.get("cover_path")),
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
                            adapter
                                .parse_by_album(
                                    &ctx,
                                    &search_results,
                                    page_size,
                                    req_ov.as_ref(),
                                    &cancel,
                                    sub_prog.as_ref(),
                                )
                                .await
                        } else if metadata_only {
                            let docs: Vec<Value> = search_results
                                .get("docs")
                                .and_then(|v| v.as_array())
                                .map(|arr| {
                                    arr.iter()
                                        .filter(|item| item.is_object())
                                        .cloned()
                                        .collect()
                                })
                                .unwrap_or_default();
                            let mut results = Vec::new();
                            let mut seen_ids = HashSet::new();
                            for item in docs {
                                let Some(song_id) = json_as_string(item.get("id"))
                                    .or_else(|| json_as_string(item.get("trackId")))
                                else {
                                    continue;
                                };
                                if !seen_ids.insert(song_id.clone()) {
                                    continue;
                                }
                                let song_name = json_as_string(item.get("title"))
                                    .or_else(|| json_as_string(item.get("trackName")));
                                let singers = json_as_string(item.get("nickname"))
                                    .or_else(|| json_as_string(item.get("anchorName")));
                                let album = json_as_string(item.get("album_title"))
                                    .or_else(|| json_as_string(item.get("albumTitle")))
                                    .or_else(|| json_as_string(item.get("albumName")));
                                let dur_s = json_as_f64(item.get("duration")).unwrap_or(0.0) as u64;
                                let cover_url = XimalayaAdapter::extract_track_cover(&item, None);
                                let song = build_metadata_song_info(
                                    &helper.source_id,
                                    json!({"search": item, "download": {}, "lyric": {}}),
                                    song_name.as_deref(),
                                    singers.as_deref(),
                                    album.as_deref(),
                                    Some("m4a"),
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
                            Ok(results)
                        } else {
                            adapter
                                .parse_by_track(
                                    &ctx,
                                    &search_results,
                                    page_size,
                                    req_ov.as_ref(),
                                    &cancel,
                                    sub_prog.as_ref(),
                                )
                                .await
                        }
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
        let mut meta = song
            .raw_data
            .get("search")
            .or_else(|| song.raw_data.get("search_result"))
            .filter(|v| v.is_object())
            .cloned()
            .unwrap_or_else(|| json!({}));
        if let Some(obj) = meta.as_object_mut() {
            if !obj.contains_key("id") && !obj.contains_key("trackId") {
                if let Some(ref ident) = song.identifier {
                    obj.insert("id".to_string(), json!(ident));
                    obj.insert("trackId".to_string(), json!(ident));
                }
            }
            if !obj.contains_key("title") && !obj.contains_key("trackName") {
                if let Some(ref name) = song.song_name {
                    obj.insert("title".to_string(), json!(name));
                }
            }
            if !obj.contains_key("nickname") && !obj.contains_key("anchorName") {
                if let Some(ref singers) = song.singers {
                    obj.insert("nickname".to_string(), json!(singers));
                }
            }
            if !obj.contains_key("album_title") && !obj.contains_key("albumTitle") {
                if let Some(ref album) = song.album {
                    obj.insert("album_title".to_string(), json!(album));
                }
            }
        }
        if json_as_string(meta.get("id"))
            .or_else(|| json_as_string(meta.get("trackId")))
            .is_none()
        {
            if song.with_valid_download_url() {
                return Ok(song.clone());
            }
            return Err(AppError::with_source(
                ErrorCode::ParseFailed,
                "Ximalaya track is missing trackId for playable resolution.",
                Some(&self.metadata.source_id),
            ));
        }

        let resolved = self
            .parse_single_track_item_for_quality(ctx, &meta, quality, request_overrides, &cancel)
            .await?;
        if resolved.with_valid_download_url() {
            Ok(merge_resolved_playable(song, resolved))
        } else {
            Err(AppError::with_source(
                ErrorCode::ParseFailed,
                format!(
                    "Failed to resolve playable audio URL for Ximalaya track `{}`.",
                    song.identifier.as_deref().unwrap_or("")
                ),
                Some(&self.metadata.source_id),
            ))
        }
    }
}
