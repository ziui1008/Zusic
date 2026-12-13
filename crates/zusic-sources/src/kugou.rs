//! Kugou Music adapter matching `musicdl 2.14.2`.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use md5::{Digest, Md5};
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use url::Url;

use zusic_core::{
    AppError, AudioProbeResult, CookieInput, ErrorCode, PlaylistResult, QualityPreference,
    RequestOverrides, RequestPhase, SongInfo,
};
use zusic_net::{
    clean_lrc, host_matches_suffix, legalize_string, obtain_hostname, resp2json,
    safe_extract_from_dict, DEFAULT_USER_AGENT, KUGOU_MUSIC_HOSTS,
};

use crate::base::{
    build_metadata_song_info, build_song_info, build_url_with_query, encode_form_pairs,
    is_meta_checked, json_as_f64, json_as_string, mark_meta_checked, merge_resolved_playable,
    AdapterContext, BaseAdapterHelper, ProgressCallback, SearchOptions, SourceAdapter,
    SourceMetadata, BOOTSTRAP_CACHE_TTL,
};
use crate::crypto_kugou::{
    KugouCryptoUtils, HIGH320K_QUALITIES, MUSIC_QUALITIES, STANDARD_QUALITIES,
};
use crate::third_party::{
    fetch_chksz_raw, fetch_haitangw_json, fetch_lzmhhh_raw, fetch_qqovo_raw, parse_json_payload,
    run_endpoint_attempt, third_party_request_options, EndpointAttempt,
};

static RE_SPECIAL_INFO: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?s)var\s+specialInfo\s*=\s*(\{.*?\});").unwrap());

pub struct KugouAdapter {
    metadata: SourceMetadata,
    pub helper: BaseAdapterHelper,
}

impl Default for KugouAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl KugouAdapter {
    pub fn new() -> Self {
        let metadata = SourceMetadata {
            source_id: "KugouMusicClient".to_string(),
            display_name: "Kugou Music".to_string(),
            supports_search: true,
            supports_playlist: true,
            supports_episodes: false,
            default_search_size: 5,
            default_threads: 5,
        };
        let helper = BaseAdapterHelper::new(&metadata.source_id);
        Self { metadata, helper }
    }

    fn empty_song(&self, search_result: &Value, download_result: Value) -> SongInfo {
        SongInfo {
            source: Some(self.metadata.source_id.clone()),
            raw_data: json!({"search": search_result, "download": download_result, "lyric": {}}),
            ..Default::default()
        }
    }

    fn construct_search_urls(
        &self,
        keyword: &str,
        rule: &BTreeMap<String, Value>,
        limit: usize,
        page_size: usize,
    ) -> Vec<String> {
        let mut urls = Vec::new();
        let mut count = 0usize;
        while limit > count {
            let mut params = BTreeMap::new();
            params.insert("format".to_string(), "json".to_string());
            params.insert("keyword".to_string(), keyword.to_string());
            params.insert("platform".to_string(), "WebFilter".to_string());
            params.insert("page".to_string(), ((count / page_size) + 1).to_string());
            params.insert("pagesize".to_string(), page_size.to_string());
            for (k, v) in rule {
                let vs = match v {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    Value::Bool(b) => b.to_string(),
                    _ => serde_json::to_string(v).unwrap_or_default(),
                };
                params.insert(k.clone(), vs);
            }
            params.insert("pagesize".to_string(), page_size.to_string());
            params.insert("page".to_string(), ((count / page_size) + 1).to_string());
            let refs: Vec<(&str, &str)> = params
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            urls.push(build_url_with_query(
                "https://songsearch.kugou.com/song_search_v2",
                refs,
            ));
            count += page_size;
        }
        urls
    }

