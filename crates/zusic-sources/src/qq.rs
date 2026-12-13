//! QQ Music adapter matching `musicdl 2.14.2`.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use url::Url;

use zusic_core::{
    AppError, AudioProbeResult, ErrorCode, PlaylistResult, QualityPreference, RequestOverrides,
    RequestPhase, SongInfo,
};
use zusic_net::{
    clean_lrc, extract_duration_seconds_from_lrc, host_matches_suffix, legalize_string,
    obtain_hostname, resp2json, safe_extract_from_dict, HttpRequestOptions, DEFAULT_USER_AGENT,
    QQ_MUSIC_HOSTS,
};

use crate::base::{
    build_metadata_song_info, build_song_info, is_meta_checked, json_as_f64, json_as_string,
    mark_meta_checked, merge_resolved_playable, AdapterContext, BaseAdapterHelper,
    ProgressCallback, SearchOptions, SourceAdapter, SourceMetadata,
};
use crate::crypto_qq::{
    Credential, QQCryptoUtils, ENCRYPTED_SORTED_QUALITIES, HIGH320K_SORTED_QUALITIES,
    HIGH320K_VKEYS_QUALITIES, SORTED_QUALITIES, STANDARD_SORTED_QUALITIES,
    STANDARD_VKEYS_QUALITIES, VKEYS_QUALITIES,
};
use crate::third_party::{
    fetch_chksz_raw, fetch_lzmhhh_raw, fetch_qqovo_raw, parse_duration_text_to_seconds,
    parse_json_payload, run_endpoint_attempt, third_party_request_options, EndpointAttempt,
};

const NON_PLAYLIST_SEGMENTS: &[&str] = &["songdetail", "albumdetail", "singer", "mv", "toplist"];

pub struct QQAdapter {
    metadata: SourceMetadata,
    pub helper: BaseAdapterHelper,
    pub use_encrypted_endpoint: bool,
}

impl Default for QQAdapter {
    fn default() -> Self {
        Self::new(false)
    }
}

impl QQAdapter {
    pub fn new(use_encrypted_endpoint: bool) -> Self {
        let metadata = SourceMetadata {
            source_id: "QQMusicClient".to_string(),
            display_name: "QQ Music".to_string(),
            supports_search: true,
            supports_playlist: true,
            supports_episodes: false,
            default_search_size: 5,
            default_threads: 5,
        };
        let mut helper = BaseAdapterHelper::new(&metadata.source_id);
        helper
            .default_search_headers
            .insert("Referer".to_string(), "https://y.qq.com/".to_string());
        helper
            .default_search_headers
            .insert("Origin".to_string(), "https://y.qq.com/".to_string());
        helper
            .default_parse_headers
            .insert("Referer".to_string(), "https://y.qq.com/".to_string());
        helper
            .default_parse_headers
            .insert("Origin".to_string(), "https://y.qq.com/".to_string());
        helper
            .default_download_headers
            .insert("Referer".to_string(), "http://y.qq.com".to_string());
        Self {
            metadata,
            helper,
            use_encrypted_endpoint,
        }
    }

