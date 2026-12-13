//! Black-box acceptance tests for `ZusicAppService` matching `test_acceptance_parity.py`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::json;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use zusic_app::{
    AdapterContext, HttpTransport, MockTransport, ProgressCallback, RecordedRequest, SearchOptions,
    SourceAdapter, SourceMetadata, SourceRegistry, TransportRequest, TransportResponse,
    ZusicAppService, MAINSTREAM_FIVE_IDS,
};
use zusic_core::{
    AppConfig, AppError, AppEvent, AudioProbeResult, CookieInput, ErrorCode, EventBus,
    PlaylistResult, ProxyConfig, RequestOverrides, RequestPhase, SearchRequest, SongInfo,
    SourceOverrideConfig, TaskStatus,
};
use zusic_sources::crypto_kuwo::SECRET_KEY_LYRIC;

// ============================================================================
// Pure-Rust deterministic helpers (Base64 + RFC 1950 stored-block zlib)
// ============================================================================

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn adler32(data: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65521;
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + byte as u32) % MOD_ADLER;
        b = (b + a) % MOD_ADLER;
    }
    (b << 16) | a
}

fn zlib_compress_stored(data: &[u8]) -> Vec<u8> {
    assert!(data.len() <= u16::MAX as usize);
    let len = data.len() as u16;
    let nlen = !len;
    let mut out = Vec::with_capacity(2 + 5 + data.len() + 4);
    out.push(0x78);
    out.push(0x01);
    out.push(0x01); // BFINAL=1, BTYPE=00 (stored)
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&nlen.to_le_bytes());
    out.extend_from_slice(data);
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

fn build_kuwo_lyric_payload(raw_ascii_lrc: &str) -> Vec<u8> {
    let raw_bytes = raw_ascii_lrc.as_bytes();
    let xor_bytes: Vec<u8> = raw_bytes
        .iter()
        .enumerate()
        .map(|(i, &b)| b ^ SECRET_KEY_LYRIC[i % SECRET_KEY_LYRIC.len()])
        .collect();
    let b64 = encode_base64(&xor_bytes);
    let mut payload = b"tp=content\r\n\r\n".to_vec();
    payload.extend_from_slice(&zlib_compress_stored(b64.as_bytes()));
    payload
}

// ============================================================================
// Mock Transport Router (1:1 port of MockTransportRouter in test_acceptance_parity.py)
// ============================================================================

struct MockTransportRouter {
    transport: Arc<MockTransport>,
    audio_bytes_by_url: Arc<HashMap<String, Vec<u8>>>,
    peak_audio_streams: Arc<AtomicUsize>,
}