    async fn get_song_meta_info(
        &self,
        ctx: &AdapterContext,
        song_id: &str,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<Value, AppError> {
        self.helper.check_cancelled(cancel)?;
        let norm_id = song_id.trim().to_ascii_uppercase();
        if norm_id.is_empty() {
            return Ok(json!({}));
        }
        let resp = match self
            .helper
            .get(
                ctx,
                &format!("https://m.kugou.com/app/i/getSongInfo.php?cmd=playInfo&hash={norm_id}"),
                RequestPhase::Parse,
                None,
                None,
                request_overrides,
                cancel,
            )
            .await
        {
            Ok(r) => r,
            Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
            Err(_) => return Ok(json!({})),
        };
        let song_detail = resp2json(&resp.bytes().await?);
        if !song_detail.is_object() || song_detail.as_object().is_none_or(|m| m.is_empty()) {
            return Ok(json!({}));
        }

        let duration = if let Some(sec) = json_as_f64(song_detail.get("timeLength")) {
            if sec > 86_400.0 {
                sec / 1000.0
            } else {
                sec
            }
        } else {
            json_as_f64(safe_extract_from_dict(
                &song_detail,
                &["extra", "128timelength"],
            ))
            .unwrap_or(0.0)
                / 1000.0
        };

        let mut album_info = json!({});
        if let Some(album_id) = json_as_string(song_detail.get("albumid")) {
            if !album_id.is_empty() && album_id != "0" {
                self.helper.check_cancelled(cancel)?;
                if let Ok(album_resp) = self
                    .helper
                    .get(
                        ctx,
                        &format!("http://mobilecdnbj.kugou.com/api/v3/album/info?albumid={album_id}&version=9108&plat=0"),
                        RequestPhase::Parse,
                        None,
                        None,
                        request_overrides,
                        cancel,
                    )
                    .await
                {
                    let album_json = resp2json(&album_resp.bytes().await?);
                    album_info = safe_extract_from_dict(&album_json, &["data"])
                        .cloned()
                        .unwrap_or_else(|| json!({}));
                }
            }
        }

        let cover_url = json_as_string(album_info.get("imgurl"))
            .or_else(|| json_as_string(song_detail.get("album_img")))
            .unwrap_or_default()
            .replace("{size}", "400");

        Ok(json!({
            "songname": song_detail.get("songName"),
            "singername": song_detail.get("singerName"),
            "album_name": album_info.get("albumname"),
            "duration": duration,
            "cover_url": cover_url,
            "song_detail": song_detail,
            "album_info": album_info,
        }))
    }

    async fn ensure_song_meta(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<Value, AppError> {
        if is_meta_checked(search_result) {
            return Ok(search_result.clone());
        }
        let has_dur = json_as_f64(search_result.get("duration"))
            .or_else(|| json_as_f64(search_result.get("Duration")))
            .or_else(|| json_as_f64(search_result.get("timelen")))
            .is_some_and(|v| v > 0.0);
        let has_album = json_as_string(search_result.get("album_name"))
            .or_else(|| json_as_string(search_result.get("AlbumName")))
            .or_else(|| {
                json_as_string(safe_extract_from_dict(
                    search_result,
                    &["albuminfo", "name"],
                ))
            })
            .is_some();
        if has_dur && has_album {
            return Ok(search_result.clone());
        }
        let Some(file_hash) = json_as_string(search_result.get("hash"))
            .or_else(|| json_as_string(search_result.get("FileHash")))
        else {
            return Ok(search_result.clone());
        };
        let meta = self
            .get_song_meta_info(ctx, &file_hash, request_overrides, cancel)
            .await?;
        let Some(meta_obj) = meta.as_object() else {
            return Ok(search_result.clone());
        };
        let mut merged = search_result.as_object().cloned().unwrap_or_default();
        for (k, v) in meta_obj {
            let empty_v = match v {
                Value::Null => true,
                Value::String(s) => s.is_empty(),
                Value::Number(n) => n.as_f64() == Some(0.0),
                Value::Object(m) => m.is_empty(),
                _ => false,
            };
            let missing = match merged.get(k) {
                None | Some(Value::Null) => true,
                Some(Value::String(s)) => s.is_empty(),
                Some(Value::Number(n)) => n.as_f64() == Some(0.0),
                Some(Value::Object(m)) => m.is_empty(),
                _ => false,
            };
            if !empty_v && missing {
                merged.insert(k.clone(), v.clone());
            }
        }
        Ok(Value::Object(merged))
    }

    fn extract_duration_seconds(search_result: &Value) -> u64 {
        let mut dur = json_as_f64(search_result.get("duration"))
            .or_else(|| json_as_f64(search_result.get("Duration")))
            .unwrap_or(0.0);
        if dur <= 0.0 {
            dur = json_as_f64(search_result.get("timelen")).unwrap_or(0.0) / 1000.0;
        }
        if dur > 0.0 {
            dur as u64
        } else {
            0
        }
    }

    fn extract_song_fields(
        search_result: &Value,
    ) -> (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    ) {
        let song_name = [
            "songname",
            "SongName",
            "songname_original",
            "OriSongName",
            "filename",
            "FileName",
            "name",
            "Name",
        ]
        .iter()
        .find_map(|k| json_as_string(search_result.get(*k)));

        let singers = json_as_string(search_result.get("singername"))
            .or_else(|| json_as_string(search_result.get("SingerName")))
            .or_else(|| {
                search_result
                    .get("singerinfo")
                    .or_else(|| search_result.get("Singers"))
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|s| json_as_string(s.get("name")))
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
            });

        let album = json_as_string(search_result.get("album_name"))
            .or_else(|| json_as_string(search_result.get("AlbumName")))
            .or_else(|| {
                json_as_string(safe_extract_from_dict(
                    search_result,
                    &["albuminfo", "name"],
                ))
            });

        let cover_url = json_as_string(safe_extract_from_dict(
            search_result,
            &["trans_param", "union_cover"],
        ))
        .or_else(|| json_as_string(search_result.get("cover_url")))
        .or_else(|| json_as_string(search_result.get("Image")))
        .map(|u| u.replace("{size}", "300"));

        (song_name, singers, album, cover_url)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_song_from_meta(
        &self,
        search_result: &Value,
        download_result: Value,
        probe: AudioProbeResult,
        file_hash: &str,
        duration_s_override: Option<u64>,
        lyric: Option<String>,
        song_name_override: Option<String>,
        singers_override: Option<String>,
        album_override: Option<String>,
        cover_url_override: Option<String>,
    ) -> SongInfo {
        let (def_name, def_singers, def_album, def_cover) =
            Self::extract_song_fields(search_result);
        let dur_s = duration_s_override
            .filter(|&d| d > 0)
            .unwrap_or_else(|| Self::extract_duration_seconds(search_result));
        let cover_url = cover_url_override
            .or(def_cover)
            .map(|u| u.replace("{size}", "300"));

        build_song_info(
            &self.metadata.source_id,
            json!({"search": search_result, "download": download_result, "lyric": {}}),
            song_name_override.or(def_name).as_deref(),
            singers_override.or(def_singers).as_deref(),
            album_override.or(def_album).as_deref(),
            probe,
            file_hash,
            dur_s,
            lyric,
            cover_url,
            None,
        )
    }

    fn apply_lossless_guard(
        &self,
        song: SongInfo,
        search_result: &Value,
        download_result: Value,
    ) -> SongInfo {
        if song.with_valid_download_url()
            && BaseAdapterHelper::is_below_320kbps(
                song.file_size_bytes.unwrap_or(0),
                song.duration_s.unwrap_or(0) as f64,
            )
        {
            return self.empty_song(search_result, download_result);
        }
        song
    }

    async fn parse_with_baka_api(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        let search_result = self
            .ensure_song_meta(ctx, search_result, request_overrides, cancel)
            .await?;
        let Some(file_hash) = json_as_string(search_result.get("hash"))
            .or_else(|| json_as_string(search_result.get("FileHash")))
        else {
            return Ok(self.empty_song(&search_result, json!({})));
        };
        let mut headers = BTreeMap::new();
        headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
        self.helper.check_cancelled(cancel)?;
        let mut opts =
            third_party_request_options(&self.metadata.source_id, headers, request_overrides);
        opts.tls_fallback = true;
        opts.allow_redirects = true;
        let resp = ctx
            .http_client
            .get_stream(
                &format!(
                    "https://api.baka.plus/meting/?server=kugou&type=url&id={file_hash}&br=2000"
                ),
                opts,
                cancel.clone(),
            )
            .await?;
        let dl_url = resp.url.clone();
        if !dl_url.starts_with("http") {
            return Ok(self.empty_song(&search_result, json!({})));
        }
        let probe = self
            .helper
            .probe_audio(ctx, &dl_url, RequestPhase::Parse, request_overrides, cancel)
            .await?;
        Ok(self.build_song_from_meta(
            &search_result,
            json!({}),
            probe,
            &file_hash,
            None,
            None,
            None,
            None,
            None,
            None,
        ))
    }

    async fn parse_with_qqovo_api(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        let search_result = self
            .ensure_song_meta(ctx, search_result, request_overrides, cancel)
            .await?;
        let Some(file_hash) = json_as_string(search_result.get("hash"))
            .or_else(|| json_as_string(search_result.get("FileHash")))
        else {
            return Ok(self.empty_song(&search_result, json!({})));
        };
        let Some((download_result, probe)) = fetch_qqovo_raw(
            &self.helper,
            ctx,
            &file_hash,
            "kugou",
            request_overrides,
            cancel,
        )
        .await?
        else {
            return Ok(self.empty_song(&search_result, json!({})));
        };
        Ok(self.build_song_from_meta(
            &search_result,
            download_result,
            probe,
            &file_hash,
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
        let Some(file_hash) = json_as_string(search_result.get("hash"))
            .or_else(|| json_as_string(search_result.get("FileHash")))
        else {
            return Ok(self.empty_song(&search_result, json!({})));
        };
        let Some((download_result, probe)) = fetch_lzmhhh_raw(
            &self.helper,
            ctx,
            &file_hash,
            "kg",
            request_overrides,
            cancel,
        )
        .await?
        else {
            return Ok(self.empty_song(&search_result, json!({})));
        };
        Ok(self.build_song_from_meta(
            &search_result,
            download_result,
            probe,
            &file_hash,
            None,
            None,
            None,
            None,
            None,
            None,
        ))
    }

    async fn parse_with_chksz_api(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        let search_result = self
            .ensure_song_meta(ctx, search_result, request_overrides, cancel)
            .await?;
        let Some(file_hash) = json_as_string(search_result.get("hash"))
            .or_else(|| json_as_string(search_result.get("FileHash")))
        else {
            return Ok(self.empty_song(&search_result, json!({})));
        };
        let url = format!("https://api.chksz.com/api/kugou_music?id={file_hash}&size=master");
        let Some((download_result, probe)) =
            fetch_chksz_raw(&self.helper, ctx, &url, request_overrides, cancel).await?
        else {
            return Ok(self.empty_song(&search_result, json!({})));
        };
        Ok(self.build_song_from_meta(
            &search_result,
            download_result,
            probe,
            &file_hash,
            None,
            None,
            None,
            None,
            None,
            None,
        ))
    }

    async fn parse_with_cocodownloader_api(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        let search_result = self
            .ensure_song_meta(ctx, search_result, request_overrides, cancel)
            .await?;
        let Some(file_hash) = json_as_string(search_result.get("hash"))
            .or_else(|| json_as_string(search_result.get("FileHash")))
        else {
            return Ok(self.empty_song(&search_result, json!({})));
        };
        let mut headers = BTreeMap::new();
        headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
        self.helper.check_cancelled(cancel)?;
        let opts =
            third_party_request_options(&self.metadata.source_id, headers, request_overrides);
        let resp = ctx
            .http_client
            .get(
                &format!("https://cocodownloader.markqq.com/api/url?id={file_hash}&provider=kugou"),
                opts,
                cancel.clone(),
            )
            .await?;
        let download_result = parse_json_payload(&resp.bytes().await?)?;
        let Some(dl_url) =
            json_as_string(download_result.get("url")).filter(|u| u.starts_with("http"))
        else {
            return Ok(self.empty_song(&search_result, download_result));
        };
        let probe = self
            .helper
            .probe_audio(ctx, &dl_url, RequestPhase::Parse, request_overrides, cancel)
            .await?;
        Ok(self.build_song_from_meta(
            &search_result,
            download_result,
            probe,
            &file_hash,
            None,
            None,
            None,
            None,
            None,
            None,
        ))
    }

    async fn parse_with_haitangw_api(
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
        let Some(file_hash) = json_as_string(search_result.get("hash"))
            .or_else(|| json_as_string(search_result.get("FileHash")))
        else {
            return Ok(self.empty_song(&search_result, json!({})));
        };
        let mut song_info = self.empty_song(&search_result, json!({}));
        let mut download_result = json!({});

        let levels: &[&str] = match quality {
            QualityPreference::LosslessFirst => &["hires", "lossless", "exhigh"],
            QualityPreference::High320k | QualityPreference::Standard => &["exhigh"],
        };
        for &q in levels {
            self.helper.check_cancelled(cancel)?;
            let urls = [
                format!(
                    "https://musicapi.haitangw.net/kgqq/kg.php?type=json&id={file_hash}&level={q}"
                ),
                format!("https://music.haitangw.cc/kgqq/kg.php?type=json&id={file_hash}&level={q}"),
            ];
            let Some((dr, probe)) =
                fetch_haitangw_json(&self.helper, ctx, &urls, request_overrides, cancel).await?
            else {
                continue;
            };
            download_result = dr;
            song_info = self.build_song_from_meta(
                &search_result,
                download_result.clone(),
                probe,
                &file_hash,
                None,
                None,
                None,
                None,
                None,
                None,
            );
            if BaseAdapterHelper::is_valid_song(&song_info) {
                break;
            }
        }
        Ok(self.apply_lossless_guard(song_info, &search_result, download_result))
    }

    async fn parse_with_jbsou_api(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        let search_result = self
            .ensure_song_meta(ctx, search_result, request_overrides, cancel)
            .await?;
        let Some(file_hash) = json_as_string(search_result.get("hash"))
            .or_else(|| json_as_string(search_result.get("FileHash")))
        else {
            return Ok(self.empty_song(&search_result, json!({})));
        };
        const BASE_URL: &str = "https://www.jbsou.cn/";
        const JBSOU_COOKIES_CACHE_KEY: &str = "bootstrap:kugou:jbsou:cookies";
        self.helper.check_cancelled(cancel)?;
        let (init_cookies, used_cache) = if let Some(cached) =
            ctx.http_client.get_cached_value(JBSOU_COOKIES_CACHE_KEY)
        {
            let cookies: BTreeMap<String, String> =
                serde_json::from_value(cached).unwrap_or_default();
            (cookies, true)
        } else {
            let mut init_headers = BTreeMap::new();
            init_headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
            let init_opts = third_party_request_options(
                &self.metadata.source_id,
                init_headers,
                request_overrides,
            );
            let init_resp = ctx
                .http_client
                .get(BASE_URL, init_opts, cancel.clone())
                .await?;
            let cookies: BTreeMap<String, String> = init_resp.set_cookies.iter().cloned().collect();
            if let Ok(val) = serde_json::to_value(&cookies) {
                ctx.http_client
                    .set_cached_value(JBSOU_COOKIES_CACHE_KEY, val, BOOTSTRAP_CACHE_TTL);
            }
            (cookies, false)
        };

        let mut headers = BTreeMap::new();
        headers.insert("Origin".to_string(), "https://www.jbsou.cn".to_string());
        headers.insert("X-Requested-With".to_string(), "XMLHttpRequest".to_string());
        headers.insert("Referer".to_string(), BASE_URL.to_string());
        headers.insert(
            "Accept".to_string(),
            "application/json, text/javascript, */*; q=0.01".to_string(),
        );
        headers.insert(
            "Content-Type".to_string(),
            "application/x-www-form-urlencoded; charset=UTF-8".to_string(),
        );
        headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
        let body = encode_form_pairs([
            ("input", file_hash.as_str()),
            ("filter", "id"),
            ("type", "kugou"),
            ("page", "1"),
        ])
        .into_bytes();

        self.helper.check_cancelled(cancel)?;
        let mut post_opts =
            third_party_request_options(&self.metadata.source_id, headers, request_overrides);
        post_opts.base_cookies = Some(CookieInput::Map(init_cookies.clone()));
        post_opts.body = Some(body);
        post_opts.tls_fallback = true;
        let resp = match ctx
            .http_client
            .post(BASE_URL, post_opts, cancel.clone())
            .await
        {
            Ok(r) => r,
            Err(err) => {
                if used_cache {
                    ctx.http_client
                        .invalidate_cached_value(JBSOU_COOKIES_CACHE_KEY);
                }
                return Err(err);
            }
        };
        let download_result = parse_json_payload(&resp.bytes().await?)?;
        let Some(raw_url) = json_as_string(safe_extract_from_dict(
            &download_result,
            &["data", "0", "url"],
        )) else {
            if used_cache {
                ctx.http_client
                    .invalidate_cached_value(JBSOU_COOKIES_CACHE_KEY);
            }
            return Ok(self.empty_song(&search_result, download_result));
        };
        let joined = Url::parse(BASE_URL)
            .and_then(|b| b.join(&raw_url))
            .map(|u| u.to_string())
            .unwrap_or(raw_url);
        let dl_url = ctx
            .http_client
            .resolve_redirect_url(
                &joined,
                Some(&self.metadata.source_id),
                RequestPhase::Parse,
                request_overrides.cloned(),
                cancel.clone(),
            )
            .await?;
        let cover_url = json_as_string(safe_extract_from_dict(
            &download_result,
            &["data", "0", "cover"],
        ))
        .and_then(|c| {
            Url::parse(BASE_URL)
                .and_then(|b| b.join(&c))
                .ok()
                .map(|u| u.to_string())
        });
        let lyric_url = json_as_string(safe_extract_from_dict(
            &download_result,
            &["data", "0", "lrc"],
        ))
        .and_then(|l| {
            Url::parse(BASE_URL)
                .and_then(|b| b.join(&l))
                .ok()
                .map(|u| u.to_string())
        });

        let probe = self
            .helper
            .probe_audio(ctx, &dl_url, RequestPhase::Parse, request_overrides, cancel)
            .await?;
        let mut song_info = self.build_song_from_meta(
            &search_result,
            download_result.clone(),
            probe,
            &file_hash,
            None,
            None,
            json_as_string(safe_extract_from_dict(
                &download_result,
                &["data", "0", "name"],
            )),
            json_as_string(safe_extract_from_dict(
                &download_result,
                &["data", "0", "artist"],
            )),
            None,
            cover_url,
        );
        if !BaseAdapterHelper::is_valid_song(&song_info) {
            return Ok(song_info);
        }
        if let Some(l_url) = lyric_url {
            let mut lrc_opts = third_party_request_options(
                &self.metadata.source_id,
                BTreeMap::new(),
                request_overrides,
            );
            lrc_opts.base_cookies = Some(CookieInput::Map(init_cookies));
            lrc_opts.allow_redirects = true;
            if let Ok(lrc_resp) = ctx.http_client.get(&l_url, lrc_opts, cancel.clone()).await {
                let txt = lrc_resp.text().await?;
                let after = txt.split("</script>").last().unwrap_or(&txt);
                let lrc = clean_lrc(Some(after));
                if !lrc.is_empty() && lrc != "NULL" {
                    song_info.lyric = Some(lrc);
                }
            }
        }
        Ok(song_info)
    }

    async fn parse_with_317ak_api(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        let search_result = self
            .ensure_song_meta(ctx, search_result, request_overrides, cancel)
            .await?;
        let Some(file_hash) = json_as_string(search_result.get("hash"))
            .or_else(|| json_as_string(search_result.get("FileHash")))
        else {
            return Ok(self.empty_song(&search_result, json!({})));
        };
        const REQUEST_KEYS: &[&str] = &[
            "charlespikachuUE9WTUhLSklYOEE3SUdIMkZNMVA=",
            "charlespikachuWE1VS0lBSjNQOExQWDNQOTcxS1U=",
            "charlespikachuN0tUSTUyVDdWTE9EUjZTVDM3UFQ=",
        ];
        let mut headers = BTreeMap::new();
        headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
        let mut song_info = self.empty_song(&search_result, json!({}));
        let mut download_result = json!({});

        for q in ["6", "5", "4", "3", "2", "1"] {
            self.helper.check_cancelled(cancel)?;
            let raw_key = REQUEST_KEYS[fastrand::usize(..REQUEST_KEYS.len())];
            let ckey = BASE64_STANDARD
                .decode(&raw_key[14..])
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default();
            let mut opts = third_party_request_options(
                &self.metadata.source_id,
                headers.clone(),
                request_overrides,
            );
            opts.tls_fallback = true;
            let resp = ctx
                .http_client
                .get(
                    &format!("https://api.317ak.com/api/yinyue/kugougl?ckey={ckey}&i={file_hash}&br={q}&type=json&lrc=1"),
                    opts,
                    cancel.clone(),
                )
                .await?;
            download_result = parse_json_payload(&resp.bytes().await?)?;
            let Some(dl_url) =
                json_as_string(download_result.get("url")).filter(|u| u.starts_with("http"))
            else {
                continue;
            };
            let probe = self
                .helper
                .probe_audio(ctx, &dl_url, RequestPhase::Parse, request_overrides, cancel)
                .await?;
            let lyric = clean_lrc(json_as_string(download_result.get("lyric")).as_deref());
            song_info = self.build_song_from_meta(
                &search_result,
                download_result.clone(),
                probe,
                &file_hash,
                None,
                if lyric.is_empty() { None } else { Some(lyric) },
                json_as_string(download_result.get("songName")),
                json_as_string(download_result.get("artistName")),
                json_as_string(download_result.get("albumName")),
                json_as_string(download_result.get("cover")),
            );
            if BaseAdapterHelper::is_valid_song(&song_info) {
                break;
            }
        }
        Ok(self.apply_lossless_guard(song_info, &search_result, download_result))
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
        if self
            .helper
            .has_user_cookies(ctx, RequestPhase::Parse, request_overrides)
        {
            return Ok(SongInfo {
                source: Some(self.metadata.source_id.clone()),
                ..Default::default()
            });
        }

        const ENDPOINTS: &[(&str, usize)] = &[
            ("kugou:baka", 0),
            ("third_party:qqovo", 1),
            ("third_party:lzmhhh", 2),
            ("kugou:jbsou", 3),
            ("kugou:317ak", 4),
            ("third_party:chksz", 5),
            ("kugou:cocodownloader", 6),
            ("kugou:haitangw", 7),
        ];

        let mut attempted_any = false;
        for &(key, idx) in ENDPOINTS {
            self.helper.check_cancelled(cancel)?;
            let outcome = run_endpoint_attempt(
                ctx,
                key,
                false,
                BaseAdapterHelper::is_valid_song,
                || async move {
                    match idx {
                        0 => {
                            self.parse_with_baka_api(ctx, search_result, request_overrides, cancel)
                                .await
                        }
                        1 => {
                            self.parse_with_qqovo_api(ctx, search_result, request_overrides, cancel)
                                .await
                        }
                        2 => {
                            self.parse_with_lzmhhh_api(
                                ctx,
                                search_result,
                                request_overrides,
                                cancel,
                            )
                            .await
                        }
                        3 => {
                            self.parse_with_jbsou_api(ctx, search_result, request_overrides, cancel)
                                .await
                        }
                        4 => {
                            self.parse_with_317ak_api(ctx, search_result, request_overrides, cancel)
                                .await
                        }
                        5 => {
                            self.parse_with_chksz_api(ctx, search_result, request_overrides, cancel)
                                .await
                        }
                        6 => {
                            self.parse_with_cocodownloader_api(
                                ctx,
                                search_result,
                                request_overrides,
                                cancel,
                            )
                            .await
                        }
                        _ => {
                            self.parse_with_haitangw_api(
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
                || self.parse_with_baka_api(ctx, search_result, request_overrides, cancel),
            )
            .await?
            {
                return Ok(cand);
            }
        }
        Ok(self.empty_song(search_result, json!({})))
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
        let Some(song_id) = json_as_string(search_result.get("hash"))
            .or_else(|| json_as_string(search_result.get("FileHash")))
        else {
            return Ok(SongInfo {
                source: Some(self.metadata.source_id.clone()),
                ..Default::default()
            });
        };

        let mut song_info = SongInfo {
            source: Some(self.metadata.source_id.clone()),
            ..Default::default()
        };
        let flac_ext_ok = matches!(
            song_info_flac.ext.as_deref(),
            Some("flac" | "ogg" | "m4a" | "wav" | "mp3")
        );
        if lossless_quality_is_sufficient && song_info_flac.with_valid_download_url() && flac_ext_ok
        {
            song_info = song_info_flac.clone();
        } else {
            let search_result = self
                .ensure_song_meta(ctx, search_result, request_overrides, cancel)
                .await?;
            let cookies =
                self.helper
                    .effective_cookies(ctx, RequestPhase::Parse, request_overrides);

            let album_id = json_as_string(search_result.get("AlbumID"))
                .or_else(|| json_as_string(search_result.get("album_id")))
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let album_audio_id = json_as_string(search_result.get("MixSongID"))
                .or_else(|| json_as_string(search_result.get("album_audio_id")))
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);

            let qualities = match quality {
                QualityPreference::LosslessFirst => MUSIC_QUALITIES,
                QualityPreference::High320k => HIGH320K_QUALITIES,
                QualityPreference::Standard => STANDARD_QUALITIES,
            };
            for &music_quality in qualities {
                self.helper.check_cancelled(cancel)?;
                let mut download_result = match KugouCryptoUtils::get_song_url(
                    &ctx.http_client,
                    &song_id,
                    album_id,
                    album_audio_id,
                    music_quality,
                    false,
                    Some(&cookies),
                    request_overrides,
                    cancel,
                    &self.metadata.source_id,
                )
                .await
                {
                    Ok(v) => v,
                    Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
                    Err(_) => Value::Null,
                };

                let extract_first_url = |val: &Value, keys: &[&str]| -> Option<String> {
                    for &k in keys {
                        if let Some(v) = val.get(k) {
                            if let Some(s) = v.as_str() {
                                if s.starts_with("http") {
                                    return Some(s.to_string());
                                }
                            } else if let Some(arr) = v.as_array() {
                                if let Some(s) = arr.first().and_then(|x| x.as_str()) {
                                    if s.starts_with("http") {
                                        return Some(s.to_string());
                                    }
                                }
                            }
                        }
                    }
                    None
                };

                let raw_url = extract_first_url(&download_result, &["url", "backupUrl"]);
                if raw_url.is_none() {
                    let mut hasher = Md5::new();
                    hasher.update(format!("{song_id}kgcloudv2").as_bytes());
                    let md5_hex = hex::encode(hasher.finalize());
                    let tracker_url = format!(
                        "https://trackercdn.kugou.com/i/v2/?cdnBackup=1&behavior=download&pid=1&cmd=21&appid=1001&hash={song_id}&key={md5_hex}"
                    );
                    match self
                        .helper
                        .request_with_retry_cap(
                            ctx,
                            false,
                            &tracker_url,
                            RequestPhase::Parse,
                            None,
                            None,
                            request_overrides,
                            None,
                            Some(1),
                            cancel,
                        )
                        .await
                    {
                        Ok(r) => download_result = resp2json(&r.bytes().await?),
                        Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
                        Err(_) => continue,
                    }
                }

                let final_url = raw_url.or_else(|| {
                    extract_first_url(
                        &download_result,
                        &["url", "backup_url", "backupUrl", "mp3Url", "backupMp3Url"],
                    )
                });
                let Some(dl_url) = final_url else {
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
        let kw = json_as_string(search_result.get("filename"))
            .or_else(|| json_as_string(search_result.get("FileName")))
            .unwrap_or_default();
        let dur = json_as_string(search_result.get("duration"))
            .or_else(|| json_as_string(search_result.get("Duration")))
            .unwrap_or_else(|| "-1".to_string());
        let krc_url = build_url_with_query(
            "https://krcs.kugou.com/search",
            [
                ("keyword", kw.as_str()),
                ("duration", dur.as_str()),
                ("hash", song_id.as_str()),
                ("ver", "1"),
                ("man", "yes"),
                ("client", "mobi"),
            ],
        );

        if chosen.lyric.is_none() {
            match self
                .helper
                .get(
                    ctx,
                    &krc_url,
                    RequestPhase::Parse,
                    None,
                    None,
                    request_overrides,
                    cancel,
                )
                .await
            {
                Ok(krc_resp) => match krc_resp.bytes().await {
                    Ok(krc_bytes) => {
                        let mut lrc_json = resp2json(&krc_bytes);
                        if let (Some(cand_id), Some(accesskey)) = (
                            json_as_string(safe_extract_from_dict(
                                &lrc_json,
                                &["candidates", "0", "id"],
                            )),
                            json_as_string(safe_extract_from_dict(
                                &lrc_json,
                                &["candidates", "0", "accesskey"],
                            )),
                        ) {
                            let dl_lrc_url = format!(
                                "https://lyrics.kugou.com/download?ver=1&client=pc&id={cand_id}&accesskey={accesskey}&fmt=lrc&charset=utf8"
                            );
                            if let Ok(dl_resp) = self
                                .helper
                                .get(
                                    ctx,
                                    &dl_lrc_url,
                                    RequestPhase::Parse,
                                    None,
                                    None,
                                    request_overrides,
                                    cancel,
                                )
                                .await
                            {
                                match dl_resp.bytes().await {
                                    Ok(dl_bytes) => {
                                        let dl_json = resp2json(&dl_bytes);
                                        if let Some(obj) = lrc_json.as_object_mut() {
                                            obj.insert(
                                                "lyrics.kugou.com/download".to_string(),
                                                dl_json.clone(),
                                            );
                                        }
                                        if let Some(content_b64) =
                                            json_as_string(dl_json.get("content"))
                                        {
                                            if let Ok(decoded) =
                                                BASE64_STANDARD.decode(content_b64.trim())
                                            {
                                                let lrc_txt = clean_lrc(Some(
                                                    &String::from_utf8_lossy(&decoded),
                                                ));
                                                if let Some(obj) = chosen.raw_data.as_object_mut() {
                                                    obj.insert("lyric".to_string(), lrc_json);
                                                }
                                                if !lrc_txt.is_empty() && lrc_txt != "NULL" {
                                                    chosen.lyric = Some(lrc_txt);
                                                }
                                            }
                                        }
                                    }
                                    Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
                                    Err(_) => {}
                                }
                            }
                        }
                    }
                    Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
                    Err(_) => {}
                },
                Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
                Err(_) => {}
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
            !self
                .helper
                .has_user_cookies(ctx, RequestPhase::Parse, request_overrides);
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
        if !map.contains_key("hash") && !map.contains_key("FileHash") {
            if let Some(ref ident) = song.identifier {
                if !ident.trim().is_empty() {
                    map.insert("hash".to_string(), Value::String(ident.trim().to_string()));
                }
            }
        }
        if !map.contains_key("songname") && !map.contains_key("SongName") {
            if let Some(ref name) = song.song_name {
                if !name.trim().is_empty() {
                    map.insert("songname".to_string(), Value::String(name.clone()));
                }
            }
        }
        if !map.contains_key("duration") && !map.contains_key("Duration") {
            if let Some(dur_s) = song.duration_s.filter(|&d| d > 0) {
                map.insert("duration".to_string(), json!(dur_s));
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
        if !host_matches_suffix(Some(&hostname), KUGOU_MUSIC_HOSTS) {
            return None;
        }
        let parsed = Url::parse(&normalized).ok()?;
        if !parsed
            .path()
            .to_ascii_lowercase()
            .contains("special/single/")
        {
            return None;
        }
        let frag_parsed = parsed.fragment().and_then(|f| {
            let fake = if f.starts_with('/') {
                format!("https://dummy.local{f}")
            } else {
                format!("https://dummy.local/{f}")
            };
            Url::parse(&fake).ok()
        });
        for u in [Some(&parsed), frag_parsed.as_ref()].into_iter().flatten() {
            for (k, v) in u.query_pairs() {
                if (k == "id" || k == "specialid") && !v.trim().is_empty() {
                    return Some(v.trim().to_string());
                }
            }
        }
        let segs: Vec<&str> = parsed
            .path()
            .trim_matches('/')
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();
        if let Some(&last) = segs.last() {
            let cand = last
                .trim_end_matches(".html")
                .trim_end_matches(".htm")
                .trim();
            if !cand.is_empty()
                && !matches!(cand.to_ascii_lowercase().as_str(), "single" | "special")
            {
                return Some(cand.to_string());
            }
        }
        None
    }

    pub fn kugou_playlist_signature(api_url: &str) -> String {
        let query_part = api_url.split_once('?').map(|(_, q)| q).unwrap_or("");
        let mut parts: Vec<&str> = query_part.split('&').collect();
        parts.sort();
        let sorted_params = parts.join("");
        let raw = format!("OIlwieks28dk2k092lksi2UIkp{sorted_params}OIlwieks28dk2k092lksi2UIkp");
        let mut hasher = Md5::new();
        hasher.update(raw.as_bytes());
        hex::encode(hasher.finalize())
    }
}

#[async_trait]
impl SourceAdapter for KugouAdapter {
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
                    async move {
                        helper.check_cancelled(&cancel)?;
                        let adapter = Arc::new(KugouAdapter::new());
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
                        let songs = safe_extract_from_dict(&json_val, &["data", "lists"])
                            .and_then(|v| v.as_array())
                            .cloned()
                            .unwrap_or_default();

                        let mut candidates = Vec::new();
                        let mut cand_ids = HashSet::new();
                        for item in songs {
                            if !item.is_object() {
                                continue;
                            }
                            if let Some(id) = json_as_string(item.get("hash"))
                                .or_else(|| json_as_string(item.get("FileHash")))
                            {
                                if !cand_ids.insert(id) {
                                    continue;
                                }
                            }
                            candidates.push(item);
                        }

                        if metadata_only {
                            let mut results = Vec::new();
                            for item in candidates {
                                let Some(file_hash) = json_as_string(item.get("FileHash"))
                                    .or_else(|| json_as_string(item.get("hash")))
                                else {
                                    continue;
                                };
                                let (song_name, singers, album, cover_url) =
                                    KugouAdapter::extract_song_fields(&item);
                                let dur_s = KugouAdapter::extract_duration_seconds(&item);
                                let has_flac = json_as_string(item.get("SQFileHash"))
                                    .is_some_and(|h| !h.trim().is_empty());
                                let ext_hint = if has_flac { Some("flac") } else { Some("mp3") };
                                let song = build_metadata_song_info(
                                    &helper.source_id,
                                    json!({"search": item, "download": {}, "lyric": {}}),
                                    song_name.as_deref(),
                                    singers.as_deref(),
                                    album.as_deref(),
                                    ext_hint,
                                    &file_hash,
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
                format!("Unsupported Kugou playlist URL (expected \".../special/single/<id>.html\"): {playlist_url}"),
                Some(&self.metadata.source_id),
            ));
        };

        let mut headers = BTreeMap::new();
        headers.insert(
            "User-Agent".to_string(),
            "Android9-AndroidPhone-11239-18-0-playlist-wifi".to_string(),
        );
        headers.insert("Host".to_string(), "gatewayretry.kugou.com".to_string());
        headers.insert("x-router".to_string(), "pubsongscdn.kugou.com".to_string());
        headers.insert(
            "mid".to_string(),
            "239526275778893399526700786998289824956".to_string(),
        );
        headers.insert("dfid".to_string(), "-".to_string());
        headers.insert(
            "clienttime".to_string(),
            chrono::Utc::now().timestamp().to_string(),
        );

        let mut tracks_in_playlist = Vec::new();
        let mut page = 1usize;
        loop {
            self.helper.check_cancelled(&cancel)?;
            let api_url = format!(
                "http://gatewayretry.kugou.com/v2/get_other_list_file?specialid={playlist_id}&need_sort=1&module=CloudMusic&clientver=11239&pagesize=300&specalidpgc={playlist_id}&userid=0&page={page}&type=0&area_code=1&appid=1005"
            );
            let signed_url = format!(
                "{api_url}&signature={}",
                Self::kugou_playlist_signature(&api_url)
            );
            let resp = match self
                .helper
                .get(
                    ctx,
                    &signed_url,
                    RequestPhase::Parse,
                    Some(&headers),
                    None,
                    Some(&opts),
                    &cancel,
                )
                .await
            {
                Ok(r) => r,
                Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
                Err(_) => break,
            };
            let body = match resp.bytes().await {
                Ok(b) => b,
                Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
                Err(_) => break,
            };
            let playlist_result = resp2json(&body);
            let page_items = safe_extract_from_dict(&playlist_result, &["data", "info"])
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            if page_items.is_empty() {
                break;
            }
            for item in page_items {
                if item.is_object() {
                    tracks_in_playlist.push(item);
                }
            }
            page += 1;
            let total_count =
                json_as_f64(safe_extract_from_dict(&playlist_result, &["data", "count"]))
                    .unwrap_or(0.0);
            if (total_count > 0.0 && tracks_in_playlist.len() as f64 >= total_count) || page > 200 {
                break;
            }
        }

        let mut unique_tracks = Vec::new();
        let mut seen = HashSet::new();
        for item in tracks_in_playlist {
            let key = json_as_string(item.get("hash"))
                .or_else(|| json_as_string(item.get("FileHash")))
                .unwrap_or_else(|| unique_tracks.len().to_string());
            if seen.insert(key) {
                unique_tracks.push(item);
            }
        }

        let mut playlist_name = None;
        self.helper.check_cancelled(&cancel)?;
        let mut page_headers = BTreeMap::new();
        page_headers.insert(
            "Referer".to_string(),
            "https://www.kugou.com/songlist/".to_string(),
        );
        if let Ok(page_resp) = self
            .helper
            .get(
                ctx,
                &resolved_url,
                RequestPhase::Parse,
                Some(&page_headers),
                None,
                Some(&opts),
                &cancel,
            )
            .await
        {
            let html_text = page_resp.text().await?;
            if let Some(caps) = RE_SPECIAL_INFO.captures(&html_text) {
                if let Some(m) = caps.get(1) {
                    let parsed_info = resp2json(m.as_str().as_bytes());
                    playlist_name = json_as_string(parsed_info.get("name"));
                }
            }
        }

        let clean_name = legalize_string(
            playlist_name
                .as_deref()
                .unwrap_or(&format!("playlist-{playlist_id}")),
            true,
            255,
            true,
            "NULL",
        );

        let opts_arc = Arc::new(opts);
        self.helper
            .resolve_playlist_tracks(
                ctx,
                unique_tracks,
                &playlist_id,
                &clean_name,
                &resolved_url,
                &cancel,
                on_progress.as_ref(),
                move |ctx, track, cancel| {
                    let opts_clone = (*opts_arc).clone();
                    async move {
                        let adapter = KugouAdapter::new();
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
                        self.empty_song(&enriched, json!({})),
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
                "KugouAdapter failed to resolve a playable URL.",
                Some(&self.metadata.source_id),
            ))
        }
    }
}
