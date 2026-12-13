//! Migu Music adapter matching `musicdl 2.14.2`.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use url::Url;

use zusic_core::{
    AppError, AudioProbeResult, ErrorCode, PlaylistResult, QualityPreference, RequestOverrides,
    RequestPhase, SongInfo,
};
use zusic_net::{
    clean_lrc, host_matches_suffix, legalize_string, obtain_hostname, resp2json,
    safe_extract_from_dict, HttpRequestOptions, DEFAULT_USER_AGENT, MIGU_MUSIC_HOSTS,
};

use crate::base::{
    build_metadata_song_info, build_song_info, build_url_with_query, json_as_f64, json_as_string,
    merge_resolved_playable, AdapterContext, BaseAdapterHelper, ProgressCallback, SearchOptions,
    SourceAdapter, SourceMetadata,
};

const NON_PLAYLIST_SEGMENTS: &[&str] = &["song", "album", "artist", "mv", "musiclibrary"];

pub struct MiguAdapter {
    metadata: SourceMetadata,
    pub helper: BaseAdapterHelper,
}

impl Default for MiguAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl MiguAdapter {
    pub const MAGIC: &'static [u8; 3] = b"\xab\xcd\x01";
    pub const MIGU_KEY: &'static [u8; 32] = b"Jk8qzuePiJ1qE3mDYhLQ3T73DtDoAhLP";

    pub fn new() -> Self {
        let metadata = SourceMetadata {
            source_id: "MiguMusicClient".to_string(),
            display_name: "Migu Music".to_string(),
            supports_search: true,
            supports_playlist: true,
            supports_episodes: false,
            default_search_size: 5,
            default_threads: 5,
        };
        let mut helper = BaseAdapterHelper::new(&metadata.source_id);
        let mut common = BTreeMap::new();
        common.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
        common.insert(
            "Accept".to_string(),
            "application/json, text/plain, */*".to_string(),
        );
        common.insert("Origin".to_string(), "https://h5.nf.migu.cn".to_string());
        common.insert("Referer".to_string(), "https://h5.nf.migu.cn/".to_string());
        common.insert("ua".to_string(), "Android_migu".to_string());
        common.insert("version".to_string(), "6.8.8".to_string());
        common.insert("channel".to_string(), "014021I".to_string());
        common.insert("subchannel".to_string(), "014021I".to_string());
        helper.default_search_headers = common.clone();
        helper.default_parse_headers = common;
        Self { metadata, helper }
    }

