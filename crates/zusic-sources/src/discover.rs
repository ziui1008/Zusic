//! Official chart discovery (Soaring / Hot / New Songs) and live search suggestions
//! across NetEase Cloud Music, QQ Music, and Kuwo Music.

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use zusic_core::{
    AppError, ChartDescriptor, ChartKind, ErrorCode, RequestPhase, SearchSuggestion, SongInfo,
};
use zusic_net::{
    legalize_string, resp2json, safe_extract_from_dict, seconds_to_hms, HttpClient,
    HttpRequestOptions,
};

use crate::base::{encode_form_pairs, json_as_string};

fn clean_display(raw: &str) -> String {
    legalize_string(raw, true, 255, false, "_")
}

fn build_query_url(base: &str, pairs: &[(&str, &str)]) -> String {
    let qs = encode_form_pairs(pairs.iter().copied());
    if qs.is_empty() {
        base.to_string()
    } else {
        format!("{base}?{qs}")
    }
}

/// Built-in official chart descriptors for NetEase, QQ, and Kuwo.
pub fn builtin_discover_charts() -> Vec<ChartDescriptor> {
    vec![
        // NetEase Cloud Music
        ChartDescriptor {
            source: "NeteaseMusicClient".to_string(),
            kind: ChartKind::Soaring,
            chart_id: "19723756".to_string(),
            title: "网易云飙升榜".to_string(),
            subtitle: "每日实时热度飙升曲目".to_string(),
        },
        ChartDescriptor {
            source: "NeteaseMusicClient".to_string(),
            kind: ChartKind::Hot,
            chart_id: "3778678".to_string(),
            title: "网易云热歌榜".to_string(),
            subtitle: "全站高频播放热门单曲".to_string(),
        },
        ChartDescriptor {
            source: "NeteaseMusicClient".to_string(),
            kind: ChartKind::NewSongs,
            chart_id: "3779629".to_string(),
            title: "网易云新歌榜".to_string(),
            subtitle: "近期首发精选新歌".to_string(),
        },
        // QQ Music
        ChartDescriptor {
            source: "QQMusicClient".to_string(),
            kind: ChartKind::Soaring,
            chart_id: "62".to_string(),
            title: "QQ 音乐飙升榜".to_string(),
            subtitle: "24 小时热度增速最快".to_string(),
        },
        ChartDescriptor {
            source: "QQMusicClient".to_string(),
            kind: ChartKind::Hot,
            chart_id: "26".to_string(),
            title: "QQ 音乐热歌榜".to_string(),
            subtitle: "全网流行畅销热曲".to_string(),
        },
        ChartDescriptor {
            source: "QQMusicClient".to_string(),
            kind: ChartKind::NewSongs,
            chart_id: "27".to_string(),
            title: "QQ 音乐新歌榜".to_string(),
            subtitle: "最新上线人气单曲".to_string(),
        },
        // Kuwo Music
        ChartDescriptor {
            source: "KuwoMusicClient".to_string(),
            kind: ChartKind::Soaring,
            chart_id: "93".to_string(),
            title: "酷我飙升榜".to_string(),
            subtitle: "酷我实时人气上升最快".to_string(),
        },
        ChartDescriptor {
            source: "KuwoMusicClient".to_string(),
            kind: ChartKind::Hot,
            chart_id: "16".to_string(),
            title: "酷我热歌榜".to_string(),
            subtitle: "酷我全站热门收听榜单".to_string(),
        },
        ChartDescriptor {
            source: "KuwoMusicClient".to_string(),
            kind: ChartKind::NewSongs,
            chart_id: "17".to_string(),
            title: "酷我新歌榜".to_string(),
            subtitle: "酷我近期热门新歌速递".to_string(),
        },
    ]
}

fn find_chart_id(source: &str, kind: ChartKind) -> Option<String> {
    builtin_discover_charts()
        .into_iter()
        .find(|c| c.source == source && c.kind == kind)
        .map(|c| c.chart_id)
}

