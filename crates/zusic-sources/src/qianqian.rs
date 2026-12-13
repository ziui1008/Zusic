//! Qianqian Music (Taihe / 91q) adapter matching `musicdl 2.14.2`.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use md5::{Digest, Md5};
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use url::Url;

use zusic_core::{
    AppError, CookieInput, ErrorCode, PlaylistResult, QualityPreference, RequestOverrides,
    RequestPhase, SongInfo,
};
use zusic_net::{
    clean_lrc, cookies2string, host_matches_suffix, legalize_string, obtain_hostname, resp2json,
    safe_extract_from_dict, DEFAULT_USER_AGENT, QIANQIAN_MUSIC_HOSTS,
};

use crate::base::{
    build_metadata_song_info, build_song_info, build_url_with_query, json_as_f64, json_as_string,
    merge_resolved_playable, AdapterContext, BaseAdapterHelper, ProgressCallback, SearchOptions,
    SourceAdapter, SourceMetadata,
};

const NON_PLAYLIST_SEGMENTS: &[&str] = &["song", "artist", "album", "mv", "video"];

static RE_AR: Lazy<Regex> = Lazy::new(|| Regex::new(r"\[ar:(.*?)\]").unwrap());

pub struct QianqianAdapter {
    metadata: SourceMetadata,
    pub helper: BaseAdapterHelper,
}

