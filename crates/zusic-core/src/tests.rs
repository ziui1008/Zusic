use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;

use tracing_subscriber::filter::LevelFilter;

use crate::*;

#[test]
fn test_dependency_boundaries_via_cargo_metadata() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace_manifest = manifest_dir
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("Cargo.toml");

    let mut cmd = cargo_metadata::MetadataCommand::new();
    cmd.manifest_path(&workspace_manifest);
    cmd.no_deps();
    if let Ok(cargo_bin) = std::env::var("CARGO") {
        cmd.cargo_path(cargo_bin);
    }
    let metadata = cmd.exec().expect("cargo metadata failed");
    let core_pkg = metadata
        .packages
        .iter()
        .find(|p| p.name == "zusic-core")
        .expect("zusic-core package not found");

    let forbidden = [
        "zusic-net",
        "zusic-sources",
        "zusic-download",
        "zusic-app",
        "zusic-gui",
        "reqwest",
        "wreq",
        "eframe",
        "egui",
        "ratatui",
        "axum",
        "tauri",
    ];
    for dep in &core_pkg.dependencies {
        if dep.kind == cargo_metadata::DependencyKind::Normal {
            assert!(
                !forbidden.contains(&dep.name.as_str()),
                "zusic-core must not depend on {}",
                dep.name
            );
        }
    }
}

#[test]
fn test_enums_and_app_error() {
    assert_eq!(TaskStatus::Queued.as_str(), "queued");
    assert_eq!(TaskStatus::Completed.as_str(), "completed");
    assert_eq!(
        serde_json::to_string(&TaskStatus::Tagging).unwrap(),
        "\"tagging\""
    );
    assert_eq!(
        serde_json::to_string(&ErrorCode::AudioProbeFailed).unwrap(),
        "\"audio_probe_failed\""
    );

    let err_with_src = AppError::with_source(
        ErrorCode::NetworkError,
        "timeout",
        Some("NeteaseMusicClient"),
    );
    assert_eq!(err_with_src.code, ErrorCode::NetworkError);
    assert_eq!(err_with_src.source.as_deref(), Some("NeteaseMusicClient"));
    assert_eq!(
        err_with_src.to_string(),
        "[NeteaseMusicClient] network_error: timeout"
    );

    let err_no_src = AppError::new(ErrorCode::Cancelled, "aborted");
    assert_eq!(err_no_src.to_string(), "cancelled: aborted");
}

#[test]
fn test_audio_probe_result_and_song_info_basics() {
    let probe = AudioProbeResult {
        ok: true,
        ext: "flac".to_string(),
        file_size: "12.5 MB".to_string(),
        file_size_bytes: 13_107_200,
        ..Default::default()
    };
    assert!(probe.ok);
    assert_eq!(probe.ext, "flac");
    let probe_json = serde_json::to_value(&probe).unwrap();
    assert_eq!(probe_json["file_size_bytes"], 13_107_200);

    let mut song = SongInfo {
        source: Some("NeteaseMusicClient".to_string()),
        song_name: Some("Track A".to_string()),
        singers: Some("Artist".to_string()),
        ext: normalize_ext(Some(".FLAC")),
        download_url: Some("https://example.com/a.flac".to_string()),
        download_url_status: Some(AudioProbeResult {
            ok: true,
            ..Default::default()
        }),
        file_size_bytes: Some(20_000_000),
        file_size: Some("19.07 MB".to_string()),
        identifier: Some("1001".to_string()),
        ..Default::default()
    };
    assert_eq!(song.ext.as_deref(), Some("flac"));
    assert!(song.with_valid_download_url());

    song.set_ext(Some("x-m4a"));
    assert_eq!(song.ext.as_deref(), Some("m4a"));
    assert_eq!(normalize_ext(Some("NULL")), None);
    assert_eq!(normalize_ext(Some("  .MPGA ")).as_deref(), Some("mp3"));

    let smaller = SongInfo {
        song_name: Some("Track B".to_string()),
        ext: Some("mp3".to_string()),
        file_size_bytes: Some(5_000_000),
        file_size: Some("4.77 MB".to_string()),
        ..Default::default()
    };
    assert!(song.larger_than(&smaller));
    assert!(!smaller.larger_than(&song));

    // Fallback comparison via file_size string when bytes absent
    let s1 = SongInfo {
        file_size: Some("10.5 MB".to_string()),
        ..Default::default()
    };
    let s2 = SongInfo {
        file_size: Some("3.2 MB".to_string()),
        ..Default::default()
    };
    assert!(s1.larger_than(&s2));
}