/// Fetch official chart tracks as lazy-playable `SongInfo` items (no upfront stream resolution).
pub async fn fetch_chart_tracks(
    http_client: &HttpClient,
    source: &str,
    kind: ChartKind,
    limit: usize,
    cancel: &CancellationToken,
) -> Result<Vec<SongInfo>, AppError> {
    let cap = limit.clamp(1, 100);
    let chart_id = find_chart_id(source, kind).ok_or_else(|| {
        AppError::with_source(
            ErrorCode::ParseFailed,
            format!("Unsupported chart ({source}, {})", kind.id()),
            Some(source),
        )
    })?;

    match source {
        "NeteaseMusicClient" => fetch_netease_chart(http_client, &chart_id, cap, cancel).await,
        "QQMusicClient" => fetch_qq_chart(http_client, &chart_id, cap, cancel).await,
        "KuwoMusicClient" => fetch_kuwo_chart(http_client, &chart_id, cap, cancel).await,
        _ => Err(AppError::with_source(
            ErrorCode::ParseFailed,
            format!("Source {source} does not support official charts."),
            Some(source),
        )),
    }
}

async fn fetch_netease_chart(
    http_client: &HttpClient,
    chart_id: &str,
    limit: usize,
    cancel: &CancellationToken,
) -> Result<Vec<SongInfo>, AppError> {
    let urls = [
        format!("https://music.163.com/api/v6/playlist/detail?id={chart_id}&n={limit}&s=0"),
        format!("https://music.163.com/api/playlist/detail?id={chart_id}"),
    ];
    let mut last_err = None;
    for url in urls {
        let mut headers = BTreeMap::new();
        headers.insert("Referer".to_string(), "https://music.163.com/".to_string());
        let opts = HttpRequestOptions {
            source_id: Some("NeteaseMusicClient".to_string()),
            phase: RequestPhase::Search,
            base_headers: headers,
            timeout_read_s: Some(10.0),
            ..Default::default()
        };
        match http_client.get(&url, opts, cancel.clone()).await {
            Ok(resp) => {
                let bytes = resp.bytes().await.map_err(|e| {
                    AppError::with_source(
                        ErrorCode::NetworkError,
                        format!("读取网易云榜单响应失败: {e}"),
                        Some("NeteaseMusicClient"),
                    )
                })?;
                let payload = resp2json(&bytes);
                let tracks = parse_netease_chart_json(&payload, limit);
                if !tracks.is_empty() {
                    return Ok(tracks);
                }
            }
            Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        AppError::with_source(
            ErrorCode::ParseFailed,
            "网易云榜单暂不可用，请稍后重试。",
            Some("NeteaseMusicClient"),
        )
    }))
}

