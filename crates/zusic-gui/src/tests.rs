//! Headless unit & E2E tests for `zusic-gui`.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use zusic_app::{HttpTransport, MockTransport, ZusicAppService, TransportResponse};
use zusic_core::{
    build_logging_subscriber, now_epoch_seconds, AppConfig, AppEvent, AudioProbeResult,
    CookieInput, LoggingConfig, SongInfo, TaskStatus,
};
use tempfile::TempDir;

use crate::cli::{is_help_or_version_requested, parse_cli_args};
use crate::dialogs::{CookieHelpDialog, TrackDetailDialog};
use crate::search_tab::{CoverDisplayState, CoverLruCache, MAX_COVER_CACHE};
use crate::settings_tab::{ValidationKind, GLOBAL_OVERRIDE_KEY};
use crate::{ActiveTab, GuiApp, MAX_EVENTS_PER_PUMP, MAX_LOG_LINES};

fn pump_until<F>(app: &mut GuiApp, mut predicate: F, timeout: Duration) -> bool
where
    F: FnMut(&GuiApp) -> bool,
{
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        app.pump_events();
        if predicate(app) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    app.pump_events();
    predicate(app)
}

fn make_song(source: &str, title: &str, id: &str, url: &str) -> SongInfo {
    SongInfo {
        source: Some(source.to_string()),
        song_name: Some(title.to_string()),
        singers: Some("Test Artist".to_string()),
        album: Some("Test Album".to_string()),
        duration: Some("03:35".to_string()),
        duration_s: Some(215),
        file_size: Some("3.20 MB".to_string()),
        file_size_bytes: Some(128),
        ext: Some("mp3".to_string()),
        identifier: Some(id.to_string()),
        download_url: Some(url.to_string()),
        download_url_status: Some(AudioProbeResult {
            ok: true,
            download_url: url.to_string(),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[test]
fn test_gui_dependency_boundaries_and_no_forbidden_crates() {
    let manifest_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let metadata = cargo_metadata::MetadataCommand::new()
        .manifest_path(&manifest_path)
        .exec()
        .expect("cargo_metadata failed");

    let gui_pkg = metadata
        .packages
        .iter()
        .find(|p| p.name == "zusic-gui")
        .expect("zusic-gui package missing");

    let direct_deps: HashSet<&str> = gui_pkg
        .dependencies
        .iter()
        .filter(|d| d.kind == cargo_metadata::DependencyKind::Normal)
        .map(|d| d.name.as_str())
        .collect();

    assert!(direct_deps.contains("zusic-core"));
    assert!(direct_deps.contains("zusic-app"));

    for forbidden in [
        "zusic-sources",
        "zusic-net",
        "zusic-download",
        "reqwest",
        "wreq",
        "lofty",
        "m3u8-rs",
        "ratatui",
        "crossterm",
        "dialoguer",
        "indicatif",
        "axum",
        "actix-web",
        "warp",
        "rocket",
        "tiny_http",
        "wry",
        "tao",
        "tauri",
        "webview2-com",
        "cef",
    ] {
        assert!(
            !direct_deps.contains(forbidden),
            "zusic-gui must not directly depend on {forbidden}"
        );
    }

    // Verify workspace-wide Cargo metadata contains zero TUI / web-panel / WebView2 crates
    let forbidden_workspace_crates: HashSet<&str> = [
        "ratatui",
        "crossterm",
        "cursive",
        "dialoguer",
        "indicatif",
        "axum",
        "actix-web",
        "warp",
        "rocket",
        "tiny_http",
        "wry",
        "tao",
        "tauri",
        "webview2-com",
        "cef",
    ]
    .into_iter()
    .collect();

    for pkg in &metadata.packages {
        assert!(
            !forbidden_workspace_crates.contains(pkg.name.as_str()),
            "Forbidden crate found in dependency graph: {}",
            pkg.name
        );
    }
}

#[test]
fn test_cli_arg_parsing_and_help_detection() {
    let args = parse_cli_args([
        "zusic-gui",
        "--config",
        "C:\\tmp\\cfg.json",
        "--log-dir",
        "C:\\tmp\\logs",
        "--withdraw",
    ])
    .expect("CLI parse should succeed");

    assert_eq!(args.config, Some(PathBuf::from("C:\\tmp\\cfg.json")));
    assert_eq!(args.log_dir, Some(PathBuf::from("C:\\tmp\\logs")));
    assert!(args.withdraw);

    assert!(is_help_or_version_requested(&[
        "zusic-gui".into(),
        "--help".into()
    ]));
    assert!(is_help_or_version_requested(&[
        "zusic-gui".into(),
        "-h".into()
    ]));
    assert!(!is_help_or_version_requested(&[
        "zusic-gui".into(),
        "--withdraw".into()
    ]));
}

#[test]
fn test_logging_ring_buffer_forwards_to_gui_log_drawer() {
    let tmp = TempDir::new().unwrap();
    let bus = Arc::new(zusic_core::EventBus::new());
    let log_cfg = LoggingConfig {
        log_dir: Some(tmp.path().join("logs")),
        enable_file: true,
        enable_stream: true,
        ..Default::default()
    };
    let (subscriber, handle) = build_logging_subscriber(&log_cfg, Some(Arc::clone(&bus))).unwrap();
    tracing::subscriber::with_default(subscriber, || {
        tracing::info!("gui ring buffer test line");
    });

    assert_eq!(handle.ring.get_records().len(), 1);
    assert!(handle.log_file.as_ref().unwrap().exists());

    let service = Arc::new(
        ZusicAppService::builder()
            .event_bus(bus)
            .log_ring(handle.ring)
            .build(),
    );
    let mut app = GuiApp::new_headless(Arc::clone(&service));
    app.pump_events();
    assert!(app
        .log_lines
        .iter()
        .any(|l| l.contains("gui ring buffer test line")));

    // Bounded to MAX_LOG_LINES (1000)
    for i in 0..1050 {
        app.handle_event(AppEvent::Log {
            timestamp: now_epoch_seconds(),
            level: "INFO".to_string(),
            logger_name: "test".to_string(),
            message: format!("line-{i}"),
        });
    }
    assert_eq!(app.log_lines.len(), MAX_LOG_LINES);
    assert!(!app.log_lines.iter().any(|l| l == "line-0"));
    assert!(app.log_lines.iter().any(|l| l == "line-1049"));

    app.shutdown();
}

#[test]
fn test_gui_app_full_e2e_workflow_headless() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    let initial_out = tmp.path().join("initial_out");

    let cover_png = b"\x89PNG\r\n\x1a\nMOCK_PNG_PAYLOAD".to_vec();
    let audio_bytes = b"ID3\x03\x00\x00\x00\x00\x00\x00MOCK_AUDIO_PAYLOAD".to_vec();
    let cover_clone = cover_png.clone();
    let audio_clone = audio_bytes.clone();

    let transport = Arc::new(MockTransport::new(move |req| {
        if req.url.contains("cover") {
            let mut headers = BTreeMap::new();
            headers.insert("Content-Type".to_string(), "image/png".to_string());
            return Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                headers,
                cover_clone.clone(),
            ));
        }
        if req.url.contains("audio") {
            let mut headers = BTreeMap::new();
            headers.insert(
                "Content-Length".to_string(),
                audio_clone.len().to_string(),
            );
            return Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                headers,
                audio_clone.clone(),
            ));
        }
        Ok(TransportResponse::from_bytes(
            200,
            &req.url,
            BTreeMap::new(),
            b"{}".to_vec(),
        ))
    }));

    let cfg = AppConfig {
        work_dir: initial_out.to_string_lossy().into_owned(),
        organize_by_source_and_query: true,
        enabled_sources: vec![
            "NeteaseMusicClient".to_string(),
            "XimalayaMusicClient".to_string(),
        ],
        search_size_per_source: 5,
        default_threads: 2,
        auto_supplement_tags: false,
        ..Default::default()
    };

    let service = Arc::new(
        ZusicAppService::builder()
            .config(cfg)
            .config_path(cfg_path.clone())
            .transport(Arc::clone(&transport) as Arc<dyn HttpTransport>)
            .build(),
    );

    let mut app = GuiApp::new_headless(Arc::clone(&service));
    assert_eq!(app.active_tab, ActiveTab::Search);
    assert_eq!(app.source_metadata.len(), 8);

    // 1. Search flow: trigger search, receive SearchStarted & SearchCompleted
    app.keyword = "blue".to_string();
    let op_id = app.trigger_search().expect("search should start");

    let mut single_track = make_song(
        "NeteaseMusicClient",
        "Blue Bird",
        "ne-101",
        "https://cdn.mock.test/audio/ne-101.mp3",
    );
    single_track.cover_url = Some("https://img.mock.test/cover.png".to_string());
    single_track.lyric = Some("[00:01.00]Habataitara".to_string());

    let mut ep1 = make_song(
        "XimalayaMusicClient",
        "Episode One",
        "xm-ep-1",
        "https://cdn.mock.test/audio/xm-ep-1.m4a",
    );
    ep1.ext = Some("m4a".to_string());
    ep1.parent_folder = Some("Tech Podcast - Host Alice".to_string());

    let mut ep2 = make_song(
        "XimalayaMusicClient",
        "Episode Two",
        "xm-ep-2",
        "https://cdn.mock.test/audio/xm-ep-2.m4a",
    );
    ep2.ext = Some("m4a".to_string());
    ep2.parent_folder = Some("Tech Podcast - Host Alice".to_string());

    let podcast_parent = SongInfo {
        source: Some("XimalayaMusicClient".to_string()),
        song_name: Some("Tech Podcast".to_string()),
        singers: Some("Host Alice".to_string()),
        album: Some("2 Episodes".to_string()),
        duration: Some("11:00".to_string()),
        file_size: Some("8.00 MB".to_string()),
        identifier: Some("xm-alb-1".to_string()),
        episodes: Some(vec![ep1, ep2]),
        ..Default::default()
    };

    // Wait for real background search to complete first, then simulate clean search result set
    assert!(pump_until(
        &mut app,
        |a| a.active_search_id.is_none(),
        Duration::from_secs(5),
    ));

    app.handle_event(AppEvent::SearchCompleted {
        timestamp: now_epoch_seconds(),
        search_id: op_id,
        keyword: "blue".to_string(),
        results: vec![single_track.clone(), podcast_parent],
        errors: BTreeMap::new(),
        cancelled: false,
    });
    assert_eq!(app.search_tab.songs.len(), 2);
    assert_eq!(
        app.search_tab.songs[0].song_name.as_deref(),
        Some("Blue Bird")
    );

    // 2. Select row 0 -> triggers cover fetch via MockTransport -> populates CoverDisplayState::Loaded
    app.search_tab.select_row(0, &service);
    assert!(pump_until(
        &mut app,
        |a| matches!(a.search_tab.cover_display, CoverDisplayState::Loaded { .. }),
        Duration::from_secs(5),
    ));

    // Stale-selection guard: switch to row 1 (no cover), publish late CoverFetched for row 0
    app.search_tab.select_row(1, &service);
    assert_eq!(app.search_tab.cover_display, CoverDisplayState::Empty);
    app.handle_event(AppEvent::CoverFetched {
        timestamp: now_epoch_seconds(),
        identifier: "NeteaseMusicClient:ne-101".to_string(),
        cover_url: "https://img.mock.test/cover.png".to_string(),
        image_bytes: cover_png.clone(),
        mime_type: "image/png".to_string(),
        error: None,
    });
    assert_eq!(app.search_tab.cover_display, CoverDisplayState::Empty);

    // 3. Open EpisodePickerDialog on row 1, choose only Episode Two, confirm download
    assert!(app.open_episode_picker());
    {
        let picker = app.episode_picker.as_mut().unwrap();
        assert_eq!(picker.episodes.len(), 2);
        picker.set_checked_indices(&[1]);
    }
    let ep_tasks = app.confirm_episode_picker().expect("episode enqueue");
    assert_eq!(ep_tasks.len(), 1);
    let ep_task_id = ep_tasks[0].task_id.clone();

    assert!(pump_until(
        &mut app,
        |a| a
            .downloads_tab
            .tasks
            .get(&ep_task_id)
            .is_some_and(|t| t.status == TaskStatus::Completed),
        Duration::from_secs(5),
    ));

    let done_task = service.get_download_task(&ep_task_id).unwrap();
    let out_path = PathBuf::from(done_task.output_path.as_ref().unwrap());
    assert!(out_path.exists());
    assert_eq!(std::fs::read(&out_path).unwrap(), audio_bytes);
    assert_eq!(
        out_path.parent().unwrap().file_name().unwrap(),
        "Tech Podcast - Host Alice"
    );

    // Terminal-state guard: late DownloadProgress must not overwrite Completed status or progress
    app.handle_event(AppEvent::DownloadProgress {
        timestamp: now_epoch_seconds(),
        task_id: ep_task_id.clone(),
        bytes_downloaded: 5,
        total_bytes: 100,
        speed_bps: 10.0,
        progress_pct: 5.0,
    });
    let guarded = app.downloads_tab.tasks.get(&ep_task_id).unwrap();
    assert_eq!(guarded.status, TaskStatus::Completed);
    assert_eq!(guarded.progress_pct, 100.0);

    // 4. PlaylistTab: PlaylistCompleted loads all tracks checked by default & downloads
    let pl_track = make_song(
        "NeteaseMusicClient",
        "Playlist Gem",
        "pl-track-1",
        "https://cdn.mock.test/audio/pl-1.mp3",
    );
    app.handle_event(AppEvent::PlaylistCompleted {
        timestamp: now_epoch_seconds(),
        request_id: "pl-req-1".to_string(),
        source: "NeteaseMusicClient".to_string(),
        playlist_id: "pl-999".to_string(),
        playlist_name: "Mock Favorites".to_string(),
        playlist_url: "https://mock-playlist.test/list/999".to_string(),
        tracks: vec![pl_track],
        failed_count: 0,
        warnings: Vec::new(),
        cancelled: false,
    });
    assert_eq!(app.playlist_tab.tracks.len(), 1);
    assert_eq!(app.playlist_tab.selected_count(), 1);
    assert!(app.playlist_tab.status_text.contains("Mock Favorites"));

    let pl_tasks = app
        .enqueue_selected_playlist_tracks()
        .expect("playlist enqueue");
    assert_eq!(pl_tasks.len(), 1);
    let pl_task_id = pl_tasks[0].task_id.clone();
    assert!(pump_until(
        &mut app,
        |a| a
            .downloads_tab
            .tasks
            .get(&pl_task_id)
            .is_some_and(|t| t.status == TaskStatus::Completed),
        Duration::from_secs(5),
    ));

    // 5. SettingsTab: invalid JSON inline error + valid save & live propagation
    let new_out = tmp.path().join("updated_output");
    app.settings_tab.work_dir = new_out.to_string_lossy().into_owned();
    app.settings_tab.organize_by_source_and_query = false;
    app.settings_tab.search_size_per_source = 3;
    app.settings_tab.default_threads = 4;
    app.settings_tab.http_proxy = "http://127.0.0.1:8888".to_string();

    assert!(app.settings_tab.select_override_target("NeteaseMusicClient"));
    app.settings_tab.ov_headers_json = "{bad json".to_string();
    assert!(app.save_settings().is_err());
    assert_eq!(app.settings_tab.validation_kind, ValidationKind::Error);
    assert!(app
        .settings_tab
        .validation_message
        .contains("Invalid Custom Headers JSON"));

    app.settings_tab.ov_search_size = "1".to_string();
    app.settings_tab.ov_threads = "3".to_string();
    app.settings_tab.ov_shared_cookies = "MUSIC_U=gui_cookie_val; __csrf=xyz".to_string();
    app.settings_tab.sync_shared_cookies();
    app.settings_tab.ov_headers_json = r#"{"X-Gui-Header": "applied-live"}"#.to_string();

    let saved = app.save_settings().expect("valid settings should save");
    assert!(cfg_path.exists());
    let reloaded = AppConfig::load(Some(&cfg_path));
    assert_eq!(reloaded.work_dir, new_out.to_string_lossy());
    assert_eq!(reloaded.default_threads, 4);
    assert_eq!(reloaded.proxy.http, "http://127.0.0.1:8888");
    assert_eq!(
        reloaded.source_overrides["NeteaseMusicClient"]
            .headers
            .get("X-Gui-Header")
            .map(String::as_str),
        Some("applied-live")
    );
    assert_eq!(saved.work_dir, reloaded.work_dir);

    // Subsequent search honors live updated config overrides (headers, cookies, proxy)
    transport.clear_recorded();
    app.keyword = "after_settings".to_string();
    let _op2 = app.trigger_search().unwrap();
    assert!(pump_until(
        &mut app,
        |a| a.active_search_id.is_none(),
        Duration::from_secs(5),
    ));
    let recorded = transport.recorded_requests();
    assert!(!recorded.is_empty());
    assert!(recorded.iter().any(|r| {
        r.headers.get("X-Gui-Header").map(String::as_str) == Some("applied-live")
            && r.cookies.get("MUSIC_U").map(String::as_str) == Some("gui_cookie_val")
            && r.proxies.get("http").map(String::as_str) == Some("http://127.0.0.1:8888")
    }));

    // Subsequent download writes directly into new_out (organize_by_source_and_query = false)
    app.search_tab.set_results(vec![single_track.clone()], "after_settings".to_string());
    app.search_tab.select_all();
    let dl_after = app.enqueue_selected_search_tracks().unwrap();
    assert_eq!(dl_after.len(), 1);
    let after_id = dl_after[0].task_id.clone();
    assert!(pump_until(
        &mut app,
        |a| a
            .downloads_tab
            .tasks
            .get(&after_id)
            .is_some_and(|t| t.status == TaskStatus::Completed),
        Duration::from_secs(5),
    ));
    let after_path = PathBuf::from(
        service
            .get_download_task(&after_id)
            .unwrap()
            .output_path
            .unwrap(),
    );
    assert_eq!(after_path.parent().unwrap(), Path::new(&new_out));

    // 6. Log drawer toggle, dialogs, clear_completed, and idempotent shutdown
    assert!(!app.logs_visible);
    app.toggle_logs();
    assert!(app.logs_visible);

    let detail = TrackDetailDialog::new(single_track);
    assert_eq!(detail.metadata_rows().len(), 14);
    assert!(CookieHelpDialog::HELP_TEXT.contains("Accepted Cookie Formats"));

    let removed = app.downloads_tab.clear_completed(&service);
    assert!(removed >= 2);
    assert!(app.downloads_tab.tasks.is_empty());

    app.shutdown();
    app.shutdown();
    assert!(app.shutdown_called);
}