#[test]
fn test_song_info_episodes_and_roundtrip() {
    let ep1 = SongInfo {
        source: Some("XimalayaMusicClient".to_string()),
        song_name: Some("Ep 1".to_string()),
        ext: Some("m4a".to_string()),
        download_url: Some("https://example.com/ep1.m4a".to_string()),
        download_url_status: Some(AudioProbeResult {
            ok: true,
            ..Default::default()
        }),
        identifier: Some("e1".to_string()),
        parent_folder: Some("Album - Host".to_string()),
        ..Default::default()
    };
    let ep2 = SongInfo {
        source: Some("XimalayaMusicClient".to_string()),
        song_name: Some("Ep 2".to_string()),
        ext: Some("m4a".to_string()),
        download_url: Some(String::new()),
        download_url_status: Some(AudioProbeResult {
            ok: false,
            ..Default::default()
        }),
        identifier: Some("e2".to_string()),
        ..Default::default()
    };
    let mut parent = SongInfo {
        source: Some("XimalayaMusicClient".to_string()),
        song_name: Some("Album".to_string()),
        episodes: Some(vec![ep1, ep2]),
        ..Default::default()
    };
    assert!(!parent.with_valid_download_url());

    if let Some(ref mut eps) = parent.episodes {
        eps[1].download_url = Some("https://example.com/ep2.m4a".to_string());
        eps[1].download_url_status = Some(AudioProbeResult {
            ok: true,
            ..Default::default()
        });
    }
    assert!(parent.with_valid_download_url());

    let serialized = serde_json::to_string(&parent).unwrap();
    let restored: SongInfo = serde_json::from_str(&serialized).unwrap();
    let eps = restored.episodes.expect("episodes missing after roundtrip");
    assert_eq!(eps.len(), 2);
    assert_eq!(eps[0].parent_folder.as_deref(), Some("Album - Host"));
}