pub(crate) fn parse_netease_chart_json(payload: &Value, limit: usize) -> Vec<SongInfo> {
    let arr = safe_extract_from_dict(payload, &["playlist", "tracks"])
        .or_else(|| safe_extract_from_dict(payload, &["result", "tracks"]))
        .and_then(Value::as_array);
    let Some(items) = arr else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items.iter().take(limit) {
        let Some(id) = json_as_string(item.get("id")).filter(|s| !s.is_empty()) else {
            continue;
        };
        let title = json_as_string(item.get("name"))
            .map(|s| clean_display(&s))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "未知歌曲".to_string());
        let artists_arr = item
            .get("ar")
            .or_else(|| item.get("artists"))
            .and_then(Value::as_array);
        let singers = artists_arr
            .map(|a| {
                a.iter()
                    .filter_map(|v| json_as_string(v.get("name")))
                    .filter(|s| !s.trim().is_empty())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "未知歌手".to_string());
        let album_obj = item.get("al").or_else(|| item.get("album"));
        let album = album_obj
            .and_then(|a| json_as_string(a.get("name")))
            .map(|s| clean_display(&s))
            .filter(|s| !s.is_empty());
        let cover_url = album_obj
            .and_then(|a| json_as_string(a.get("picUrl")))
            .filter(|s| s.starts_with("http"));
        let dur_ms = item
            .get("dt")
            .or_else(|| item.get("duration"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let duration_s = (dur_ms / 1000 > 0).then_some(dur_ms / 1000);
        out.push(SongInfo {
            raw_data: json!({"search": item, "download": {}, "lyric": {}}),
            source: Some("NeteaseMusicClient".to_string()),
            root_source: Some("NeteaseMusicClient".to_string()),
            song_name: Some(title),
            singers: Some(singers),
            album,
            duration_s,
            duration: duration_s.map(|d| seconds_to_hms(d as f64)),
            cover_url,
            identifier: Some(id),
            ..Default::default()
        });
    }
    out
}

async fn fetch_qq_chart(
    http_client: &HttpClient,
    chart_id: &str,
    limit: usize,
    cancel: &CancellationToken,
) -> Result<Vec<SongInfo>, AppError> {
    let top_id = chart_id.parse::<i64>().unwrap_or(26);
    let body_val = json!({
        "detail": {
            "module": "musicToplist.ToplistInfoServer",
            "method": "GetDetail",
            "param": {
                "topId": top_id,
                "offset": 0,
                "num": limit,
                "period": ""
            }
        },
        "comm": {
            "ct": 24,
            "cv": 0
        }
    });
    let mut headers = BTreeMap::new();
    headers.insert("Referer".to_string(), "https://y.qq.com/".to_string());
    headers.insert("Content-Type".to_string(), "application/json".to_string());
    let opts = HttpRequestOptions {
        source_id: Some("QQMusicClient".to_string()),
        phase: RequestPhase::Search,
        base_headers: headers,
        body: Some(body_val.to_string().into_bytes()),
        timeout_read_s: Some(10.0),
        ..Default::default()
    };
    let resp = http_client
        .post(
            "https://u.y.qq.com/cgi-bin/musicu.fcg",
            opts,
            cancel.clone(),
        )
        .await?;
    let bytes = resp.bytes().await.map_err(|e| {
        AppError::with_source(
            ErrorCode::NetworkError,
            format!("读取 QQ 音乐榜单响应失败: {e}"),
            Some("QQMusicClient"),
        )
    })?;
    let payload = resp2json(&bytes);
    let tracks = parse_qq_chart_json(&payload, limit);
    if tracks.is_empty() {
        return Err(AppError::with_source(
            ErrorCode::ParseFailed,
            "QQ 音乐榜单暂不可用，请稍后重试。",
            Some("QQMusicClient"),
        ));
    }
    Ok(tracks)
}

pub(crate) fn parse_qq_chart_json(payload: &Value, limit: usize) -> Vec<SongInfo> {
    let arr = safe_extract_from_dict(payload, &["detail", "data", "songInfoList"])
        .or_else(|| safe_extract_from_dict(payload, &["toplist", "data", "songInfoList"]))
        .and_then(Value::as_array);
    let Some(items) = arr else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items.iter().take(limit) {
        let Some(mid) = json_as_string(item.get("mid"))
            .or_else(|| json_as_string(item.get("songmid")))
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let title = json_as_string(item.get("name"))
            .or_else(|| json_as_string(item.get("title")))
            .map(|s| clean_display(&s))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "未知歌曲".to_string());
        let singers = item
            .get("singer")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| json_as_string(v.get("name")))
                    .filter(|s| !s.trim().is_empty())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "未知歌手".to_string());
        let album_obj = item.get("album");
        let album = album_obj
            .and_then(|a| json_as_string(a.get("name")))
            .map(|s| clean_display(&s))
            .filter(|s| !s.is_empty());
        let album_mid = album_obj
            .and_then(|a| json_as_string(a.get("mid")))
            .filter(|s| !s.trim().is_empty());
        let cover_url = album_mid
            .map(|m| format!("https://y.gtimg.cn/music/photo_new/T002R300x300M000{m}.jpg"));
        let interval = item.get("interval").and_then(Value::as_u64).unwrap_or(0);
        let duration_s = (interval > 0).then_some(interval);
        out.push(SongInfo {
            raw_data: json!({"search": item, "download": {}, "lyric": {}}),
            source: Some("QQMusicClient".to_string()),
            root_source: Some("QQMusicClient".to_string()),
            song_name: Some(title),
            singers: Some(singers),
            album,
            duration_s,
            duration: duration_s.map(|d| seconds_to_hms(d as f64)),
            cover_url,
            identifier: Some(mid),
            ..Default::default()
        });
    }
    out
}