    fn empty_song(&self, search_result: &Value, download_result: Value) -> SongInfo {
        SongInfo {
            source: Some(self.metadata.source_id.clone()),
            raw_data: json!({"search": search_result, "download": download_result, "lyric": {}}),
            ..Default::default()
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn construct_search_pages(
        &self,
        ctx: &AdapterContext,
        keyword: &str,
        rule: &BTreeMap<String, Value>,
        request_overrides: Option<&RequestOverrides>,
        limit: usize,
        page_size: usize,
        cancel: &CancellationToken,
    ) -> Result<Vec<(String, Option<String>, Vec<u8>)>, AppError> {
        let base_url = if self.use_encrypted_endpoint {
            QQCryptoUtils::ENC_ENDPOINT
        } else {
            QQCryptoUtils::ENDPOINT
        };
        let cookies = self
            .helper
            .effective_cookies(ctx, RequestPhase::Search, request_overrides);
        let credential = Credential::from_cookies_dict(&cookies);

        let mut pages = Vec::new();
        let mut count = 0usize;
        while limit > count {
            let mut params = serde_json::Map::new();
            params.insert(
                "searchid".to_string(),
                json!(QQCryptoUtils::random_search_id()),
            );
            params.insert("query".to_string(), json!(keyword));
            params.insert("search_type".to_string(), json!(0));
            params.insert("num_per_page".to_string(), json!(page_size));
            params.insert("page_num".to_string(), json!((count / page_size) + 1));
            params.insert("highlight".to_string(), json!(1));
            params.insert("grp".to_string(), json!(1));
            for (k, v) in rule {
                params.insert(k.clone(), v.clone());
            }
            params.insert("num_per_page".to_string(), json!(page_size));
            params.insert("page_num".to_string(), json!((count / page_size) + 1));

            let payload = QQCryptoUtils::build_request_data(
                &params,
                "music.search.SearchCgiService",
                "DoSearchForQQMusicMobile",
                Some(&credential),
                None,
                true,
                Some(&ctx.http_client),
                request_overrides,
                cancel,
            )
            .await?;

            let sign = if self.use_encrypted_endpoint {
                Some(QQCryptoUtils::sign(&payload))
            } else {
                None
            };
            let body = serde_json::to_string(&payload)
                .unwrap_or_default()
                .into_bytes();
            pages.push((base_url.to_string(), sign, body));
            count += page_size;
        }
        Ok(pages)
    }

    async fn get_song_meta_info(
        &self,
        ctx: &AdapterContext,
        song_id: &str,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<Value, AppError> {
        self.helper.check_cancelled(cancel)?;
        let payload = json!({
            "songinfo": {
                "method": "get_song_detail_yqq",
                "module": "music.pf_song_detail_svr",
                "param": {"song_mid": song_id}
            }
        });
        let mut extra_headers = BTreeMap::new();
        extra_headers.insert("Content-Type".to_string(), "application/json".to_string());
        match self
            .helper
            .post(
                ctx,
                QQCryptoUtils::ENDPOINT,
                RequestPhase::Parse,
                Some(&extra_headers),
                None,
                request_overrides,
                Some(serde_json::to_vec(&payload).unwrap()),
                cancel,
            )
            .await
        {
            Ok(resp) => {
                let json_val = resp2json(&resp.bytes().await?);
                Ok(
                    safe_extract_from_dict(&json_val, &["songinfo", "data", "track_info"])
                        .cloned()
                        .unwrap_or_else(|| json!({})),
                )
            }
            Err(e) if e.code == ErrorCode::Cancelled => Err(e),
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
        if is_meta_checked(search_result)
            || json_as_string(safe_extract_from_dict(search_result, &["album", "title"])).is_some()
            || json_as_string(search_result.get("albumname")).is_some()
        {
            return Ok(search_result.clone());
        }
        let song_id = json_as_string(search_result.get("mid"))
            .or_else(|| json_as_string(search_result.get("songmid")));
        let Some(sid) = song_id else {
            return Ok(search_result.clone());
        };
        let meta = self
            .get_song_meta_info(ctx, &sid, request_overrides, cancel)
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
        duration_s_override: Option<u64>,
        lyric: Option<String>,
        song_name_override: Option<String>,
        singers_override: Option<String>,
        album_override: Option<String>,
        cover_url_override: Option<String>,
        ekey: Option<String>,
    ) -> SongInfo {
        let duration_s = duration_s_override
            .filter(|&d| d > 0)
            .unwrap_or_else(|| json_as_f64(search_result.get("interval")).unwrap_or(0.0) as u64);
        let song_name = song_name_override
            .or_else(|| json_as_string(search_result.get("title")))
            .or_else(|| json_as_string(search_result.get("songname")));
        let singers = singers_override.or_else(|| {
            search_result
                .get("singer")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|s| json_as_string(s.get("name")))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
        });
        let album = album_override
            .or_else(|| json_as_string(safe_extract_from_dict(search_result, &["album", "title"])))
            .or_else(|| json_as_string(search_result.get("albumname")));
        let cover_url = cover_url_override.or_else(|| {
            let album_mid =
                json_as_string(safe_extract_from_dict(search_result, &["album", "mid"]))
                    .or_else(|| json_as_string(search_result.get("albummid")))
                    .unwrap_or_default();
            if album_mid.trim().is_empty() {
                None
            } else {
                Some(format!(
                    "https://y.gtimg.cn/music/photo_new/T002R800x800M000{album_mid}.jpg"
                ))
            }
        });

        let mut raw_data =
            json!({"search": search_result, "download": download_result, "lyric": {}});
        if let Some(ek) = ekey {
            if let Some(obj) = raw_data.as_object_mut() {
                obj.insert("ekey".to_string(), Value::String(ek));
            }
        }

        build_song_info(
            &self.metadata.source_id,
            raw_data,
            song_name.as_deref(),
            singers.as_deref(),
            album.as_deref(),
            probe,
            song_id,
            duration_s,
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

    async fn parse_with_vkeys_api(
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
        let Some(song_id) = json_as_string(search_result.get("mid"))
            .or_else(|| json_as_string(search_result.get("songmid")))
        else {
            return Ok(self.empty_song(&search_result, json!({})));
        };
        let mut headers = BTreeMap::new();
        headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
        let mut song_info = self.empty_song(&search_result, json!({}));
        let mut download_result = json!({});

        let vkeys_qualities = match quality {
            QualityPreference::LosslessFirst => VKEYS_QUALITIES,
            QualityPreference::High320k => HIGH320K_VKEYS_QUALITIES,
            QualityPreference::Standard => STANDARD_VKEYS_QUALITIES,
        };
        let mut found_dl_url: Option<String> = None;
        for &q in vkeys_qualities {
            self.helper.check_cancelled(cancel)?;
            let opts = third_party_request_options(
                &self.metadata.source_id,
                headers.clone(),
                request_overrides,
            );
            let resp = ctx
                .http_client
                .get(
                    &format!(
                        "https://api.vkeys.cn/music/tencent/song/link?mid={song_id}&quality={q}"
                    ),
                    opts,
                    cancel.clone(),
                )
                .await?;
            download_result = parse_json_payload(&resp.bytes().await?)?;
            let Some(dl_url) =
                json_as_string(safe_extract_from_dict(&download_result, &["data", "url"]))
                    .filter(|u| u.starts_with("http"))
            else {
                continue;
            };
            found_dl_url = Some(dl_url);
            break;
        }

        if let Some(dl_url) = found_dl_url {
            // Overlap audio probe and lyric fetch concurrently to save a full network RTT!
            let mut lrc_opts = third_party_request_options(
                &self.metadata.source_id,
                headers.clone(),
                request_overrides,
            );
            lrc_opts.timeout_read_s = Some(2.5);
            let lrc_url = format!("https://api.vkeys.cn/v2/music/tencent/lyric?mid={song_id}");
            let (probe_res, lrc_res) = tokio::join!(
                self.helper.probe_audio(
                    ctx,
                    &dl_url,
                    RequestPhase::Parse,
                    request_overrides,
                    cancel
                ),
                ctx.http_client.get(&lrc_url, lrc_opts, cancel.clone()),
            );
            let probe = probe_res?;
            song_info = self.build_song_from_meta(
                &search_result,
                download_result.clone(),
                probe,
                &song_id,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
            );
            song_info = self.apply_lossless_guard(song_info, &search_result, download_result);
            if !BaseAdapterHelper::is_valid_song(&song_info) {
                return Ok(song_info);
            }
            if let Ok(lrc_resp) = lrc_res {
                if let Ok(lrc_bytes) = lrc_resp.bytes().await {
                    let lrc_json = resp2json(&lrc_bytes);
                    let lrc_txt = clean_lrc(
                        json_as_string(safe_extract_from_dict(&lrc_json, &["data", "lrc"]))
                            .as_deref(),
                    );
                    let trans_txt = clean_lrc(
                        json_as_string(safe_extract_from_dict(&lrc_json, &["data", "trans"]))
                            .as_deref(),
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
            }
            return Ok(song_info);
        }

        Ok(self.apply_lossless_guard(song_info, &search_result, download_result))
    }

    async fn parse_with_xcvts_api(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        let search_result = self
            .ensure_song_meta(ctx, search_result, request_overrides, cancel)
            .await?;
        let Some(song_id) = json_as_string(search_result.get("mid"))
            .or_else(|| json_as_string(search_result.get("songmid")))
        else {
            return Ok(self.empty_song(&search_result, json!({})));
        };

        const REQUEST_KEYS: &[&str] = &[
            "charlespikachuNzg5OTMzNDRiOWJmMTEwNTY1NTU5OTAwOWNkYmEzZDI=",
            "charlespikachuY2U3NzhlYjBkMTg1OGVkZmI0YjIwNzFhMTE1ZjFlZGY=",
            "charlespikachuNzRhNjdhZjM3ZjUyODg4MjYxNmRkMzU1OTdlYTc0MGQ=",
        ];
        const QUALITIES: &[&str] = &["臻品母带", "臻品全景声", "臻品2.0", "SQ无损"];

        let mut headers = BTreeMap::new();
        headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
        let mut song_info = self.empty_song(&search_result, json!({}));
        let mut download_result = json!({});

        for &q in QUALITIES {
            self.helper.check_cancelled(cancel)?;
            let raw_key = REQUEST_KEYS[fastrand::usize(..REQUEST_KEYS.len())];
            let api_key = BASE64_STANDARD
                .decode(&raw_key[14..])
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default();
            let opts = third_party_request_options(
                &self.metadata.source_id,
                headers.clone(),
                request_overrides,
            );
            let xcvts_url = crate::build_url_with_query(
                "https://api.xcvts.cn/api/music/qq",
                [
                    ("apiKey", api_key.as_str()),
                    ("mid", song_id.as_str()),
                    ("type", q),
                ],
            );
            let resp = ctx
                .http_client
                .get(&xcvts_url, opts, cancel.clone())
                .await?;
            download_result = parse_json_payload(&resp.bytes().await?)?;
            let Some(dl_url) =
                json_as_string(safe_extract_from_dict(&download_result, &["data", "music"]))
                    .filter(|u| u.starts_with("http"))
            else {
                continue;
            };
            let lyric = clean_lrc(
                json_as_string(safe_extract_from_dict(&download_result, &["data", "lyric"]))
                    .as_deref(),
            );
            let probe = self
                .helper
                .probe_audio(ctx, &dl_url, RequestPhase::Parse, request_overrides, cancel)
                .await?;
            let meta_dur_s = json_as_f64(search_result.get("interval"))
                .filter(|d| d.is_finite() && *d > 0.0)
                .map(|d| d.round() as u64)
                .unwrap_or(0);
            let dur_override = if meta_dur_s > 0 {
                Some(meta_dur_s)
            } else {
                extract_duration_seconds_from_lrc(Some(&lyric))
                    .map(|d| d as u64)
                    .filter(|&d| d > 0)
            };
            song_info = self.build_song_from_meta(
                &search_result,
                download_result.clone(),
                probe,
                &song_id,
                dur_override,
                if lyric.is_empty() { None } else { Some(lyric) },
                json_as_string(safe_extract_from_dict(&download_result, &["data", "title"])),
                json_as_string(safe_extract_from_dict(
                    &download_result,
                    &["data", "singer"],
                ))
                .map(|s| s.replace('/', ", ")),
                json_as_string(safe_extract_from_dict(
                    &download_result,
                    &["data", "album_name"],
                )),
                json_as_string(safe_extract_from_dict(&download_result, &["data", "cover"])),
                None,
            );
            if BaseAdapterHelper::is_valid_song(&song_info) {
                break;
            }
        }
        Ok(self.apply_lossless_guard(song_info, &search_result, download_result))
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
        let Some(song_id) = json_as_string(search_result.get("mid"))
            .or_else(|| json_as_string(search_result.get("songmid")))
        else {
            return Ok(self.empty_song(&search_result, json!({})));
        };
        let Some((download_result, probe)) = fetch_qqovo_raw(
            &self.helper,
            ctx,
            &song_id,
            "tencent",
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
            &song_id,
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
        let Some(song_id) = json_as_string(search_result.get("mid"))
            .or_else(|| json_as_string(search_result.get("songmid")))
        else {
            return Ok(self.empty_song(&search_result, json!({})));
        };
        let Some((download_result, probe)) =
            fetch_lzmhhh_raw(&self.helper, ctx, &song_id, "qq", request_overrides, cancel).await?
        else {
            return Ok(self.empty_song(&search_result, json!({})));
        };
        Ok(self.build_song_from_meta(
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
        let Some(song_id) = json_as_string(search_result.get("mid"))
            .or_else(|| json_as_string(search_result.get("songmid")))
        else {
            return Ok(self.empty_song(&search_result, json!({})));
        };
        let url = format!("https://api.chksz.com/api/qq_music?mid={song_id}&size=master");
        let Some((download_result, probe)) =
            fetch_chksz_raw(&self.helper, ctx, &url, request_overrides, cancel).await?
        else {
            return Ok(self.empty_song(&search_result, json!({})));
        };
        Ok(self.build_song_from_meta(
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
            None,
        ))
    }

    async fn parse_with_lxmusic_api(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        let search_result = self
            .ensure_song_meta(ctx, search_result, request_overrides, cancel)
            .await?;
        let Some(song_id) = json_as_string(search_result.get("mid"))
            .or_else(|| json_as_string(search_result.get("songmid")))
        else {
            return Ok(self.empty_song(&search_result, json!({})));
        };
        let mut headers = BTreeMap::new();
        headers.insert("Content-Type".to_string(), "application/json".to_string());
        headers.insert(
            "User-Agent".to_string(),
            "lx-music-request/2.12.2".to_string(),
        );
        headers.insert("X-Request-Key".to_string(), "share-v3".to_string());

        let mut song_info = self.empty_song(&search_result, json!({}));
        for q in ["flac24bit", "hires", "flac", "320k"] {
            self.helper.check_cancelled(cancel)?;
            let opts = third_party_request_options(
                &self.metadata.source_id,
                headers.clone(),
                request_overrides,
            );
            let resp = ctx
                .http_client
                .get(
                    &format!("https://lxmusicapi.onrender.com/url/tx/{song_id}/{q}"),
                    opts,
                    cancel.clone(),
                )
                .await?;
            let download_result = parse_json_payload(&resp.bytes().await?)?;
            let Some(dl_url) =
                json_as_string(download_result.get("url")).filter(|u| u.starts_with("http"))
            else {
                continue;
            };
            let msg = json_as_string(download_result.get("msg")).unwrap_or_default();
            if msg.contains("无法获取") || dl_url.contains("http://panspace.kuwo.cn/") {
                continue;
            }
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
                None,
            );
            if BaseAdapterHelper::is_valid_song(&song_info) {
                break;
            }
        }
        Ok(song_info)
    }

    async fn parse_with_tang_api(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        let search_result = self
            .ensure_song_meta(ctx, search_result, request_overrides, cancel)
            .await?;
        let Some(song_id) = json_as_string(search_result.get("mid"))
            .or_else(|| json_as_string(search_result.get("songmid")))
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
                &format!("https://tang.api.s01s.cn/music_open_api.php?mid={song_id}"),
                opts,
                cancel.clone(),
            )
            .await?;
        let download_result = parse_json_payload(&resp.bytes().await?)?;
        let dl_url = [
            "song_play_url_sq",
            "song_play_url_pq",
            "song_play_url_accom",
            "song_play_url_hq",
            "song_play_url",
            "song_play_url_standard",
            "song_play_url_fq",
        ]
        .iter()
        .find_map(|k| json_as_string(download_result.get(*k)))
        .filter(|u| u.starts_with("http"));
        let Some(dl_url) = dl_url else {
            return Ok(self.empty_song(&search_result, download_result));
        };
        let probe = self
            .helper
            .probe_audio(ctx, &dl_url, RequestPhase::Parse, request_overrides, cancel)
            .await?;
        let dur_s = json_as_string(download_result.get("duration"))
            .map(|s| parse_duration_text_to_seconds(&s))
            .unwrap_or(0);
        let lyric = clean_lrc(json_as_string(download_result.get("song_lyric")).as_deref());
        Ok(self.build_song_from_meta(
            &search_result,
            download_result.clone(),
            probe,
            &song_id,
            Some(dur_s),
            if lyric.is_empty() { None } else { Some(lyric) },
            json_as_string(download_result.get("song_name")),
            json_as_string(download_result.get("singer_name")),
            json_as_string(download_result.get("album_name")),
            json_as_string(download_result.get("album_pic")),
            None,
        ))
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

        // Ordered by live availability & latency: vkeys (~120-340ms) then tang (~900ms).
        const ENDPOINTS: &[(&str, usize)] = &[
            ("qq:vkeys", 0),
            ("qq:tang", 4),
            ("third_party:qqovo", 3),
            ("qq:xcvts", 1),
            ("third_party:chksz", 2),
            ("third_party:lzmhhh", 5),
            ("qq:lxmusic", 6),
        ];

        let mut attempted_any = false;
        let chain_started = std::time::Instant::now();
        const FALLBACK_CHAIN_BUDGET: std::time::Duration = std::time::Duration::from_millis(2600);
        for (pos, &(key, idx)) in ENDPOINTS.iter().enumerate() {
            if pos > 0 && chain_started.elapsed() >= FALLBACK_CHAIN_BUDGET {
                break;
            }
            if idx == 1 && quality != QualityPreference::LosslessFirst {
                continue;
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
                            self.parse_with_vkeys_api(
                                ctx,
                                search_result,
                                quality,
                                request_overrides,
                                cancel,
                            )
                            .await
                        }
                        1 => {
                            self.parse_with_xcvts_api(ctx, search_result, request_overrides, cancel)
                                .await
                        }
                        2 => {
                            self.parse_with_chksz_api(ctx, search_result, request_overrides, cancel)
                                .await
                        }
                        3 => {
                            self.parse_with_qqovo_api(ctx, search_result, request_overrides, cancel)
                                .await
                        }
                        4 => {
                            self.parse_with_tang_api(ctx, search_result, request_overrides, cancel)
                                .await
                        }
                        5 => {
                            self.parse_with_lzmhhh_api(
                                ctx,
                                search_result,
                                request_overrides,
                                cancel,
                            )
                            .await
                        }
                        _ => {
                            self.parse_with_lxmusic_api(
                                ctx,
                                search_result,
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
                    self.parse_with_vkeys_api(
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
        let Some(song_id) = json_as_string(search_result.get("mid"))
            .or_else(|| json_as_string(search_result.get("songmid")))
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
            let credential = Credential::from_cookies_dict(&cookies);

            let (qualities, module, method, endpoint) = if self.use_encrypted_endpoint {
                (
                    ENCRYPTED_SORTED_QUALITIES,
                    "music.vkey.GetEVkey",
                    "CgiGetEVkey",
                    QQCryptoUtils::ENC_ENDPOINT,
                )
            } else {
                let q = match quality {
                    QualityPreference::LosslessFirst => SORTED_QUALITIES,
                    QualityPreference::High320k => HIGH320K_SORTED_QUALITIES,
                    QualityPreference::Standard => STANDARD_SORTED_QUALITIES,
                };
                (
                    q,
                    "music.vkey.GetVkey",
                    "UrlGetVkey",
                    QQCryptoUtils::ENDPOINT,
                )
            };

            let mut extra_headers = BTreeMap::new();
            extra_headers.insert("Content-Type".to_string(), "application/json".to_string());

            for &(prefix, ext_dot) in qualities {
                self.helper.check_cancelled(cancel)?;
                let mut params = serde_json::Map::new();
                params.insert(
                    "filename".to_string(),
                    json!([format!("{prefix}{song_id}{song_id}{ext_dot}")]),
                );
                params.insert("guid".to_string(), json!(QQCryptoUtils::random_guid()));
                params.insert("songmid".to_string(), json!([song_id]));
                params.insert("songtype".to_string(), json!([0]));

                let mut common_ov = serde_json::Map::new();
                common_ov.insert("ct".to_string(), json!("19"));

                let current_rule = QQCryptoUtils::build_request_data(
                    &params,
                    module,
                    method,
                    Some(&credential),
                    Some(&common_ov),
                    true,
                    Some(&ctx.http_client),
                    request_overrides,
                    cancel,
                )
                .await?;

                let req_url = if self.use_encrypted_endpoint {
                    let sign = QQCryptoUtils::sign(&current_rule);
                    format!("{endpoint}?sign={sign}")
                } else {
                    endpoint.to_string()
                };
                let body = serde_json::to_string(&current_rule)
                    .unwrap_or_default()
                    .into_bytes();

                let resp = match self
                    .helper
                    .request_with_retry_cap(
                        ctx,
                        true,
                        &req_url,
                        RequestPhase::Parse,
                        Some(&extra_headers),
                        None,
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
                let key_prefix = format!("{module}.{method}");
                let rel_url = json_as_string(safe_extract_from_dict(
                    &download_result,
                    &[&key_prefix, "data", "midurlinfo", "0", "purl"],
                ))
                .or_else(|| {
                    json_as_string(safe_extract_from_dict(
                        &download_result,
                        &[&key_prefix, "data", "midurlinfo", "0", "wifiurl"],
                    ))
                });
                let Some(rel) = rel_url.filter(|s| !s.is_empty()) else {
                    continue;
                };

                let ekey = if self.use_encrypted_endpoint {
                    json_as_string(safe_extract_from_dict(
                        &download_result,
                        &[&key_prefix, "data", "midurlinfo", "0", "ekey"],
                    ))
                } else {
                    None
                };

                let full_url = Url::parse(QQCryptoUtils::MUSIC_DOMAIN)
                    .and_then(|base| base.join(&rel))
                    .map(|u| u.to_string())
                    .unwrap_or_else(|_| format!("{}{rel}", QQCryptoUtils::MUSIC_DOMAIN));

                let probe = self
                    .helper
                    .probe_audio(
                        ctx,
                        &full_url,
                        RequestPhase::Parse,
                        request_overrides,
                        cancel,
                    )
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
                    ekey,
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
        let mut lrc_ro = request_overrides.cloned().unwrap_or_default();
        lrc_ro.headers.clear();
        let mut lrc_headers = BTreeMap::new();
        lrc_headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
        lrc_headers.insert(
            "Referer".to_string(),
            "https://y.qq.com/portal/player.html".to_string(),
        );
        let lrc_url = format!(
            "https://c.y.qq.com/lyric/fcgi-bin/fcg_query_lyric_new.fcg?songmid={song_id}&g_tk=5381&loginUin=0&hostUin=0&format=json&inCharset=utf8&outCharset=utf-8&platform=yqq"
        );
        if chosen.lyric.is_none() {
            match ctx
                .http_client
                .get(
                    &lrc_url,
                    HttpRequestOptions {
                        source_id: Some(self.metadata.source_id.clone()),
                        phase: RequestPhase::Parse,
                        base_headers: lrc_headers,
                        request_overrides: Some(lrc_ro),
                        ..Default::default()
                    },
                    cancel.clone(),
                )
                .await
            {
                Ok(lrc_resp) => match lrc_resp.bytes().await {
                    Ok(bytes) => {
                        let lrc_json = resp2json(&bytes);
                        let trans_txt = json_as_string(lrc_json.get("trans"))
                            .and_then(|raw_b64| BASE64_STANDARD.decode(raw_b64.trim()).ok())
                            .map(|decoded| clean_lrc(Some(&String::from_utf8_lossy(&decoded))))
                            .filter(|s| !s.is_empty() && s != "NULL");
                        if let Some(raw_b64) = json_as_string(lrc_json.get("lyric")) {
                            if let Ok(decoded) = BASE64_STANDARD.decode(raw_b64.trim()) {
                                let lrc_txt = clean_lrc(Some(&String::from_utf8_lossy(&decoded)));
                                if let Some(obj) = chosen.raw_data.as_object_mut() {
                                    obj.insert("lyric".to_string(), lrc_json);
                                }
                                if !lrc_txt.is_empty() && lrc_txt != "NULL" {
                                    chosen.lyric = Some(lrc_txt);
                                }
                                if let Some(t) = trans_txt {
                                    chosen.lyric_translation = Some(t);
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
        if !map.contains_key("mid") && !map.contains_key("songmid") {
            if let Some(ref ident) = song.identifier {
                if !ident.trim().is_empty() {
                    map.insert("mid".to_string(), Value::String(ident.trim().to_string()));
                }
            }
        }
        if !map.contains_key("title") && !map.contains_key("songname") && !map.contains_key("name")
        {
            if let Some(ref name) = song.song_name {
                if !name.trim().is_empty() {
                    map.insert("title".to_string(), Value::String(name.clone()));
                }
            }
        }
        if !map.contains_key("interval") {
            if let Some(dur_s) = song.duration_s.filter(|&d| d > 0) {
                map.insert("interval".to_string(), json!(dur_s));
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
        if !host_matches_suffix(Some(&hostname), QQ_MUSIC_HOSTS) {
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

        for u in [Some(&parsed), frag_parsed.as_ref()].into_iter().flatten() {
            for key in ["id", "disstid", "tid"] {
                for (k, v) in u.query_pairs() {
                    if k == key && !v.trim().is_empty() {
                        return Some(v.trim().to_string());
                    }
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
            } else if !segs.is_empty() && !matches!(hostname.as_str(), "c.y.qq.com" | "c6.y.qq.com")
            {
                let cand = segs
                    .last()
                    .unwrap()
                    .trim_end_matches(".html")
                    .trim_end_matches(".htm")
                    .trim();
                if !cand.is_empty()
                    && !matches!(cand.to_ascii_lowercase().as_str(), "playlist" | "ryqq")
                {
                    return Some(cand.to_string());
                }
            }
        }
        None
    }
}

#[async_trait]
impl SourceAdapter for QQAdapter {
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
        let kw = keyword.trim();
        if kw.is_empty() {
            return Err(AppError::with_source(
                ErrorCode::InvalidInput,
                "Search keyword must not be empty.",
                Some(&self.metadata.source_id),
            ));
        }
        let (total_limit, page_size) = self.helper.effective_search_limits(ctx, opts.limit);
        let pages = self
            .construct_search_pages(
                ctx,
                kw,
                &opts.rule,
                opts.request_overrides.as_ref(),
                total_limit,
                page_size,
                &cancel,
            )
            .await?;
        let helper = self.helper.clone();
        let use_enc = self.use_encrypted_endpoint;
        let metadata_only = opts.metadata_only;

        self.helper
            .run_paginated_search_with_progress(
                ctx,
                keyword,
                &opts,
                &cancel,
                on_progress.as_ref(),
                pages,
                move |ctx, _kw, (base_url, sign, body), page_size, req_ov, cancel, sub_prog| {
                    let helper = helper.clone();
                    async move {
                        helper.check_cancelled(&cancel)?;
                        let adapter = Arc::new(QQAdapter::new(use_enc));
                        let req_url = match sign {
                            Some(s) => format!("{base_url}?sign={s}"),
                            None => base_url,
                        };
                        let mut extra_headers = BTreeMap::new();
                        extra_headers
                            .insert("Content-Type".to_string(), "application/json".to_string());

                        let resp = helper
                            .post(
                                &ctx,
                                &req_url,
                                RequestPhase::Search,
                                Some(&extra_headers),
                                None,
                                req_ov.as_ref(),
                                Some(body.clone()),
                                &cancel,
                            )
                            .await?;

                        let mut json_val = resp2json(&resp.bytes().await?);
                        let mut songs = safe_extract_from_dict(
                            &json_val,
                            &[
                                "music.search.SearchCgiService.DoSearchForQQMusicMobile",
                                "data",
                                "body",
                                "item_song",
                            ],
                        )
                        .and_then(|v| v.as_array())
                        .cloned()
                        .unwrap_or_default();

                        // If QQ encrypted search transiently returns empty (e.g. cold QIMEI or
                        // per-request rate filter), re-sign once with a fresh `searchid`.
                        if songs.is_empty() && use_enc {
                            if let Ok(mut retry_payload) = serde_json::from_slice::<Value>(&body) {
                                if let Some(param) = retry_payload
                                    .pointer_mut(
                                        "/music.search.SearchCgiService.DoSearchForQQMusicMobile/param",
                                    )
                                    .and_then(Value::as_object_mut)
                                {
                                    param.insert(
                                        "searchid".to_string(),
                                        json!(QQCryptoUtils::random_search_id()),
                                    );
                                }
                                let retry_sign = QQCryptoUtils::sign(&retry_payload);
                                let retry_url =
                                    format!("{}?sign={retry_sign}", QQCryptoUtils::ENC_ENDPOINT);
                                let retry_body = serde_json::to_string(&retry_payload)
                                    .unwrap_or_default()
                                    .into_bytes();
                                if let Ok(fallback_resp) = helper
                                    .post(
                                        &ctx,
                                        &retry_url,
                                        RequestPhase::Search,
                                        Some(&extra_headers),
                                        None,
                                        req_ov.as_ref(),
                                        Some(retry_body),
                                        &cancel,
                                    )
                                    .await
                                {
                                    if let Ok(fb_bytes) = fallback_resp.bytes().await {
                                        json_val = resp2json(&fb_bytes);
                                        songs = safe_extract_from_dict(
                                            &json_val,
                                            &[
                                                "music.search.SearchCgiService.DoSearchForQQMusicMobile",
                                                "data",
                                                "body",
                                                "item_song",
                                            ],
                                        )
                                        .and_then(|v| v.as_array())
                                        .cloned()
                                        .unwrap_or_default();
                                    }
                                }
                            }
                        }

                        let mut candidates = Vec::new();
                        let mut cand_ids = HashSet::new();
                        for item in songs {
                            if !item.is_object() {
                                continue;
                            }
                            if let Some(id) = json_as_string(item.get("mid"))
                                .or_else(|| json_as_string(item.get("songmid")))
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
                                let Some(song_id) = json_as_string(item.get("mid"))
                                    .or_else(|| json_as_string(item.get("songmid")))
                                else {
                                    continue;
                                };
                                let song_name = json_as_string(item.get("title"))
                                    .or_else(|| json_as_string(item.get("name")))
                                    .or_else(|| json_as_string(item.get("songname")));
                                let singers = item
                                    .get("singer")
                                    .and_then(|v| v.as_array())
                                    .map(|arr| {
                                        arr.iter()
                                            .filter_map(|s| json_as_string(s.get("name")))
                                            .collect::<Vec<_>>()
                                            .join(", ")
                                    });
                                let album = json_as_string(safe_extract_from_dict(
                                    &item,
                                    &["album", "title"],
                                ))
                                .or_else(|| {
                                    json_as_string(safe_extract_from_dict(
                                        &item,
                                        &["album", "name"],
                                    ))
                                })
                                .or_else(|| json_as_string(item.get("albumname")));
                                let album_mid = json_as_string(safe_extract_from_dict(
                                    &item,
                                    &["album", "mid"],
                                ))
                                .or_else(|| json_as_string(item.get("albummid")))
                                .unwrap_or_default();
                                let cover_url = if album_mid.trim().is_empty() {
                                    None
                                } else {
                                    Some(format!(
                                        "https://y.gtimg.cn/music/photo_new/T002R800x800M000{album_mid}.jpg"
                                    ))
                                };
                                let dur_s = json_as_f64(item.get("interval")).unwrap_or(0.0) as u64;
                                let size_flac = json_as_f64(safe_extract_from_dict(
                                    &item,
                                    &["file", "size_flac"],
                                ))
                                .unwrap_or(0.0);
                                let size_mp3 = json_as_f64(safe_extract_from_dict(
                                    &item,
                                    &["file", "size_320mp3"],
                                ))
                                .unwrap_or(0.0)
                                    + json_as_f64(safe_extract_from_dict(
                                        &item,
                                        &["file", "size_128mp3"],
                                    ))
                                    .unwrap_or(0.0);
                                let ext_hint = if size_flac > 0.0 {
                                    Some("flac")
                                } else if size_mp3 > 0.0 {
                                    Some("mp3")
                                } else {
                                    Some("m4a")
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
        if !host_matches_suffix(Some(&hostname), QQ_MUSIC_HOSTS) {
            return Ok(false);
        }
        if matches!(hostname.as_str(), "c.y.qq.com" | "c6.y.qq.com")
            && Self::extract_playlist_id(&normalized).is_none()
        {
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
                format!("Unsupported QQ Music playlist URL: {playlist_url}"),
                Some(&self.metadata.source_id),
            ));
        };

        let mut extra_headers = BTreeMap::new();
        extra_headers.insert(
            "Referer".to_string(),
            format!("https://y.qq.com/n/ryqq/playlist/{playlist_id}"),
        );
        let url = format!(
            "https://c.y.qq.com/qzone/fcg-bin/fcg_ucc_getcdinfo_byids_cp.fcg?disstid={playlist_id}&type=1&json=1&utf8=1&onlysong=0&format=json"
        );
        let resp = self
            .helper
            .get(
                ctx,
                &url,
                RequestPhase::Parse,
                Some(&extra_headers),
                None,
                Some(&opts),
                &cancel,
            )
            .await?;
        let playlist_result = resp2json(&resp.bytes().await?);
        let tracks_in_playlist =
            safe_extract_from_dict(&playlist_result, &["cdlist", "0", "songlist"])
                .or_else(|| safe_extract_from_dict(&playlist_result, &["cdlist", "0", "list"]))
                .or_else(|| safe_extract_from_dict(&playlist_result, &["songlist"]))
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|v| v.is_object())
                .collect::<Vec<_>>();

        let raw_pl_name = json_as_string(safe_extract_from_dict(
            &playlist_result,
            &["cdlist", "0", "dissname"],
        ))
        .unwrap_or_else(|| format!("playlist-{playlist_id}"));
        let playlist_name = legalize_string(&raw_pl_name, true, 255, true, "NULL");

        let opts_arc = Arc::new(opts);
        let use_enc = self.use_encrypted_endpoint;
        self.helper
            .resolve_playlist_tracks(
                ctx,
                tracks_in_playlist,
                &playlist_id,
                &playlist_name,
                &resolved_url,
                &cancel,
                on_progress.as_ref(),
                move |ctx, track, cancel| {
                    let opts_clone = (*opts_arc).clone();
                    async move {
                        let adapter = QQAdapter::new(use_enc);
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
                "QQAdapter failed to resolve a playable URL.",
                Some(&self.metadata.source_id),
            ))
        }
    }
}