impl MockTransportRouter {
    fn new(slow_audio_delay: Duration) -> Self {
        let mut audio_map = HashMap::new();
        let mut ne_flac = b"fLaC".to_vec();
        ne_flac.extend(vec![0x00; 4096]);
        audio_map.insert(
            "https://cdn.example.com/netease_track.flac".to_string(),
            ne_flac,
        );

        let mut qq_mp3 = b"ID3".to_vec();
        qq_mp3.extend(vec![0x01; 3072]);
        audio_map.insert(
            "https://isure.stream.qqmusic.qq.com/M800qq001qq001.mp3".to_string(),
            qq_mp3,
        );

        let mut kg_mp3 = b"ID3".to_vec();
        kg_mp3.extend(vec![0x02; 3072]);
        audio_map.insert(
            "https://cdn.example.com/kugou_track.mp3".to_string(),
            kg_mp3,
        );

        let mut kw_flac = b"fLaC".to_vec();
        kw_flac.extend(vec![0x03; 4096]);
        audio_map.insert(
            "https://cdn.example.com/kuwo_track.flac".to_string(),
            kw_flac,
        );

        let mut mg_mp3 = b"ID3".to_vec();
        mg_mp3.extend(vec![0x04; 3072]);
        audio_map.insert("https://cdn.example.com/migu_track.mp3".to_string(), mg_mp3);

        let mut qn_mp3 = b"ID3".to_vec();
        qn_mp3.extend(vec![0x05; 3072]);
        audio_map.insert(
            "https://cdn.example.com/qianqian_track.mp3".to_string(),
            qn_mp3,
        );

        let mut xm1 = b"\x00\x00\x00\x18ftypM4A ".to_vec();
        xm1.extend(vec![0x06; 2048]);
        audio_map.insert("https://cdn.example.com/ximalaya_ep1.m4a".to_string(), xm1);

        let mut xm2 = b"\x00\x00\x00\x18ftypM4A ".to_vec();
        xm2.extend(vec![0x07; 2048]);
        audio_map.insert("https://cdn.example.com/ximalaya_ep2.m4a".to_string(), xm2);

        let audio_bytes_by_url = Arc::new(audio_map);
        let active_streams = Arc::new(AtomicUsize::new(0));
        let peak_audio_streams = Arc::new(AtomicUsize::new(0));

        let audio_ref = Arc::clone(&audio_bytes_by_url);
        let active_ref = Arc::clone(&active_streams);
        let peak_ref = Arc::clone(&peak_audio_streams);

        let transport = Arc::new(MockTransport::new(move |req: &TransportRequest| {
            let url = req.url.as_str();
            let base_url = url.split('?').next().unwrap_or(url);

            if let Some(payload) = audio_ref.get(base_url) {
                return Ok(Self::audio_response(
                    req,
                    base_url,
                    payload,
                    slow_audio_delay,
                    &active_ref,
                    &peak_ref,
                ));
            }

            // Shortener / Redirect URLs for playlists
            if url.starts_with("https://163cn.tv/") {
                return Ok(TransportResponse::from_bytes(
                    200,
                    "https://music.163.com/#/playlist?id=1001",
                    BTreeMap::new(),
                    b"redirected".to_vec(),
                ));
            }
            if url.starts_with("https://c.y.qq.com/base/fcgi-bin/u") {
                return Ok(TransportResponse::from_bytes(
                    200,
                    "https://y.qq.com/n/ryqq/playlist/2002",
                    BTreeMap::new(),
                    b"redirected".to_vec(),
                ));
            }

            // ---------------- NetEase ----------------
            if base_url == "https://music.163.com/api/cloudsearch/pc" {
                return Self::json_response(
                    url,
                    json!({
                        "result": {
                            "songs": [{
                                "id": 10001,
                                "name": "NetEase Song",
                                "ar": [{"name": "NE Artist"}],
                                "al": {"name": "NE Album", "picUrl": "https://img.example.com/ne.jpg"},
                                "dt": 215000
                            }]
                        }
                    }),
                );
            }
            if base_url == "https://interface3.music.163.com/eapi/song/enhance/player/url/v1" {
                return Self::json_response(
                    url,
                    json!({"data": [{"id": 10001, "url": "https://cdn.example.com/netease_track.flac"}]}),
                );
            }
            if base_url == "https://interface3.music.163.com/api/song/lyric" {
                return Self::json_response(
                    url,
                    json!({"lrc": {"lyric": "[00:01.00]NetEase Lyric Line\n[00:02.00]"}}),
                );
            }
            if base_url == "https://music.163.com/api/v6/playlist/detail" {
                return Self::json_response(
                    url,
                    json!({
                        "playlist": {
                            "name": "NetEase Hits",
                            "trackIds": [{"id": 10001}],
                            "tracks": [{
                                "id": 10001,
                                "name": "NetEase Song",
                                "ar": [{"name": "NE Artist"}],
                                "al": {"name": "NE Album"},
                                "dt": 215000
                            }]
                        }
                    }),
                );
            }

            // ---------------- QQ Music ----------------
            if base_url == "https://api.tencentmusic.com/tme/trpc/proxy" {
                return Self::json_response(
                    url,
                    json!({"data": r#"{"data":{"q16":"q16mock","q36":"q36mock"}}"#}),
                );
            }
            if base_url == "https://u.y.qq.com/cgi-bin/musicu.fcg" {
                let body_text = req
                    .body
                    .as_deref()
                    .map(|b| String::from_utf8_lossy(b).into_owned())
                    .unwrap_or_default();
                if body_text.contains("DoSearchForQQMusicMobile") {
                    return Self::json_response(
                        url,
                        json!({
                            "music.search.SearchCgiService.DoSearchForQQMusicMobile": {
                                "data": {
                                    "body": {
                                        "item_song": [{
                                            "mid": "qq001",
                                            "title": "QQ Song",
                                            "singer": [{"name": "QQ Artist"}],
                                            "album": {"title": "QQ Album", "mid": "alb001"},
                                            "interval": 185
                                        }]
                                    }
                                }
                            }
                        }),
                    );
                }
                if body_text.contains("UrlGetVkey") {
                    return Self::json_response(
                        url,
                        json!({
                            "music.vkey.GetVkey.UrlGetVkey": {
                                "data": {"midurlinfo": [{"purl": "M800qq001qq001.mp3"}]}
                            }
                        }),
                    );
                }
            }
            if base_url == "https://c.y.qq.com/lyric/fcgi-bin/fcg_query_lyric_new.fcg" {
                let b64_lrc = encode_base64("[00:01.00]QQ Lyric Line".as_bytes());
                return Self::json_response(url, json!({"lyric": b64_lrc}));
            }
            if base_url == "https://c.y.qq.com/qzone/fcg-bin/fcg_ucc_getcdinfo_byids_cp.fcg" {
                return Self::json_response(
                    url,
                    json!({
                        "cdlist": [{
                            "dissname": "QQ Playlist",
                            "songlist": [{
                                "mid": "qq001",
                                "title": "QQ Song",
                                "singer": [{"name": "QQ Artist"}],
                                "album": {"title": "QQ Album", "mid": "alb001"},
                                "interval": 185
                            }]
                        }]
                    }),
                );
            }

            // ---------------- Kugou ----------------
            if base_url == "https://songsearch.kugou.com/song_search_v2" {
                return Self::json_response(
                    url,
                    json!({
                        "data": {
                            "lists": [{
                                "FileHash": "KGHASH001",
                                "SongName": "Kugou Song",
                                "SingerName": "KG Artist",
                                "AlbumName": "KG Album",
                                "Duration": 195
                            }]
                        }
                    }),
                );
            }
            if base_url.starts_with("https://gateway.kugou.com/v5/url")
                || base_url == "https://trackercdn.kugou.com/i/v2/"
            {
                return Self::json_response(
                    url,
                    json!({"url": ["https://cdn.example.com/kugou_track.mp3"]}),
                );
            }
            if base_url == "https://krcs.kugou.com/search" {
                return Self::json_response(
                    url,
                    json!({"candidates": [{"id": "cand1", "accesskey": "acc1"}]}),
                );
            }
            if base_url == "https://lyrics.kugou.com/download" {
                let b64_lrc = encode_base64("[00:02.00]Kugou Lyric".as_bytes());
                return Self::json_response(url, json!({"content": b64_lrc}));
            }
            if base_url == "http://gatewayretry.kugou.com/v2/get_other_list_file" {
                return Self::json_response(
                    url,
                    json!({
                        "data": {
                            "count": 1,
                            "info": [{
                                "hash": "KGHASH001",
                                "filename": "Kugou Song",
                                "singername": "KG Artist",
                                "album_name": "KG Album",
                                "duration": 195
                            }]
                        }
                    }),
                );
            }
            if base_url.contains("kugou.com") && url.contains("special/single") {
                return Ok(TransportResponse::from_bytes(
                    200,
                    url,
                    BTreeMap::new(),
                    br#"<script>var specialInfo = {"name": "Kugou Special"};</script>"#.to_vec(),
                ));
            }

            // ---------------- Kuwo ----------------
            if base_url == "http://www.kuwo.cn/search/searchMusicBykeyWord" {
                return Self::json_response(
                    url,
                    json!({
                        "abslist": [{
                            "MUSICRID": "MUSIC_40001",
                            "SONGNAME": "Kuwo Song",
                            "ARTIST": "KW Artist",
                            "ALBUM": "KW Album",
                            "DURATION": "205"
                        }]
                    }),
                );
            }
            if base_url == "http://mobi.kuwo.cn/mobi.s" {
                return Ok(TransportResponse::from_bytes(
                    200,
                    url,
                    BTreeMap::new(),
                    b"format=flac\nurl=https://cdn.example.com/kuwo_track.flac\nsig=ok".to_vec(),
                ));
            }
            if base_url == "http://newlyric.kuwo.cn/newlyric.lrc" {
                let payload = build_kuwo_lyric_payload("[00:01.000]<0,100>Kuwo Lyric");
                return Ok(TransportResponse::from_bytes(
                    200,
                    url,
                    BTreeMap::new(),
                    payload,
                ));
            }
            if base_url == "https://m.kuwo.cn/newh5app/wapi/api/www/playlist/playListInfo" {
                return Self::json_response(
                    url,
                    json!({
                        "data": {
                            "name": "Kuwo Playlist",
                            "total": 1,
                            "musicList": [{
                                "rid": "40001",
                                "name": "Kuwo Song",
                                "artist": "KW Artist",
                                "album": "KW Album",
                                "duration": 205
                            }]
                        }
                    }),
                );
            }

            // ---------------- Migu ----------------
            if base_url == "https://c.musicapp.migu.cn/v1.0/content/search_all.do" {
                return Self::json_response(
                    url,
                    json!({
                        "songResultData": {
                            "result": [{
                                "contentId": "MG001",
                                "copyrightId": "CR001",
                                "name": "Migu Song",
                                "singers": [{"name": "MG Artist"}],
                                "albums": [{"name": "MG Album"}],
                                "rateFormats": [{"formatType": "HQ", "resourceType": "2", "size": "5000000"}]
                            }]
                        }
                    }),
                );
            }
            if base_url == "https://c.musicapp.migu.cn/strategy/listen-url/h5/v2.4" {
                return Self::json_response(
                    url,
                    json!({
                        "data": {
                            "url": "https://cdn.example.com/migu_track.mp3",
                            "song": {"duration": 180}
                        }
                    }),
                );
            }
            if base_url == "https://app.c.nf.migu.cn/MIGUM3.0/strategy/pc/listen/v1.0" {
                return Self::json_response(url, json!({"data": {"lrcUrl": ""}}));
            }
            if base_url == "https://app.c.nf.migu.cn/MIGUM3.0/resource/playlist/song/v2.0" {
                return Self::json_response(
                    url,
                    json!({
                        "data": {
                            "totalCount": 1,
                            "songList": [{
                                "contentId": "MG001",
                                "copyrightId": "CR001",
                                "songName": "Migu Song",
                                "singerList": [{"name": "MG Artist"}],
                                "album": "MG Album",
                                "rateFormats": [{"formatType": "HQ", "resourceType": "2", "size": "5000000"}]
                            }]
                        }
                    }),
                );
            }
            if base_url == "https://app.c.nf.migu.cn/resource/playlist/v2.0" {
                return Self::json_response(url, json!({"data": {"title": "Migu Playlist"}}));
            }

            // ---------------- Qianqian ----------------
            if base_url == "https://music.91q.com/v1/song/tracklink" {
                return Self::json_response(
                    url,
                    json!({"data": {"path": "https://cdn.example.com/qianqian_track.mp3", "duration": 210}}),
                );
            }
            if base_url == "https://music.91q.com/v1/tracklist/info" {
                return Self::json_response(
                    url,
                    json!({
                        "data": {
                            "title": "Qianqian Playlist",
                            "trackCount": 1,
                            "trackList": [{
                                "TSID": "QQN001",
                                "title": "Qianqian Song",
                                "artist": [{"name": "QN Artist"}],
                                "albumTitle": "QN Album"
                            }]
                        }
                    }),
                );
            }

            // ---------------- Ximalaya (Multi-Episode Album) ----------------
            if base_url == "https://www.ximalaya.com/revision/search" {
                if url.contains("core=album") {
                    return Self::json_response(
                        url,
                        json!({
                            "data": {
                                "result": {
                                    "response": {
                                        "docs": [{
                                            "id": "ALB900",
                                            "title": "Story Album",
                                            "nickname": "Storyteller",
                                            "tracks": 2,
                                            "cover_path": "https://img.example.com/xm.jpg"
                                        }]
                                    }
                                }
                            }
                        }),
                    );
                }
                return Self::json_response(
                    url,
                    json!({"data": {"result": {"response": {"docs": []}}}}),
                );
            }
            if base_url == "https://mobile.ximalaya.com/mobile/v1/album/track/" {
                return Self::json_response(
                    url,
                    json!({
                        "ret": 0,
                        "data": {
                            "maxPageId": 1,
                            "list": [
                                {"trackId": "EP01", "title": "Episode One", "nickname": "Storyteller", "duration": 60},
                                {"trackId": "EP02", "title": "Episode Two", "nickname": "Storyteller", "duration": 75}
                            ]
                        }
                    }),
                );
            }
            if base_url == "https://api.telecom.ac.cn/ximalaya" {
                let tid = url
                    .split("trackid=")
                    .nth(1)
                    .and_then(|s| s.split('&').next())
                    .unwrap_or("");
                let ep_url = if tid == "EP01" {
                    "https://cdn.example.com/ximalaya_ep1.m4a"
                } else {
                    "https://cdn.example.com/ximalaya_ep2.m4a"
                };
                return Self::json_response(
                    url,
                    json!({
                        "AudioName": format!("Title {tid}"),
                        "AudioLen": if tid == "EP01" { 60 } else { 75 },
                        "AudioUrls": [{"url": ep_url}]
                    }),
                );
            }

            Self::json_response_status(404, url, json!({}))
        }));

        Self {
            transport,
            audio_bytes_by_url,
            peak_audio_streams,
        }
    }

    fn json_response(url: &str, val: serde_json::Value) -> Result<TransportResponse, AppError> {
        Self::json_response_status(200, url, val)
    }

    fn json_response_status(
        status: u16,
        url: &str,
        val: serde_json::Value,
    ) -> Result<TransportResponse, AppError> {
        let mut headers = BTreeMap::new();
        headers.insert(
            "Content-Type".to_string(),
            "application/json; charset=utf-8".to_string(),
        );
        Ok(TransportResponse::from_bytes(
            status,
            url,
            headers,
            serde_json::to_vec(&val).unwrap(),
        ))
    }

    fn audio_response(
        req: &TransportRequest,
        base_url: &str,
        payload: &[u8],
        slow_delay: Duration,
        active: &AtomicUsize,
        peak: &AtomicUsize,
    ) -> TransportResponse {
        let ctype = if base_url.ends_with(".flac") {
            "audio/flac"
        } else if base_url.ends_with(".m4a") {
            "audio/mp4"
        } else {
            "audio/mpeg"
        };
        let mut headers = BTreeMap::new();
        headers.insert("Content-Type".to_string(), ctype.to_string());
        headers.insert("Content-Length".to_string(), payload.len().to_string());
        if req.method.as_str() == "HEAD" {
            return TransportResponse::from_bytes(200, base_url, headers, Vec::new());
        }
        if !slow_delay.is_zero() {
            let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(cur, Ordering::SeqCst);
            std::thread::sleep(slow_delay);
            active.fetch_sub(1, Ordering::SeqCst);
        }
        TransportResponse::from_bytes(200, base_url, headers, payload.to_vec())
    }

    fn recorded(&self) -> Vec<RecordedRequest> {
        self.transport.recorded_requests()
    }

    fn peak_streams(&self) -> usize {
        self.peak_audio_streams.load(Ordering::SeqCst)
    }
}

fn drain_events_until<F>(bus: &EventBus, mut predicate: F, timeout: Duration) -> Vec<AppEvent>
where
    F: FnMut(&[AppEvent]) -> bool,
{
    let mut events = Vec::new();
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let batch = bus.drain(100);
        if !batch.is_empty() {
            events.extend(batch);
            if predicate(&events) {
                return events;
            }
        } else {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    panic!(
        "Timed out waiting for event condition; collected {} events: {:?}",
        events.len(),
        events
    );
}

// ============================================================================
// Acceptance Tests
// ============================================================================

#[test]
fn test_multi_source_keyword_search_mainstream_sources_and_events() {
    let tmp = TempDir::new().unwrap();
    let router = MockTransportRouter::new(Duration::ZERO);
    let cfg = AppConfig {
        work_dir: tmp.path().join("outputs").to_string_lossy().into_owned(),
        default_threads: 4,
        max_retries: 1,
        auto_supplement_tags: false,
        ..Default::default()
    };
    let svc = ZusicAppService::builder()
        .config(cfg)
        .transport(Arc::clone(&router.transport) as Arc<dyn HttpTransport>)
        .build();

    let mainstream: Vec<String> = MAINSTREAM_FIVE_IDS.iter().map(|s| s.to_string()).collect();
    let search_id = svc
        .start_search(SearchRequest {
            keyword: "Test Song".to_string(),
            sources: mainstream.clone(),
            search_size_per_source: Some(1),
            ..Default::default()
        })
        .unwrap();

    let events = drain_events_until(
        svc.event_bus(),
        |evs| {
            evs.iter().any(|e| {
                matches!(e, AppEvent::SearchCompleted { search_id: sid, .. } if sid == &search_id)
            })
        },
        Duration::from_secs(8),
    );

    let started: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            AppEvent::SearchStarted {
                search_id: sid,
                sources,
                ..
            } if sid == &search_id => Some(sources.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(started.len(), 1);
    assert_eq!(started[0], mainstream);

    assert!(
        events.iter().any(|e| matches!(
            e,
            AppEvent::SearchProgress { search_id: sid, .. } if sid == &search_id
        )),
        "expected SearchProgress events"
    );

    let (results, errors, cancelled) = events
        .iter()
        .find_map(|e| match e {
            AppEvent::SearchCompleted {
                search_id: sid,
                results,
                errors,
                cancelled,
                ..
            } if sid == &search_id => Some((results.clone(), errors.clone(), *cancelled)),
            _ => None,
        })
        .unwrap();

    assert!(!cancelled);
    assert!(errors.is_empty(), "unexpected search errors: {errors:?}");

    let by_source: HashMap<String, SongInfo> = results
        .into_iter()
        .filter_map(|s| s.source.clone().map(|src| (src, s)))
        .collect();
    let expected_keys: HashSet<String> = mainstream.into_iter().collect();
    let actual_keys: HashSet<String> = by_source.keys().cloned().collect();
    assert_eq!(actual_keys, expected_keys);

    for (sid, song) in &by_source {
        assert!(
            song.with_valid_download_url(),
            "{sid} missing valid download URL"
        );
        assert!(song
            .song_name
            .as_deref()
            .is_some_and(|n| !n.is_empty() && n != "NULL"));
        assert!(song
            .singers
            .as_deref()
            .is_some_and(|n| !n.is_empty() && n != "NULL"));
        assert!(song
            .album
            .as_deref()
            .is_some_and(|n| !n.is_empty() && n != "NULL"));
        assert!(song.duration_s.is_some_and(|d| d > 0));
        assert!(song.duration.as_deref().is_some_and(|d| d != "-:-:-"));
        assert!(song.file_size_bytes.is_some_and(|b| b > 0));
        assert!(matches!(song.ext.as_deref(), Some("flac" | "mp3" | "m4a")));
        assert!(song.identifier.as_deref().is_some_and(|i| !i.is_empty()));
    }

    assert_eq!(
        by_source["NeteaseMusicClient"].lyric.as_deref(),
        Some("[00:01.00]NetEase Lyric Line")
    );
    assert_eq!(
        by_source["QQMusicClient"].lyric.as_deref(),
        Some("[00:01.00]QQ Lyric Line")
    );
    assert_eq!(
        by_source["KuwoMusicClient"].lyric.as_deref(),
        Some("[00:01.000]Kuwo Lyric")
    );

    svc.shutdown(true);
}

#[test]
fn test_playlist_url_parsing_all_platforms_and_variants() {
    let cases = [
        // NetEase: shortener redirect + fragment query
        (
            "https://163cn.tv/short123",
            "NeteaseMusicClient",
            "1001",
            "NetEase Hits",
            "10001",
        ),
        (
            "https://music.163.com/#/playlist?id=1001",
            "NeteaseMusicClient",
            "1001",
            "NetEase Hits",
            "10001",
        ),
        // QQ: shortener redirect + query variant
        (
            "https://c.y.qq.com/base/fcgi-bin/u?__=abc",
            "QQMusicClient",
            "2002",
            "QQ Playlist",
            "qq001",
        ),
        (
            "https://y.qq.com/n/yqq/playlist?id=2002",
            "QQMusicClient",
            "2002",
            "QQ Playlist",
            "qq001",
        ),
        // Kugou: path variant + query variant
        (
            "https://www.kugou.com/yy/special/single/3003.html",
            "KugouMusicClient",
            "3003",
            "Kugou Special",
            "KGHASH001",
        ),
        (
            "https://m.kugou.com/special/single/index.html?specialid=3003",
            "KugouMusicClient",
            "3003",
            "Kugou Special",
            "KGHASH001",
        ),
        // Kuwo: path variant + fragment/query variant
        (
            "https://www.kuwo.cn/playlist_detail/4004",
            "KuwoMusicClient",
            "4004",
            "Kuwo Playlist",
            "40001",
        ),
        (
            "https://m.kuwo.cn/#/playlist_detail?pid=4004",
            "KuwoMusicClient",
            "4004",
            "Kuwo Playlist",
            "40001",
        ),
        // Migu: path variant + fragment/query variant
        (
            "https://music.migu.cn/v3/music/playlist/5005",
            "MiguMusicClient",
            "5005",
            "Migu Playlist",
            "MG001",
        ),
        (
            "https://h5.nf.migu.cn/#/playlist?playlistId=5005",
            "MiguMusicClient",
            "5005",
            "Migu Playlist",
            "MG001",
        ),
        // Qianqian: path variant + query variant
        (
            "https://music.91q.com/tracklist/6006",
            "QianqianMusicClient",
            "6006",
            "Qianqian Playlist",
            "QQN001",
        ),
        (
            "https://music.91q.com/tracklist?id=6006",
            "QianqianMusicClient",
            "6006",
            "Qianqian Playlist",
            "QQN001",
        ),
    ];

    assert_eq!(cases.len(), 12);

    let tmp = TempDir::new().unwrap();
    let router = MockTransportRouter::new(Duration::ZERO);
    let cfg = AppConfig {
        work_dir: tmp.path().join("outputs").to_string_lossy().into_owned(),
        max_retries: 1,
        ..Default::default()
    };
    let svc = ZusicAppService::builder()
        .config(cfg)
        .transport(Arc::clone(&router.transport) as Arc<dyn HttpTransport>)
        .build();

    for (url, expected_source, expected_pid, expected_name, expected_track_id) in cases {
        let result = svc
            .parse_playlist(url, None, None)
            .unwrap_or_else(|e| panic!("parse_playlist failed for {url}: {e}"));
        assert_eq!(result.source, expected_source, "source mismatch for {url}");
        assert_eq!(result.playlist_id, expected_pid, "pid mismatch for {url}");
        assert_eq!(
            result.playlist_name, expected_name,
            "name mismatch for {url}"
        );
        assert_eq!(result.failed_count, 0, "failed_count != 0 for {url}");
        assert_eq!(result.tracks.len(), 1, "tracks.len() != 1 for {url}");
        assert_eq!(
            result.tracks[0].identifier.as_deref(),
            Some(expected_track_id),
            "track id mismatch for {url}"
        );
        assert!(
            result.tracks[0].with_valid_download_url(),
            "invalid download url for {url}"
        );
    }

    svc.shutdown(true);
}

#[test]
fn test_playlist_async_event_and_unsupported_url_error() {
    let tmp = TempDir::new().unwrap();
    let router = MockTransportRouter::new(Duration::ZERO);
    let cfg = AppConfig {
        work_dir: tmp.path().join("outputs").to_string_lossy().into_owned(),
        max_retries: 1,
        ..Default::default()
    };
    let svc = ZusicAppService::builder()
        .config(cfg)
        .transport(Arc::clone(&router.transport) as Arc<dyn HttpTransport>)
        .build();

    // 1. Valid async playlist parse emits PlaylistCompleted
    let op_ok = svc
        .start_playlist_parse("https://music.163.com/playlist?id=1001")
        .unwrap();
    let ok_events = drain_events_until(
        svc.event_bus(),
        |evs| {
            evs.iter().any(|e| {
                matches!(e, AppEvent::PlaylistCompleted { request_id, .. } if request_id == &op_ok)
            })
        },
        Duration::from_secs(5),
    );
    let (src, pid, track_count) = ok_events
        .iter()
        .find_map(|e| match e {
            AppEvent::PlaylistCompleted {
                request_id,
                source,
                playlist_id,
                tracks,
                ..
            } if request_id == &op_ok => Some((source.clone(), playlist_id.clone(), tracks.len())),
            _ => None,
        })
        .unwrap();
    assert_eq!(src, "NeteaseMusicClient");
    assert_eq!(pid, "1001");
    assert_eq!(track_count, 1);

    // 2. Unsupported URLs (bilibili, ximalaya, invalid/unknown) -> ErrorCode::UnsupportedUrl
    for unsupported in [
        "https://www.bilibili.com/video/BV1xx411c7mD",
        "https://www.ximalaya.com/album/12345",
        "https://unsupported.example.com/playlist/999",
    ] {
        let err = svc.parse_playlist(unsupported, None, None).unwrap_err();
        assert_eq!(
            err.code,
            ErrorCode::UnsupportedUrl,
            "expected UnsupportedUrl for {unsupported}, got {err}"
        );
    }

    // 3. Async unsupported URL emits PlaylistFailed with unsupported_url
    let op_bad = svc
        .start_playlist_parse("https://unsupported.example.com/playlist/999")
        .unwrap();
    let bad_events = drain_events_until(
        svc.event_bus(),
        |evs| {
            evs.iter().any(|e| {
                matches!(e, AppEvent::PlaylistFailed { request_id, .. } if request_id == &op_bad)
            })
        },
        Duration::from_secs(5),
    );
    let error_code = bad_events
        .iter()
        .find_map(|e| match e {
            AppEvent::PlaylistFailed {
                request_id,
                error_code,
                ..
            } if request_id == &op_bad => Some(error_code.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(error_code, ErrorCode::UnsupportedUrl.as_str());

    svc.shutdown(true);
}

#[test]
fn test_batch_and_multi_episode_download_with_config_overrides_and_concurrency() {
    let tmp = TempDir::new().unwrap();
    let router = MockTransportRouter::new(Duration::from_millis(80));
    let out_dir_1 = tmp.path().join("downloads_one");
    let config_file = tmp.path().join("cfg").join("config.json");

    let mut source_overrides = BTreeMap::new();
    source_overrides.insert(
        "NeteaseMusicClient".to_string(),
        SourceOverrideConfig {
            headers: BTreeMap::from([(
                "X-Source-Client".to_string(),
                "netease-custom".to_string(),
            )]),
            search_cookies: CookieInput::Map(BTreeMap::from([(
                "s_ck".to_string(),
                "search_val".to_string(),
            )])),
            parse_cookies: CookieInput::Map(BTreeMap::from([(
                "p_ck".to_string(),
                "parse_val".to_string(),
            )])),
            download_cookies: CookieInput::Raw("d_ck=dl_val; extra=1".to_string()),
            proxies: BTreeMap::from([("https".to_string(), "http://127.0.0.1:9999".to_string())]),
            ..Default::default()
        },
    );

    let cfg = AppConfig {
        work_dir: out_dir_1.to_string_lossy().into_owned(),
        organize_by_source_and_query: true,
        default_threads: 3,
        max_retries: 1,
        auto_supplement_tags: true,
        proxy: ProxyConfig {
            http: "http://127.0.0.1:8888".to_string(),
            https: "http://127.0.0.1:8888".to_string(),
            auto_set_proxies: false,
        },
        global_headers: BTreeMap::from([("X-Global-App".to_string(), "global-v1".to_string())]),
        global_cookies: CookieInput::Map(BTreeMap::from([(
            "global_ck".to_string(),
            "gval".to_string(),
        )])),
        source_overrides,
        ..Default::default()
    };

    let svc = ZusicAppService::builder()
        .config(cfg.clone())
        .config_path(config_file.clone())
        .transport(Arc::clone(&router.transport) as Arc<dyn HttpTransport>)
        .build();

    // 1. Search NetEase + Ximalaya (multi-episode)
    let search_id = svc
        .start_search(SearchRequest {
            keyword: "Story".to_string(),
            sources: vec![
                "NeteaseMusicClient".to_string(),
                "XimalayaMusicClient".to_string(),
            ],
            search_size_per_source: Some(1),
            ..Default::default()
        })
        .unwrap();

    let s_events = drain_events_until(
        svc.event_bus(),
        |evs| {
            evs.iter().any(|e| {
                matches!(e, AppEvent::SearchCompleted { search_id: sid, .. } if sid == &search_id)
            })
        },
        Duration::from_secs(8),
    );
    let results = s_events
        .iter()
        .find_map(|e| match e {
            AppEvent::SearchCompleted {
                search_id: sid,
                results,
                ..
            } if sid == &search_id => Some(results.clone()),
            _ => None,
        })
        .unwrap();

    let ne_songs: Vec<_> = results
        .iter()
        .filter(|s| s.source.as_deref() == Some("NeteaseMusicClient"))
        .cloned()
        .collect();
    let xm_albums: Vec<_> = results
        .iter()
        .filter(|s| {
            s.source.as_deref() == Some("XimalayaMusicClient")
                && s.episodes.as_ref().is_some_and(|eps| !eps.is_empty())
        })
        .cloned()
        .collect();
    assert_eq!(ne_songs.len(), 1);
    assert_eq!(xm_albums.len(), 1);
    assert_eq!(xm_albums[0].episodes.as_ref().unwrap().len(), 2);

    // 2. Batch enqueue (1 NetEase track + 1 multi-episode Ximalaya album -> 3 download tasks)
    let tasks = svc
        .enqueue_downloads(&[ne_songs[0].clone(), xm_albums[0].clone()], "Story")
        .unwrap();
    assert_eq!(tasks.len(), 3);
    let task_ids: HashSet<String> = tasks.iter().map(|t| t.task_id.clone()).collect();

    let dl_events = drain_events_until(
        svc.event_bus(),
        |evs| {
            let completed_ids: HashSet<String> = evs
                .iter()
                .filter_map(|e| match e {
                    AppEvent::DownloadStateChanged {
                        task_id,
                        status: TaskStatus::Completed,
                        ..
                    } => Some(task_id.clone()),
                    _ => None,
                })
                .collect();
            task_ids.iter().all(|id| completed_ids.contains(id))
        },
        Duration::from_secs(10),
    );
    assert!(!dl_events.is_empty());
    assert!(
        router.peak_streams() >= 2,
        "Expected concurrent downloads with default_threads=3, got peak {}",
        router.peak_streams()
    );

    let completed_tasks: Vec<_> = task_ids
        .iter()
        .map(|tid| svc.get_download_task(tid).unwrap())
        .collect();
    for task in &completed_tasks {
        assert_eq!(task.status, TaskStatus::Completed);
        let out_path = Path::new(task.output_path.as_ref().unwrap());
        assert!(out_path.exists());
        assert!(fs::metadata(out_path).unwrap().len() > 0);
        assert!(out_path.starts_with(&out_dir_1));
        assert!(
            !out_path
                .with_extension(format!(
                    "{}.part",
                    out_path.extension().unwrap_or_default().to_string_lossy()
                ))
                .exists(),
            "leftover .part file found for {}",
            out_path.display()
        );
    }

    let ne_task = completed_tasks
        .iter()
        .find(|t| t.song_info.source.as_deref() == Some("NeteaseMusicClient"))
        .unwrap();
    let ne_out = Path::new(ne_task.output_path.as_ref().unwrap());
    assert_eq!(
        fs::read(ne_out).unwrap(),
        router.audio_bytes_by_url["https://cdn.example.com/netease_track.flac"]
    );
    assert!(ne_out.with_extension("lrc").exists());

    let xm_tasks: Vec<_> = completed_tasks
        .iter()
        .filter(|t| t.song_info.source.as_deref() == Some("XimalayaMusicClient"))
        .collect();
    assert_eq!(xm_tasks.len(), 2);
    for xt in xm_tasks {
        let out_path = Path::new(xt.output_path.as_ref().unwrap());
        assert!(
            out_path
                .components()
                .any(|c| c.as_os_str() == "Story Album - Storyteller"),
            "Expected parent folder 'Story Album - Storyteller' in {}",
            out_path.display()
        );
    }

    // Verify outbound HTTP requests received global & source-specific overrides by phase
    let recorded = router.recorded();
    let ne_search_reqs: Vec<_> = recorded
        .iter()
        .filter(|r| {
            r.url
                .starts_with("https://music.163.com/api/cloudsearch/pc")
        })
        .collect();
    assert!(!ne_search_reqs.is_empty());
    assert_eq!(
        ne_search_reqs[0]
            .headers
            .get("X-Global-App")
            .map(String::as_str),
        Some("global-v1")
    );
    assert_eq!(
        ne_search_reqs[0]
            .headers
            .get("X-Source-Client")
            .map(String::as_str),
        Some("netease-custom")
    );
    assert_eq!(
        ne_search_reqs[0]
            .cookies
            .get("global_ck")
            .map(String::as_str),
        Some("gval")
    );
    assert_eq!(
        ne_search_reqs[0].cookies.get("s_ck").map(String::as_str),
        Some("search_val")
    );
    assert_eq!(
        ne_search_reqs[0].proxies.get("https").map(String::as_str),
        Some("http://127.0.0.1:9999")
    );

    let ne_parse_reqs: Vec<_> = recorded
        .iter()
        .filter(|r| r.url.starts_with("https://interface3.music.163.com/eapi/"))
        .collect();
    assert!(!ne_parse_reqs.is_empty());
    assert_eq!(
        ne_parse_reqs[0].cookies.get("p_ck").map(String::as_str),
        Some("parse_val")
    );

    let ne_dl_reqs: Vec<_> = recorded
        .iter()
        .filter(|r| r.method == "GET" && r.url == "https://cdn.example.com/netease_track.flac")
        .collect();
    assert!(!ne_dl_reqs.is_empty());
    assert_eq!(
        ne_dl_reqs[0].cookies.get("d_ck").map(String::as_str),
        Some("dl_val")
    );
    assert_eq!(
        ne_dl_reqs[0].cookies.get("extra").map(String::as_str),
        Some("1")
    );
    assert_eq!(
        ne_dl_reqs[0].proxies.get("https").map(String::as_str),
        Some("http://127.0.0.1:9999")
    );

    // 3. Live update_config propagates to subsequent downloads and persists config.json
    let out_dir_2 = tmp.path().join("downloads_two");
    let mut new_cfg = cfg;
    new_cfg.work_dir = out_dir_2.to_string_lossy().into_owned();
    new_cfg.organize_by_source_and_query = false;
    svc.update_config(new_cfg, true).unwrap();
    assert!(config_file.exists());
    assert_eq!(
        AppConfig::load(Some(&config_file)).work_dir,
        out_dir_2.to_string_lossy()
    );

    let tasks_2 = svc.enqueue_downloads(&[ne_songs[0].clone()], "").unwrap();
    let t2_id = tasks_2[0].task_id.clone();
    drain_events_until(
        svc.event_bus(),
        |evs| {
            evs.iter().any(|e| {
                matches!(
                    e,
                    AppEvent::DownloadStateChanged {
                        task_id,
                        status: TaskStatus::Completed,
                        ..
                    } if task_id == &t2_id
                )
            })
        },
        Duration::from_secs(8),
    );
    let t2 = svc.get_download_task(&t2_id).unwrap();
    assert_eq!(
        Path::new(t2.output_path.as_ref().unwrap())
            .parent()
            .unwrap(),
        out_dir_2.as_path()
    );

    svc.shutdown(true);
}

#[test]
fn test_download_atomic_part_cleanup_on_failure() {
    let tmp = TempDir::new().unwrap();
    let out_dir = tmp.path().join("atomic_out");
    let transport = Arc::new(MockTransport::new(|req| {
        if req.url.contains("partial-fail.mp3") {
            return Ok(TransportResponse::from_bytes(
                500,
                &req.url,
                BTreeMap::new(),
                b"server error".to_vec(),
            ));
        }
        Ok(TransportResponse::from_bytes(
            404,
            &req.url,
            BTreeMap::new(),
            Vec::new(),
        ))
    }));
    let cfg = AppConfig {
        work_dir: out_dir.to_string_lossy().into_owned(),
        organize_by_source_and_query: false,
        max_retries: 1,
        auto_supplement_tags: false,
        ..Default::default()
    };
    let svc = ZusicAppService::builder()
        .config(cfg)
        .transport(transport)
        .build();

    let song = SongInfo {
        source: Some("NeteaseMusicClient".to_string()),
        song_name: Some("Broken Track".to_string()),
        singers: Some("Artist".to_string()),
        ext: Some("mp3".to_string()),
        identifier: Some("err-1".to_string()),
        download_url: Some("https://cdn.example.com/partial-fail.mp3".to_string()),
        download_url_status: Some(AudioProbeResult {
            ok: true,
            ..Default::default()
        }),
        ..Default::default()
    };

    let tasks = svc.enqueue_downloads(&[song], "").unwrap();
    let tid = tasks[0].task_id.clone();
    drain_events_until(
        svc.event_bus(),
        |evs| {
            evs.iter().any(|e| {
                matches!(
                    e,
                    AppEvent::DownloadStateChanged {
                        task_id,
                        status: TaskStatus::Failed,
                        ..
                    } if task_id == &tid
                )
            })
        },
        Duration::from_secs(5),
    );

    let failed_task = svc.get_download_task(&tid).unwrap();
    assert_eq!(failed_task.status, TaskStatus::Failed);
    if out_dir.exists() {
        for entry in fs::read_dir(&out_dir).unwrap() {
            let p = entry.unwrap().path();
            assert!(
                !p.to_string_lossy().ends_with(".part"),
                "found leftover .part file: {}",
                p.display()
            );
        }
    }

    svc.shutdown(true);
}

#[test]
fn test_extensibility_register_custom_source_adapter_and_execute_via_service() {
    struct CustomMockAdapter {
        meta: SourceMetadata,
    }

    impl CustomMockAdapter {
        fn new() -> Self {
            let mut meta = SourceMetadata::new("CustomMockSource", "Custom Mock Source");
            meta.supports_search = true;
            meta.supports_playlist = true;
            meta.supports_episodes = false;
            meta.default_search_size = 2;
            meta.default_threads = 1;
            Self { meta }
        }
    }

    #[async_trait]
    impl SourceAdapter for CustomMockAdapter {
        fn metadata(&self) -> &SourceMetadata {
            &self.meta
        }

        async fn search(
            &self,
            ctx: &AdapterContext,
            keyword: &str,
            opts: SearchOptions,
            cancel: CancellationToken,
            on_progress: Option<ProgressCallback>,
        ) -> Result<Vec<SongInfo>, AppError> {
            if let Some(ref cb) = on_progress {
                cb(&self.meta.source_id, 0, 1);
            }
            let url = format!("https://custom.music.example/api/search?q={keyword}");
            let resp = ctx
                .http_client
                .get(
                    &url,
                    zusic_net::HttpRequestOptions {
                        source_id: Some(self.meta.source_id.clone()),
                        phase: RequestPhase::Search,
                        ..Default::default()
                    },
                    cancel.clone(),
                )
                .await?;
            let data = resp.json().await?;
            let items = data["items"].as_array().cloned().unwrap_or_default();
            let mut out = Vec::new();
            for item in items.into_iter().take(opts.limit.unwrap_or(5)) {
                let dl_url = item["url"].as_str().unwrap();
                let probe = ctx
                    .audio_probe
                    .probe(
                        dl_url,
                        Some(&self.meta.source_id),
                        RequestPhase::Parse,
                        None,
                        None,
                        None,
                        cancel.clone(),
                    )
                    .await?;
                out.push(SongInfo {
                    source: Some(self.meta.source_id.clone()),
                    song_name: item["title"].as_str().map(str::to_string),
                    singers: item["artist"].as_str().map(str::to_string),
                    album: item["album"].as_str().map(str::to_string),
                    ext: Some(probe.ext.clone()),
                    file_size_bytes: Some(probe.file_size_bytes),
                    file_size: Some(probe.file_size.clone()),
                    duration_s: item["duration_s"].as_u64(),
                    duration: Some("00:03:00".to_string()),
                    identifier: item["id"].as_str().map(str::to_string),
                    download_url: Some(probe.download_url.clone()),
                    download_url_status: Some(probe),
                    ..Default::default()
                });
            }
            if let Some(ref cb) = on_progress {
                cb(&self.meta.source_id, 1, 1);
            }
            Ok(out)
        }

        fn can_handle_playlist(&self, playlist_url: &str) -> bool {
            playlist_url.starts_with("https://custom.music.example/playlist/")
        }

        async fn parse_playlist(
            &self,
            ctx: &AdapterContext,
            playlist_url: &str,
            _opts: RequestOverrides,
            cancel: CancellationToken,
            on_progress: Option<ProgressCallback>,
        ) -> Result<PlaylistResult, AppError> {
            let pid = playlist_url
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .unwrap_or("0")
                .to_string();
            let tracks = self
                .search(
                    ctx,
                    &pid,
                    SearchOptions {
                        limit: Some(5),
                        ..Default::default()
                    },
                    cancel,
                    on_progress,
                )
                .await?;
            Ok(PlaylistResult {
                source: self.meta.source_id.clone(),
                playlist_id: pid.clone(),
                playlist_name: format!("Custom-{pid}"),
                playlist_url: playlist_url.to_string(),
                tracks,
                failed_count: 0,
                warnings: Vec::new(),
            })
        }
    }

    let tmp = TempDir::new().unwrap();
    let custom_audio = {
        let mut v = b"ID3".to_vec();
        v.extend(vec![0x09; 1024]);
        v
    };
    let custom_audio_clone = custom_audio.clone();

    let transport = Arc::new(MockTransport::new(move |req: &TransportRequest| {
        if req
            .url
            .starts_with("https://custom.music.example/api/search")
        {
            let mut headers = BTreeMap::new();
            headers.insert("Content-Type".to_string(), "application/json".to_string());
            return Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                headers,
                serde_json::to_vec(&json!({
                    "items": [{
                        "id": "cm-1",
                        "title": "Plugin Track",
                        "artist": "Plugin Artist",
                        "album": "Plugin Album",
                        "duration_s": 180,
                        "url": "https://cdn.example.com/custom_plugin.mp3"
                    }]
                }))
                .unwrap(),
            ));
        }
        if req.url == "https://cdn.example.com/custom_plugin.mp3" {
            let mut headers = BTreeMap::new();
            headers.insert("Content-Type".to_string(), "audio/mpeg".to_string());
            headers.insert(
                "Content-Length".to_string(),
                custom_audio_clone.len().to_string(),
            );
            let body = if req.method.as_str() == "HEAD" {
                Vec::new()
            } else {
                custom_audio_clone.clone()
            };
            return Ok(TransportResponse::from_bytes(200, &req.url, headers, body));
        }
        Ok(TransportResponse::from_bytes(
            404,
            &req.url,
            BTreeMap::new(),
            Vec::new(),
        ))
    }));

    let cfg = AppConfig {
        work_dir: tmp.path().join("outputs").to_string_lossy().into_owned(),
        max_retries: 1,
        auto_supplement_tags: false,
        ..Default::default()
    };
    let registry = Arc::new(SourceRegistry::new(true));
    let svc = ZusicAppService::builder()
        .config(cfg)
        .transport(transport)
        .registry(registry)
        .build();

    let adapter = CustomMockAdapter::new();
    let meta = adapter.metadata().clone();
    svc.register_adapter_fn(meta, || Arc::new(CustomMockAdapter::new()))
        .unwrap();

    // 1. Search via custom adapter
    let search_id = svc
        .start_search(SearchRequest {
            keyword: "plugin".to_string(),
            sources: vec!["CustomMockSource".to_string()],
            ..Default::default()
        })
        .unwrap();
    let events = drain_events_until(
        svc.event_bus(),
        |evs| {
            evs.iter().any(|e| {
                matches!(e, AppEvent::SearchCompleted { search_id: sid, .. } if sid == &search_id)
            })
        },
        Duration::from_secs(5),
    );
    let results = events
        .iter()
        .find_map(|e| match e {
            AppEvent::SearchCompleted {
                search_id: sid,
                results,
                ..
            } if sid == &search_id => Some(results.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].source.as_deref(), Some("CustomMockSource"));
    assert_eq!(results[0].song_name.as_deref(), Some("Plugin Track"));

    // 2. Parse playlist via custom adapter
    let pl = svc
        .parse_playlist("https://custom.music.example/playlist/777", None, None)
        .unwrap();
    assert_eq!(pl.source, "CustomMockSource");
    assert_eq!(pl.playlist_id, "777");
    assert_eq!(pl.playlist_name, "Custom-777");
    assert_eq!(pl.tracks.len(), 1);
    assert!(pl.tracks[0].with_valid_download_url());

    // 3. Download track returned by custom adapter
    let tasks = svc.enqueue_downloads(&pl.tracks, "plugin").unwrap();
    assert_eq!(tasks.len(), 1);
    let tid = tasks[0].task_id.clone();
    drain_events_until(
        svc.event_bus(),
        |evs| {
            evs.iter().any(|e| {
                matches!(
                    e,
                    AppEvent::DownloadStateChanged {
                        task_id,
                        status: TaskStatus::Completed,
                        ..
                    } if task_id == &tid
                )
            })
        },
        Duration::from_secs(5),
    );
    let done = svc.get_download_task(&tid).unwrap();
    assert_eq!(
        fs::read(done.output_path.as_ref().unwrap()).unwrap(),
        custom_audio
    );

    svc.shutdown(true);
}

#[test]
fn test_incremental_search_source_completed_and_per_source_timeout_isolation() {
    struct TimingAdapter {
        meta: SourceMetadata,
        delay: Duration,
        songs: Vec<SongInfo>,
    }

    #[async_trait]
    impl SourceAdapter for TimingAdapter {
        fn metadata(&self) -> &SourceMetadata {
            &self.meta
        }

        async fn search(
            &self,
            _ctx: &AdapterContext,
            _keyword: &str,
            _opts: SearchOptions,
            cancel: CancellationToken,
            on_progress: Option<ProgressCallback>,
        ) -> Result<Vec<SongInfo>, AppError> {
            if let Some(ref cb) = on_progress {
                cb(&self.meta.source_id, 0, 1);
            }
            if !self.delay.is_zero() {
                tokio::select! {
                    _ = cancel.cancelled() => {
                        return Err(AppError::cancelled("Cancelled", Some(&self.meta.source_id)));
                    }
                    _ = tokio::time::sleep(self.delay) => {}
                }
            }
            if let Some(ref cb) = on_progress {
                cb(&self.meta.source_id, 1, 1);
            }
            Ok(self.songs.clone())
        }
    }

    let tmp = TempDir::new().unwrap();
    let cfg = AppConfig {
        work_dir: tmp.path().join("out").to_string_lossy().into_owned(),
        source_search_timeout_s: 2.0,
        enabled_sources: vec!["FastSource".to_string(), "SlowSource".to_string()],
        ..Default::default()
    };

    let registry = Arc::new(SourceRegistry::new(false));
    let fast_songs = vec![
        SongInfo {
            source: Some("FastSource".to_string()),
            song_name: Some("Fast Track 1".to_string()),
            singers: Some("Fast Artist".to_string()),
            ext: Some("mp3".to_string()),
            identifier: Some("f1".to_string()),
            download_url: Some("https://cdn.test/f1.mp3".to_string()),
            download_url_status: Some(AudioProbeResult {
                ok: true,
                ..Default::default()
            }),
            ..Default::default()
        },
        SongInfo {
            source: Some("FastSource".to_string()),
            song_name: Some("Fast Track 2".to_string()),
            singers: Some("Fast Artist".to_string()),
            ext: Some("mp3".to_string()),
            identifier: Some("f2".to_string()),
            download_url: Some("https://cdn.test/f2.mp3".to_string()),
            download_url_status: Some(AudioProbeResult {
                ok: true,
                ..Default::default()
            }),
            ..Default::default()
        },
    ];
    let fast_songs_c = fast_songs.clone();
    registry
        .register(zusic_app::make_factory(
            SourceMetadata::new("FastSource", "Fast"),
            move || {
                Arc::new(TimingAdapter {
                    meta: SourceMetadata::new("FastSource", "Fast"),
                    delay: Duration::from_millis(20),
                    songs: fast_songs_c.clone(),
                })
            },
        ))
        .unwrap();
    registry
        .register(zusic_app::make_factory(
            SourceMetadata::new("SlowSource", "Slow"),
            || {
                Arc::new(TimingAdapter {
                    meta: SourceMetadata::new("SlowSource", "Slow"),
                    delay: Duration::from_secs(12),
                    songs: Vec::new(),
                })
            },
        ))
        .unwrap();

    let svc = ZusicAppService::builder()
        .config(cfg)
        .registry(registry)
        .build();

    let start = Instant::now();
    let op_id = svc
        .start_search(SearchRequest {
            keyword: "timing".to_string(),
            sources: vec!["FastSource".to_string(), "SlowSource".to_string()],
            ..Default::default()
        })
        .unwrap();

    // FastSource must emit SearchSourceCompleted immediately (< 1.5s) while SlowSource is still running!
    let early_events = drain_events_until(
        svc.event_bus(),
        |evs| {
            evs.iter().any(|e| {
                matches!(
                    e,
                    AppEvent::SearchSourceCompleted {
                        search_id,
                        source,
                        timed_out: false,
                        ..
                    } if search_id == &op_id && source == "FastSource"
                )
            })
        },
        Duration::from_millis(1500),
    );
    assert!(
        start.elapsed() < Duration::from_millis(1500),
        "FastSource SearchSourceCompleted must arrive before SlowSource timeout"
    );
    let fast_ev = early_events.iter().find_map(|e| match e {
        AppEvent::SearchSourceCompleted {
            search_id,
            source,
            results,
            error,
            timed_out,
            ..
        } if search_id == &op_id && source == "FastSource" => {
            Some((results.len(), error.clone(), *timed_out))
        }
        _ => None,
    });
    assert_eq!(fast_ev, Some((2, None, false)));

    // Wait for SlowSource to hit 2s timeout and SearchCompleted to arrive (< 4.5s, well under 12s)
    let rest_events = drain_events_until(
        svc.event_bus(),
        |evs| {
            evs.iter().any(
                |e| matches!(e, AppEvent::SearchCompleted { search_id, .. } if search_id == &op_id),
            )
        },
        Duration::from_secs(5),
    );
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "Per-source timeout must isolate SlowSource around 2s"
    );

    let all_events: Vec<AppEvent> = early_events.into_iter().chain(rest_events).collect();
    let slow_timed_out = all_events.iter().any(|e| {
        matches!(
            e,
            AppEvent::SearchSourceCompleted {
                search_id,
                source,
                timed_out: true,
                error: Some(_),
                ..
            } if search_id == &op_id && source == "SlowSource"
        )
    });
    assert!(
        slow_timed_out,
        "SlowSource must emit SearchSourceCompleted with timed_out=true"
    );

    let completed = all_events
        .iter()
        .find_map(|e| match e {
            AppEvent::SearchCompleted {
                search_id,
                results,
                errors,
                cancelled,
                ..
            } if search_id == &op_id => Some((results.len(), errors.clone(), *cancelled)),
            _ => None,
        })
        .unwrap();
    assert_eq!(completed.0, 2);
    assert!(completed.1.contains_key("SlowSource"));
    assert!(!completed.2);

    svc.shutdown(true);
}

#[test]
fn test_env_check_progress_and_initial_playlist_progress_events() {
    struct PlaylistStubAdapter {
        meta: SourceMetadata,
    }

    #[async_trait]
    impl SourceAdapter for PlaylistStubAdapter {
        fn metadata(&self) -> &SourceMetadata {
            &self.meta
        }

        async fn search(
            &self,
            _ctx: &AdapterContext,
            _keyword: &str,
            _opts: SearchOptions,
            _cancel: CancellationToken,
            _on_progress: Option<ProgressCallback>,
        ) -> Result<Vec<SongInfo>, AppError> {
            Ok(Vec::new())
        }

        fn can_handle_playlist(&self, playlist_url: &str) -> bool {
            playlist_url.contains("progress-playlist.test")
        }

        async fn parse_playlist(
            &self,
            _ctx: &AdapterContext,
            playlist_url: &str,
            _opts: RequestOverrides,
            _cancel: CancellationToken,
            on_progress: Option<ProgressCallback>,
        ) -> Result<PlaylistResult, AppError> {
            if let Some(ref cb) = on_progress {
                cb(&self.meta.source_id, 1, 1);
            }
            Ok(PlaylistResult {
                source: self.meta.source_id.clone(),
                playlist_id: "p1".to_string(),
                playlist_name: "Progress Playlist".to_string(),
                playlist_url: playlist_url.to_string(),
                tracks: Vec::new(),
                failed_count: 0,
                warnings: Vec::new(),
            })
        }
    }

    let tmp = TempDir::new().unwrap();
    let tools_dir = tmp.path().join("tools");
    let work_dir = tmp.path().join("out");
    fs::create_dir_all(&work_dir).unwrap();

    let registry = Arc::new(SourceRegistry::new(false));
    let mut meta = SourceMetadata::new("PlStub", "Playlist Stub");
    meta.supports_playlist = true;
    registry
        .register(zusic_app::make_factory(meta.clone(), move || {
            Arc::new(PlaylistStubAdapter { meta: meta.clone() })
        }))
        .unwrap();

    let svc = ZusicAppService::builder()
        .config(AppConfig {
            work_dir: work_dir.to_string_lossy().into_owned(),
            ..Default::default()
        })
        .registry(registry)
        .tools_dir(tools_dir)
        .env_search_exe_dir(false)
        .env_search_system_path(false)
        .env_verify_exec(false)
        .build();

    // 1. EnvCheckProgress events before EnvCheckCompleted
    svc.start_environment_check().unwrap();
    let env_events = drain_events_until(
        svc.event_bus(),
        |evs| {
            evs.iter()
                .any(|e| matches!(e, AppEvent::EnvCheckCompleted { .. }))
        },
        Duration::from_secs(5),
    );
    let progress_steps: Vec<(usize, usize)> = env_events
        .iter()
        .filter_map(|e| match e {
            AppEvent::EnvCheckProgress {
                completed, total, ..
            } => Some((*completed, *total)),
            _ => None,
        })
        .collect();
    assert!(
        progress_steps.len() >= 2,
        "Expected >= 2 EnvCheckProgress events, got {:?}",
        progress_steps
    );
    assert!(progress_steps.last().is_some_and(|(c, t)| *t > 0 && c == t));

    // 2. Initial PlaylistProgress(0, 0) emitted before adapter completion
    let req_id = svc
        .start_playlist_parse("https://progress-playlist.test/list/1")
        .unwrap();
    let pl_events = drain_events_until(
        svc.event_bus(),
        |evs| {
            evs.iter().any(|e| {
                matches!(e, AppEvent::PlaylistCompleted { request_id, .. } if request_id == &req_id)
            })
        },
        Duration::from_secs(5),
    );
    let has_initial_progress = pl_events.iter().any(|e| {
        matches!(
            e,
            AppEvent::PlaylistProgress {
                request_id,
                completed: 0,
                total: 0,
                ..
            } if request_id == &req_id
        )
    });
    assert!(
        has_initial_progress,
        "Expected initial PlaylistProgress(0, 0) event"
    );

    svc.shutdown(true);
}