async fn fetch_kuwo_chart(
    http_client: &HttpClient,
    chart_id: &str,
    limit: usize,
    cancel: &CancellationToken,
) -> Result<Vec<SongInfo>, AppError> {
    let urls = [
        format!(
            "http://kbangserver.kuwo.cn/ksong.s?from=pc&fmt=json&pn=0&rn={limit}&type=bang&data=content&id={chart_id}&show_copyright_off=0&pcmp4=1&isbang=1"
        ),
        format!(
            "https://www.kuwo.cn/api/www/bang/bang/musicList?bangId={chart_id}&pn=1&rn={limit}&httpsStatus=1"
        ),
    ];
    let mut last_err = None;
    for url in urls {
        let mut headers = BTreeMap::new();
        headers.insert(
            "Referer".to_string(),
            "https://www.kuwo.cn/rankList".to_string(),
        );
        let opts = HttpRequestOptions {
            source_id: Some("KuwoMusicClient".to_string()),
            phase: RequestPhase::Search,
            base_headers: headers,
            timeout_read_s: Some(10.0),
            ..Default::default()
        };
        match http_client.get(&url, opts, cancel.clone()).await {
            Ok(resp) => {
                let bytes = resp.bytes().await.map_err(|e| {
                    AppError::with_source(
                        ErrorCode::NetworkError,
                        format!("读取酷我榜单响应失败: {e}"),
                        Some("KuwoMusicClient"),
                    )
                })?;
                let payload = resp2json(&bytes);
                let tracks = parse_kuwo_chart_json(&payload, limit);
                if !tracks.is_empty() {
                    return Ok(tracks);
                }
            }
            Err(e) if e.code == ErrorCode::Cancelled => return Err(e),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        AppError::with_source(
            ErrorCode::ParseFailed,
            "酷我榜单暂不可用，请稍后重试。",
            Some("KuwoMusicClient"),
        )
    }))
}

pub(crate) fn parse_kuwo_chart_json(payload: &Value, limit: usize) -> Vec<SongInfo> {
    let arr = payload
        .get("musiclist")
        .or_else(|| safe_extract_from_dict(payload, &["data", "musicList"]))
        .and_then(Value::as_array);
    let Some(items) = arr else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items.iter().take(limit) {
        let Some(rid) = json_as_string(item.get("id"))
            .or_else(|| json_as_string(item.get("rid")))
            .map(|s| s.trim_start_matches("MUSIC_").to_string())
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let title = json_as_string(item.get("name"))
            .map(|s| clean_display(&s))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "未知歌曲".to_string());
        let singers = json_as_string(item.get("artist"))
            .map(|s| clean_display(&s))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "未知歌手".to_string());
        let album = json_as_string(item.get("album"))
            .map(|s| clean_display(&s))
            .filter(|s| !s.is_empty());
        let cover_url = json_as_string(item.get("pic"))
            .or_else(|| json_as_string(item.get("albumpic")))
            .map(|s| {
                if s.starts_with("http") {
                    s
                } else if !s.trim().is_empty() {
                    format!(
                        "https://img1.kuwo.cn/star/albumcover/{}",
                        s.trim_start_matches('/')
                    )
                } else {
                    String::new()
                }
            })
            .filter(|s| s.starts_with("http"));
        let duration_s = item
            .get("duration")
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
            })
            .filter(|&d| d > 0);
        out.push(SongInfo {
            raw_data: json!({"search": item, "download": {}, "lyric": {}}),
            source: Some("KuwoMusicClient".to_string()),
            root_source: Some("KuwoMusicClient".to_string()),
            song_name: Some(title),
            singers: Some(singers),
            album,
            duration_s,
            duration: duration_s.map(|d| seconds_to_hms(d as f64)),
            cover_url,
            identifier: Some(rid),
            ..Default::default()
        });
    }
    out
}

/// Fetch live search suggestions concurrently from NetEase, QQ, and Kuwo (best-effort, fast timeout).
pub async fn fetch_search_suggestions(
    http_client: &HttpClient,
    keyword: &str,
    cancel: &CancellationToken,
) -> Vec<SearchSuggestion> {
    let trimmed = keyword.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    let timeout_dur = Duration::from_millis(1200);
    let fut_ne = fetch_netease_suggest(http_client, trimmed, cancel);
    let fut_qq = fetch_qq_suggest(http_client, trimmed, cancel);
    let fut_kw = fetch_kuwo_suggest(http_client, trimmed, cancel);

    let (r_ne, r_qq, r_kw) =
        match tokio::time::timeout(timeout_dur, async { tokio::join!(fut_ne, fut_qq, fut_kw) })
            .await
        {
            Ok(res) => res,
            Err(_) => return Vec::new(),
        };

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for list in [r_ne, r_qq, r_kw] {
        for item in list {
            let key = item.text.to_lowercase();
            if seen.insert(key) {
                out.push(item);
                if out.len() >= 8 {
                    return out;
                }
            }
        }
    }
    out
}