    pub fn decrypt_resp_bytes(
        raw: &[u8],
        headers: &BTreeMap<String, String>,
    ) -> Result<Value, AppError> {
        if raw.is_empty() {
            return Ok(json!({}));
        }
        let sig = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("signature"))
            .map(|(_, v)| v.as_str());
        if (sig == Some("1") || raw.starts_with(Self::MAGIC)) && raw.len() >= 4 {
            let seed = raw[3];
            let key = Self::MIGU_KEY;
            let plain: Vec<u8> = raw[4..]
                .iter()
                .enumerate()
                .map(|(i, &b)| b.wrapping_add(seed).wrapping_sub(key[i % key.len()]))
                .collect();
            return serde_json::from_slice(&plain).map_err(|e| {
                AppError::new(
                    ErrorCode::ParseFailed,
                    format!("Failed to parse decrypted Migu JSON: {e}"),
                )
            });
        }
        serde_json::from_slice(raw).map_err(|e| {
            AppError::new(
                ErrorCode::ParseFailed,
                format!("Failed to parse Migu JSON: {e}"),
            )
        })
    }

    fn safe_obtain_file_size(meta: &Value) -> u64 {
        let Some(obj) = meta.as_object() else {
            return 0;
        };
        let raw = ["size", "iosSize", "androidSize", "isize", "asize"]
            .iter()
            .find_map(|k| json_as_string(obj.get(*k)))
            .unwrap_or_else(|| "0".to_string());
        let trimmed = raw.trim();
        let upper = trimmed.to_ascii_uppercase();
        if let Some(num) = upper.strip_suffix("GB") {
            return num
                .trim()
                .parse::<f64>()
                .map(|v| (v * 1024.0 * 1024.0 * 1024.0) as u64)
                .unwrap_or(0);
        }
        if let Some(num) = upper.strip_suffix("MB") {
            return num
                .trim()
                .parse::<f64>()
                .map(|v| (v * 1024.0 * 1024.0) as u64)
                .unwrap_or(0);
        }
        if let Some(num) = upper.strip_suffix("KB") {
            return num
                .trim()
                .parse::<f64>()
                .map(|v| (v * 1024.0) as u64)
                .unwrap_or(0);
        }
        trimmed.parse::<f64>().map(|v| v as u64).unwrap_or(0)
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
            params.insert("text".to_string(), keyword.to_string());
            params.insert("pageNo".to_string(), ((count / page_size) + 1).to_string());
            params.insert("pageSize".to_string(), page_size.to_string());
            params.insert("isCopyright".to_string(), "1".to_string());
            params.insert("sort".to_string(), "1".to_string());
            params.insert(
                "searchSwitch".to_string(),
                r#"{"song":1,"album":0,"singer":0,"tagSong":1,"mvSong":0,"bestShow":1}"#
                    .to_string(),
            );
            for (k, v) in rule {
                let vs = match v {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    Value::Bool(b) => b.to_string(),
                    _ => serde_json::to_string(v).unwrap_or_default(),
                };
                params.insert(k.clone(), vs);
            }
            params.insert("pageSize".to_string(), page_size.to_string());
            params.insert("pageNo".to_string(), ((count / page_size) + 1).to_string());

            let refs: Vec<(&str, &str)> = params
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            urls.push(build_url_with_query(
                "https://c.musicapp.migu.cn/v1.0/content/search_all.do",
                refs,
            ));
            count += page_size;
        }
        urls
    }

    async fn parse_with_official_api(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<SongInfo, AppError> {
        self.parse_with_official_api_for_quality(
            ctx,
            search_result,
            ctx.config.quality_preference,
            request_overrides,
            cancel,
        )
        .await
    }

    async fn parse_with_official_api_for_quality(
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
        let Some(content_id) = json_as_string(search_result.get("contentId")) else {
            return Ok(empty);
        };
        let Some(copyright_id) = json_as_string(search_result.get("copyrightId")) else {
            return Ok(empty);
        };

        let mut headers = BTreeMap::new();
        headers.insert(
            "Content-Type".to_string(),
            "application/json;charset=UTF-8".to_string(),
        );
        headers.insert("birth".to_string(), "h5page".to_string());
        headers.insert("signature".to_string(), "1".to_string());

        let mut formats = Vec::new();
        for key in ["rateFormats", "newRateFormats", "audioFormats"] {
            if let Some(arr) = search_result.get(key).and_then(|v| v.as_array()) {
                formats.extend(arr.iter().cloned());
            }
        }
        if formats.is_empty() {
            formats.push(json!({"formatType": "PQ", "resourceType": "2"}));
        }
        match quality {
            QualityPreference::LosslessFirst => {
                formats.sort_by_key(|f| std::cmp::Reverse(Self::safe_obtain_file_size(f)));
            }
            QualityPreference::High320k => {
                formats.sort_by_key(|f| {
                    let ft = json_as_string(f.get("formatType")).unwrap_or_default();
                    let tier = match ft.as_str() {
                        "HQ" => 0u8,
                        "PQ" => 1,
                        "LQ" => 2,
                        "SQ" | "ZQ" => 3,
                        _ => 4,
                    };
                    (tier, std::cmp::Reverse(Self::safe_obtain_file_size(f)))
                });
            }
            QualityPreference::Standard => {
                formats.sort_by_key(|f| {
                    let ft = json_as_string(f.get("formatType")).unwrap_or_default();
                    let tier = match ft.as_str() {
                        "PQ" => 0u8,
                        "LQ" => 1,
                        "HQ" => 2,
                        "SQ" | "ZQ" => 3,
                        _ => 4,
                    };
                    (tier, Self::safe_obtain_file_size(f))
                });
            }
        }

        let mut song_info = empty;
        for fmt_item in formats {
            self.helper.check_cancelled(cancel)?;
            if !fmt_item.is_object() {
                continue;
            }
            let Some(format_type) = json_as_string(fmt_item.get("formatType")) else {
                continue;
            };
            let Some(resource_type) = json_as_string(fmt_item.get("resourceType")) else {
                continue;
            };
            if format_type == "Z3D" {
                continue;
            }

            let url = build_url_with_query(
                "https://c.musicapp.migu.cn/strategy/listen-url/h5/v2.4",
                [
                    ("contentId", content_id.as_str()),
                    ("copyrightId", copyright_id.as_str()),
                    ("resourceType", resource_type.as_str()),
                    ("netType", "01"),
                    ("toneFlag", format_type.as_str()),
                    ("scene", ""),
                    ("lowerQualityContentId", content_id.as_str()),
                ],
            );

            let download_result = match self
                .helper
                .request_with_retry_cap(
                    ctx,
                    false,
                    &url,
                    RequestPhase::Parse,
                    Some(&headers),
                    None,
                    request_overrides,
                    None,
                    Some(1),
                    cancel,
                )
                .await
            {
                Ok(resp) => {
                    let resp_headers = resp.headers.clone();
                    let raw = resp.bytes().await?;
                    Self::decrypt_resp_bytes(&raw, &resp_headers).unwrap_or_else(|_| json!({}))
                }
                Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
                Err(_) => continue,
            };

            let raw_dl_url =
                json_as_string(safe_extract_from_dict(&download_result, &["data", "url"]))
                    .unwrap_or_else(|| {
                        format!(
                            "https://app.pd.nf.migu.cn/MIGUM3.0/v1.0/content/sub/listenSong.do?channel=mx&copyrightId={copyright_id}&contentId={content_id}&toneFlag={format_type}&resourceType={resource_type}&userId=15548614588710179085069&netType=00"
                        )
                    });
            let dl_url = if quality == QualityPreference::Standard {
                raw_dl_url.clone()
            } else {
                raw_dl_url.replace("/MP3_128_16_Stero/", "/MP3_320_16_Stero/")
            };
            if !dl_url.starts_with("http") {
                continue;
            }

            let duration_s = json_as_f64(safe_extract_from_dict(
                &download_result,
                &["data", "song", "duration"],
            ))
            .unwrap_or(0.0) as u64;
            let mut probe: AudioProbeResult = self
                .helper
                .probe_audio(ctx, &dl_url, RequestPhase::Parse, request_overrides, cancel)
                .await?;
            if !probe.ok && dl_url != raw_dl_url && raw_dl_url.starts_with("http") {
                probe = self
                    .helper
                    .probe_audio(
                        ctx,
                        &raw_dl_url,
                        RequestPhase::Parse,
                        request_overrides,
                        cancel,
                    )
                    .await?;
            }

            let singers = search_result
                .get("singers")
                .or_else(|| search_result.get("singerList"))
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|s| json_as_string(s.get("name")))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            let album = json_as_string(search_result.get("album")).unwrap_or_else(|| {
                search_result
                    .get("albums")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|a| json_as_string(a.get("name")))
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default()
            });
            let mut cover_url = search_result
                .get("imgItems")
                .and_then(|v| v.as_array())
                .and_then(|arr| arr.last())
                .and_then(|item| json_as_string(item.get("img")))
                .or_else(|| {
                    ["img3", "img2", "img1"]
                        .iter()
                        .find_map(|k| json_as_string(search_result.get(*k)))
                });
            if let Some(ref c) = cover_url {
                if !c.starts_with("http") {
                    if let Ok(joined) =
                        Url::parse("https://d.musicapp.migu.cn").and_then(|b| b.join(c))
                    {
                        cover_url = Some(joined.to_string());
                    }
                }
            }

            let song_name = json_as_string(search_result.get("name"))
                .or_else(|| json_as_string(search_result.get("songName")));

            song_info = build_song_info(
                &self.metadata.source_id,
                json!({"search": search_result, "download": download_result, "lyric": {}}),
                song_name.as_deref(),
                Some(&singers),
                Some(&album),
                probe,
                &content_id,
                duration_s,
                None,
                cover_url,
                None,
            );
            if BaseAdapterHelper::is_valid_song(&song_info) {
                break;
            }
        }

        if !BaseAdapterHelper::is_valid_song(&song_info) {
            return Ok(song_info);
        }

        // Supplement lyric
        let mut lyric_url = json_as_string(search_result.get("lyricUrl"));
        if lyric_url.is_none() {
            self.helper.check_cancelled(cancel)?;
            let meta_url = format!(
                "https://app.c.nf.migu.cn/MIGUM3.0/strategy/pc/listen/v1.0?scene=&netType=01&resourceType=2&copyrightId={copyright_id}&contentId={content_id}&toneFlag=PQ"
            );
            if let Ok(meta_resp) = self
                .helper
                .get(
                    ctx,
                    &meta_url,
                    RequestPhase::Parse,
                    None,
                    None,
                    request_overrides,
                    cancel,
                )
                .await
            {
                let meta_json = resp2json(&meta_resp.bytes().await?);
                lyric_url = json_as_string(safe_extract_from_dict(&meta_json, &["data", "lrcUrl"]));
            }
        }
        if let Some(l_url) = lyric_url.filter(|u| u.starts_with("http")) {
            self.helper.check_cancelled(cancel)?;
            let mut lrc_headers = BTreeMap::new();
            lrc_headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
            lrc_headers.insert("Referer".to_string(), "https://y.migu.cn/".to_string());
            if let Ok(lrc_resp) = ctx
                .http_client
                .get(
                    &l_url,
                    HttpRequestOptions {
                        source_id: Some(self.metadata.source_id.clone()),
                        phase: RequestPhase::Parse,
                        base_headers: lrc_headers,
                        request_overrides: request_overrides.cloned(),
                        allow_redirects: true,
                        ..Default::default()
                    },
                    cancel.clone(),
                )
                .await
            {
                let lrc_txt = clean_lrc(Some(&lrc_resp.text().await?));
                if !lrc_txt.is_empty() && lrc_txt != "NULL" {
                    song_info.lyric = Some(lrc_txt);
                }
            }
        }

        Ok(song_info)
    }

    pub fn extract_playlist_id(url: &str) -> Option<String> {
        let normalized = BaseAdapterHelper::normalize_url(url);
        if normalized.is_empty() {
            return None;
        }
        let hostname = obtain_hostname(&normalized)?;
        if !host_matches_suffix(Some(&hostname), MIGU_MUSIC_HOSTS) {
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
            for key in ["playlistId", "id"] {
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
            } else if let Some(&last) = segs.last() {
                let cand = last
                    .trim_end_matches(".html")
                    .trim_end_matches(".htm")
                    .trim();
                if !cand.is_empty()
                    && !matches!(
                        cand.to_ascii_lowercase().as_str(),
                        "playlist" | "v3" | "v4" | "v5" | "music"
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
impl SourceAdapter for MiguAdapter {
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
                        let adapter = Arc::new(MiguAdapter::new());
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
                        let songs =
                            safe_extract_from_dict(&json_val, &["songResultData", "result"])
                                .and_then(|v| v.as_array())
                                .cloned()
                                .unwrap_or_default();

                        let mut candidates = Vec::new();
                        let mut cand_ids = HashSet::new();
                        for item in songs {
                            if !item.is_object() {
                                continue;
                            }
                            if let Some(id) = json_as_string(item.get("contentId")) {
                                if !cand_ids.insert(id) {
                                    continue;
                                }
                            }
                            candidates.push(item);
                        }

                        if metadata_only {
                            let mut results = Vec::new();
                            for item in candidates {
                                let Some(content_id) = json_as_string(item.get("contentId")) else {
                                    continue;
                                };
                                let song_name = json_as_string(item.get("name"))
                                    .or_else(|| json_as_string(item.get("songName")));
                                let singers = item
                                    .get("singers")
                                    .or_else(|| item.get("singerList"))
                                    .and_then(|v| v.as_array())
                                    .map(|arr| {
                                        arr.iter()
                                            .filter_map(|s| json_as_string(s.get("name")))
                                            .collect::<Vec<_>>()
                                            .join(", ")
                                    })
                                    .unwrap_or_default();
                                let album =
                                    json_as_string(item.get("album")).unwrap_or_else(|| {
                                        item.get("albums")
                                            .and_then(|v| v.as_array())
                                            .map(|arr| {
                                                arr.iter()
                                                    .filter_map(|a| json_as_string(a.get("name")))
                                                    .collect::<Vec<_>>()
                                                    .join(", ")
                                            })
                                            .unwrap_or_default()
                                    });
                                let mut cover_url = item
                                    .get("imgItems")
                                    .and_then(|v| v.as_array())
                                    .and_then(|arr| arr.last())
                                    .and_then(|img| json_as_string(img.get("img")))
                                    .or_else(|| {
                                        ["img3", "img2", "img1"]
                                            .iter()
                                            .find_map(|k| json_as_string(item.get(*k)))
                                    });
                                if let Some(ref c) = cover_url {
                                    if !c.starts_with("http") {
                                        if let Ok(joined) = Url::parse("https://d.musicapp.migu.cn")
                                            .and_then(|b| b.join(c))
                                        {
                                            cover_url = Some(joined.to_string());
                                        }
                                    }
                                }
                                let has_flac = ["rateFormats", "newRateFormats", "audioFormats"]
                                    .iter()
                                    .filter_map(|k| item.get(*k).and_then(|v| v.as_array()))
                                    .flatten()
                                    .any(|f| {
                                        matches!(
                                            json_as_string(f.get("formatType")).as_deref(),
                                            Some("SQ" | "ZQ")
                                        )
                                    });
                                let ext_hint = if has_flac { Some("flac") } else { Some("mp3") };
                                let dur_s = json_as_f64(item.get("duration")).unwrap_or(0.0) as u64;
                                let song = build_metadata_song_info(
                                    &helper.source_id,
                                    json!({"search": item, "download": {}, "lyric": {}}),
                                    song_name.as_deref(),
                                    Some(&singers),
                                    Some(&album),
                                    ext_hint,
                                    &content_id,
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
                        let resolved = helper
                            .resolve_items_concurrently_with_progress(
                                candidates,
                                concurrency,
                                &cancel,
                                sub_prog.as_ref(),
                                move |item, cancel| {
                                    let adapter = Arc::clone(&adapter);
                                    let ctx = ctx_c.clone();
                                    let ro = ro_c.clone();
                                    async move {
                                        adapter
                                            .parse_with_official_api(
                                                &ctx,
                                                &item,
                                                ro.as_ref(),
                                                &cancel,
                                            )
                                            .await
                                    }
                                },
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
                format!("Unsupported Migu playlist URL: {playlist_url}"),
                Some(&self.metadata.source_id),
            ));
        };

        let mut tracks_in_playlist = Vec::new();
        let mut page = 1usize;
        loop {
            self.helper.check_cancelled(&cancel)?;
            let url = format!(
                "https://app.c.nf.migu.cn/MIGUM3.0/resource/playlist/song/v2.0?pageNo={page}&pageSize=50&playlistId={playlist_id}"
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
            let page_items = safe_extract_from_dict(&playlist_result, &["data", "songList"])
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
            let total_count = json_as_f64(safe_extract_from_dict(
                &playlist_result,
                &["data", "totalCount"],
            ))
            .unwrap_or(0.0);
            if (total_count > 0.0 && tracks_in_playlist.len() as f64 >= total_count) || page > 200 {
                break;
            }
        }

        let mut unique_tracks = Vec::new();
        let mut seen = HashSet::new();
        for item in tracks_in_playlist {
            let key = json_as_string(item.get("contentId"))
                .unwrap_or_else(|| unique_tracks.len().to_string());
            if seen.insert(key) {
                unique_tracks.push(item);
            }
        }

        let mut playlist_title = None;
        self.helper.check_cancelled(&cancel)?;
        if let Ok(meta_resp) = self
            .helper
            .get(
                ctx,
                &format!(
                    "https://app.c.nf.migu.cn/resource/playlist/v2.0?playlistId={playlist_id}"
                ),
                RequestPhase::Parse,
                None,
                None,
                Some(&opts),
                &cancel,
            )
            .await
        {
            let meta_json = resp2json(&meta_resp.bytes().await?);
            playlist_title = json_as_string(safe_extract_from_dict(&meta_json, &["data", "title"]));
        }

        let playlist_name = legalize_string(
            playlist_title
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
                &playlist_name,
                &resolved_url,
                &cancel,
                on_progress.as_ref(),
                move |ctx, track, cancel| {
                    let opts_clone = (*opts_arc).clone();
                    async move {
                        let adapter = MiguAdapter::new();
                        adapter
                            .parse_with_official_api(&ctx, &track, Some(&opts_clone), &cancel)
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
        let mut meta = song
            .raw_data
            .get("search")
            .or_else(|| song.raw_data.get("search_result"))
            .filter(|v| v.is_object())
            .cloned()
            .unwrap_or_else(|| json!({}));
        if let Some(obj) = meta.as_object_mut() {
            if !obj.contains_key("contentId") {
                if let Some(ref ident) = song.identifier {
                    obj.insert("contentId".to_string(), json!(ident));
                }
            }
            if !obj.contains_key("name") && !obj.contains_key("songName") {
                if let Some(ref name) = song.song_name {
                    obj.insert("name".to_string(), json!(name));
                }
            }
        }
        if json_as_string(meta.get("contentId")).is_none()
            || json_as_string(meta.get("copyrightId")).is_none()
        {
            if song.with_valid_download_url() {
                return Ok(song.clone());
            }
            return Err(AppError::with_source(
                ErrorCode::ParseFailed,
                "Migu track is missing contentId/copyrightId for playable resolution.",
                Some(&self.metadata.source_id),
            ));
        }

        let resolved = self
            .parse_with_official_api_for_quality(ctx, &meta, quality, request_overrides, &cancel)
            .await?;
        if resolved.with_valid_download_url() {
            Ok(merge_resolved_playable(song, resolved))
        } else {
            Err(AppError::with_source(
                ErrorCode::ParseFailed,
                format!(
                    "Failed to resolve playable audio URL for Migu track `{}`.",
                    song.identifier.as_deref().unwrap_or("")
                ),
                Some(&self.metadata.source_id),
            ))
        }
    }
}