#[test]
fn test_settings_override_enable_global_cookie_clear_and_cover_lru_eviction() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("cfg_reg.json");
    let cfg = AppConfig {
        work_dir: tmp.path().join("out").to_string_lossy().into_owned(),
        enabled_sources: vec![
            "NeteaseMusicClient".to_string(),
            "QQMusicClient".to_string(),
        ],
        global_cookies: CookieInput::Raw("SESSION=initial_cookie".to_string()),
        ..Default::default()
    };

    let service = Arc::new(
        ZusicAppService::builder()
            .config(cfg)
            .config_path(cfg_path)
            .build(),
    );
    let mut app = GuiApp::new_headless(Arc::clone(&service));

    // 1. Clear global_cookies by clearing ov_search_cookies on "Global" + save_settings
    assert!(app.settings_tab.select_override_target(GLOBAL_OVERRIDE_KEY));
    assert!(app
        .settings_tab
        .ov_search_cookies
        .contains("SESSION=initial_cookie"));
    app.settings_tab.ov_search_cookies.clear();
    app.save_settings().expect("save after clearing global cookies");
    assert!(service.config().global_cookies.is_empty());

    // 2. Disabling QQMusicClient via SettingsTab unchecks top bar & updates enabled_sources
    assert_eq!(app.source_checks.get("QQMusicClient"), Some(&true));
    assert!(app.settings_tab.select_override_target("QQMusicClient"));
    app.settings_tab.ov_enabled = false;
    let saved2 = app.save_settings().expect("save disabled source");
    assert!(!saved2.source_overrides["QQMusicClient"].enabled);
    assert!(!saved2
        .enabled_sources
        .contains(&"QQMusicClient".to_string()));
    assert_eq!(app.source_checks.get("QQMusicClient"), Some(&false));

    // 3. reset_defaults restores top-bar checkboxes for default enabled_sources
    let reset_cfg = app.reset_settings_defaults().expect("reset defaults");
    assert!(reset_cfg
        .enabled_sources
        .contains(&"QQMusicClient".to_string()));
    assert_eq!(app.source_checks.get("QQMusicClient"), Some(&true));

    // 4. Cover LRU cache is bounded to MAX_COVER_CACHE (64) and promotes MRU hits
    let cover_bytes = b"\x89PNG\r\n\x1a\nCOV".to_vec();
    for idx in 0..80 {
        app.handle_event(AppEvent::CoverFetched {
            timestamp: now_epoch_seconds(),
            identifier: format!("NeteaseMusicClient:cov-{idx}"),
            cover_url: format!("https://img.mock.test/{idx}.png"),
            image_bytes: cover_bytes.clone(),
            mime_type: "image/png".to_string(),
            error: None,
        });
    }
    assert_eq!(app.search_tab.cover_cache.len(), MAX_COVER_CACHE);
    assert!(!app
        .search_tab
        .cover_cache
        .contains_key("NeteaseMusicClient:cov-0"));
    assert!(app
        .search_tab
        .cover_cache
        .contains_key("NeteaseMusicClient:cov-79"));

    // Verify LRU MRU promotion explicitly
    let mut lru = CoverLruCache::new(3);
    lru.insert("a".into(), vec![1]);
    lru.insert("b".into(), vec![2]);
    lru.insert("c".into(), vec![3]);
    assert!(lru.get("a").is_some()); // 'a' becomes MRU; 'b' is now LRU
    let evicted = lru.insert("d".into(), vec![4]);
    assert_eq!(evicted.as_deref(), Some("b"));
    assert!(lru.contains_key("a"));
    assert!(!lru.contains_key("b"));
    assert!(lru.contains_key("c"));
    assert!(lru.contains_key("d"));

    // Top bar All / Mainstream 5 quick buttons
    app.select_all_sources();
    assert_eq!(app.selected_sources().len(), 8);
    app.select_mainstream_five();
    assert_eq!(app.selected_sources().len(), 5);

    app.shutdown();
}