async fn fetch_netease_suggest(
    http_client: &HttpClient,
    keyword: &str,
    cancel: &CancellationToken,
) -> Vec<SearchSuggestion> {
    let url = build_query_url(
        "https://music.163.com/api/search/suggest/web",
        &[("s", keyword), ("limit", "6")],
    );
    let mut headers = BTreeMap::new();
    headers.insert("Referer".to_string(), "https://music.163.com/".to_string());
    let opts = HttpRequestOptions {
        source_id: Some("NeteaseMusicClient".to_string()),
        phase: RequestPhase::Search,
        base_headers: headers,
        timeout_read_s: Some(1.0),
        max_retries: Some(0),
        ..Default::default()
    };
    let Ok(resp) = http_client.get(&url, opts, cancel.clone()).await else {
        return Vec::new();
    };
    let Ok(bytes) = resp.bytes().await else {
        return Vec::new();
    };
    parse_netease_suggest_json(&resp2json(&bytes))
}

pub(crate) fn parse_netease_suggest_json(payload: &Value) -> Vec<SearchSuggestion> {
    let mut out = Vec::new();
    if let Some(songs) =
        safe_extract_from_dict(payload, &["result", "songs"]).and_then(Value::as_array)
    {
        for s in songs.iter().take(5) {
            let Some(name) = json_as_string(s.get("name")).filter(|v| !v.trim().is_empty()) else {
                continue;
            };
            let artist = s
                .get("artists")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(|v| json_as_string(v.get("name")))
                .unwrap_or_default();
            let text = if artist.is_empty() {
                name
            } else {
                format!("{name} {artist}")
            };
            out.push(SearchSuggestion {
                text,
                source: "NeteaseMusicClient".to_string(),
            });
        }
    }
    if let Some(artists) =
        safe_extract_from_dict(payload, &["result", "artists"]).and_then(Value::as_array)
    {
        for a in artists.iter().take(2) {
            if let Some(name) = json_as_string(a.get("name")).filter(|v| !v.trim().is_empty()) {
                out.push(SearchSuggestion {
                    text: name,
                    source: "NeteaseMusicClient".to_string(),
                });
            }
        }
    }
    out
}

async fn fetch_qq_suggest(
    http_client: &HttpClient,
    keyword: &str,
    cancel: &CancellationToken,
) -> Vec<SearchSuggestion> {
    let url = build_query_url(
        "https://c.y.qq.com/splcloud/fcgi-bin/smartbox_new.fcg",
        &[("key", keyword), ("format", "json")],
    );
    let mut headers = BTreeMap::new();
    headers.insert("Referer".to_string(), "https://y.qq.com/".to_string());
    let opts = HttpRequestOptions {
        source_id: Some("QQMusicClient".to_string()),
        phase: RequestPhase::Search,
        base_headers: headers,
        timeout_read_s: Some(1.0),
        max_retries: Some(0),
        ..Default::default()
    };
    let Ok(resp) = http_client.get(&url, opts, cancel.clone()).await else {
        return Vec::new();
    };
    let Ok(bytes) = resp.bytes().await else {
        return Vec::new();
    };
    parse_qq_suggest_json(&resp2json(&bytes))
}

pub(crate) fn parse_qq_suggest_json(payload: &Value) -> Vec<SearchSuggestion> {
    let mut out = Vec::new();
    if let Some(songs) =
        safe_extract_from_dict(payload, &["data", "song", "itemlist"]).and_then(Value::as_array)
    {
        for s in songs.iter().take(4) {
            let Some(name) = json_as_string(s.get("name")).filter(|v| !v.trim().is_empty()) else {
                continue;
            };
            let singer = json_as_string(s.get("singer")).unwrap_or_default();
            let text = if singer.is_empty() {
                name
            } else {
                format!("{name} {singer}")
            };
            out.push(SearchSuggestion {
                text,
                source: "QQMusicClient".to_string(),
            });
        }
    }
    if let Some(singers) =
        safe_extract_from_dict(payload, &["data", "singer", "itemlist"]).and_then(Value::as_array)
    {
        for a in singers.iter().take(2) {
            if let Some(name) = json_as_string(a.get("name")).filter(|v| !v.trim().is_empty()) {
                out.push(SearchSuggestion {
                    text: name,
                    source: "QQMusicClient".to_string(),
                });
            }
        }
    }
    out
}

