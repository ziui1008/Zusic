//! Kuwo Music adapter matching `musicdl 2.14.2`.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use once_cell::sync::Lazy;
use regex::Regex;
use scraper::{Html, Selector};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use url::Url;

use zusic_core::{
    AppError, AudioProbeResult, ErrorCode, PlaylistResult, QualityPreference, RequestOverrides,
    RequestPhase, SongInfo,
};
use zusic_net::{
    clean_lrc, host_matches_suffix, legalize_string, obtain_hostname, resp2json,
    safe_extract_from_dict, DEFAULT_USER_AGENT, KUWO_MUSIC_HOSTS,
};

use crate::base::{
    build_metadata_song_info, build_song_info, build_url_with_query, is_meta_checked, json_as_f64,
    json_as_string, mark_meta_checked, merge_resolved_playable, AdapterContext, BaseAdapterHelper,
    ProgressCallback, SearchOptions, SourceAdapter, SourceMetadata,
};
use crate::crypto_kuwo::KuwoCryptoUtils;
use crate::third_party::{
    parse_duration_text_to_seconds, parse_json_payload, run_endpoint_attempt,
    third_party_request_options, EndpointAttempt,
};

const NON_PLAYLIST_SEGMENTS: &[&str] = &[
    "play_detail",
    "singer_detail",
    "album_detail",
    "mvplay",
    "song",
    "artist",
];