impl Default for QianqianAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl QianqianAdapter {
    pub const APPID: &'static str = "16073360";
    pub const SECRET: &'static str = "0b50b02fd0d73a9c4c8c3a781c30845f";
    pub const MUSIC_QUALITIES: &'static [&'static str] = &["3000", "320", "128", "64"];

    pub fn qualities_for_preference(quality: QualityPreference) -> &'static [&'static str] {
        match quality {
            QualityPreference::LosslessFirst => &["3000", "320", "128", "64"],
            QualityPreference::High320k => &["320", "128", "64"],
            QualityPreference::Standard => &["128", "64", "320"],
        }
    }

    pub fn new() -> Self {
        let metadata = SourceMetadata {
            source_id: "QianqianMusicClient".to_string(),
            display_name: "Qianqian Music".to_string(),
            supports_search: true,
            supports_playlist: true,
            supports_episodes: false,
            default_search_size: 5,
            default_threads: 5,
        };
        let mut helper = BaseAdapterHelper::new(&metadata.source_id);
        let mut h = BTreeMap::new();
        h.insert("accept".to_string(), "*/*".to_string());
        h.insert(
            "accept-language".to_string(),
            "zh-CN,zh;q=0.9,en-US;q=0.8,en;q=0.7".to_string(),
        );
        h.insert(
            "referer".to_string(),
            "https://music.91q.com/player".to_string(),
        );
        h.insert("sec-ch-ua-platform".to_string(), "\"Windows\"".to_string());
        h.insert(
            "sec-ch-ua".to_string(),
            "\"Google Chrome\";v=\"143\", \"Chromium\";v=\"143\", \"Not A(Brand\";v=\"24\""
                .to_string(),
        );
        h.insert("sec-fetch-site".to_string(), "same-origin".to_string());
        h.insert("sec-fetch-dest".to_string(), "empty".to_string());
        h.insert("sec-ch-ua-mobile".to_string(), "?0".to_string());
        h.insert("priority".to_string(), "u=1, i".to_string());
        h.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
        h.insert("from".to_string(), "web".to_string());
        h.insert("sec-fetch-mode".to_string(), "cors".to_string());
        helper.default_search_headers = h.clone();
        helper.default_parse_headers = h;
        helper.default_download_headers.clear();
        helper
            .default_download_headers
            .insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
        Self { metadata, helper }
    }

    pub fn add_sign_and_ts_to_params_with_ts(
        params: &BTreeMap<String, String>,
        timestamp: &str,
        secret: &str,
    ) -> BTreeMap<String, String> {
        let mut out = params.clone();
        out.insert("timestamp".to_string(), timestamp.to_string());
        let raw = out
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");
        let mut hasher = Md5::new();
        hasher.update(format!("{raw}{secret}").as_bytes());
        out.insert("sign".to_string(), hex::encode(hasher.finalize()));
        out
    }

    pub fn add_sign_and_ts_to_params(
        params: &BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        let ts = chrono::Utc::now().timestamp().to_string();
        Self::add_sign_and_ts_to_params_with_ts(params, &ts, Self::SECRET)
    }

    fn auth_headers(
        &self,
        ctx: &AdapterContext,
        phase: RequestPhase,
        request_overrides: Option<&RequestOverrides>,
    ) -> BTreeMap<String, String> {
        let cookies = self.helper.effective_cookies(ctx, phase, request_overrides);
        let mut extra = BTreeMap::new();
        if cookies.is_empty() {
            return extra;
        }
        if let Some(tok) = cookies.get("access_token") {
            extra.insert("authorization".to_string(), format!("access_token {tok}"));
        }
        let cookie_input = CookieInput::Map(cookies);
        if let Ok(cookie_str) = cookies2string(Some(&cookie_input)) {
            if !cookie_str.is_empty() {
                extra.insert("cookie".to_string(), cookie_str);
            }
        }
        extra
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
            params.insert("word".to_string(), keyword.to_string());
            params.insert("type".to_string(), "1".to_string());
            params.insert("pageNo".to_string(), ((count / page_size) + 1).to_string());
            params.insert("pageSize".to_string(), page_size.to_string());
            params.insert("appid".to_string(), Self::APPID.to_string());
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

            let signed = Self::add_sign_and_ts_to_params(&params);
            let refs: Vec<(&str, &str)> = signed
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            urls.push(build_url_with_query(
                "https://music.91q.com/v1/search",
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
        let Some(song_id) = json_as_string(search_result.get("TSID")) else {
            return Ok(empty);
        };

        let extra_headers = self.auth_headers(ctx, RequestPhase::Parse, request_overrides);
        let mut song_info = empty;

        for &rate in Self::qualities_for_preference(quality) {
            self.helper.check_cancelled(cancel)?;
            let mut p = BTreeMap::new();
            p.insert("TSID".to_string(), song_id.clone());
            p.insert("appid".to_string(), Self::APPID.to_string());
            p.insert("rate".to_string(), rate.to_string());
            let signed = Self::add_sign_and_ts_to_params(&p);
            let refs: Vec<(&str, &str)> = signed
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let track_url = build_url_with_query("https://music.91q.com/v1/song/tracklink", refs);

            let resp = match self
                .helper
                .request_with_retry_cap(
                    ctx,
                    false,
                    &track_url,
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

            let download_result = resp2json(&resp.bytes().await?);
            let dl_url =
                json_as_string(safe_extract_from_dict(&download_result, &["data", "path"]))
                    .or_else(|| {
                        json_as_string(safe_extract_from_dict(
                            &download_result,
                            &["data", "trail_audio_info", "path"],
                        ))
                    });
            let Some(dl_url) = dl_url.filter(|u| u.starts_with("http")) else {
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
            .unwrap_or(0.0) as u64;
            let singers = search_result
                .get("artist")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|s| json_as_string(s.get("name")))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();

            song_info = build_song_info(
                &self.metadata.source_id,
                json!({"search": search_result, "download": download_result, "lyric": {}}),
                json_as_string(search_result.get("title")).as_deref(),
                Some(&singers),
                json_as_string(search_result.get("albumTitle")).as_deref(),
                probe,
                &song_id,
                dur_s,
                None,
                json_as_string(search_result.get("pic")),
                None,
            );
            if BaseAdapterHelper::is_valid_song(&song_info) {
                break;
            }
        }

        if !BaseAdapterHelper::is_valid_song(&song_info) {
            return Ok(song_info);
        }

        if let Some(lyric_url) =
            json_as_string(search_result.get("lyric")).filter(|u| u.starts_with("http"))
        {
            self.helper.check_cancelled(cancel)?;
            let is_first_party_lrc = url::Url::parse(&lyric_url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
                .is_some_and(|h| h == "91q.com" || h.ends_with(".91q.com"));
            let lrc_headers = if is_first_party_lrc {
                Some(&extra_headers)
            } else {
                None
            };
            match self
                .helper
                .get(
                    ctx,
                    &lyric_url,
                    RequestPhase::Parse,
                    lrc_headers,
                    None,
                    if is_first_party_lrc {
                        request_overrides
                    } else {
                        None
                    },
                    cancel,
                )
                .await
            {
                Ok(lrc_resp) => match lrc_resp.text().await {
                    Ok(raw) => {
                        let lrc_txt = clean_lrc(Some(&raw));
                        if !lrc_txt.is_empty() && lrc_txt != "NULL" {
                            song_info.lyric = Some(lrc_txt);
                        }
                    }
                    Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
                    Err(_) => {}
                },
                Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
                Err(_) => {}
            }
        }

        if song_info
            .singers
            .as_deref()
            .is_none_or(|s| s.is_empty() || s == "NULL")
        {
            if let Some(ref lrc) = song_info.lyric {
                if let Some(caps) = RE_AR.captures(lrc) {
                    if let Some(m) = caps.get(1) {
                        let artist = m.as_str().trim();
                        if !artist.is_empty() {
                            song_info.singers =
                                Some(legalize_string(artist, true, 255, true, "NULL"));
                        }
                    }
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
        if !host_matches_suffix(Some(&hostname), QIANQIAN_MUSIC_HOSTS) {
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
            && !path_segments
                .iter()
                .any(|seg| matches!(*seg, "tracklist" | "songlist" | "playlist"))
        {
            return None;
        }

        for u in [Some(&parsed), frag_parsed.as_ref()].into_iter().flatten() {
            for (k, v) in u.query_pairs() {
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
            if let Some(&last) = segs.last() {
                let cand = last
                    .trim_end_matches(".html")
                    .trim_end_matches(".htm")
                    .trim();
                if !cand.is_empty()
                    && !matches!(
                        cand.to_ascii_lowercase().as_str(),
                        "tracklist" | "songlist" | "playlist" | "player"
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
impl SourceAdapter for QianqianAdapter {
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
                        let adapter = Arc::new(QianqianAdapter::new());
                        let auth_h =
                            adapter.auth_headers(&ctx, RequestPhase::Search, req_ov.as_ref());
                        let resp = helper
                            .get(
                                &ctx,
                                &search_url,
                                RequestPhase::Search,
                                Some(&auth_h),
                                None,
                                req_ov.as_ref(),
                                &cancel,
                            )
                            .await?;
                        let json_val = resp2json(&resp.bytes().await?);
                        let songs = safe_extract_from_dict(&json_val, &["data", "typeTrack"])
                            .and_then(|v| v.as_array())
                            .cloned()
                            .unwrap_or_default();

                        let mut candidates = Vec::new();
                        let mut cand_ids = HashSet::new();
                        for item in songs {
                            if !item.is_object() {
                                continue;
                            }
                            if let Some(id) = json_as_string(item.get("TSID")) {
                                if !cand_ids.insert(id) {
                                    continue;
                                }
                            }
                            candidates.push(item);
                        }

                        if metadata_only {
                            let mut results = Vec::new();
                            for item in candidates {
                                let Some(song_id) = json_as_string(item.get("TSID")) else {
                                    continue;
                                };
                                let singers = item
                                    .get("artist")
                                    .and_then(|v| v.as_array())
                                    .map(|arr| {
                                        arr.iter()
                                            .filter_map(|s| json_as_string(s.get("name")))
                                            .collect::<Vec<_>>()
                                            .join(", ")
                                    })
                                    .unwrap_or_default();
                                let dur_s = json_as_f64(item.get("duration")).unwrap_or(0.0) as u64;
                                let has_flac = item
                                    .get("allRate")
                                    .and_then(|v| v.as_array())
                                    .is_some_and(|arr| {
                                        arr.iter().any(|r| {
                                            json_as_string(Some(r)).is_some_and(|s| {
                                                s == "3000" || s.eq_ignore_ascii_case("flac")
                                            })
                                        })
                                    });
                                let ext_hint = if has_flac { Some("flac") } else { Some("mp3") };
                                let song = build_metadata_song_info(
                                    &helper.source_id,
                                    json!({"search": item, "download": {}, "lyric": {}}),
                                    json_as_string(item.get("title")).as_deref(),
                                    Some(&singers),
                                    json_as_string(item.get("albumTitle")).as_deref(),
                                    ext_hint,
                                    &song_id,
                                    dur_s,
                                    json_as_string(item.get("pic")),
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
                format!("Unsupported Qianqian playlist URL: {playlist_url}"),
                Some(&self.metadata.source_id),
            ));
        };

        let extra_headers = self.auth_headers(ctx, RequestPhase::Parse, Some(&opts));
        let mut tracks_in_playlist = Vec::new();
        let mut playlist_result_first = Value::Null;
        let mut page = 1usize;

        loop {
            self.helper.check_cancelled(&cancel)?;
            let mut p = BTreeMap::new();
            p.insert("pageNo".to_string(), page.to_string());
            p.insert("pageSize".to_string(), "50".to_string());
            p.insert("appid".to_string(), Self::APPID.to_string());
            p.insert("id".to_string(), playlist_id.clone());
            let signed = Self::add_sign_and_ts_to_params(&p);
            let refs: Vec<(&str, &str)> = signed
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let info_url = build_url_with_query("https://music.91q.com/v1/tracklist/info", refs);

            let resp = match self
                .helper
                .get(
                    ctx,
                    &info_url,
                    RequestPhase::Parse,
                    Some(&extra_headers),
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
            let page_items = safe_extract_from_dict(&playlist_result, &["data", "trackList"])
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
            let total_count = json_as_f64(safe_extract_from_dict(
                &playlist_result,
                &["data", "trackCount"],
            ))
            .unwrap_or(0.0);
            if (total_count > 0.0 && tracks_in_playlist.len() as f64 >= total_count) || page > 200 {
                break;
            }
        }

        let mut unique_tracks = Vec::new();
        let mut seen = HashSet::new();
        for item in tracks_in_playlist {
            let key =
                json_as_string(item.get("TSID")).unwrap_or_else(|| unique_tracks.len().to_string());
            if seen.insert(key) {
                unique_tracks.push(item);
            }
        }

        let raw_pl_name = json_as_string(safe_extract_from_dict(
            &playlist_result_first,
            &["data", "title"],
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
                        let adapter = QianqianAdapter::new();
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
            if !obj.contains_key("TSID") {
                if let Some(ref ident) = song.identifier {
                    obj.insert("TSID".to_string(), json!(ident));
                }
            }
            if !obj.contains_key("title") {
                if let Some(ref name) = song.song_name {
                    obj.insert("title".to_string(), json!(name));
                }
            }
            if !obj.contains_key("albumTitle") {
                if let Some(ref album) = song.album {
                    obj.insert("albumTitle".to_string(), json!(album));
                }
            }
            if !obj.contains_key("pic") {
                if let Some(ref pic) = song.cover_url {
                    obj.insert("pic".to_string(), json!(pic));
                }
            }
        }
        if json_as_string(meta.get("TSID")).is_none() {
            if song.with_valid_download_url() {
                return Ok(song.clone());
            }
            return Err(AppError::with_source(
                ErrorCode::ParseFailed,
                "Qianqian track is missing TSID for playable resolution.",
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
                    "Failed to resolve playable audio URL for Qianqian track `{}`.",
                    song.identifier.as_deref().unwrap_or("")
                ),
                Some(&self.metadata.source_id),
            ))
        }
    }
}