#[test]
fn test_pump_events_caps_at_max_events_leaving_remainder_queued() {
    let service = Arc::new(ZusicAppService::with_defaults());
    let mut app = GuiApp::new_headless(Arc::clone(&service));

    let total = MAX_EVENTS_PER_PUMP + 25;
    for i in 0..total {
        service.event_bus().publish(AppEvent::Log {
            timestamp: now_epoch_seconds(),
            level: "INFO".to_string(),
            logger_name: "burst".to_string(),
            message: format!("burst-{i}"),
        });
    }
    assert_eq!(service.event_bus().qsize(), total);

    let drained_first = app.pump_events();
    assert_eq!(drained_first, MAX_EVENTS_PER_PUMP);
    assert_eq!(service.event_bus().qsize(), 25);

    let drained_second = app.pump_events();
    assert_eq!(drained_second, 25);
    assert_eq!(service.event_bus().qsize(), 0);
    assert_eq!(app.log_lines.len(), total);

    app.shutdown();
}

#[test]
fn test_startup_env_check_auto_downloads_and_installs_missing_ffmpeg() {
    use std::io::Write;
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("cfg_env.json");
    let tools_dir = tmp.path().join("tools");
    let work_dir = tmp.path().join("out");
    std::fs::create_dir_all(&work_dir).unwrap();

    let cfg = AppConfig {
        work_dir: work_dir.to_string_lossy().into_owned(),
        auto_check_env_on_startup: true,
        auto_install_missing_deps: true,
        ..Default::default()
    }
    .normalized();

    let payload = b"MZ_GUI_MOCK_FFMPEG_EXE";
    let cursor = std::io::Cursor::new(Vec::new());
    let mut writer = zip::ZipWriter::new(cursor);
    let opts = zip::write::SimpleFileOptions::default();
    let entry_name = if cfg!(windows) {
        "ffmpeg-pkg/bin/ffmpeg.exe"
    } else {
        "ffmpeg-pkg/bin/ffmpeg"
    };
    writer.start_file(entry_name, opts).unwrap();
    writer.write_all(payload).unwrap();
    let zip_bytes = writer.finish().unwrap().into_inner();

    let mut hdrs = BTreeMap::new();
    hdrs.insert("content-length".to_string(), zip_bytes.len().to_string());
    let transport = Arc::new(MockTransport::from_responses(vec![
        Ok(TransportResponse::from_bytes(200, "https://mock.env/ffmpeg.zip", hdrs, zip_bytes)),
    ]));

    let service = Arc::new(
        ZusicAppService::builder()
            .config(cfg)
            .config_path(cfg_path)
            .transport(transport)
            .tools_dir(tools_dir.clone())
            .ffmpeg_download_urls(vec!["https://mock.env/ffmpeg.zip".to_string()])
            .env_search_system_path(false)
            .env_verify_exec(false)
            .build(),
    );

    let mut app = GuiApp::new_headless(Arc::clone(&service));
    app.trigger_startup_env_check();

    // First settles EnvCheckCompleted -> opens dialog & triggers install, then EnvInstallCompleted sets all_ready
    assert!(pump_until(
        &mut app,
        |a| a.env_report.as_ref().is_some_and(|r| r.all_ready),
        Duration::from_secs(5),
    ));

    assert!(app.env_dialog_open);
    assert!(!app.env_install_state.installing);
    assert!(app.env_install_state.error.is_none());
    assert!(app.env_install_state.success_message.is_some());

    let expected_bin = if cfg!(windows) {
        tools_dir.join("ffmpeg.exe")
    } else {
        tools_dir.join("ffmpeg")
    };
    assert!(expected_bin.exists());
    assert_eq!(std::fs::read(&expected_bin).unwrap(), payload);

    app.shutdown();
}