static RE_COVER: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"https://img\d+\.kuwo\.cn/star/(?:albumcover|starheads)/[^"'<>\s]+?\.jpg"#)
        .unwrap()
});
static RE_DURATION_MIN: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"songTimeMinutes:\s*"([^"]+)""#).unwrap());
static RE_DURATION_SEC: Lazy<Regex> = Lazy::new(|| Regex::new(r"duration:\s*(\d+)").unwrap());
static RE_HTTP_URL: Lazy<Regex> = Lazy::new(|| Regex::new(r#"http[^\s$"]+"#).unwrap());

pub struct KuwoAdapter {
    metadata: SourceMetadata,
    pub helper: BaseAdapterHelper,
}

impl Default for KuwoAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl KuwoAdapter {
    pub const MUSIC_QUALITIES: &'static [(u32, &'static str)] = &[(22000, "flac"), (320, "mp3")];

    pub fn new() -> Self {
        let metadata = SourceMetadata {
            source_id: "KuwoMusicClient".to_string(),
            display_name: "Kuwo Music".to_string(),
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

    fn extract_song_id(item: &Value) -> String {
        let raw = json_as_string(item.get("MUSICRID"))
            .or_else(|| json_as_string(item.get("musicrid")))
            .or_else(|| json_as_string(item.get("rid")))
            .or_else(|| json_as_string(item.get("id")))
            .unwrap_or_default();
        raw.strip_prefix("MUSIC_")
            .unwrap_or(&raw)
            .trim()
            .to_string()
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
            params.insert("vipver".to_string(), "1".to_string());
            params.insert("client".to_string(), "kt".to_string());
            params.insert("ft".to_string(), "music".to_string());
            params.insert("cluster".to_string(), "0".to_string());
            params.insert("strategy".to_string(), "2012".to_string());
            params.insert("encoding".to_string(), "utf8".to_string());
            params.insert("rformat".to_string(), "json".to_string());
            params.insert("mobi".to_string(), "1".to_string());
            params.insert("issubtitle".to_string(), "1".to_string());
            params.insert("show_copyright_off".to_string(), "1".to_string());
            params.insert("pn".to_string(), (count / page_size).to_string());
            params.insert("rn".to_string(), page_size.to_string());
            params.insert("all".to_string(), keyword.to_string());
            for (k, v) in rule {
                let vs = match v {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    Value::Bool(b) => b.to_string(),
                    _ => serde_json::to_string(v).unwrap_or_default(),
                };
                params.insert(k.clone(), vs);
            }
            params.insert("rn".to_string(), page_size.to_string());
            params.insert("pn".to_string(), (count / page_size).to_string());

            let refs: Vec<(&str, &str)> = params
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            urls.push(build_url_with_query(
                "http://www.kuwo.cn/search/searchMusicBykeyWord",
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
        if song_id.is_empty() {
            return Ok(json!({}));
        }

        let mut h5_headers = BTreeMap::new();
        h5_headers.insert(
            "User-Agent".to_string(),
            "Mozilla/5.0 (iPhone; CPU iPhone OS 16_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/16.0 Mobile/15E148 Safari/604.1".to_string(),
        );
        h5_headers.insert(
            "Referer".to_string(),
            format!("https://m.kuwo.cn/yinyue/{song_id}"),
        );
        h5_headers.insert(
            "Accept".to_string(),
            "application/json, text/plain, */*".to_string(),
        );

        match self
            .helper
            .get(
                ctx,
                &format!("https://m.kuwo.cn/newh5/singles/songinfoandlrc?musicId={song_id}"),
                RequestPhase::Parse,
                Some(&h5_headers),
                None,
                request_overrides,
                cancel,
            )
            .await
        {
            Ok(resp) => {
                let json_val = resp2json(&resp.bytes().await?);
                if let Some(detail) = safe_extract_from_dict(&json_val, &["data", "songinfo"]) {
                    if json_as_string(detail.get("album")).is_some()
                        && json_as_string(detail.get("duration")).is_some()
                    {
                        return Ok(detail.clone());
                    }
                }
            }
            Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
            Err(_) => {}
        }

        // Fallback to HTML detail page via scraper
        self.helper.check_cancelled(cancel)?;
        let mut html_headers = BTreeMap::new();
        html_headers.insert("Referer".to_string(), "https://www.kuwo.cn/".to_string());
        html_headers.insert("Accept-Language".to_string(), "zh-CN,zh;q=0.9".to_string());
        let resp = match self
            .helper
            .get(
                ctx,
                &format!("https://www.kuwo.cn/play_detail/{song_id}"),
                RequestPhase::Parse,
                Some(&html_headers),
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
        let raw_text = resp.text().await?;
        if raw_text.is_empty() {
            return Ok(json!({}));
        }

        let decoded = html_escape::decode_html_entities(&raw_text).into_owned();
        let page_text = decoded.replace(r"\u002F", "/");
        let doc = Html::parse_document(&page_text);

        let text_of = |sel_str: &str| -> Option<String> {
            let sel = Selector::parse(sel_str).ok()?;
            doc.select(&sel)
                .next()
                .map(|el| el.text().collect::<String>().trim().to_string())
                .filter(|s| !s.is_empty())
        };
        let value_of = |sel_str: &str| -> Option<String> {
            let sel = Selector::parse(sel_str).ok()?;
            doc.select(&sel)
                .next()
                .and_then(|el| el.value().attr("value"))
                .map(str::to_string)
        };

        let cover_candidates: Vec<String> = RE_COVER
            .find_iter(&page_text)
            .map(|m| m.as_str().to_string())
            .collect();
        let pic = cover_candidates
            .iter()
            .find(|u| u.contains("/500/"))
            .cloned()
            .or_else(|| cover_candidates.last().cloned());

        let duration_text = if let Some(c) = RE_DURATION_MIN.captures(&page_text) {
            c.get(1).map(|m| m.as_str().to_string()).unwrap_or_default()
        } else if let Some(c) = RE_DURATION_SEC.captures(&page_text) {
            let sec: u64 = c.get(1).and_then(|m| m.as_str().parse().ok()).unwrap_or(0);
            format!("{:02}:{:02}", sec / 60, sec % 60)
        } else {
            String::new()
        };

        Ok(json!({
            "id": song_id,
            "songName": value_of("#songinfo-name"),
            "artist": text_of("p.artist_name span.name"),
            "album": text_of("span.album_name"),
            "duration": parse_duration_text_to_seconds(&duration_text),
            "pic": pic,
        }))
    }

    async fn ensure_song_meta(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        song_id: &str,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<Value, AppError> {
        if is_meta_checked(search_result)
            || json_as_string(search_result.get("SONGNAME"))
                .or_else(|| json_as_string(search_result.get("name")))
                .or_else(|| json_as_string(search_result.get("songName")))
                .is_some()
        {
            return Ok(search_result.clone());
        }
        let meta = self
            .get_song_meta_info(ctx, song_id, request_overrides, cancel)
            .await?;
        let Some(meta_obj) = meta.as_object() else {
            return Ok(search_result.clone());
        };
        let mut merged = search_result.as_object().cloned().unwrap_or_default();
        for (k, v) in meta_obj {
            let missing = match merged.get(k) {
                None | Some(Value::Null) => true,
                Some(Value::String(s)) if s.is_empty() => true,
                _ => false,
            };
            if !v.is_null() && missing {
                merged.insert(k.clone(), v.clone());
            }
        }
        Ok(Value::Object(merged))
    }

    fn build_song_from_meta(
        &self,
        search_result: &Value,
        download_result: Value,
        probe: AudioProbeResult,
        song_id: &str,
        lyric: Option<String>,
    ) -> SongInfo {
        let song_name = json_as_string(search_result.get("SONGNAME"))
            .or_else(|| json_as_string(search_result.get("name")))
            .or_else(|| json_as_string(search_result.get("songName")));
        let singers = json_as_string(search_result.get("ARTIST"))
            .or_else(|| json_as_string(search_result.get("artist")));
        let album = json_as_string(search_result.get("ALBUM"))
            .or_else(|| json_as_string(search_result.get("album")));
        let cover_url = json_as_string(search_result.get("hts_MVPIC"))
            .or_else(|| json_as_string(search_result.get("albumpic")))
            .or_else(|| json_as_string(search_result.get("pic")));
        let dur_s = json_as_f64(search_result.get("DURATION"))
            .or_else(|| json_as_f64(search_result.get("duration")))
            .unwrap_or(0.0) as u64;

        build_song_info(
            &self.metadata.source_id,
            json!({"search": search_result, "download": download_result, "lyric": {}}),
            song_name.as_deref(),
            singers.as_deref(),
            album.as_deref(),
            probe,
            song_id,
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

    pub async fn parse_with_nxinxz_api(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        self.parse_with_nxinxz_api_for_quality(
            ctx,
            search_result,
            QualityPreference::LosslessFirst,
            request_overrides,
            cancel,
        )
        .await
    }

    async fn parse_with_nxinxz_api_for_quality(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        quality: QualityPreference,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        let song_id = Self::extract_song_id(search_result);
        if song_id.is_empty() {
            return Ok(self.empty_song(search_result, json!({})));
        }
        let search_result = self
            .ensure_song_meta(ctx, search_result, &song_id, request_overrides, cancel)
            .await?;
        let mut headers = BTreeMap::new();
        headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
        let mut song_info = self.empty_song(&search_result, json!({}));
        let mut download_result = json!({});

        let levels: &[&str] = match quality {
            QualityPreference::LosslessFirst => &["lossless", "exhigh", "standard"],
            QualityPreference::High320k => &["exhigh", "standard"],
            QualityPreference::Standard => &["standard"],
        };
        for &q in levels {
            self.helper.check_cancelled(cancel)?;
            let opts = third_party_request_options(
                &self.metadata.source_id,
                headers.clone(),
                request_overrides,
            );
            let resp = ctx
                .http_client
                .get(
                    &format!("http://music.nxinxz.com/kw.php?id={song_id}&level={q}&type=json"),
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
            let probe = self
                .helper
                .probe_audio(ctx, &dl_url, RequestPhase::Parse, request_overrides, cancel)
                .await?;
            song_info = self.build_song_from_meta(
                &search_result,
                download_result.clone(),
                probe,
                &song_id,
                None,
            );
            if BaseAdapterHelper::is_valid_song(&song_info) {
                break;
            }
        }
        Ok(self.apply_lossless_guard(song_info, &search_result, download_result))
    }

    async fn parse_with_haitangw_api(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        quality: QualityPreference,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        let song_id = Self::extract_song_id(search_result);
        if song_id.is_empty() {
            return Ok(self.empty_song(search_result, json!({})));
        }
        let search_result = self
            .ensure_song_meta(ctx, search_result, &song_id, request_overrides, cancel)
            .await?;
        let mut headers = BTreeMap::new();
        headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
        let mut song_info = self.empty_song(&search_result, json!({}));
        let mut download_result = json!({});

        let levels: &[&str] = match quality {
            QualityPreference::LosslessFirst => &["lossless", "exhigh", "standard"],
            QualityPreference::High320k => &["exhigh", "standard"],
            QualityPreference::Standard => &["standard"],
        };
        for &q in levels {
            self.helper.check_cancelled(cancel)?;
            let opts = third_party_request_options(
                &self.metadata.source_id,
                headers.clone(),
                request_overrides,
            );
            let resp = ctx
                .http_client
                .get(
                    &format!("https://musicapi.haitangw.net/music/kw.php?id={song_id}&level={q}&type=json"),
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
            let probe = self
                .helper
                .probe_audio(ctx, &dl_url, RequestPhase::Parse, request_overrides, cancel)
                .await?;
            song_info = self.build_song_from_meta(
                &search_result,
                download_result.clone(),
                probe,
                &song_id,
                None,
            );
            if BaseAdapterHelper::is_valid_song(&song_info) {
                break;
            }
        }
        Ok(self.apply_lossless_guard(song_info, &search_result, download_result))
    }

    async fn parse_with_xcloudv_api(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        let song_id = Self::extract_song_id(search_result);
        if song_id.is_empty() {
            return Ok(self.empty_song(search_result, json!({})));
        }
        let search_result = self
            .ensure_song_meta(ctx, search_result, &song_id, request_overrides, cancel)
            .await?;
        let mut headers = BTreeMap::new();
        headers.insert(
            "Origin".to_string(),
            "https://music.xcloudv.top".to_string(),
        );
        headers.insert(
            "Referer".to_string(),
            "https://music.xcloudv.top/".to_string(),
        );
        headers.insert("Content-Type".to_string(), "application/json".to_string());
        headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());

        let body = serde_json::to_vec(&json!({
            "action": "url",
            "songid": song_id,
            "yz": "5",
        }))
        .unwrap();
        self.helper.check_cancelled(cancel)?;
        let mut opts =
            third_party_request_options(&self.metadata.source_id, headers, request_overrides);
        opts.body = Some(body);
        let resp = ctx
            .http_client
            .post(
                "https://music.xcloudv.top/php/kuwo_backup_source.php",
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
        Ok(self.build_song_from_meta(&search_result, download_result, probe, &song_id, None))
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
        // Ordered by live latency: haitangw (~200ms) is ~3x faster than nxinxz (~750ms).
        const ENDPOINTS: &[(&str, usize)] = &[
            ("kuwo:haitangw", 1),
            ("kuwo:nxinxz", 0),
            ("kuwo:xcloudv", 2),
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
                            self.parse_with_nxinxz_api_for_quality(
                                ctx,
                                search_result,
                                quality,
                                request_overrides,
                                cancel,
                            )
                            .await
                        }
                        1 => {
                            self.parse_with_haitangw_api(
                                ctx,
                                search_result,
                                quality,
                                request_overrides,
                                cancel,
                            )
                            .await
                        }
                        _ => {
                            self.parse_with_xcloudv_api(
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
                    self.parse_with_haitangw_api(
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
        let song_id = Self::extract_song_id(search_result);
        if song_id.is_empty() {
            return Ok(SongInfo {
                source: Some(self.metadata.source_id.clone()),
                ..Default::default()
            });
        }

        let mut song_info = SongInfo {
            source: Some(self.metadata.source_id.clone()),
            ..Default::default()
        };
        let flac_ext_ok = song_info_flac.ext.as_deref() == Some("flac");
        if lossless_quality_is_sufficient && song_info_flac.with_valid_download_url() && flac_ext_ok
        {
            song_info = song_info_flac.clone();
        } else {
            let search_result = self
                .ensure_song_meta(ctx, search_result, &song_id, request_overrides, cancel)
                .await?;
            let mut extra_headers = BTreeMap::new();
            extra_headers.insert("User-Agent".to_string(), "okhttp/3.10.0".to_string());

            let qualities: &[(u32, &str)] = match quality {
                QualityPreference::LosslessFirst => Self::MUSIC_QUALITIES,
                QualityPreference::High320k | QualityPreference::Standard => &[(320, "mp3")],
            };
            for &(_bitrate, fmt) in qualities {
                self.helper.check_cancelled(cancel)?;
                let query = format!(
                    "user=0&corp=kuwo&source=kwplayer_ar_5.1.0.0_B_jiakong_vh.apk&p2p=1&type=convert_url2&sig=0&format={fmt}&rid={song_id}"
                );
                let enc_q = KuwoCryptoUtils::encrypt_query(&query);
                let mobi_url = build_url_with_query(
                    "http://mobi.kuwo.cn/mobi.s",
                    [("f", "kuwo"), ("q", enc_q.as_str())],
                );
                let resp = match self
                    .helper
                    .request_with_retry_cap(
                        ctx,
                        false,
                        &mobi_url,
                        RequestPhase::Parse,
                        Some(&extra_headers),
                        None,
                        request_overrides,
                        None,
                        Some(1),
                        cancel,
                    )
                    .await
                {
                    Ok(r) => r,
                    Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
                    Err(_) => continue,
                };
                let resp_text = resp.text().await?;
                let Some(dl_url) = RE_HTTP_URL.find(&resp_text).map(|m| m.as_str().to_string())
                else {
                    continue;
                };
                let probe = self
                    .helper
                    .probe_audio(ctx, &dl_url, RequestPhase::Parse, request_overrides, cancel)
                    .await?;
                song_info = self.build_song_from_meta(
                    &search_result,
                    Value::String(resp_text),
                    probe,
                    &song_id,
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
        if chosen.lyric.is_none() {
            let encoded_params = KuwoCryptoUtils::build_lyrics_params(&song_id, true);
            let lrc_url = format!("http://newlyric.kuwo.cn/newlyric.lrc?{encoded_params}");
            match self
                .helper
                .get(
                    ctx,
                    &lrc_url,
                    RequestPhase::Parse,
                    None,
                    None,
                    request_overrides,
                    cancel,
                )
                .await
            {
                Ok(lrc_resp) => match lrc_resp.bytes().await {
                    Ok(lrc_bytes) => {
                        let raw_lrc = KuwoCryptoUtils::decode_lyrics(&lrc_bytes, true);
                        let lyric = clean_lrc(Some(&KuwoCryptoUtils::convert_raw_lrc(&raw_lrc)));
                        if !lyric.is_empty() && lyric != "NULL" {
                            chosen.lyric = Some(lyric);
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
        let song_id = Self::extract_song_id(track_meta);
        let mut enriched = if !song_id.is_empty() {
            match self
                .ensure_song_meta(ctx, track_meta, &song_id, request_overrides, cancel)
                .await
            {
                Ok(v) => v,
                Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
                Err(_) => track_meta.clone(),
            }
        } else {
            track_meta.clone()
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
        if Self::extract_song_id(&Value::Object(map.clone())).is_empty() {
            if let Some(ref ident) = song.identifier {
                if !ident.trim().is_empty() {
                    map.insert(
                        "MUSICRID".to_string(),
                        Value::String(ident.trim().to_string()),
                    );
                }
            }
        }
        if !map.contains_key("SONGNAME") && !map.contains_key("name") {
            if let Some(ref name) = song.song_name {
                if !name.trim().is_empty() {
                    map.insert("SONGNAME".to_string(), Value::String(name.clone()));
                }
            }
        }
        if !map.contains_key("DURATION") {
            if let Some(dur_s) = song.duration_s.filter(|&d| d > 0) {
                map.insert("DURATION".to_string(), json!(dur_s));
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
        if !host_matches_suffix(Some(&hostname), KUWO_MUSIC_HOSTS) {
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
            && !path_segments.iter().any(|seg| seg.contains("playlist"))
        {
            return None;
        }

        for u in [Some(&parsed), frag_parsed.as_ref()].into_iter().flatten() {
            for key in ["pid", "id"] {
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
            if let Some(&last) = segs.last() {
                let cand = last
                    .trim_end_matches(".html")
                    .trim_end_matches(".htm")
                    .trim();
                if !cand.is_empty()
                    && !matches!(
                        cand.to_ascii_lowercase().as_str(),
                        "playlist" | "playlist_detail" | "playlists" | "m"
                    )
                {
                    return Some(cand.to_string());
                }
            }
        }
        None
    }
}

#[async_trait]
impl SourceAdapter for KuwoAdapter {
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
                        let adapter = Arc::new(KuwoAdapter::new());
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
                        let songs = json_val
                            .get("abslist")
                            .and_then(|v| v.as_array())
                            .cloned()
                            .unwrap_or_default();

                        let mut candidates = Vec::new();
                        let mut cand_ids = HashSet::new();
                        for item in songs {
                            if !item.is_object() {
                                continue;
                            }
                            let item_id = KuwoAdapter::extract_song_id(&item);
                            if !item_id.is_empty() && !cand_ids.insert(item_id) {
                                continue;
                            }
                            candidates.push(item);
                        }

                        if metadata_only {
                            let mut results = Vec::new();
                            for item in candidates {
                                let song_id = KuwoAdapter::extract_song_id(&item);
                                if song_id.is_empty() {
                                    continue;
                                }
                                let song_name = json_as_string(item.get("SONGNAME"))
                                    .or_else(|| json_as_string(item.get("name")))
                                    .or_else(|| json_as_string(item.get("songName")));
                                let singers = json_as_string(item.get("ARTIST"))
                                    .or_else(|| json_as_string(item.get("artist")));
                                let album = json_as_string(item.get("ALBUM"))
                                    .or_else(|| json_as_string(item.get("album")));
                                let cover_url = json_as_string(item.get("hts_MVPIC"))
                                    .or_else(|| json_as_string(item.get("albumpic")))
                                    .or_else(|| json_as_string(item.get("pic")))
                                    .or_else(|| {
                                        json_as_string(item.get("web_albumpic_short")).map(|s| {
                                            if s.starts_with("http") {
                                                s
                                            } else {
                                                format!(
                                                    "https://img2.kuwo.cn/star/albumcover/{}",
                                                    s.trim_start_matches('/')
                                                )
                                            }
                                        })
                                    });
                                let dur_s = json_as_f64(item.get("DURATION"))
                                    .or_else(|| json_as_f64(item.get("duration")))
                                    .unwrap_or(0.0)
                                    as u64;
                                let has_flac = json_as_string(item.get("haslossless")).as_deref()
                                    == Some("1")
                                    || json_as_string(item.get("N_MINFO"))
                                        .or_else(|| json_as_string(item.get("MINFO")))
                                        .is_some_and(|m| m.to_ascii_lowercase().contains("flac"));
                                let ext_hint = if has_flac { Some("flac") } else { Some("mp3") };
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
                format!("Unsupported Kuwo playlist URL: {playlist_url}"),
                Some(&self.metadata.source_id),
            ));
        };

        let mut tracks_in_playlist = Vec::new();
        let mut playlist_result_first = Value::Null;
        let mut page = 1usize;
        loop {
            self.helper.check_cancelled(&cancel)?;
            let url = format!(
                "https://m.kuwo.cn/newh5app/wapi/api/www/playlist/playListInfo?pid={playlist_id}&pn={page}&rn=100"
            );
            let resp = match self
                .helper
                .get(
                    ctx,
                    &url,
                    RequestPhase::Parse,
                    None,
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
            let playlist_result = resp2json(&resp.bytes().await?);
            let page_items = safe_extract_from_dict(&playlist_result, &["data", "musicList"])
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            if page_items.is_empty() {
                break;
            }
            if playlist_result_first.is_null() && playlist_result.is_object() {
                playlist_result_first = playlist_result.clone();
            }
            for item in page_items {
                if item.is_object() {
                    tracks_in_playlist.push(item);
                }
            }
            page += 1;
            let total_count =
                json_as_f64(safe_extract_from_dict(&playlist_result, &["data", "total"]))
                    .unwrap_or(0.0);
            if (total_count > 0.0 && tracks_in_playlist.len() as f64 >= total_count) || page > 200 {
                break;
            }
        }

        let mut unique_tracks = Vec::new();
        let mut seen = HashSet::new();
        for item in tracks_in_playlist {
            let key = json_as_string(item.get("musicrid"))
                .or_else(|| json_as_string(item.get("MUSICRID")))
                .or_else(|| json_as_string(item.get("rid")))
                .unwrap_or_else(|| unique_tracks.len().to_string());
            if seen.insert(key) {
                unique_tracks.push(item);
            }
        }

        let raw_pl_name = json_as_string(safe_extract_from_dict(
            &playlist_result_first,
            &["data", "name"],
        ))
        .unwrap_or_else(|| format!("playlist-{playlist_id}"));
        let playlist_name = legalize_string(&raw_pl_name, true, 255, true, "NULL");

        let opts_arc = Arc::new(opts);
        self.helper
            .resolve_playlist_tracks(
                ctx,
                unique_tracks,
                &playlist_id,
                &playlist_name,
                &resolved_url,
                &cancel,
                on_progress.as_ref(),
                move |ctx, track, cancel| {
                    let opts_clone = (*opts_arc).clone();
                    async move {
                        let adapter = KuwoAdapter::new();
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
                let song_id = Self::extract_song_id(&meta);
                let mut enriched = if !song_id.is_empty() {
                    match self
                        .ensure_song_meta(ctx, &meta, &song_id, request_overrides, &cancel)
                        .await
                    {
                        Ok(v) => v,
                        Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
                        Err(_) => meta.clone(),
                    }
                } else {
                    meta.clone()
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
                "KuwoAdapter failed to resolve a playable URL.",
                Some(&self.metadata.source_id),
            ))
        }
    }
}
