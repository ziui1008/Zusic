//! Bilibili audio adapter matching `musicdl 2.14.2`.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use zusic_core::{AppError, ErrorCode, RequestOverrides, RequestPhase, SongInfo};
use zusic_net::{resp2json, safe_extract_from_dict};

use crate::base::{
    build_song_info, build_url_with_query, json_as_f64, json_as_string, AdapterContext,
    BaseAdapterHelper, ProgressCallback, SearchOptions, SourceAdapter, SourceMetadata,
};

fn default_bilibili_headers() -> BTreeMap<String, String> {
    let mut h = BTreeMap::new();
    h.insert(
        "User-Agent".to_string(),
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/121.0.0.0 Safari/537.36 Edg/121.0.0.0".to_string(),
    );
    h.insert(
        "Sec-Ch-Ua".to_string(),
        "\"Not A(Brand\";v=\"99\", \"Microsoft Edge\";v=\"121\", \"Chromium\";v=\"121\""
            .to_string(),
    );
    h.insert(
        "Referer".to_string(),
        "https://www.bilibili.com/".to_string(),
    );
    h.insert("Sec-Ch-Ua-Mobile".to_string(), "?0".to_string());
    h.insert("Sec-Ch-Ua-Platform".to_string(), "\"Windows\"".to_string());
    h.insert("Cache-Control".to_string(), "max-age=0".to_string());
    h.insert("Upgrade-Insecure-Requests".to_string(), "1".to_string());
    h.insert("Sec-Fetch-Dest".to_string(), "document".to_string());
    h.insert("Sec-Fetch-Mode".to_string(), "navigate".to_string());
    h.insert("Sec-Fetch-Site".to_string(), "none".to_string());
    h.insert("Sec-Fetch-User".to_string(), "?1".to_string());
    h.insert(
        "Accept".to_string(),
        "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8,application/signed-exchange;v=b3;q=0.7".to_string(),
    );
    h.insert(
        "Accept-Language".to_string(),
        "zh-CN,zh;q=0.9,en;q=0.8,en-GB;q=0.7,en-US;q=0.6,zh-TW;q=0.5".to_string(),
    );
    h
}

fn default_bilibili_cookies() -> BTreeMap<String, String> {
    let mut c = BTreeMap::new();
    c.insert(
        "buvid3".to_string(),
        "2E109C72-251F-3827-FA8E-921FA0D7EC5291319infoc".to_string(),
    );
    c.insert("b_nut".to_string(), "1676213591".to_string());
    c.insert("i-wanna-go-back".to_string(), "-1".to_string());
    c.insert(
        "_uuid".to_string(),
        "2B2D7A6C-8310C-1167-F548-2F1095A6E93F290252infoc".to_string(),
    );
    c.insert(
        "buvid4".to_string(),
        "31696B5F-BB23-8F2B-3310-8B3C55FB49D491966-023021222-WcoPnBbwgLUAZ6TJuAUN8Q%3D%3D"
            .to_string(),
    );
    c.insert("CURRENT_FNVAL".to_string(), "4048".to_string());
    c.insert("nostalgia_conf".to_string(), "-1".to_string());
    c.insert("b_ut".to_string(), "5".to_string());
    c.insert("FEED_LIVE_VERSION".to_string(), "V8".to_string());
    c.insert("header_theme_version".to_string(), "CLOSE".to_string());
    c.insert("CURRENT_QUALITY".to_string(), "80".to_string());
    c.insert("enable_web_push".to_string(), "DISABLE".to_string());
    c.insert(
        "buvid_fp".to_string(),
        "52ad4773acad74caefdb23875d5217cd".to_string(),
    );
    c.insert("PVID".to_string(), "1".to_string());
    c.insert(
        "CURRENT_PID".to_string(),
        "418c8490-cadb-11ed-b23b-dd640f2e1c14".to_string(),
    );
    c.insert("browser_resolution".to_string(), "1912-924".to_string());
    c.insert("hit-dyn-v2".to_string(), "1".to_string());
    c.insert("sid".to_string(), "8dt1ioao".to_string());
    c.insert("rpdid".to_string(), "|(JY))RmR~|u0J'uY~YkuJ~Ru".to_string());
    c.insert("buvid_fp_plain".to_string(), "undefined".to_string());
    c.insert("home_feed_column".to_string(), "5".to_string());
    c.insert(
        "fingerprint".to_string(),
        "847f1839b443252d91ff0df7465fa8d9".to_string(),
    );
    c.insert("LIVE_BUVID".to_string(), "AUTO8716766313471956".to_string());
    c.insert("hit-new-style-dyn".to_string(), "1".to_string());
    c
}