#[test]
fn test_song_info_save_path_sanitization_length_and_no_side_effect_mkdir() {
    let tmp = tempfile::tempdir().unwrap();
    let nonexistent_dir = tmp.path().join("never_created_on_get");
    let non_dir_str = nonexistent_dir.to_string_lossy().into_owned();

    // Missing/invalid ext or song_name returns None cleanly
    assert_eq!(
        SongInfo {
            song_name: Some("A".into()),
            ext: None,
            work_dir: non_dir_str.clone(),
            ..Default::default()
        }
        .save_path(),
        None
    );
    assert_eq!(
        SongInfo {
            song_name: Some("A".into()),
            ext: Some("".into()),
            work_dir: non_dir_str.clone(),
            ..Default::default()
        }
        .save_path(),
        None
    );
    assert_eq!(
        SongInfo {
            song_name: Some("A".into()),
            ext: Some("NULL".into()),
            work_dir: non_dir_str.clone(),
            ..Default::default()
        }
        .save_path(),
        None
    );
    assert_eq!(
        SongInfo {
            song_name: Some("A".into()),
            ext: Some("exe".into()),
            work_dir: non_dir_str.clone(),
            ..Default::default()
        }
        .save_path(),
        None
    );
    assert_eq!(
        SongInfo {
            song_name: None,
            ext: Some("mp3".into()),
            work_dir: non_dir_str.clone(),
            ..Default::default()
        }
        .save_path(),
        None
    );
    assert_eq!(
        SongInfo {
            song_name: Some("".into()),
            ext: Some("mp3".into()),
            work_dir: non_dir_str.clone(),
            ..Default::default()
        }
        .save_path(),
        None
    );

    // Reserved Windows names and path separators sanitized individually
    let song = SongInfo {
        song_name: Some("CON".into()),
        identifier: Some("sub/id\\bad:name*?".into()),
        ext: Some(".MP3".into()),
        work_dir: non_dir_str.clone(),
        ..Default::default()
    };
    let sp = song.save_path().expect("expected valid save_path");
    assert!(
        !nonexistent_dir.exists(),
        "save_path getter must NOT create directories on disk"
    );
    let p = Path::new(&sp);
    assert_eq!(p.parent().unwrap(), lexical_absolute(&nonexistent_dir));
    assert_eq!(p.extension().unwrap(), "mp3");
    let stem = p.file_stem().unwrap().to_string_lossy();
    assert!(!stem.to_ascii_uppercase().starts_with("CON "));
    let fname = p.file_name().unwrap().to_string_lossy();
    assert!(!fname.contains('/') && !fname.contains('\\'));

    // Max path length <= 240
    let long_song = SongInfo {
        song_name: Some("X".repeat(260)),
        identifier: Some("Y".repeat(100)),
        ext: Some("flac".into()),
        work_dir: non_dir_str.clone(),
        ..Default::default()
    };
    let long_sp = long_song.save_path().unwrap();
    assert!(long_sp.chars().count() <= 240);
    assert!(long_sp.ends_with(".flac"));
    assert!(!nonexistent_dir.exists());

    // Dynamic work_dir and collision index
    let real_dir = tmp.path().join("real_out");
    fs::create_dir_all(&real_dir).unwrap();
    let mut dyn_song = SongInfo {
        song_name: Some("Hello".into()),
        identifier: Some("42".into()),
        ext: Some("mp3".into()),
        work_dir: non_dir_str.clone(),
        ..Default::default()
    };
    let first_path = dyn_song.save_path().unwrap();
    assert_eq!(
        Path::new(&first_path).parent().unwrap(),
        lexical_absolute(&nonexistent_dir)
    );
    dyn_song.work_dir = real_dir.to_string_lossy().into_owned();
    let second_path = dyn_song.save_path().unwrap();
    assert_eq!(
        Path::new(&second_path).parent().unwrap(),
        lexical_absolute(&real_dir)
    );
    fs::write(&second_path, b"abc").unwrap();
    let third_path = dyn_song.save_path().unwrap();
    assert_ne!(third_path, second_path);
    assert!(Path::new(&third_path)
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .contains("(1)"));

    // Long path collision resolves uniquely within 240 chars without infinite loop
    let long_existing = SongInfo {
        song_name: Some("Z".repeat(260)),
        identifier: Some("id1".into()),
        ext: Some("mp3".into()),
        work_dir: real_dir.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let lp1 = long_existing.save_path().unwrap();
    assert!(lp1.chars().count() <= 240);
    fs::write(&lp1, b"123").unwrap();
    let lp2 = long_existing.save_path().unwrap();
    assert_ne!(lp2, lp1);
    assert!(lp2.chars().count() <= 240);

    // parent_folder support for episodes without creating directory
    let ep_song = SongInfo {
        song_name: Some("Ep 1".into()),
        identifier: Some("10".into()),
        ext: Some("m4a".into()),
        work_dir: non_dir_str,
        parent_folder: Some("Podcast/Show:Name".into()),
        ..Default::default()
    };
    let ep_sp = ep_song.save_path().unwrap();
    assert_eq!(
        Path::new(&ep_sp).parent().unwrap().file_name().unwrap(),
        "Podcast_Show_Name"
    );
    assert!(!nonexistent_dir.exists());
}

#[test]
fn test_golden_vectors_save_path_and_legalize_path_length() {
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
    let raw = fs::read_to_string(&golden_path).expect("golden text_and_paths.json missing");
    let doc: serde_json::Value = serde_json::from_str(&raw).unwrap();

    for case in doc["song_info_save_path"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let song = SongInfo {
            song_name: case["song_name"].as_str().map(str::to_string),
            identifier: case["identifier"].as_str().map(str::to_string),
            ext: case["ext"].as_str().map(str::to_string),
            work_dir: case["work_dir"].as_str().unwrap().to_string(),
            parent_folder: case["parent_folder"].as_str().map(str::to_string),
            ..Default::default()
        };
        let actual = song.save_path();
        let expected = case["expected_save_path"].as_str().map(str::to_string);
        assert_eq!(actual, expected, "song_info_save_path mismatch for {name}");
        if let Some(exp_len) = case["expected_len"].as_u64() {
            assert_eq!(
                actual.as_ref().unwrap().chars().count() as u64,
                exp_len,
                "length mismatch for {name}"
            );
        }
    }

    for case in doc["legalize_path_length"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let raw_path = case["raw_path"].as_str().unwrap();
        let max_path = case["max_path"].as_u64().unwrap() as usize;
        let keep_ext = case["keep_ext"].as_bool().unwrap();
        let with_hash = case["with_hash_suffix"].as_bool().unwrap();
        let expected = case["expected"].as_str().map(str::to_string);
        let actual = SongInfo::legalize_path_length(raw_path, max_path, keep_ext, with_hash);
        assert_eq!(actual, expected, "legalize_path_length mismatch for {name}");
    }
}

#[test]
fn test_request_playlist_and_download_task_models() {
    let req = SearchRequest {
        keyword: "hello".into(),
        sources: vec!["NeteaseMusicClient".into()],
        search_size_per_source: Some(10),
        ..Default::default()
    };
    assert_eq!(req.keyword, "hello");

    let pl = PlaylistResult {
        source: "NeteaseMusicClient".into(),
        playlist_id: "123".into(),
        playlist_name: "Favs".into(),
        playlist_url: "https://music.163.com/playlist?id=123".into(),
        ..Default::default()
    };
    assert_eq!(pl.failed_count, 0);

    let task = DownloadTask::new(
        "t1",
        SongInfo {
            song_name: Some("Test".into()),
            ext: Some("mp3".into()),
            ..Default::default()
        },
    );
    assert_eq!(task.status, TaskStatus::Queued);
}

#[test]
fn test_config_persistence_and_proxy_graceful_fallback() {
    assert!(default_work_dir().ends_with("zusic_outputs"));
    assert!(default_config_path().to_string_lossy().contains("zusic"));

    let proxy_cfg = ProxyConfig {
        auto_set_proxies: true,
        ..Default::default()
    };
    let proxies = proxy_cfg.to_proxies_map();
    assert!(proxies.is_empty());

    let tmp = tempfile::tempdir().unwrap();
    let cfg_file = tmp.path().join("nested").join("config.json");
    let mut source_overrides = BTreeMap::new();
    source_overrides.insert(
        "NeteaseMusicClient".to_string(),
        SourceOverrideConfig {
            enabled: true,
            search_size_per_source: Some(15),
            thread_count: Some(4),
            search_cookies: CookieInput::Map(BTreeMap::from([(
                "MUSIC_U".to_string(),
                "src_search".to_string(),
            )])),
            parse_cookies: CookieInput::Raw("MUSIC_U=src_parse".to_string()),
            download_cookies: CookieInput::Raw(r#"{"MUSIC_U": "src_dl"}"#.to_string()),
            headers: BTreeMap::from([(
                "Referer".to_string(),
                "https://music.163.com/".to_string(),
            )]),
            proxies: BTreeMap::from([("https".to_string(), "http://127.0.0.1:8888".to_string())]),
        },
    );

    let cfg = AppConfig {
        work_dir: tmp.path().join("downloads").to_string_lossy().into_owned(),
        search_size_per_source: 12,
        default_threads: 8,
        proxy: ProxyConfig {
            http: "http://127.0.0.1:7890".into(),
            https: "http://127.0.0.1:7890".into(),
            auto_set_proxies: false,
        },
        global_headers: BTreeMap::from([("X-Global".into(), "1".into())]),
        global_cookies: CookieInput::Raw("g_ck=abc".into()),
        source_overrides,
        ..Default::default()
    };

    let saved_path = cfg.save(Some(&cfg_file)).unwrap();
    assert_eq!(saved_path, cfg_file);

    let loaded = AppConfig::load(Some(&cfg_file));
    assert_eq!(loaded.search_size_per_source, 12);
    assert_eq!(loaded.default_threads, 8);
    assert_eq!(loaded.proxy.http, "http://127.0.0.1:7890");
    assert_eq!(
        loaded.effective_search_size(Some("NeteaseMusicClient"), None),
        15
    );
    assert_eq!(
        loaded.effective_search_size(Some("NeteaseMusicClient"), Some(3)),
        3
    );
    assert_eq!(loaded.effective_threads(Some("NeteaseMusicClient")), 4);
    assert_eq!(
        loaded.source_overrides["NeteaseMusicClient"]
            .download_cookies
            .to_map()
            .get("MUSIC_U")
            .map(String::as_str),
        Some("src_dl")
    );

    // Corrupt JSON falls back cleanly to defaults
    fs::write(&cfg_file, "{broken json").unwrap();
    let fallback = AppConfig::load(Some(&cfg_file));
    assert_eq!(fallback.search_size_per_source, 5);
}

#[test]
fn test_override_merge_precedence_and_owned_isolation() {
    let mut source_overrides = BTreeMap::new();
    source_overrides.insert(
        "QQMusicClient".to_string(),
        SourceOverrideConfig {
            headers: BTreeMap::from([
                ("X-Level".into(), "source".into()),
                ("X-Source".into(), "yes".into()),
            ]),
            search_cookies: CookieInput::Map(BTreeMap::from([
                ("shared".into(), "source_search".into()),
                ("s".into(), "1".into()),
            ])),
            parse_cookies: CookieInput::Raw("shared=source_parse; p=1".into()),
            download_cookies: CookieInput::Raw(r#"{"shared": "source_dl", "d": "1"}"#.into()),
            proxies: BTreeMap::from([("https".into(), "http://source:9090".into())]),
            ..Default::default()
        },
    );

    let cfg = AppConfig {
        timeout_connect_s: 4.0,
        timeout_read_s: 12.0,
        verify_tls: true,
        proxy: ProxyConfig {
            http: "http://global:8080".into(),
            https: "http://global:8080".into(),
            auto_set_proxies: false,
        },
        global_headers: BTreeMap::from([
            ("User-Agent".into(), "GlobalUA".into()),
            ("X-Level".into(), "global".into()),
            ("X-Global".into(), "yes".into()),
        ]),
        global_cookies: CookieInput::Raw("shared=global; g=1".into()),
        source_overrides,
        ..Default::default()
    };

    let caller_overrides = RequestOverrides {
        headers: BTreeMap::from([
            ("X-Level".into(), "call".into()),
            ("X-Call".into(), "yes".into()),
        ]),
        cookies: Some(CookieInput::Map(BTreeMap::from([(
            "shared".into(),
            "call_cookie".into(),
        )]))),
        timeout_connect_s: Some(2.0),
        timeout_read_s: Some(5.0),
        verify: Some(false),
        ..Default::default()
    };

    let base_headers = BTreeMap::from([
        ("User-Agent".into(), "BaseUA".into()),
        ("X-Level".into(), "base".into()),
        ("X-Base".into(), "yes".into()),
    ]);
    let base_cookies = CookieInput::Map(BTreeMap::from([
        ("shared".into(), "base".into()),
        ("b".into(), "1".into()),
    ]));

    let mut opts = merge_request_overrides(
        Some(&cfg),
        Some("QQMusicClient"),
        RequestPhase::Parse,
        Some(&base_headers),
        Some(&base_cookies),
        None,
        Some(&caller_overrides),
    );

    assert_eq!(opts.headers["X-Base"], "yes");
    assert_eq!(opts.headers["X-Global"], "yes");
    assert_eq!(opts.headers["X-Source"], "yes");
    assert_eq!(opts.headers["X-Call"], "yes");
    assert_eq!(opts.headers["X-Level"], "call");
    assert_eq!(opts.headers["User-Agent"], "GlobalUA");

    assert_eq!(opts.cookies["b"], "1");
    assert_eq!(opts.cookies["g"], "1");
    assert_eq!(opts.cookies["p"], "1");
    assert_eq!(opts.cookies["shared"], "call_cookie");

    assert_eq!(opts.proxies["http"], "http://global:8080");
    assert_eq!(opts.proxies["https"], "http://source:9090");
    assert_eq!(opts.timeout_connect_s, 2.0);
    assert_eq!(opts.timeout_read_s, 5.0);
    assert!(!opts.verify);

    // Mutating returned owned options must not mutate AppConfig or caller_overrides
    opts.headers.insert("X-Source".into(), "mutated".into());
    opts.cookies.insert("p".into(), "mutated".into());
    opts.proxies.insert("http".into(), "mutated".into());
    assert_eq!(
        cfg.source_overrides["QQMusicClient"].headers["X-Source"],
        "yes"
    );
    assert_eq!(cfg.proxy.http, "http://global:8080");
    assert_eq!(caller_overrides.headers["X-Level"], "call");
}

#[test]
fn test_event_bus_thread_safety_and_drain() {
    let bus = Arc::new(EventBus::new());
    let received = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let wakeup_count = Arc::new(Mutex::new(0usize));

    let rec_clone = Arc::clone(&received);
    bus.add_listener(Arc::new(move |ev| {
        rec_clone.lock().unwrap().push(ev.event_type());
    }));

    let wc_clone = Arc::clone(&wakeup_count);
    bus.set_wakeup_callback(Some(Arc::new(move || {
        *wc_clone.lock().unwrap() += 1;
    })));

    let mut handles = Vec::new();
    for idx in 0..4 {
        let b = Arc::clone(&bus);
        handles.push(thread::spawn(move || {
            for j in 0..25 {
                b.publish(AppEvent::DownloadProgress {
                    timestamp: now_epoch_seconds(),
                    task_id: format!("{idx}-{j}"),
                    bytes_downloaded: j as u64,
                    total_bytes: 100,
                    speed_bps: 1.0,
                    progress_pct: j as f64,
                });
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    assert_eq!(bus.qsize(), 100);
    assert_eq!(received.lock().unwrap().len(), 100);
    assert_eq!(*wakeup_count.lock().unwrap(), 100);

    let first_batch = bus.drain(60);
    let second_batch = bus.drain(60);
    assert_eq!(first_batch.len(), 60);
    assert_eq!(second_batch.len(), 40);
    assert_eq!(bus.qsize(), 0);

    bus.publish(AppEvent::SearchStarted {
        timestamp: 0.0,
        search_id: "s1".into(),
        keyword: "k".into(),
        sources: vec![],
    });
    bus.publish(AppEvent::SearchCompleted {
        timestamp: 0.0,
        search_id: "s1".into(),
        keyword: "k".into(),
        results: vec![],
        errors: BTreeMap::new(),
        cancelled: false,
    });
    bus.publish(AppEvent::DownloadStateChanged {
        timestamp: 0.0,
        task_id: "t1".into(),
        status: TaskStatus::Completed,
        output_path: None,
        error_message: None,
        warning_message: None,
        song_info: None,
    });
    assert_eq!(bus.qsize(), 3);
    assert!(bus.get_nowait().is_some());
    assert_eq!(bus.qsize(), 2);
    bus.clear();
    assert_eq!(bus.qsize(), 0);
}

#[test]
fn test_logging_ring_buffer_file_and_windows_null_handle_safety() {
    let tmp = tempfile::tempdir().unwrap();
    let bus = Arc::new(EventBus::new());
    let log_cfg = LoggingConfig {
        level: LevelFilter::INFO,
        log_dir: Some(tmp.path().to_path_buf()),
        log_filename: "app.log".to_string(),
        max_records: 5,
        enable_file: true,
        enable_stream: false, // simulate missing console stream safely
    };

    let (subscriber, handle) = build_logging_subscriber(&log_cfg, Some(Arc::clone(&bus))).unwrap();
    tracing::subscriber::with_default(subscriber, || {
        for i in 0..8 {
            tracing::info!("log line {i}");
        }
    });

    let records = handle.ring.get_records();
    assert_eq!(records.len(), 5);
    assert_eq!(records[0].message, "log line 3");
    assert_eq!(records[4].message, "log line 7");
    assert!(!records[4].formatted.contains("\x1b["));

    let events = bus.drain(20);
    assert_eq!(events.len(), 8);
    assert!(events.iter().all(|ev| matches!(ev, AppEvent::Log { .. })));

    let log_text = fs::read_to_string(tmp.path().join("app.log")).unwrap();
    assert!(log_text.contains("log line 7"));

    // Verify Windows GetStdHandle helper does not panic
    let _ = has_valid_stderr_handle();
}

#[test]
fn test_paused_status_and_download_history_store_persistence() {
    assert_eq!(TaskStatus::Paused.as_str(), "paused");
    assert!(!TaskStatus::Paused.is_terminal());
    assert_eq!(
        serde_json::to_string(&TaskStatus::Paused).unwrap(),
        "\"paused\""
    );

    let tmp = tempfile::tempdir().unwrap();
    let history_path = tmp.path().join("history.json");

    let mut song = SongInfo {
        source: Some("NeteaseMusicClient".to_string()),
        identifier: Some("track-42".to_string()),
        song_name: Some("Midnight Rain".to_string()),
        singers: Some("Alice".to_string()),
        album: Some("Blue Hour".to_string()),
        ext: Some("flac".to_string()),
        bitrate: Some(980),
        file_size_bytes: Some(20_480_000),
        download_url: Some("https://secret-signed.cdn.test/track?token=abc".to_string()),
        raw_data: serde_json::json!({ "huge_secret_blob": "must_never_be_saved" }),
        ..Default::default()
    };
    song.default_download_cookies
        .insert("MUSIC_U".to_string(), "super-secret-cookie".to_string());

    let mut store = DownloadHistoryStore::new();
    let entry1 =
        DownloadHistoryEntry::from_song_and_path(&song, r"C:\Music\Midnight Rain.flac", 0, 1000.0);
    store.record(entry1);
    assert!(store.contains_song(&song));
    assert_eq!(store.len(), 1);

    // Recording same song again deduplicates and promotes to index 0 with updated path.
    let entry2 = DownloadHistoryEntry::from_song_and_path(
        &song,
        r"C:\Music\Midnight Rain (2).flac",
        21_000_000,
        2000.0,
    );
    store.record(entry2);
    assert_eq!(store.len(), 1);
    assert_eq!(
        store.entries()[0].saved_path,
        r"C:\Music\Midnight Rain (2).flac"
    );
    assert_eq!(store.entries()[0].file_size_bytes, 21_000_000);

    // Save atomically and verify no raw_data, signed URL, or cookies are persisted.
    store.save(Some(&history_path)).unwrap();
    let raw_json = fs::read_to_string(&history_path).unwrap();
    assert!(!raw_json.contains("huge_secret_blob"));
    assert!(!raw_json.contains("super-secret-cookie"));
    assert!(!raw_json.contains("secret-signed.cdn.test"));

    // Reload roundtrip.
    let reloaded = DownloadHistoryStore::load(Some(&history_path));
    assert_eq!(reloaded.len(), 1);
    assert!(reloaded.contains_song(&song));

    // Corrupt file triggers .json.corrupt backup and clean empty fallback.
    fs::write(&history_path, "{broken json").unwrap();
    let recovered = DownloadHistoryStore::load(Some(&history_path));
    assert!(recovered.is_empty());
    assert!(history_path.with_extension("json.corrupt").exists());
}

#[test]
fn test_lrc_parser_multi_timestamps_offset_and_active_lookup() {
    let raw = "\
[ti:Midnight Rain]
[ar:Alice]
[offset:500]
[00:02.00][00:10.500]Chorus line
[00:05:25]Second verse
[00:08]Plain seconds
[00:12.00]
";
    let lines = parse_lrc(raw);
    assert_eq!(lines.len(), 4);
    // Positive offset 500ms shifts lines earlier by 500ms
    assert_eq!(lines[0].time_ms, 1_500);
    assert_eq!(lines[0].text, "Chorus line");
    assert_eq!(lines[1].time_ms, 4_750);
    assert_eq!(lines[1].text, "Second verse");
    assert_eq!(lines[2].time_ms, 7_500);
    assert_eq!(lines[2].text, "Plain seconds");
    assert_eq!(lines[3].time_ms, 10_000);
    assert_eq!(lines[3].text, "Chorus line");

    assert_eq!(active_lrc_index(&lines, 0), None);
    assert_eq!(active_lrc_index(&lines, 1_499), None);
    assert_eq!(active_lrc_index(&lines, 1_500), Some(0));
    assert_eq!(active_lrc_index(&lines, 6_000), Some(1));
    assert_eq!(active_lrc_index(&lines, 15_000), Some(3));

    // Plain lyrics without timestamps fall back cleanly to empty vector.
    assert!(parse_lrc("Just plain text\nSecond line").is_empty());

    assert_eq!(format_duration_ms(0), "00:00");
    assert_eq!(format_duration_ms(65_000), "01:05");
    assert_eq!(format_duration_ms(3_661_000), "1:01:01");
}

#[test]
fn test_playback_status_active_guards_idle_and_paused() {
    assert!(PlaybackStatus::Loading.is_active());
    assert!(PlaybackStatus::Playing.is_active());
    assert!(!PlaybackStatus::Idle.is_active());
    assert!(!PlaybackStatus::Paused.is_active());
    assert!(!PlaybackStatus::Error.is_active());
}

#[test]
fn test_phase_b_header_ci_precedence_lrc_bom_and_windows_reserved_names() {
    // 1. Layer 4 "Referer" must override Layer 2 lowercase "referer" (case-insensitive precedence)
    let mut cfg = AppConfig::default();
    cfg.global_headers.insert(
        "referer".to_string(),
        "https://wrong-layer2.example/".to_string(),
    );
    let mut call_ov = RequestOverrides::default();
    call_ov.headers.insert(
        "Referer".to_string(),
        "https://right-layer4.example/".to_string(),
    );
    let merged = merge_request_overrides(
        Some(&cfg),
        None,
        RequestPhase::Parse,
        None,
        None,
        None,
        Some(&call_ov),
    );
    let referer_entries: Vec<_> = merged
        .headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("referer"))
        .collect();
    assert_eq!(referer_entries.len(), 1);
    assert_eq!(referer_entries[0].1, "https://right-layer4.example/");

    // 2. parse_lrc strips UTF-8 BOM, supports bare \r, keeps [男]/[Chorus] lyric brackets, and spaces between chained timestamps
    let lrc = "\u{feff}[00:01.00][男]你好\r[00:02.00] [00:04.00][Chorus]Sing";
    let parsed = parse_lrc(lrc);
    assert_eq!(parsed.len(), 3);
    assert_eq!(parsed[0].time_ms, 1_000);
    assert_eq!(parsed[0].text, "[男]你好");
    assert_eq!(parsed[1].time_ms, 2_000);
    assert_eq!(parsed[1].text, "[Chorus]Sing");
    assert_eq!(parsed[2].time_ms, 4_000);
    assert_eq!(parsed[2].text, "[Chorus]Sing");

    // 3. Windows reserved names with trailing spaces before dot or after truncation are escaped
    assert_eq!(
        sanitize_filename_windows("CON .flac", "_", None),
        "CON _.flac"
    );
    assert_eq!(sanitize_filename_windows("CONCERT", "_", Some(3)), "CON_");
}

#[test]
fn test_v070_session_sanitized_persistence_and_legacy_config_compat() {
    let dir = tempfile::TempDir::new().unwrap();
    let sess_path = dir.path().join("session.json");

    let mut song = SongInfo {
        source: Some("NeteaseMusicClient".to_string()),
        identifier: Some("186016".to_string()),
        song_name: Some("晴天".to_string()),
        singers: Some("周杰伦".to_string()),
        album: Some("叶惠美".to_string()),
        duration: Some("04:29".to_string()),
        duration_s: Some(269),
        ext: Some("flac".to_string()),
        cover_url: Some("https://img.example/yh.jpg".to_string()),
        download_url: Some("https://secret-signed.example/audio.flac?token=TOPSECRET".to_string()),
        raw_data: serde_json::json!({"cookie": "MUSIC_U=secret"}),
        ..Default::default()
    };
    song.file_size = Some("30.00 MB".to_string());

    let session = PlaybackSession {
        queue: vec![LocalTrackEntry::from_song(&song, 1234.0)],
        queue_index: Some(0),
        position_ms: 42_500,
        volume: 0.72,
        muted: false,
        play_mode: "shuffle".to_string(),
        lyrics_offset_ms: -400,
        lyrics_font_size: 17.0,
        desktop_lyrics: DesktopLyricsSession {
            open: true,
            locked: true,
            font_size: 26.0,
            pos_x: Some(300.0),
            pos_y: Some(820.0),
            width: Some(680.0),
            height: Some(130.0),
            ..Default::default()
        },
    };
    session.save(Some(&sess_path)).unwrap();

    // Verify zero sensitive signed URL / cookie / raw_data persisted on disk
    let raw = fs::read_to_string(&sess_path).unwrap();
    assert!(!raw.contains("TOPSECRET"));
    assert!(!raw.contains("MUSIC_U"));
    assert!(!raw.contains("download_url"));

    let loaded = PlaybackSession::load(Some(&sess_path));
    assert_eq!(loaded, session);
    assert_eq!(loaded.queue[0].song_name, "晴天");
    assert_eq!(loaded.position_ms, 42_500);
    assert_eq!(loaded.desktop_lyrics.pos_x, Some(300.0));

    // Corrupt session falls back cleanly and creates .json.corrupt backup
    fs::write(&sess_path, "{invalid json").unwrap();
    let recovered = PlaybackSession::load(Some(&sess_path));
    assert!(recovered.queue.is_empty());
    assert!(sess_path.with_extension("json.corrupt").exists());

    // Legacy v0.6.2 config JSON without v0.7.0 fields deserializes with expected defaults
    let legacy_json = r#"{"work_dir": "D:/Music", "search_size_per_source": 8}"#;
    let legacy_cfg: AppConfig = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(legacy_cfg.search_size_per_source, 8);
    assert!(legacy_cfg.close_to_tray);
    assert!(legacy_cfg.enable_global_hotkeys);
    assert!(legacy_cfg.enable_smtc);
    assert_eq!(legacy_cfg.preview_cache_max_mb, 512);
    assert!(legacy_cfg.auto_switch_source_on_fail);
    assert!(legacy_cfg.auto_skip_on_play_error);
    assert_eq!(legacy_cfg.download_filename_template, "{title} - {artist}");
    assert_eq!(
        legacy_cfg.filename_conflict_policy,
        FilenameConflictPolicy::Rename
    );
    assert!(legacy_cfg.show_bilingual_lyrics);
}

#[test]
fn test_v075_bilingual_lrc_and_playlist_interchange_json_m3u_lxmc() {
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    // 1. Bilingual LRC matching from separate original + translation tracks
    let orig = "[00:01.00]Hello world\n[00:05.50]Good night\n";
    let trans = "[00:01.05]你好世界\n[00:05.45]晚安\n";
    let bilingual = parse_bilingual_lrc(orig, Some(trans));
    assert_eq!(bilingual.len(), 2);
    assert!(has_bilingual_translations(&bilingual));
    assert_eq!(bilingual[0].translation.as_deref(), Some("你好世界"));
    assert_eq!(bilingual[1].translation.as_deref(), Some("晚安"));

    // 2. Auto-fold merged bilingual LRC with identical timestamps
    let merged = "[00:01.00]Hello\n[00:01.00]你好\n[00:04.00]World\n[00:04.00]世界\n";
    let folded = parse_bilingual_lrc(merged, None);
    assert_eq!(folded.len(), 2);
    assert_eq!(folded[0].text, "Hello");
    assert_eq!(folded[0].translation.as_deref(), Some("你好"));
    assert_eq!(folded[1].translation.as_deref(), Some("世界"));

    // 3. Playlist interchange: JSON, M3U, plain .lxmc, and zlib-compressed .lxmc
    let song = SongInfo {
        source: Some("NeteaseMusicClient".to_string()),
        identifier: Some("186016".to_string()),
        song_name: Some("晴天".to_string()),
        singers: Some("周杰伦".to_string()),
        album: Some("叶惠美".to_string()),
        duration_s: Some(269),
        ext: Some("flac".to_string()),
        ..Default::default()
    };
    let mut store = LocalPlaylistStore::new();
    let pl = store
        .create_playlist_with_tracks("我的华语精选", &[song], 100.0)
        .unwrap();

    // JSON round-trip
    let json_bytes = export_playlist_bytes(&pl, PlaylistExportFormat::Json).unwrap();
    let imp_json = import_playlist_bytes("华语.json", &json_bytes, 200.0).unwrap();
    assert_eq!(imp_json.name, "我的华语精选");
    assert_eq!(imp_json.tracks.len(), 1);
    assert_eq!(imp_json.tracks[0].identifier, "186016");

    // M3U round-trip
    let m3u_bytes = export_playlist_bytes(&pl, PlaylistExportFormat::M3u).unwrap();
    let imp_m3u = import_playlist_bytes("华语.m3u8", &m3u_bytes, 200.0).unwrap();
    assert_eq!(imp_m3u.name, "我的华语精选");
    assert_eq!(imp_m3u.tracks.len(), 1);
    assert_eq!(imp_m3u.tracks[0].source, "NeteaseMusicClient");
    assert_eq!(imp_m3u.tracks[0].song_name, "晴天");
    assert_eq!(imp_m3u.tracks[0].singers, "周杰伦");

    // Plain .lxmc round-trip
    let lxmc_bytes = export_playlist_bytes(&pl, PlaylistExportFormat::Lxmc).unwrap();
    let imp_lxmc = import_playlist_bytes("lx.lxmc", &lxmc_bytes, 200.0).unwrap();
    assert_eq!(imp_lxmc.name, "我的华语精选");
    assert_eq!(imp_lxmc.tracks.len(), 1);
    assert_eq!(imp_lxmc.tracks[0].source, "NeteaseMusicClient");
    assert_eq!(imp_lxmc.tracks[0].identifier, "186016");
    assert_eq!(imp_lxmc.tracks[0].album, "叶惠美");

    // Zlib-compressed .lxmc import
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
    enc.write_all(&lxmc_bytes).unwrap();
    let compressed = enc.finish().unwrap();
    let imp_zlib = import_playlist_bytes("compressed.lxmc", &compressed, 200.0).unwrap();
    assert_eq!(imp_zlib.tracks.len(), 1);
    assert_eq!(imp_zlib.tracks[0].song_name, "晴天");
}