async fn fetch_kuwo_suggest(
    http_client: &HttpClient,
    keyword: &str,
    cancel: &CancellationToken,
) -> Vec<SearchSuggestion> {
    let url = build_query_url("https://tips.kuwo.cn/t.s", &[("c", "mbox"), ("w", keyword)]);
    let opts = HttpRequestOptions {
        source_id: Some("KuwoMusicClient".to_string()),
        phase: RequestPhase::Search,
        timeout_read_s: Some(1.0),
        max_retries: Some(0),
        ..Default::default()
    };
    let Ok(resp) = http_client.get(&url, opts, cancel.clone()).await else {
        return Vec::new();
    };
    let Ok(bytes) = resp.bytes().await else {
        return Vec::new();
    };
    parse_kuwo_suggest_text(&String::from_utf8_lossy(&bytes))
}

pub(crate) fn parse_kuwo_suggest_text(raw: &str) -> Vec<SearchSuggestion> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("RELWORD=") {
            let word = rest.split('\r').next().unwrap_or(rest).trim();
            if !word.is_empty() {
                out.push(SearchSuggestion {
                    text: word.to_string(),
                    source: "KuwoMusicClient".to_string(),
                });
                if out.len() >= 4 {
                    break;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_discover_chart_and_suggest_parsers() {
        assert_eq!(builtin_discover_charts().len(), 9);

        let ne_payload = json!({
            "playlist": {
                "tracks": [{
                    "id": 186016,
                    "name": "晴天",
                    "ar": [{"name": "周杰伦"}],
                    "al": {"name": "叶惠美", "picUrl": "https://p1.music.126.net/a.jpg"},
                    "dt": 269000
                }]
            }
        });
        let ne_tracks = parse_netease_chart_json(&ne_payload, 10);
        assert_eq!(ne_tracks.len(), 1);
        assert_eq!(ne_tracks[0].identifier.as_deref(), Some("186016"));
        assert_eq!(ne_tracks[0].song_name.as_deref(), Some("晴天"));
        assert_eq!(ne_tracks[0].duration_s, Some(269));

        let qq_payload = json!({
            "detail": {
                "data": {
                    "songInfoList": [{
                        "mid": "0039MnYb0qxYhV",
                        "name": "晴天",
                        "singer": [{"name": "周杰伦"}],
                        "album": {"name": "叶惠美", "mid": "000MkMni19ClKG"},
                        "interval": 269
                    }]
                }
            }
        });
        let qq_tracks = parse_qq_chart_json(&qq_payload, 10);
        assert_eq!(qq_tracks.len(), 1);
        assert_eq!(qq_tracks[0].identifier.as_deref(), Some("0039MnYb0qxYhV"));
        assert!(qq_tracks[0]
            .cover_url
            .as_deref()
            .unwrap()
            .contains("000MkMni19ClKG"));

        let kw_payload = json!({
            "musiclist": [{
                "id": "MUSIC_228908",
                "name": "晴天",
                "artist": "周杰伦",
                "album": "叶惠美",
                "duration": "269",
                "pic": "120/1/2/3.jpg"
            }]
        });
        let kw_tracks = parse_kuwo_chart_json(&kw_payload, 10);
        assert_eq!(kw_tracks.len(), 1);
        assert_eq!(kw_tracks[0].identifier.as_deref(), Some("228908"));
        assert_eq!(kw_tracks[0].duration_s, Some(269));

        let ne_sug = parse_netease_suggest_json(&json!({
            "result": {
                "songs": [{"name": "晴天", "artists": [{"name": "周杰伦"}]}]
            }
        }));
        assert_eq!(ne_sug[0].text, "晴天 周杰伦");

        let qq_sug = parse_qq_suggest_json(&json!({
            "data": {
                "song": {"itemlist": [{"name": "七里香", "singer": "周杰伦"}]}
            }
        }));
        assert_eq!(qq_sug[0].text, "七里香 周杰伦");

        let kw_sug = parse_kuwo_suggest_text("HIT=2\nRELWORD=稻香\nRELWORD=夜曲\n");
        assert_eq!(kw_sug.len(), 2);
        assert_eq!(kw_sug[0].text, "稻香");
    }
}