pub struct BilibiliAdapter {
    metadata: SourceMetadata,
    pub helper: BaseAdapterHelper,
}

impl Default for BilibiliAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl BilibiliAdapter {
    pub fn new() -> Self {
        let metadata = SourceMetadata {
            source_id: "BilibiliMusicClient".to_string(),
            display_name: "Bilibili".to_string(),
            supports_search: true,
            supports_playlist: false,
            supports_episodes: false,
            default_search_size: 5,
            default_threads: 5,
        };
        let mut helper = BaseAdapterHelper::new(&metadata.source_id);
        let h = default_bilibili_headers();
        let c = default_bilibili_cookies();
        helper.default_search_headers = h.clone();
        helper.default_parse_headers = h.clone();
        helper.default_download_headers = h;
        helper.default_search_cookies = c.clone();
        helper.default_parse_cookies = c.clone();
        helper.default_download_cookies = c;
        Self { metadata, helper }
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
            params.insert("__refresh__".to_string(), "true".to_string());
            params.insert("_extra".to_string(), String::new());
            params.insert("page".to_string(), ((count / page_size) + 1).to_string());
            params.insert("page_size".to_string(), page_size.to_string());
            params.insert("platform".to_string(), "pc".to_string());
            params.insert("highlight".to_string(), "1".to_string());
            params.insert("context".to_string(), String::new());
            params.insert("single_column".to_string(), "0".to_string());
            params.insert("keyword".to_string(), keyword.to_string());
            params.insert("category_id".to_string(), String::new());
            params.insert("search_type".to_string(), "video".to_string());
            params.insert("dynamic_offset".to_string(), "0".to_string());
            params.insert("preload".to_string(), "true".to_string());
            params.insert("com2co".to_string(), "true".to_string());
            for (k, v) in rule {
                let vs = match v {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    Value::Bool(b) => b.to_string(),
                    _ => serde_json::to_string(v).unwrap_or_default(),
                };
                params.insert(k.clone(), vs);
            }
            params.insert("page_size".to_string(), page_size.to_string());
            params.insert("page".to_string(), ((count / page_size) + 1).to_string());

            let refs: Vec<(&str, &str)> = params
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            urls.push(build_url_with_query(
                "https://api.bilibili.com/x/web-interface/search/type",
                refs,
            ));
            count += page_size;
        }
        urls
    }

    fn extract_dash_audios(download_result: &Value) -> Vec<Value> {
        let paths: [&[&str]; 3] = [
            &["data", "dash", "flac", "audio"],
            &["data", "dash", "dolby", "audio"],
            &["data", "dash", "audio"],
        ];
        for path in paths {
            let Some(raw) = safe_extract_from_dict(download_result, path) else {
                continue;
            };
            let candidates: Vec<Value> = match raw {
                Value::Object(_) => vec![raw.clone()],
                Value::Array(arr) => arr.iter().filter(|v| v.is_object()).cloned().collect(),
                _ => Vec::new(),
            };
            let valid: Vec<Value> = candidates
                .into_iter()
                .filter(|a| Self::pick_audio_url(a).is_some())
                .collect();
            if !valid.is_empty() {
                return valid;
            }
        }
        Vec::new()
    }

    fn pick_audio_url(audio_entry: &Value) -> Option<String> {
        for key in ["baseUrl", "base_url", "backupUrl", "backup_url"] {
            if let Some(val) = audio_entry.get(key) {
                match val {
                    Value::String(s) if s.starts_with("http") => return Some(s.clone()),
                    Value::Array(arr) => {
                        for item in arr {
                            if let Some(s) = item.as_str() {
                                if s.starts_with("http") {
                                    return Some(s.to_string());
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        None
    }

    async fn parse_with_official_api(
        &self,
        ctx: &AdapterContext,
        search_result: &Value,
        page_size: usize,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<Vec<SongInfo>, AppError> {
        self.helper.check_cancelled(cancel)?;
        let Some(song_bvid) = json_as_string(search_result.get("bvid")) else {
            return Ok(Vec::new());
        };

        let view_resp = match self
            .helper
            .get(
                ctx,
                &format!("https://api.bilibili.com/x/web-interface/view?bvid={song_bvid}"),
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
            Err(_) => return Ok(Vec::new()),
        };

        let view_json = resp2json(&view_resp.bytes().await?);
        let pages = safe_extract_from_dict(&view_json, &["data", "pages"])
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let root_title = json_as_string(safe_extract_from_dict(&view_json, &["data", "title"]))
            .unwrap_or_default();

        let cand_limit = if ctx.config.strict_limit_search_size_per_page {
            (page_size * 2).clamp(4, 12)
        } else {
            10
        };
        let cand_pages: Vec<(String, String)> = pages
            .into_iter()
            .filter(|page| page.is_object())
            .filter_map(|page| {
                let cid = json_as_string(page.get("cid"))?;
                let episode_name = json_as_string(page.get("part"))?;
                Some((cid, episode_name))
            })
            .take(cand_limit)
            .collect();

        let cover_url = json_as_string(search_result.get("pic")).map(|c| {
            if c.starts_with("http") {
                c
            } else {
                format!("https:{c}")
            }
        });
        let author = json_as_string(search_result.get("author"));
        let source_id = self.metadata.source_id.clone();
        let helper = self.helper.clone();
        let ctx_owned = ctx.clone();
        let ro_owned = request_overrides.cloned();
        let search_result_owned = search_result.clone();

        let resolved = self
            .helper
            .resolve_items_concurrently(
                cand_pages,
                ctx.config
                    .effective_threads(Some(&self.metadata.source_id))
                    .clamp(4, 6),
                cancel,
                move |(cid, episode_name), cancel| {
                    let helper = helper.clone();
                    let ctx = ctx_owned.clone();
                    let ro = ro_owned.clone();
                    let song_bvid = song_bvid.clone();
                    let root_title = root_title.clone();
                    let cover_url = cover_url.clone();
                    let author = author.clone();
                    let source_id = source_id.clone();
                    let search_result = search_result_owned.clone();
                    async move {
                        helper.check_cancelled(&cancel)?;
                        let play_resp = match helper
                            .get(
                                &ctx,
                                &format!("https://api.bilibili.com/x/player/playurl?fnval=16&bvid={song_bvid}&cid={cid}"),
                                RequestPhase::Parse,
                                None,
                                None,
                                ro.as_ref(),
                                &cancel,
                            )
                            .await
                        {
                            Ok(r) => r,
                            Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
                            Err(_) => return Ok(None),
                        };

                        let download_result = resp2json(&play_resp.bytes().await?);
                        if !download_result.is_object()
                            || download_result.as_object().is_none_or(|m| m.is_empty())
                        {
                            return Ok(None);
                        }

                        let mut audios = Self::extract_dash_audios(&download_result);
                        if audios.is_empty() {
                            return Ok(None);
                        }
                        audios.sort_by(|a, b| {
                            let bw_a = json_as_f64(a.get("bandwidth")).unwrap_or(0.0) as u64;
                            let fs_a = json_as_f64(a.get("filesize")).unwrap_or(0.0) as u64;
                            let bw_b = json_as_f64(b.get("bandwidth")).unwrap_or(0.0) as u64;
                            let fs_b = json_as_f64(b.get("filesize")).unwrap_or(0.0) as u64;
                            (bw_b, fs_b).cmp(&(bw_a, fs_a))
                        });

                        let Some(dl_url) = audios.iter().find_map(Self::pick_audio_url) else {
                            return Ok(None);
                        };

                        let mut probe = helper
                            .probe_audio(&ctx, &dl_url, RequestPhase::Parse, ro.as_ref(), &cancel)
                            .await?;
                        if matches!(probe.ext.as_str(), "m4s" | "mp4") {
                            probe.ext = "m4a".to_string();
                        }

                        let duration_s = json_as_f64(safe_extract_from_dict(
                            &download_result,
                            &["data", "dash", "duration"],
                        ))
                        .unwrap_or(0.0) as u64;

                        let display_title = if episode_name == root_title {
                            episode_name
                        } else {
                            format!("{root_title} - {episode_name}")
                        };

                        let eps_info = build_song_info(
                            &source_id,
                            json!({"search": search_result, "download": download_result, "lyric": {}}),
                            Some(&display_title),
                            author.as_deref(),
                            Some(&song_bvid),
                            probe,
                            &cid,
                            duration_s,
                            None,
                            cover_url,
                            None,
                        );
                        if BaseAdapterHelper::is_valid_song(&eps_info) {
                            Ok(Some(eps_info))
                        } else {
                            Ok(None)
                        }
                    }
                },
            )
            .await?;

        let mut flat_songs: Vec<SongInfo> = resolved.into_iter().flatten().collect();
        if ctx.config.strict_limit_search_size_per_page && flat_songs.len() > page_size {
            flat_songs.truncate(page_size);
        }
        Ok(flat_songs)
    }
}

#[async_trait]
impl SourceAdapter for BilibiliAdapter {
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
                        let adapter = Arc::new(BilibiliAdapter::new());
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
                        let videos: Vec<Value> =
                            safe_extract_from_dict(&json_val, &["data", "result"])
                                .and_then(|v| v.as_array())
                                .map(|arr| arr.iter().filter(|v| v.is_object()).cloned().collect())
                                .unwrap_or_default();

                        let ctx_c = ctx.clone();
                        let ro_c = req_ov.clone();
                        let per_video = helper
                            .resolve_items_concurrently_with_progress(
                                videos,
                                4,
                                &cancel,
                                sub_prog.as_ref(),
                                move |item, cancel| {
                                    let adapter = Arc::clone(&adapter);
                                    let ctx = ctx_c.clone();
                                    let req_ov = ro_c.clone();
                                    async move {
                                        adapter
                                            .parse_with_official_api(
                                                &ctx,
                                                &item,
                                                page_size,
                                                req_ov.as_ref(),
                                                &cancel,
                                            )
                                            .await
                                    }
                                },
                            )
                            .await?;

                        let mut results = Vec::new();
                        let mut seen_ids = HashSet::new();
                        for parsed_songs in per_video {
                            for song in parsed_songs {
                                if let Some(ref ident) = song.identifier {
                                    if seen_ids.contains(ident) {
                                        continue;
                                    }
                                }
                                if BaseAdapterHelper::is_valid_song(&song) {
                                    if let Some(ref ident) = song.identifier {
                                        seen_ids.insert(ident.clone());
                                    }
                                    results.push(song);
                                }
                                if ctx.config.strict_limit_search_size_per_page
                                    && results.len() >= page_size
                                {
                                    return Ok(results);
                                }
                            }
                        }
                        Ok(results)
                    }
                },
            )
            .await
    }
}
