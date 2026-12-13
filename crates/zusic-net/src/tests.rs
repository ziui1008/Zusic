use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use tokio_util::sync::CancellationToken;

use zusic_core::{
    AppConfig, AppError, CookieInput, ErrorCode, ProxyConfig, RequestOverrides, RequestPhase,
    SourceOverrideConfig,
};

use crate::*;

#[test]
fn test_cookies_conversion_and_golden() {
    assert!(cookies2dict(None).is_empty());
    assert!(cookies2dict(Some(&CookieInput::Raw(String::new()))).is_empty());
    assert_eq!(
        cookies2dict(Some(&CookieInput::Raw("MUSIC_U=abc==; csrf=123".into()))),
        BTreeMap::from([
            ("MUSIC_U".into(), "abc==".into()),
            ("csrf".into(), "123".into()),
        ])
    );
    assert_eq!(
        cookies2dict(Some(&CookieInput::Raw(r#"{"MUSIC_U": "xyz"}"#.into()))),
        BTreeMap::from([("MUSIC_U".into(), "xyz".into())])
    );

    assert_eq!(cookies2string(None).unwrap(), "");
    assert_eq!(
        cookies2string(Some(&CookieInput::Raw("a=1; b=2".into()))).unwrap(),
        "a=1; b=2"
    );
    assert_eq!(
        cookies2string(Some(&CookieInput::Raw(r#"{"a": "1"}"#.into()))).unwrap(),
        "a=1"
    );
    let s = cookies2string(Some(&CookieInput::Map(BTreeMap::from([
        ("MUSIC_U".into(), "abc".into()),
        ("csrf".into(), "123".into()),
    ]))))
    .unwrap();
    assert!(s.contains("MUSIC_U=abc") && s.contains("csrf=123"));

    // Golden vector assertions for cookies
    let golden = load_golden_json();
    for case in golden["cookies"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let input = case["input"].as_str().unwrap();
        let expected_dict: BTreeMap<String, String> = case["expected_dict"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
            .collect();
        let got_dict = cookies2dict(Some(&CookieInput::Raw(input.to_string())));
        assert_eq!(got_dict, expected_dict, "cookies2dict mismatch for {name}");

        let ordered_pairs: Vec<(String, String)> = case["expected_dict"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
            .collect();
        let got_str = cookies_pairs_to_string(&ordered_pairs);
        assert_eq!(
            got_str,
            case["expected_string_from_dict"].as_str().unwrap(),
            "cookies2string mismatch for {name}"
        );
    }
}

#[test]
fn test_hosts_matching_and_golden() {
    assert_eq!(
        obtain_hostname("https://music.163.com/#/playlist?id=123").as_deref(),
        Some("music.163.com")
    );
    assert_eq!(
        obtain_hostname("y.qq.com/n/ryqq/playlist/999").as_deref(),
        Some("y.qq.com")
    );
    assert_eq!(obtain_hostname(""), None);

    assert!(host_matches_suffix(
        Some("music.163.com"),
        NETEASE_MUSIC_HOSTS
    ));
    assert!(host_matches_suffix(Some("sub.y.qq.com"), QQ_MUSIC_HOSTS));
    assert!(host_matches_suffix(
        Some("www.kugou.com"),
        KUGOU_MUSIC_HOSTS
    ));
    assert!(host_matches_suffix(Some("m.kuwo.cn"), KUWO_MUSIC_HOSTS));
    assert!(host_matches_suffix(Some("music.migu.cn"), MIGU_MUSIC_HOSTS));
    assert!(host_matches_suffix(
        Some("music.91q.com"),
        QIANQIAN_MUSIC_HOSTS
    ));
    assert!(host_matches_suffix(
        Some("www.bilibili.com"),
        BILIBILI_HOSTS
    ));
    assert!(host_matches_suffix(
        Some("www.ximalaya.com"),
        XIMALAYA_HOSTS
    ));
    assert!(!host_matches_suffix(
        Some("evil-music.163.com.attacker.example"),
        NETEASE_MUSIC_HOSTS
    ));

    let golden = load_golden_json();
    for case in golden["hosts"].as_array().unwrap() {
        let url = case["url"].as_str().unwrap();
        let host = obtain_hostname(url);
        assert_eq!(
            host.as_deref(),
            Some(case["expected_host"].as_str().unwrap())
        );
        if let Some(m) = case["matches_netease"].as_bool() {
            assert_eq!(host_matches_suffix(host.as_deref(), NETEASE_MUSIC_HOSTS), m);
        }
        if let Some(m) = case["matches_qq"].as_bool() {
            assert_eq!(host_matches_suffix(host.as_deref(), QQ_MUSIC_HOSTS), m);
        }
        if let Some(m) = case["matches_migu"].as_bool() {
            assert_eq!(host_matches_suffix(host.as_deref(), MIGU_MUSIC_HOSTS), m);
        }
    }
}

#[tokio::test]
async fn test_http_client_concurrent_isolated_requests_and_owned_options() {
    let transport = Arc::new(MockTransport::new(|req| {
        Ok(TransportResponse::from_bytes(
            200,
            req.url.clone(),
            BTreeMap::new(),
            br#"{"ok":true}"#.to_vec(),
        ))
    }));

    let mut source_overrides = BTreeMap::new();
    source_overrides.insert(
        "NeteaseMusicClient".to_string(),
        SourceOverrideConfig {
            search_cookies: CookieInput::Map(BTreeMap::from([("MUSIC_U".into(), "u1".into())])),
            headers: BTreeMap::from([("Referer".into(), "https://music.163.com/".into())]),
            ..Default::default()
        },
    );

    let cfg = AppConfig {
        maintain_session: true,
        global_headers: BTreeMap::from([("X-Global".into(), "g".into())]),
        proxy: ProxyConfig {
            http: "http://127.0.0.1:7890".into(),
            ..Default::default()
        },
        source_overrides,
        ..Default::default()
    };

    let client = Arc::new(HttpClient::with_transport(cfg, transport.clone()));
    let mut joins = Vec::new();
    for idx in 0..12 {
        let c = Arc::clone(&client);
        joins.push(tokio::spawn(async move {
            let opts = HttpRequestOptions {
                source_id: Some("NeteaseMusicClient".into()),
                phase: RequestPhase::Search,
                request_overrides: Some(RequestOverrides {
                    headers: BTreeMap::from([("X-Idx".into(), idx.to_string())]),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let resp = c
                .get(
                    &format!("https://example.com/{idx}"),
                    opts,
                    CancellationToken::new(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status_code, 200);
        }));
    }
    for j in joins {
        j.await.unwrap();
    }

    let recorded = transport.recorded_requests();
    assert_eq!(recorded.len(), 12);
    for r in &recorded {
        assert_eq!(r.headers.get("X-Global").map(String::as_str), Some("g"));
        assert_eq!(
            r.headers.get("Referer").map(String::as_str),
            Some("https://music.163.com/")
        );
        assert_eq!(r.cookies.get("MUSIC_U").map(String::as_str), Some("u1"));
    }
    // Original config untouched
    assert!(!client.config().global_headers.contains_key("X-Mutated"));
}

#[tokio::test]
async fn test_http_client_no_set_cookie_bleed_and_partition_cleanup() {
    // Real local TCP HTTP server exercising ReqwestTransport end-to-end
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    type SeenRequestLog = Arc<Mutex<Vec<(String, Option<String>)>>>;
    let seen_requests: SeenRequestLog = Arc::new(Mutex::new(Vec::new()));
    let stop_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));

    let seen_clone = Arc::clone(&seen_requests);
    let stop_clone = Arc::clone(&stop_flag);
    let srv = thread::spawn(move || {
        listener.set_nonblocking(true).ok();
        while !stop_clone.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut first_line = String::new();
                    if reader.read_line(&mut first_line).is_err() {
                        continue;
                    }
                    let path = first_line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                        .to_string();
                    let mut cookie_hdr: Option<String> = None;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            break;
                        }
                        let trimmed = line.trim_end_matches(['\r', '\n']);
                        if trimmed.is_empty() {
                            break;
                        }
                        if let Some((k, v)) = trimmed.split_once(':') {
                            if k.eq_ignore_ascii_case("cookie") {
                                cookie_hdr = Some(v.trim().to_string());
                            }
                        }
                    }
                    seen_clone.lock().unwrap().push((path.clone(), cookie_hdr));
                    let set_cookie = if path == "/set_a" {
                        "Set-Cookie: sid=from_source_a; Path=/\r\n"
                    } else {
                        ""
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n{set_cookie}Connection: close\r\n\r\nok"
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    let base_url = format!("http://{addr}");

    // 1) maintain_session = false: zero Set-Cookie persistence or bleed
    let client_stateless = HttpClient::new(AppConfig {
        maintain_session: false,
        ..Default::default()
    });
    for (path, src) in [
        ("/set_a", "SourceA"),
        ("/next_a", "SourceA"),
        ("/next_b", "SourceB"),
    ] {
        let opts = HttpRequestOptions {
            source_id: Some(src.into()),
            ..Default::default()
        };
        let resp = client_stateless
            .get(&format!("{base_url}{path}"), opts, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(resp.status_code, 200);
    }
    client_stateless.close();

    assert_eq!(
        *seen_requests.lock().unwrap(),
        vec![
            ("/set_a".to_string(), None),
            ("/next_a".to_string(), None),
            ("/next_b".to_string(), None),
        ]
    );

    // 2) maintain_session = true: SourceA keeps its cookie jar, SourceB has zero bleed
    seen_requests.lock().unwrap().clear();
    let client_stateful = HttpClient::new(AppConfig {
        maintain_session: true,
        ..Default::default()
    });
    for (path, src) in [
        ("/set_a", "SourceA"),
        ("/next_a", "SourceA"),
        ("/next_b", "SourceB"),
    ] {
        let opts = HttpRequestOptions {
            source_id: Some(src.into()),
            ..Default::default()
        };
        let resp = client_stateful
            .get(&format!("{base_url}{path}"), opts, CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(resp.status_code, 200);
    }

    assert_eq!(
        *seen_requests.lock().unwrap(),
        vec![
            ("/set_a".to_string(), None),
            ("/next_a".to_string(), Some("sid=from_source_a".to_string())),
            ("/next_b".to_string(), None),
        ]
    );

    // 3) Partitioned renew_session(source_id) & close() cleanup
    client_stateful
        .get(
            &format!("{base_url}/set_a"),
            HttpRequestOptions {
                source_id: Some("SourceB".into()),
                ..Default::default()
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(client_stateful.jar_count(), 2);
    client_stateful.renew_session(Some("SourceA"));
    assert_eq!(client_stateful.jar_count(), 1);
    client_stateful.close();
    assert_eq!(client_stateful.jar_count(), 0);

    stop_flag.store(true, Ordering::Relaxed);
    let _ = srv.join();
}

#[tokio::test]
async fn test_http_client_retries_cancel_tls_fallback_redirect_and_impersonate_fallback() {
    // 1. Retries
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_clone = Arc::clone(&attempts);
    let retry_transport = Arc::new(MockTransport::new(move |req| {
        let n = attempts_clone.fetch_add(1, Ordering::SeqCst) + 1;
        if n < 3 {
            return Err(AppError::new(ErrorCode::NetworkError, "transient"));
        }
        Ok(TransportResponse::from_bytes(
            200,
            req.url.clone(),
            BTreeMap::new(),
            b"ok".to_vec(),
        ))
    }));
    let client = HttpClient::with_transport(
        AppConfig {
            max_retries: 3,
            enable_search_curl_cffi: true, // Also verifies graceful fallback without tls-impersonate
            ..Default::default()
        },
        retry_transport,
    );
    let resp = client
        .get(
            "https://example.com/retry",
            HttpRequestOptions::default(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status_code, 200);
    assert_eq!(attempts.load(Ordering::SeqCst), 3);

    // 2. Cancellation stops immediately
    let cancel = CancellationToken::new();
    cancel.cancel();
    let err = client
        .get(
            "https://example.com/cancelled",
            HttpRequestOptions::default(),
            cancel,
        )
        .await
        .err()
        .unwrap();
    assert_eq!(err.code, ErrorCode::Cancelled);

    // 3. Exhausted retries returns NetworkError
    let fail_transport = Arc::new(MockTransport::new(|_| {
        Err(AppError::new(ErrorCode::NetworkError, "down"))
    }));
    let fail_client = HttpClient::with_transport(
        AppConfig {
            max_retries: 2,
            ..Default::default()
        },
        fail_transport,
    );
    let net_err = fail_client
        .get(
            "https://example.com/down",
            HttpRequestOptions::default(),
            CancellationToken::new(),
        )
        .await
        .err()
        .unwrap();
    assert_eq!(net_err.code, ErrorCode::NetworkError);

    // 4. TLS fallback retries with verify_tls = false on TLS/SSL error
    let tls_calls = Arc::new(Mutex::new(Vec::<bool>::new()));
    let tls_calls_clone = Arc::clone(&tls_calls);
    let tls_transport = Arc::new(MockTransport::new(move |req| {
        tls_calls_clone.lock().unwrap().push(req.verify_tls);
        if req.verify_tls {
            return Err(AppError::new(
                ErrorCode::NetworkError,
                "TLS/SSL handshake error: self-signed",
            ));
        }
        Ok(TransportResponse::from_bytes(
            200,
            req.url.clone(),
            BTreeMap::new(),
            b"ok".to_vec(),
        ))
    }));
    let tls_client = HttpClient::with_transport(
        AppConfig {
            max_retries: 1,
            ..Default::default()
        },
        tls_transport,
    );
    let tls_resp = tls_client
        .get(
            "https://example.com/tls",
            HttpRequestOptions {
                tls_fallback: true,
                ..Default::default()
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(tls_resp.status_code, 200);
    assert_eq!(*tls_calls.lock().unwrap(), vec![true, false]);

    // 5. Redirect resolution: HEAD 405 -> GET fallback
    let redir_transport = Arc::new(MockTransport::new(|req| {
        if req.method == reqwest::Method::HEAD {
            Ok(TransportResponse::from_bytes(
                405,
                req.url.clone(),
                BTreeMap::new(),
                Vec::new(),
            ))
        } else {
            Ok(TransportResponse::from_bytes(
                200,
                "https://music.163.com/playlist?id=9999",
                BTreeMap::new(),
                Vec::new(),
            ))
        }
    }));
    let redir_client = HttpClient::with_transport(AppConfig::default(), redir_transport);
    let resolved = redir_client
        .resolve_redirect_url(
            "163cn.tv/short",
            None,
            RequestPhase::Parse,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(resolved, "https://music.163.com/playlist?id=9999");
}

#[tokio::test]
async fn test_audio_probe_head_get_and_magic_sniffing() {
    // 1. HEAD succeeds from URL suffix + Content-Length
    let t1 = Arc::new(MockTransport::new(|req| {
        assert_eq!(req.method, reqwest::Method::HEAD);
        Ok(TransportResponse::from_bytes(
            200,
            req.url.clone(),
            BTreeMap::from([
                ("Content-Type".into(), "audio/flac".into()),
                ("Content-Length".into(), "20971520".into()),
            ]),
            Vec::new(),
        ))
    }));
    let probe1 = AudioProbe::new(Arc::new(HttpClient::with_transport(
        AppConfig::default(),
        t1,
    )));
    let res1 = probe1
        .probe(
            "https://cdn.example.com/track.flac?token=1",
            None,
            RequestPhase::Parse,
            None,
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(res1.ok);
    assert_eq!(res1.ext, "flac");
    assert_eq!(res1.file_size_bytes, 20_971_520);
    assert_eq!(res1.file_size, "20.0 MB");

    // 2. HEAD 405 -> GET fallback using Content-Disposition + Content-Range
    let t2 = Arc::new(MockTransport::new(|req| {
        if req.method == reqwest::Method::HEAD {
            return Ok(TransportResponse::from_bytes(
                405,
                req.url.clone(),
                BTreeMap::new(),
                Vec::new(),
            ));
        }
        Ok(TransportResponse::from_bytes(
            206,
            "https://cdn.example.com/stream",
            BTreeMap::from([
                ("Content-Type".into(), "application/octet-stream".into()),
                ("Content-Range".into(), "bytes 0-1023/5242880".into()),
                (
                    "Content-Disposition".into(),
                    r#"attachment; filename="demo_track.m4a""#.into(),
                ),
            ]),
            vec![0u8; 16],
        ))
    }));
    let probe2 = AudioProbe::new(Arc::new(HttpClient::with_transport(
        AppConfig::default(),
        t2,
    )));
    let res2 = probe2
        .probe(
            "https://cdn.example.com/stream",
            None,
            RequestPhase::Parse,
            None,
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(res2.ok);
    assert_eq!(res2.ext, "m4a");
    assert_eq!(res2.file_size_bytes, 5_242_880);
    assert_eq!(res2.file_size, "5.0 MB");

    // 3. Byte sniffing with real FLAC magic header ("fLaC") when URL/headers are opaque
    let t3 = Arc::new(MockTransport::new(|req| {
        if req.method == reqwest::Method::HEAD {
            return Ok(TransportResponse::from_bytes(
                200,
                req.url.clone(),
                BTreeMap::from([("Content-Type".into(), "application/octet-stream".into())]),
                Vec::new(),
            ));
        }
        let mut flac_magic = b"fLaC\x00\x00\x00\x22".to_vec();
        flac_magic.extend_from_slice(&[0u8; 64]);
        Ok(TransportResponse::from_chunks(
            200,
            req.url.clone(),
            BTreeMap::from([
                ("Content-Type".into(), "application/octet-stream".into()),
                ("Content-Length".into(), "1048576".into()),
            ]),
            vec![flac_magic[..4].to_vec(), flac_magic[4..].to_vec()],
        ))
    }));
    let probe3 = Arc::new(AudioProbe::new(Arc::new(HttpClient::with_transport(
        AppConfig::default(),
        t3,
    ))));
    let res3 = probe3
        .probe(
            "https://cdn.example.com/download?id=99",
            None,
            RequestPhase::Parse,
            None,
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(res3.ok);
    assert_eq!(res3.ext, "flac");
    assert!(res3.method.contains("infer"));

    // 4. Concurrent probes
    let mut joins = Vec::new();
    for i in 0..8 {
        let p = Arc::clone(&probe3);
        joins.push(tokio::spawn(async move {
            p.probe(
                &format!("https://cdn.example.com/download?id={i}"),
                None,
                RequestPhase::Parse,
                None,
                None,
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap()
        }));
    }
    for j in joins {
        let r = j.await.unwrap();
        assert!(r.ok && r.ext == "flac");
    }

    // 5. Cancellation
    let cancel = CancellationToken::new();
    cancel.cancel();
    let err = probe3
        .probe(
            "https://cdn.example.com/download?id=1",
            None,
            RequestPhase::Parse,
            None,
            None,
            None,
            cancel,
        )
        .await
        .err()
        .unwrap();
    assert_eq!(err.code, ErrorCode::Cancelled);
}

#[test]
fn test_audio_and_text_helpers_and_golden() {
    let raw_lrc =
        "\u{feff}[00:01.00]\r\n[00:02.50]Hello World\r\n[00:05.00]  \n[01:02.300]Line Two\n";
    let cleaned = clean_lrc(Some(raw_lrc));
    assert_eq!(cleaned, "[00:02.50]Hello World\n[01:02.300]Line Two");
    let dur = extract_duration_seconds_from_lrc(Some(&cleaned)).unwrap();
    assert!((dur - 62.3).abs() < 1e-6);

    // Pure-music placeholders, credit-only lines, and [99:00.00] sentinels must NOT produce bogus 5s/99m durations
    let instrumental_lrc = "[00:00.00] 编曲 : Richard Clayderman\n[00:01.00] 制作人 : Richard Clayderman\n[00:02.00] 作曲 : Paul de Senneville\n[00:05.00]纯音乐，请欣赏\n";
    assert_eq!(
        extract_duration_seconds_from_lrc(Some(instrumental_lrc)),
        None
    );
    let sentinel_lrc = "[00:00.00]此歌曲为没有填词的纯音乐，请您欣赏\n[99:00.00]纯音乐，请欣赏\n";
    assert_eq!(extract_duration_seconds_from_lrc(Some(sentinel_lrc)), None);

    assert_eq!(seconds_to_hms(0.0), "-:-:-");
    assert_eq!(seconds_to_hms(3665.0), "01:01:05");
    assert_eq!(byte2mb(1_048_576), "1.0 MB");
    assert_eq!(mb2byte("1.5 MB"), 1_572_864);
    assert_eq!(format_size(512), "512 B");
    assert_eq!(format_size(2048), "2.00 KB");
    assert_eq!(choose_audio_ext_from_ffprobe_output(Some("flac")), ".flac");
    assert_eq!(
        choose_audio_ext_from_ffprobe_output(Some("pcm_s16le")),
        ".wav"
    );

    assert_eq!(
        legalize_string("<b>Song &amp; Title</b> 🚀", true, 255, true, "NULL"),
        "Song & Title"
    );
    assert_eq!(legalize_string("", true, 255, true, "NULL"), "NULL");
    assert_eq!(
        legalize_string(
            "&amp;amp;nbsp;&quot;Quote&quot;&#x266a;",
            true,
            255,
            true,
            "NULL"
        ),
        "_Quote_♪"
    );
    assert_eq!(
        legalize_string("Café naïve résumé ™ 𝄞 𠮷 𠀀", true, 255, true, "NULL"),
        "Café naïve résumé 𝄞 𠮷 𠀀"
    );

    assert!(is_valid_status(200));
    assert!(!is_valid_status(404));
    assert_eq!(resp2json(b"null"), serde_json::json!({}));
    assert_eq!(
        resp2json(br#"{a: 'hello',}"#),
        serde_json::json!({"a": "hello"})
    );
    assert_eq!(
        resp2json(br#"var specialInfo = {"name": "test",};"#),
        serde_json::json!({"name": "test"})
    );

    let nested =
        serde_json::json!({"data": {"items": [{"url": "u1"}, {"url": "u2"}, {"url": "u1"}]}});
    assert_eq!(
        safe_extract_from_dict(&nested, &["data", "items", "0", "url"]).and_then(|v| v.as_str()),
        Some("u1")
    );
    assert_eq!(safe_extract_from_dict(&nested, &["missing"]), None);
    assert_eq!(
        search_dict_by_key(&nested, &["url"]),
        vec![serde_json::json!("u1"), serde_json::json!("u2")]
    );

    let tmp = tempfile::tempdir().unwrap();
    let out_txt = tmp.path().join("lyrics").join("song.lrc");
    assert!(atomic_write_text(&out_txt, &(cleaned.clone() + "\n")));
    assert_eq!(fs::read_to_string(&out_txt).unwrap(), cleaned + "\n");

    // Golden vector assertions for clean_lrc & legalize_string
    let golden = load_golden_json();
    for case in golden["clean_lrc"].as_array().unwrap() {
        let input = case["input"].as_str().unwrap();
        let expected = case["expected"].as_str().unwrap();
        assert_eq!(clean_lrc(Some(input)), expected);
    }
    for case in golden["legalize_string"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let input = case["input"].as_str().unwrap();
        let fit_gbk = case["fit_gbk"].as_bool().unwrap();
        let max_len = case["max_len"].as_u64().unwrap() as usize;
        let expected = case["expected"].as_str().unwrap();
        assert_eq!(
            legalize_string(input, fit_gbk, max_len, true, "NULL"),
            expected,
            "legalize_string golden mismatch for {name}"
        );
    }
}

fn load_golden_json() -> serde_json::Value {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let golden_path = manifest_dir
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests")
        .join("fixtures")
        .join("golden")
        .join("text_and_paths.json");
    let raw = fs::read_to_string(golden_path).expect("golden text_and_paths.json missing");
    serde_json::from_str(&raw).unwrap()
}

#[tokio::test]
async fn test_audio_probe_mid_stream_error_and_cancel() {
    // 1) Truncated TCP stream (Content-Length: 1000, only 4 bytes sent before EOF)
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let stop_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_clone = Arc::clone(&stop_flag);

    let srv = thread::spawn(move || {
        listener.set_nonblocking(true).ok();
        while !stop_clone.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut first_line = String::new();
                    if reader.read_line(&mut first_line).is_err() {
                        continue;
                    }
                    let method = first_line.split_whitespace().next().unwrap_or("");
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            break;
                        }
                        if line.trim_end_matches(['\r', '\n']).is_empty() {
                            break;
                        }
                    }
                    if method == "HEAD" {
                        let _ = stream.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n",
                        );
                    } else {
                        let _ = stream.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n\x01\x02\x03\x04",
                        );
                    }
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    let probe = AudioProbe::new(Arc::new(HttpClient::new(AppConfig::default())));
    let res = probe
        .probe(
            &format!("http://{addr}/truncated"),
            None,
            RequestPhase::Parse,
            None,
            None,
            None,
            CancellationToken::new(),
        )
        .await
        .expect("mid-stream EOF must return Ok(AudioProbeResult), not Err");
    assert!(!res.ok);
    assert!(
        res.reason.iter().any(|r| r.contains("GET error:")),
        "expected GET error in reason, got {:?}",
        res.reason
    );

    stop_flag.store(true, Ordering::Relaxed);
    let _ = srv.join();

    // 2) Mid-stream cancellation during sample_bytes still propagates ErrorCode::Cancelled
    let cancel = CancellationToken::new();
    let cancel_trigger = cancel.clone();
    let t_cancel = Arc::new(MockTransport::new(move |req| {
        if req.method == reqwest::Method::HEAD {
            return Ok(TransportResponse::from_bytes(
                200,
                req.url.clone(),
                BTreeMap::from([("Content-Type".into(), "application/octet-stream".into())]),
                Vec::new(),
            ));
        }
        cancel_trigger.cancel();
        Ok(TransportResponse::from_chunks(
            200,
            req.url.clone(),
            BTreeMap::from([("Content-Type".into(), "application/octet-stream".into())]),
            vec![vec![0u8; 4096], vec![0u8; 4096]],
        ))
    }));
    let probe_cancel = AudioProbe::new(Arc::new(HttpClient::with_transport(
        AppConfig::default(),
        t_cancel,
    )));
    let err = probe_cancel
        .probe(
            "https://cdn.example.com/stream",
            None,
            RequestPhase::Parse,
            None,
            None,
            None,
            cancel,
        )
        .await
        .expect_err("cancelled mid-stream must propagate Err");
    assert_eq!(err.code, ErrorCode::Cancelled);
}

#[test]
fn test_random_update_ua_replaces_lowercase_user_agent() {
    let client = HttpClient::new(AppConfig {
        random_update_ua: true,
        ..Default::default()
    });
    let opts = HttpRequestOptions {
        base_headers: BTreeMap::from([("user-agent".to_string(), "OldLowerUA".to_string())]),
        ..Default::default()
    };
    let resolved = client.build_request_options(&opts);
    let ua_keys: Vec<&String> = resolved
        .headers
        .keys()
        .filter(|k| k.eq_ignore_ascii_case("user-agent"))
        .collect();
    assert_eq!(ua_keys, vec!["User-Agent"]);
    assert_ne!(resolved.headers["User-Agent"], "OldLowerUA");
}

#[test]
fn test_endpoint_health_tracker_circuit_breaker_and_half_open_gate() {
    use std::time::Duration;

    // 1. Default 90s cooldown trips after 2 consecutive failures and skips in ~0ms
    let default_tracker = EndpointHealthTracker::new();
    assert!(default_tracker.try_acquire_attempt("netease:tmetu"));
    assert!(!default_tracker.is_circuit_open("netease:tmetu"));

    // 1st failure does not trip yet
    default_tracker.record_failure("netease:tmetu");
    assert!(!default_tracker.is_circuit_open("netease:tmetu"));
    assert!(default_tracker.try_acquire_attempt("netease:tmetu"));

    // 2nd consecutive failure opens circuit
    default_tracker.record_failure("netease:tmetu");
    assert!(default_tracker.is_circuit_open("netease:tmetu"));
    let t0 = std::time::Instant::now();
    assert!(!default_tracker.try_acquire_attempt("netease:tmetu"));
    assert!(t0.elapsed() < Duration::from_millis(50));

    // record_success resets failure state; reset() clears all
    default_tracker.reset();
    assert!(!default_tracker.is_circuit_open("netease:tmetu"));
    assert!(default_tracker.try_acquire_attempt("netease:tmetu"));

    // 2. Short-cooldown tracker tests half-open single-probe gate & recovery
    let tracker = EndpointHealthTracker::with_cooldown(Duration::from_millis(70));
    tracker.record_failure("qq:lxmusic");
    tracker.record_failure("qq:lxmusic");
    assert!(tracker.is_circuit_open("qq:lxmusic"));
    assert!(!tracker.try_acquire_attempt("qq:lxmusic"));

    // Wait for cooldown expiry -> exactly one caller gets half-open probe
    std::thread::sleep(Duration::from_millis(90));
    assert!(tracker.try_acquire_attempt("qq:lxmusic"));
    assert!(!tracker.try_acquire_attempt("qq:lxmusic"));

    // Failed half-open probe immediately re-opens circuit
    tracker.record_failure("qq:lxmusic");
    assert!(tracker.is_circuit_open("qq:lxmusic"));
    assert!(!tracker.try_acquire_attempt("qq:lxmusic"));

    // Wait again -> probe succeeds -> closes circuit for everyone
    std::thread::sleep(Duration::from_millis(90));
    assert!(tracker.try_acquire_attempt("qq:lxmusic"));
    tracker.record_success("qq:lxmusic");
    assert!(!tracker.is_circuit_open("qq:lxmusic"));
    assert!(tracker.try_acquire_attempt("qq:lxmusic"));
    assert!(tracker.try_acquire_attempt("qq:lxmusic"));

    // Valid HTTP 200 Ok(None) (release_probe without record_failure) never trips circuit
    tracker.release_probe("kugou:jbsou");
    tracker.release_probe("kugou:jbsou");
    tracker.release_probe("kugou:jbsou");
    assert!(!tracker.is_circuit_open("kugou:jbsou"));
    assert!(tracker.try_acquire_attempt("kugou:jbsou"));
}

#[tokio::test]
async fn test_http_request_options_min_timeout_clamping_respects_overrides() {
    let transport = Arc::new(MockTransport::new(|req| {
        Ok(TransportResponse::from_bytes(
            200,
            &req.url,
            BTreeMap::new(),
            b"ok".to_vec(),
        ))
    }));

    // 1. Default AppConfig (10s/20s) is clamped down to fast-fail option caps (3s/5s)
    let client_default = HttpClient::with_transport(AppConfig::default(), transport.clone());
    let fast_opts = HttpRequestOptions {
        timeout_connect_s: Some(3.0),
        timeout_read_s: Some(5.0),
        ..Default::default()
    };
    client_default
        .get(
            "https://example.com/fast",
            fast_opts,
            CancellationToken::new(),
        )
        .await
        .unwrap();

    // 2. Smaller AppConfig (1.2s/2.0s) is NEVER inflated by 3s/5s option caps (.min clamping)
    let client_small = HttpClient::with_transport(
        AppConfig {
            timeout_connect_s: 1.2,
            timeout_read_s: 2.0,
            ..Default::default()
        },
        transport.clone(),
    );
    let fast_opts2 = HttpRequestOptions {
        timeout_connect_s: Some(3.0),
        timeout_read_s: Some(5.0),
        ..Default::default()
    };
    client_small
        .get(
            "https://example.com/small",
            fast_opts2,
            CancellationToken::new(),
        )
        .await
        .unwrap();

    // 3. Explicit user request_overrides take precedence over per-request caps
    let override_opts = HttpRequestOptions {
        timeout_connect_s: Some(3.0),
        timeout_read_s: Some(5.0),
        request_overrides: Some(RequestOverrides {
            timeout_connect_s: Some(7.5),
            timeout_read_s: Some(12.5),
            ..Default::default()
        }),
        ..Default::default()
    };
    client_default
        .get(
            "https://example.com/override",
            override_opts,
            CancellationToken::new(),
        )
        .await
        .unwrap();

    let recorded = transport.recorded_requests();
    assert_eq!(recorded.len(), 3);
    assert_eq!(recorded[0].timeout_connect_s, 3.0);
    assert_eq!(recorded[0].timeout_read_s, 5.0);
    assert_eq!(recorded[1].timeout_connect_s, 1.2);
    assert_eq!(recorded[1].timeout_read_s, 2.0);
    assert_eq!(recorded[2].timeout_connect_s, 7.5);
    assert_eq!(recorded[2].timeout_read_s, 12.5);
}

#[tokio::test]
async fn test_p0_cookie_isolation_206_range_size_and_non_retryable_404() {
    // 1. isolate_cookies prevents global & per-source VIP cookies from leaking
    let transport = Arc::new(MockTransport::new(|req| {
        Ok(TransportResponse::from_bytes(
            200,
            req.url.clone(),
            BTreeMap::new(),
            b"ok".to_vec(),
        ))
    }));
    let mut cfg = AppConfig {
        global_cookies: CookieInput::Raw("MUSIC_U=secret_vip_token".to_string()),
        ..Default::default()
    };
    cfg.source_overrides.insert(
        "NeteaseMusicClient".to_string(),
        zusic_core::SourceOverrideConfig {
            parse_cookies: CookieInput::Raw("VIP_PARSE=top_secret".to_string()),
            ..Default::default()
        },
    );
    let client = HttpClient::with_transport(cfg, Arc::clone(&transport) as Arc<dyn HttpTransport>);
    let isolated_opts = HttpRequestOptions {
        source_id: Some("NeteaseMusicClient".to_string()),
        phase: RequestPhase::Parse,
        isolate_cookies: true,
        ..Default::default()
    };
    client
        .get(
            "https://third-party.example/api",
            isolated_opts,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let rec = transport.recorded_requests();
    assert_eq!(rec.len(), 1);
    assert!(
        rec[0].cookies.is_empty(),
        "isolated third-party request must not carry global/source VIP cookies: {:?}",
        rec[0].cookies
    );

    // 2. Content-Range total size takes precedence over slice Content-Length on 206
    let mut hdrs = BTreeMap::new();
    hdrs.insert("content-length".to_string(), "8192".to_string());
    hdrs.insert(
        "content-range".to_string(),
        "bytes 0-8191/12345678".to_string(),
    );
    assert_eq!(AudioProbe::parse_size_from_headers(&hdrs), Some(12_345_678));

    // 3. Permanent 404 does not burn retries
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_c = Arc::clone(&attempts);
    let t404 = Arc::new(MockTransport::new(move |req| {
        attempts_c.fetch_add(1, Ordering::SeqCst);
        Ok(TransportResponse::from_bytes(
            404,
            req.url.clone(),
            BTreeMap::new(),
            b"not found".to_vec(),
        ))
    }));
    let c404 = HttpClient::with_transport(
        AppConfig {
            max_retries: 3,
            ..Default::default()
        },
        t404,
    );
    let Err(err) = c404
        .get(
            "https://example.com/missing",
            HttpRequestOptions::default(),
            CancellationToken::new(),
        )
        .await
    else {
        panic!("404 should fail");
    };
    assert_eq!(err.code, ErrorCode::NetworkError);
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn test_http_client_bootstrap_ttl_cache_expiry_and_isolation() {
    let client_a = HttpClient::new(AppConfig::default());
    let client_b = HttpClient::new(AppConfig::default());

    assert!(client_a.get_cached_value("k1").is_none());
    client_a.set_cached_value(
        "k1",
        serde_json::json!({"token": "abc"}),
        std::time::Duration::from_secs(60),
    );
    assert_eq!(
        client_a.get_cached_value("k1"),
        Some(serde_json::json!({"token": "abc"}))
    );
    // Instance isolation: client_b does not see client_a's cached values.
    assert!(client_b.get_cached_value("k1").is_none());

    // Explicit invalidation clears the entry.
    client_a.invalidate_cached_value("k1");
    assert!(client_a.get_cached_value("k1").is_none());

    // Short TTL expires cleanly.
    client_a.set_cached_value(
        "short",
        serde_json::json!("v"),
        std::time::Duration::from_millis(25),
    );
    tokio::time::sleep(std::time::Duration::from_millis(45)).await;
    assert!(client_a.get_cached_value("short").is_none());

    // close() clears remaining cached entries.
    client_a.set_cached_value(
        "long",
        serde_json::json!("v2"),
        std::time::Duration::from_secs(60),
    );
    client_a.close();
    assert!(client_a.get_cached_value("long").is_none());
}

#[tokio::test]
async fn test_p0_isolated_cookies_strip_request_overrides_and_tls_fallback_hardening() {
    use zusic_core::RequestOverrides;

    // 1. isolate_cookies must strip caller request_overrides cookies & Authorization header
    let transport = Arc::new(MockTransport::new(|req| {
        Ok(TransportResponse::from_bytes(
            200,
            req.url.clone(),
            BTreeMap::new(),
            b"ok".to_vec(),
        ))
    }));
    let client = HttpClient::with_transport(
        AppConfig::default(),
        Arc::clone(&transport) as Arc<dyn HttpTransport>,
    );
    let mut ro = RequestOverrides {
        cookies: Some(CookieInput::Raw("MUSIC_U=caller_secret".to_string())),
        ..Default::default()
    };
    ro.headers
        .insert("Authorization".to_string(), "Bearer top_secret".to_string());
    ro.headers
        .insert("Cookie".to_string(), "EXTRA=leak".to_string());
    ro.headers
        .insert("X-Custom".to_string(), "keep_me".to_string());

    client
        .get(
            "https://third-party.example/parse",
            HttpRequestOptions {
                phase: RequestPhase::Parse,
                request_overrides: Some(ro),
                isolate_cookies: true,
                ..Default::default()
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let rec = transport.recorded_requests();
    assert_eq!(rec.len(), 1);
    assert!(rec[0].cookies.is_empty());
    assert!(!rec[0]
        .headers
        .keys()
        .any(|k| k.eq_ignore_ascii_case("cookie") || k.eq_ignore_ascii_case("authorization")));
    assert_eq!(
        rec[0].headers.get("X-Custom").map(String::as_str),
        Some("keep_me")
    );

    // 2. Non-TLS error on a URL containing "ssl"/"tls" must NOT trigger tls_fallback
    let url_ssl_calls = Arc::new(Mutex::new(Vec::<bool>::new()));
    let url_ssl_calls_c = Arc::clone(&url_ssl_calls);
    let url_ssl_transport = Arc::new(MockTransport::new(move |req| {
        url_ssl_calls_c.lock().unwrap().push(req.verify_tls);
        Err(AppError::new(
            ErrorCode::NetworkError,
            format!("HTTP request error for {}: connection timed out", req.url),
        ))
    }));
    let url_ssl_client = HttpClient::with_transport(
        AppConfig {
            max_retries: 1,
            ..Default::default()
        },
        url_ssl_transport,
    );
    let err = match url_ssl_client
        .get(
            "https://ssl-cdn.example.com/tls/track.mp3",
            HttpRequestOptions {
                tls_fallback: true,
                ..Default::default()
            },
            CancellationToken::new(),
        )
        .await
    {
        Err(e) => e,
        Ok(_) => panic!("expected network timeout error without tls fallback"),
    };
    assert_eq!(err.code, ErrorCode::NetworkError);
    assert_eq!(
        *url_ssl_calls.lock().unwrap(),
        vec![true],
        "URL containing 'ssl'/'tls' must not trigger insecure TLS fallback"
    );

    // 3. When real TLS fallback triggers, cookies & Authorization are stripped and Set-Cookie is NOT persisted
    let fallback_reqs = Arc::new(Mutex::new(Vec::<TransportRequest>::new()));
    let fallback_reqs_c = Arc::clone(&fallback_reqs);
    let fallback_transport = Arc::new(MockTransport::new(move |req| {
        fallback_reqs_c.lock().unwrap().push(req.clone());
        if req.verify_tls {
            return Err(AppError::new(
                ErrorCode::NetworkError,
                format!("TLS/SSL request error for {}: invalid cert", req.url),
            ));
        }
        let mut resp =
            TransportResponse::from_bytes(200, req.url.clone(), BTreeMap::new(), b"audio".to_vec());
        resp.set_cookies
            .push(("POISON".to_string(), "mitm_cookie".to_string()));
        Ok(resp)
    }));
    let fallback_client = HttpClient::with_transport(
        AppConfig {
            max_retries: 1,
            maintain_session: true,
            global_cookies: CookieInput::Raw("SESSION=vip_secret".to_string()),
            ..Default::default()
        },
        fallback_transport,
    );
    let mut auth_ro = RequestOverrides::default();
    auth_ro
        .headers
        .insert("Authorization".to_string(), "Bearer secret".to_string());
    let resp = fallback_client
        .get(
            "https://broken-cert.example/song.mp3",
            HttpRequestOptions {
                request_overrides: Some(auth_ro),
                tls_fallback: true,
                ..Default::default()
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status_code, 200);
    let sent = fallback_reqs.lock().unwrap().clone();
    assert_eq!(sent.len(), 2);
    assert!(sent[0].verify_tls);
    assert!(!sent[1].verify_tls);
    assert!(
        sent[1].cookies.is_empty(),
        "insecure fallback request must strip cookies"
    );
    assert!(
        !sent[1]
            .headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("authorization") || k.eq_ignore_ascii_case("cookie")),
        "insecure fallback request must strip Authorization/Cookie headers"
    );

    // Next verified request must NOT carry poisoned Set-Cookie from the unverified response
    let _ = fallback_client
        .get(
            "https://broken-cert.example/next",
            HttpRequestOptions {
                tls_fallback: false,
                ..Default::default()
            },
            CancellationToken::new(),
        )
        .await;
    let sent_after = fallback_reqs.lock().unwrap().clone();
    assert!(!sent_after.last().unwrap().cookies.contains_key("POISON"));
}

#[test]
fn test_phase_b_raii_health_permit_no_hit_and_probe_html_rejection() {
    // 1. Dropping AttemptPermit releases half-open probe immediately (no 90s leak on abort)
    let tracker = EndpointHealthTracker::with_cooldown(std::time::Duration::from_millis(20));
    tracker.record_failure("ep:abort");
    tracker.record_failure("ep:abort");
    assert!(tracker.acquire_attempt("ep:abort").is_none());
    std::thread::sleep(std::time::Duration::from_millis(30));

    let permit1 = tracker
        .acquire_attempt("ep:abort")
        .expect("cooldown elapsed; first half-open probe allowed");
    assert!(
        tracker.acquire_attempt("ep:abort").is_none(),
        "second concurrent probe blocked while permit1 is live"
    );
    drop(permit1); // Simulates aborted future drop
    let permit2 = tracker
        .acquire_attempt("ep:abort")
        .expect("dropping permit1 must immediately release half-open probe");
    permit2.record_success();
    assert!(!tracker.is_circuit_open("ep:abort"));

    // 2. 6 consecutive NoHits open the circuit breaker
    for _ in 0..6 {
        let p = tracker
            .acquire_attempt("ep:nohit")
            .expect("closed before threshold");
        p.record_no_hit();
    }
    assert!(
        tracker.is_circuit_open("ep:nohit"),
        "6 consecutive NoHits must trip circuit breaker"
    );

    // 3. AudioProbe rejects text/html and HTML error body even when URL ends with .mp3
    let probe = AudioProbe::new(Arc::new(HttpClient::new(AppConfig::default())));
    let mut reason = Vec::new();
    assert_eq!(
        probe.infer_ext(
            "https://cdn.example/song.mp3",
            None,
            Some("text/html; charset=utf-8"),
            None,
            b"<!DOCTYPE html><html>403 Forbidden</html>",
            &mut reason,
        ),
        None
    );

    // 4. HTTP 206 with unknown total (`bytes 0-8191/*`) must NOT report slice Content-Length as total size
    let mut hdrs = BTreeMap::new();
    hdrs.insert("content-range".to_string(), "bytes 0-8191/*".to_string());
    hdrs.insert("content-length".to_string(), "8192".to_string());
    assert_eq!(
        AudioProbe::parse_size_from_headers_with_status(&hdrs, 206),
        None
    );

    // 5. Content-Disposition prefers RFC 6266 filename*= over earlier filename=
    let cd = r#"attachment; filename="fallback.mp3"; filename*=UTF-8''real%20track.flac"#;
    assert_eq!(
        AudioProbe::extract_filename_from_cd(Some(cd)).as_deref(),
        Some("real track.flac")
    );
}
