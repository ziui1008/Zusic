//! Headless unit & E2E tests for `zusic-gui`.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tempfile::TempDir;
use zusic_app::{HttpTransport, MockTransport, TransportResponse, ZusicAppService};
use zusic_core::{
    build_logging_subscriber, now_epoch_seconds, AppConfig, AppEvent, AudioProbeResult,
    CookieInput, LoggingConfig, SongInfo, TaskStatus,
};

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
            headers.insert("Content-Length".to_string(), audio_clone.len().to_string());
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

    assert!(app
        .settings_tab
        .select_override_target("NeteaseMusicClient"));
    app.settings_tab.ov_headers_json = "{bad json".to_string();
    assert!(app.save_settings().is_err());
    assert_eq!(app.settings_tab.validation_kind, ValidationKind::Error);
    assert!(app
        .settings_tab
        .validation_message
        .contains("自定义请求头 JSON 无效"));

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
    app.search_tab
        .set_results(vec![single_track.clone()], "after_settings".to_string());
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
    assert!(CookieHelpDialog::HELP_TEXT.contains("支持的 Cookie 格式"));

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
    app.save_settings()
        .expect("save after clearing global cookies");
    assert!(service.config().global_cookies.is_empty());

    // 1b. Typing into ov_shared_cookies ("通用 Cookie") directly without clicking Sync also saves
    app.settings_tab.ov_shared_cookies = "MUSIC_U=typed_in_shared".to_string();
    app.save_settings()
        .expect("save after typing shared global cookie");
    assert_eq!(
        service
            .config()
            .global_cookies
            .to_map()
            .get("MUSIC_U")
            .map(String::as_str),
        Some("typed_in_shared")
    );
    assert!(
        std::mem::size_of::<AppEvent>() <= 300,
        "AppEvent must remain compact after boxing SongInfo, got {} bytes",
        std::mem::size_of::<AppEvent>()
    );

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
    let transport = Arc::new(MockTransport::from_responses(vec![Ok(
        TransportResponse::from_bytes(200, "https://mock.env/ffmpeg.zip", hdrs, zip_bytes),
    )]));

    let service = Arc::new(
        ZusicAppService::builder()
            .config(cfg)
            .config_path(cfg_path)
            .transport(transport)
            .tools_dir(tools_dir.clone())
            .ffmpeg_download_urls(vec!["https://mock.env/ffmpeg.zip".to_string()])
            .env_search_exe_dir(false)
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

#[test]
fn test_r2_four_workflow_progress_states_and_startup_prep_strict_resets() {
    use crate::search_tab::SourceSearchStatus;
    use zusic_core::{DependencyItem, DependencyStatus, EnvironmentReport};

    let tmp = TempDir::new().unwrap();
    let cfg = AppConfig {
        work_dir: tmp.path().join("out").to_string_lossy().into_owned(),
        ..Default::default()
    };
    let service = Arc::new(
        ZusicAppService::builder()
            .config(cfg)
            .env_search_exe_dir(false)
            .env_search_system_path(false)
            .env_verify_exec(false)
            .build(),
    );
    let mut app = GuiApp::new_headless(Arc::clone(&service));

    // --- Workflow 1: Multi-source SearchProgressState + streaming reconciliation ---
    let sources = vec![
        "NeteaseMusicClient".to_string(),
        "QQMusicClient".to_string(),
        "XimalayaMusicClient".to_string(),
    ];
    app.handle_event(AppEvent::SearchStarted {
        timestamp: now_epoch_seconds(),
        search_id: "s-r2".to_string(),
        keyword: "jay".to_string(),
        sources: sources.clone(),
    });
    assert!(app.search_tab.progress.active);
    assert_eq!(app.search_tab.progress.fraction(), 0.0);

    app.handle_event(AppEvent::SearchProgress {
        timestamp: now_epoch_seconds(),
        search_id: "s-r2".to_string(),
        source: "NeteaseMusicClient".to_string(),
        completed: 1,
        total: 2,
        message: "1/2".to_string(),
    });
    assert!(app.search_tab.progress.fraction() > 0.0);

    let streamed_qq = make_song(
        "QQMusicClient",
        "QQ Hit",
        "qq-1",
        "https://cdn.test/qq1.mp3",
    );
    app.handle_event(AppEvent::SearchSourceCompleted {
        timestamp: now_epoch_seconds(),
        search_id: "s-r2".to_string(),
        source: "QQMusicClient".to_string(),
        results: vec![streamed_qq.clone()],
        error: None,
        timed_out: false,
        completed_sources: 1,
        total_sources: 3,
        elapsed_ms: 120,
    });
    assert_eq!(app.search_tab.songs.len(), 1);
    assert!(app.search_tab.progress.had_streaming_results);

    // User checks and focuses streamed QQ row 0 before other sources finish
    app.search_tab.checked[0] = true;
    app.search_tab.focused_index = Some(0);

    let netease_song = make_song(
        "NeteaseMusicClient",
        "Netease Hit",
        "ne-1",
        "https://cdn.test/ne1.mp3",
    );
    app.handle_event(AppEvent::SearchSourceCompleted {
        timestamp: now_epoch_seconds(),
        search_id: "s-r2".to_string(),
        source: "NeteaseMusicClient".to_string(),
        results: vec![netease_song.clone()],
        error: None,
        timed_out: false,
        completed_sources: 2,
        total_sources: 3,
        elapsed_ms: 220,
    });
    app.handle_event(AppEvent::SearchSourceCompleted {
        timestamp: now_epoch_seconds(),
        search_id: "s-r2".to_string(),
        source: "XimalayaMusicClient".to_string(),
        results: Vec::new(),
        error: Some("请求超时 (>15s)".to_string()),
        timed_out: true,
        completed_sources: 3,
        total_sources: 3,
        elapsed_ms: 15000,
    });
    assert_eq!(
        app.search_tab
            .progress
            .source_states
            .get("XimalayaMusicClient"),
        Some(&SourceSearchStatus::TimedOut)
    );
    assert!((app.search_tab.progress.fraction() - 1.0).abs() < 1e-4);

    // Final SearchCompleted reorders to canonical order (Netease at 0, QQ at 1)
    app.handle_event(AppEvent::SearchCompleted {
        timestamp: now_epoch_seconds(),
        search_id: "s-r2".to_string(),
        keyword: "jay".to_string(),
        results: vec![netease_song, streamed_qq],
        errors: BTreeMap::from([("XimalayaMusicClient".to_string(), "timeout".to_string())]),
        cancelled: false,
    });
    assert!(!app.search_tab.progress.active);
    assert_eq!(app.search_tab.songs.len(), 2);
    assert_eq!(app.search_tab.songs[0].identifier.as_deref(), Some("ne-1"));
    assert_eq!(app.search_tab.songs[1].identifier.as_deref(), Some("qq-1"));
    // Reconciliation preserved user's checked flag & remapped focused_index to QQ at index 1
    assert_eq!(app.search_tab.checked, vec![false, true]);
    assert_eq!(app.search_tab.focused_index, Some(1));

    // --- Workflow 2: PlaylistTab progress ---
    app.handle_event(AppEvent::PlaylistStarted {
        timestamp: now_epoch_seconds(),
        request_id: "pl-r2".to_string(),
        playlist_url: "https://music.163.com/playlist?id=1".to_string(),
    });
    assert_eq!(app.playlist_tab.active_request_id.as_deref(), Some("pl-r2"));
    assert_eq!(app.playlist_tab.progress_total, 0);

    app.handle_event(AppEvent::PlaylistProgress {
        timestamp: now_epoch_seconds(),
        request_id: "pl-r2".to_string(),
        source: "NeteaseMusicClient".to_string(),
        completed: 2,
        total: 5,
        message: "2/5".to_string(),
    });
    assert_eq!(app.playlist_tab.progress_completed, 2);
    assert_eq!(app.playlist_tab.progress_total, 5);
    assert!(app.has_active_async_work());

    app.handle_event(AppEvent::PlaylistCompleted {
        timestamp: now_epoch_seconds(),
        request_id: "pl-r2".to_string(),
        source: "NeteaseMusicClient".to_string(),
        playlist_id: "1".to_string(),
        playlist_name: "List".to_string(),
        playlist_url: "https://music.163.com/playlist?id=1".to_string(),
        tracks: vec![
            make_song("NeteaseMusicClient", "T1", "t1", "https://cdn.test/1.mp3"),
            make_song("NeteaseMusicClient", "T2", "t2", "https://cdn.test/2.mp3"),
            make_song("NeteaseMusicClient", "T3", "t3", "https://cdn.test/3.mp3"),
            make_song("NeteaseMusicClient", "T4", "t4", "https://cdn.test/4.mp3"),
            make_song("NeteaseMusicClient", "T5", "t5", "https://cdn.test/5.mp3"),
        ],
        failed_count: 0,
        warnings: Vec::new(),
        cancelled: false,
    });
    assert!(app.playlist_tab.active_request_id.is_none());
    assert_eq!(app.playlist_tab.progress_completed, 5);
    assert_eq!(app.playlist_tab.progress_total, 5);

    // --- Workflow 3: DownloadsTab progress & active task summary ---
    let dl_song = make_song(
        "NeteaseMusicClient",
        "DL",
        "dl-1",
        "https://cdn.test/dl.mp3",
    );
    app.handle_event(AppEvent::DownloadStateChanged {
        timestamp: now_epoch_seconds(),
        task_id: "t-1".to_string(),
        status: TaskStatus::Downloading,
        output_path: None,
        error_message: None,
        warning_message: None,
        song_info: Some(Box::new(dl_song.clone())),
    });
    assert!(app.downloads_tab.has_active_tasks());
    app.handle_event(AppEvent::DownloadProgress {
        timestamp: now_epoch_seconds(),
        task_id: "t-1".to_string(),
        bytes_downloaded: 45,
        total_bytes: 100,
        speed_bps: 1024.0,
        progress_pct: 45.0,
    });
    assert_eq!(app.downloads_tab.summary(), (1, 1, 45.0));

    app.handle_event(AppEvent::DownloadStateChanged {
        timestamp: now_epoch_seconds(),
        task_id: "t-1".to_string(),
        status: TaskStatus::Completed,
        output_path: Some("C:\\tmp\\dl.mp3".to_string()),
        error_message: None,
        warning_message: None,
        song_info: Some(Box::new(dl_song)),
    });
    assert!(!app.downloads_tab.has_active_tasks());
    assert_eq!(app.downloads_tab.summary(), (0, 1, 100.0));

    // --- Workflow 4: StartupPrepState progress & strict checking resets ---
    app.handle_event(AppEvent::EnvCheckProgress {
        timestamp: now_epoch_seconds(),
        stage: "ffmpeg".to_string(),
        completed: 2,
        total: 3,
        message: "正在检测 FFmpeg 组件...".to_string(),
    });
    assert!(app.startup_prep.checking);
    assert_eq!(app.startup_prep.completed, 2);
    assert_eq!(app.startup_prep.total, 3);
    assert!(app.has_active_async_work());

    let ready_report = EnvironmentReport {
        all_ready: true,
        items: vec![DependencyItem {
            id: "ffmpeg".to_string(),
            name: "FFmpeg".to_string(),
            status: DependencyStatus::Ready,
            required: false,
            installable: true,
            path: None,
            version: Some("7.1".to_string()),
            detail: "OK".to_string(),
        }],
        missing_installable_ids: Vec::new(),
        ffmpeg_path: None,
        ffmpeg_version: Some("7.1".to_string()),
    };
    app.handle_event(AppEvent::EnvCheckCompleted {
        timestamp: now_epoch_seconds(),
        report: ready_report,
    });
    assert!(!app.startup_prep.checking);

    // Reset on EnvInstallCompleted
    app.startup_prep.checking = true;
    app.handle_event(AppEvent::EnvInstallCompleted {
        timestamp: now_epoch_seconds(),
        dep_id: "ffmpeg".to_string(),
        success: false,
        installed_path: None,
        version: None,
        error_message: Some("cancelled".to_string()),
        report: None,
    });
    assert!(!app.startup_prep.checking);

    // Reset on shutdown() and on start_environment_check() Err(_)
    app.startup_prep.checking = true;
    app.shutdown();
    assert!(!app.startup_prep.checking);
    app.startup_prep.checking = true;
    app.trigger_env_check(false);
    assert!(!app.startup_prep.checking);
}

#[test]
fn test_r3_repaint_control_idle_vs_active_and_headless_egui_context() {
    use crate::theme::{apply_theme, glass_progress_bar, paint_liquid_backdrop};
    use std::time::Duration;

    let service = Arc::new(
        ZusicAppService::builder()
            .env_search_exe_dir(false)
            .env_search_system_path(false)
            .env_verify_exec(false)
            .build(),
    );
    let mut app = GuiApp::new_headless(Arc::clone(&service));

    // 1. State-machine invariants for has_active_async_work() & next_repaint_hint()
    assert!(!app.has_active_async_work());
    assert_eq!(app.next_repaint_hint(), None);

    service.event_bus().publish(AppEvent::Log {
        timestamp: now_epoch_seconds(),
        level: "INFO".to_string(),
        logger_name: "repaint_test".to_string(),
        message: "queued".to_string(),
    });
    assert_eq!(app.next_repaint_hint(), Some(Duration::ZERO));
    app.pump_events();
    assert_eq!(app.next_repaint_hint(), None);

    app.startup_prep.checking = true;
    assert!(app.has_active_async_work());
    assert_eq!(app.next_repaint_hint(), Some(Duration::from_millis(100)));
    app.startup_prep.checking = false;
    assert_eq!(app.next_repaint_hint(), None);

    // 2. Headless egui::Context::run verifies 0 Hz idle repaint_delay vs ~100ms active
    let ctx = egui::Context::default();
    apply_theme(&ctx);

    let run_frame = |app: &mut GuiApp, time_s: f64| -> Duration {
        let raw = egui::RawInput {
            time: Some(time_s),
            ..Default::default()
        };
        let out = ctx.run(raw, |ctx| {
            paint_liquid_backdrop(ctx);
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.fill(egui::Color32::TRANSPARENT))
                .show(ctx, |ui| {
                    glass_progress_bar(ui, 0.42, "测试进度", 220.0, 18.0);
                    let _ = app.search_tab.ui(ui, &app.service);
                });
            if app.env_dialog_open {
                let _ = crate::dialogs::EnvCheckDialog::show_with_prep(
                    ctx,
                    app.env_report.as_ref(),
                    &app.env_install_state,
                    &app.startup_prep,
                );
            }
            match app.next_repaint_hint() {
                Some(d) if d.is_zero() => ctx.request_repaint(),
                Some(d) => ctx.request_repaint_after(d),
                None => {}
            }
        });
        out.viewport_output
            .get(&egui::ViewportId::ROOT)
            .map(|v| v.repaint_delay)
            .unwrap_or(Duration::MAX)
    };

    // Warm up initial egui layout frames while idle
    for i in 0..3 {
        let _ = run_frame(&mut app, i as f64 * 0.2);
    }
    let idle_delay = run_frame(&mut app, 1.0);
    assert!(
        idle_delay >= Duration::from_secs(60),
        "Idle UI must not schedule high-FPS repaints, got {:?}",
        idle_delay
    );

    // Active progress/startup prep requests <= 100ms (10 Hz) once Window layout settles (not 0ms vsync spin)
    app.startup_prep.checking = true;
    app.env_dialog_open = true;
    let _ = run_frame(&mut app, 1.2);
    let _ = run_frame(&mut app, 1.4);
    let active_delay = run_frame(&mut app, 1.6);
    assert!(
        active_delay > Duration::ZERO && active_delay <= Duration::from_millis(100),
        "Active async UI should request ~100ms repaint, got {:?}",
        active_delay
    );

    app.shutdown();
}

#[test]
fn test_rapid_trigger_search_rejects_late_stale_search_completed_after_new_search_finishes() {
    let transport = Arc::new(MockTransport::new(|req| {
        Ok(TransportResponse::from_bytes(
            200,
            &req.url,
            BTreeMap::new(),
            b"{}".to_vec(),
        ))
    }));
    let cfg = AppConfig {
        enabled_sources: vec![
            "NeteaseMusicClient".to_string(),
            "QQMusicClient".to_string(),
        ],
        ..Default::default()
    };
    let service = Arc::new(
        ZusicAppService::builder()
            .config(cfg)
            .transport(Arc::clone(&transport) as Arc<dyn HttpTransport>)
            .env_search_exe_dir(false)
            .env_search_system_path(false)
            .env_verify_exec(false)
            .build(),
    );
    let mut app = GuiApp::new_headless(Arc::clone(&service));

    // 1. Trigger search 1 ("old") and receive partial streaming result
    app.keyword = "old".to_string();
    let op1 = app.trigger_search().expect("op1 should start");
    app.handle_event(AppEvent::SearchSourceCompleted {
        timestamp: now_epoch_seconds(),
        search_id: op1.clone(),
        source: "NeteaseMusicClient".to_string(),
        results: vec![make_song(
            "NeteaseMusicClient",
            "Old Track",
            "old-1",
            "https://cdn.test/old-1.mp3",
        )],
        error: None,
        timed_out: false,
        completed_sources: 1,
        total_sources: 2,
        elapsed_ms: 15,
    });
    assert_eq!(app.search_tab.songs.len(), 1);

    // 2. Rapidly trigger search 2 ("new"); old rows clear immediately
    app.keyword = "new".to_string();
    let op2 = app.trigger_search().expect("op2 should start");
    assert_ne!(op1, op2);
    assert!(app.search_tab.songs.is_empty());

    // Stale SearchSourceCompleted from op1 while op2 is active is ignored
    app.handle_event(AppEvent::SearchSourceCompleted {
        timestamp: now_epoch_seconds(),
        search_id: op1.clone(),
        source: "QQMusicClient".to_string(),
        results: vec![make_song(
            "QQMusicClient",
            "Stale QQ",
            "stale-qq",
            "https://cdn.test/stale-qq.mp3",
        )],
        error: None,
        timed_out: false,
        completed_sources: 2,
        total_sources: 2,
        elapsed_ms: 25,
    });
    assert!(app.search_tab.songs.is_empty());

    // 3. Search 2 completes -> active_search_id returns to None
    let new_song = make_song(
        "NeteaseMusicClient",
        "New Track",
        "new-1",
        "https://cdn.test/new-1.mp3",
    );
    app.handle_event(AppEvent::SearchSourceCompleted {
        timestamp: now_epoch_seconds(),
        search_id: op2.clone(),
        source: "NeteaseMusicClient".to_string(),
        results: vec![new_song.clone()],
        error: None,
        timed_out: false,
        completed_sources: 1,
        total_sources: 2,
        elapsed_ms: 20,
    });
    app.handle_event(AppEvent::SearchCompleted {
        timestamp: now_epoch_seconds(),
        search_id: op2.clone(),
        keyword: "new".to_string(),
        results: vec![new_song],
        errors: BTreeMap::new(),
        cancelled: false,
    });
    assert!(app.active_search_id.is_none());
    assert_eq!(app.search_tab.current_keyword, "new");
    assert_eq!(app.search_tab.songs.len(), 1);
    assert_eq!(
        app.search_tab.songs[0].song_name.as_deref(),
        Some("New Track")
    );
    let expected_status = app.status_text.clone();

    // 4. Late SearchCompleted from superseded op1 arrives AFTER op2 finished (both non-cancelled & cancelled)
    app.handle_event(AppEvent::SearchCompleted {
        timestamp: now_epoch_seconds(),
        search_id: op1.clone(),
        keyword: "old".to_string(),
        results: vec![make_song(
            "NeteaseMusicClient",
            "Old Track",
            "old-1",
            "https://cdn.test/old-1.mp3",
        )],
        errors: BTreeMap::new(),
        cancelled: false,
    });
    assert_eq!(
        app.search_tab.current_keyword, "new",
        "Late SearchCompleted from superseded op1 must not overwrite op2 keyword"
    );
    assert_eq!(
        app.search_tab.songs[0].song_name.as_deref(),
        Some("New Track"),
        "Late SearchCompleted from superseded op1 must not overwrite op2 results"
    );

    app.handle_event(AppEvent::SearchCompleted {
        timestamp: now_epoch_seconds(),
        search_id: op1,
        keyword: "old".to_string(),
        results: Vec::new(),
        errors: BTreeMap::new(),
        cancelled: true,
    });
    assert_eq!(
        app.status_text, expected_status,
        "Late cancelled SearchCompleted from superseded op1 must not clobber op2 completion status"
    );

    app.shutdown();
}

#[test]
fn test_search_tab_async_cover_decode_and_corrupt_eviction() {
    use std::io::Cursor;

    let mut png_bytes = Vec::new();
    let img = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
        4,
        4,
        image::Rgba([64, 128, 255, 255]),
    ));
    img.write_to(&mut Cursor::new(&mut png_bytes), image::ImageFormat::Png)
        .expect("encode test PNG");

    let ctx = egui::Context::default();
    let mut tab = crate::SearchTab::new();
    tab.active_cover_id = Some("good-1".to_string());
    tab.handle_cover_fetched("good-1", "https://img.test/good.png", &png_bytes, None);

    // 1. Valid PNG decodes off-thread into cover_textures and clears pending flag.
    tab.schedule_cover_decode(Some(&ctx), "good-1", &png_bytes);
    assert!(tab.has_pending_cover_decode());

    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && tab.has_pending_cover_decode() {
        tab.poll_decoded_covers(&ctx);
        std::thread::sleep(Duration::from_millis(10));
    }
    tab.poll_decoded_covers(&ctx);
    assert!(!tab.has_pending_cover_decode());
    assert!(tab.has_decoded_texture("good-1"));

    // 2. Corrupt payload is evicted from cover_cache and marks display Invalid.
    let corrupt = b"not-a-valid-image-payload";
    tab.active_cover_id = Some("bad-1".to_string());
    tab.handle_cover_fetched("bad-1", "https://img.test/bad.png", corrupt, None);
    assert!(tab.cover_cache.contains_key("bad-1"));

    tab.schedule_cover_decode(Some(&ctx), "bad-1", corrupt);
    let deadline2 = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline2 && tab.has_pending_cover_decode() {
        tab.poll_decoded_covers(&ctx);
        std::thread::sleep(Duration::from_millis(10));
    }
    tab.poll_decoded_covers(&ctx);
    assert!(!tab.has_pending_cover_decode());
    assert!(!tab.cover_cache.contains_key("bad-1"));
    assert!(!tab.has_decoded_texture("bad-1"));
    assert_eq!(tab.cover_display, CoverDisplayState::Invalid);
}

#[test]
fn test_settings_tab_non_blocking_folder_picker_polling() {
    let tmp = tempfile::tempdir().unwrap();
    let initial_dir = tmp.path().join("initial");
    let chosen_dir = tmp.path().join("chosen_music");

    let service = Arc::new(
        ZusicAppService::builder()
            .config(AppConfig {
                work_dir: initial_dir.to_string_lossy().into_owned(),
                ..Default::default()
            })
            .env_search_exe_dir(false)
            .env_search_system_path(false)
            .env_verify_exec(false)
            .build(),
    );

    let mut tab = crate::SettingsTab::new(&service);
    assert!(!tab.is_folder_picker_open());

    // 1. Selecting a directory updates work_dir and clears picker state.
    let (tx, rx) = std::sync::mpsc::channel();
    tab.attach_folder_picker_receiver_for_test(rx);
    assert!(tab.is_folder_picker_open());
    assert!(!tab.poll_folder_picker());

    tx.send(Some(chosen_dir.clone())).unwrap();
    assert!(tab.poll_folder_picker());
    assert!(!tab.is_folder_picker_open());
    assert_eq!(tab.work_dir, chosen_dir.to_string_lossy());

    // 2. Cancelling the dialog (None) restores idle state without altering work_dir.
    let (tx2, rx2) = std::sync::mpsc::channel();
    tab.attach_folder_picker_receiver_for_test(rx2);
    assert!(tab.is_folder_picker_open());
    tx2.send(None).unwrap();
    assert!(!tab.poll_folder_picker());
    assert!(!tab.is_folder_picker_open());
    assert_eq!(tab.work_dir, chosen_dir.to_string_lossy());

    service.shutdown(true);
}

#[test]
fn test_gui_paused_task_is_idle_and_history_cache_syncs() {
    let tmp = tempfile::tempdir().unwrap();
    let history_path = tmp.path().join("history.json");

    let song = make_song(
        "NeteaseMusicClient",
        "Cached Song",
        "cached-1",
        "https://cdn.test/cached.mp3",
    );
    let mut initial_store = zusic_core::DownloadHistoryStore::new();
    initial_store.record(zusic_core::DownloadHistoryEntry::from_song_and_path(
        &song,
        r"C:\Music\Cached Song.mp3",
        1024,
        100.0,
    ));
    initial_store.save(Some(&history_path)).unwrap();

    let service = Arc::new(
        ZusicAppService::builder()
            .config(AppConfig {
                work_dir: tmp.path().join("out").to_string_lossy().into_owned(),
                auto_supplement_tags: false,
                ..Default::default()
            })
            .history_path(&history_path)
            .env_search_exe_dir(false)
            .env_search_system_path(false)
            .env_verify_exec(false)
            .build(),
    );

    let mut app = GuiApp::new_headless(Arc::clone(&service));

    // Startup loads history keys into both SearchTab and PlaylistTab.
    let key = zusic_core::song_history_key(&song).unwrap();
    assert!(app.search_tab.downloaded_keys.contains(&key));
    assert!(app.playlist_tab.downloaded_keys.contains(&key));
    assert_eq!(app.downloads_tab.history_count, 1);

    // Paused download task must NOT keep active 10 Hz repaint loop running (stays 0 Hz idle).
    let mut paused_task = zusic_core::DownloadTask::new("t-paused".to_string(), song.clone());
    paused_task.status = TaskStatus::Paused;
    paused_task.progress_pct = 50.0;
    app.downloads_tab.upsert_task(paused_task);
    assert!(!app.downloads_tab.has_active_tasks());
    assert!(!app.has_active_async_work());
    assert_eq!(app.next_repaint_hint(), None);

    app.shutdown();
}

#[test]
fn test_gui_preview_player_bar_lrc_sync_quality_pref_and_zero_hz_on_pause() {
    use zusic_core::{PlaybackStatus, QualityPreference};

    // Build a valid 30-second PCM WAV payload so real rodio/symphonia decoding runs in CI
    // without ever finishing playback prematurely on busy 2-core VMs.
    let sample_rate: u32 = 8000;
    let num_samples: u32 = sample_rate * 30;
    let data_size: u32 = num_samples * 2;
    let mut wav = Vec::with_capacity(44 + data_size as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_size).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_size.to_le_bytes());
    wav.resize(44 + data_size as usize, 0u8);

    let wav_clone = wav.clone();
    let transport = Arc::new(MockTransport::new(move |req| {
        let mut h = BTreeMap::new();
        h.insert("Content-Type".to_string(), "audio/wav".to_string());
        Ok(TransportResponse::from_bytes(
            200,
            &req.url,
            h,
            wav_clone.clone(),
        ))
    }));

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.json");
    let service = Arc::new(
        ZusicAppService::builder()
            .config(AppConfig {
                work_dir: tmp.path().join("out").to_string_lossy().into_owned(),
                auto_supplement_tags: false,
                ..Default::default()
            })
            .config_path(&cfg_path)
            .transport(transport)
            .mock_audio_player(true)
            .env_search_exe_dir(false)
            .env_search_system_path(false)
            .env_verify_exec(false)
            .build(),
    );

    let mut app = GuiApp::new_headless(Arc::clone(&service));

    // Quality preference selector syncs GuiApp, SettingsTab, and persists to config.json.
    assert_eq!(app.quality_preference, QualityPreference::LosslessFirst);
    app.set_quality_preference(QualityPreference::High320k);
    assert_eq!(app.quality_preference, QualityPreference::High320k);
    assert_eq!(
        app.settings_tab.quality_preference,
        QualityPreference::High320k
    );
    assert_eq!(
        AppConfig::load(Some(&cfg_path)).quality_preference,
        QualityPreference::High320k
    );

    // Start preview playback with LRC lyrics.
    let mut song = make_song(
        "NeteaseMusicClient",
        "LRC Demo",
        "lrc-1",
        "https://cdn.test/demo.wav",
    );
    song.ext = Some("wav".to_string());
    song.lyric =
        Some("[00:02.00]First lyric\n[00:12.00]Second lyric\n[00:25.00]Third lyric".into());
    app.search_tab
        .set_results(vec![song.clone()], "demo".to_string());
    app.search_tab.select_row(0, &app.service);
    app.start_preview_song(song);

    let reached_playing = pump_until(
        &mut app,
        |a| a.player_bar.snapshot.status == PlaybackStatus::Playing,
        Duration::from_secs(10),
    );
    assert!(reached_playing, "Preview player should enter Playing state");
    // Drain any leftover queued events before inspecting steady-state repaint hint.
    while app.pump_events() > 0 {}
    assert!(app.has_active_async_work());
    assert_eq!(app.next_repaint_hint(), Some(Duration::from_millis(33)));

    // Seek moves active synchronized LRC line accurately with plenty of headroom before next line.
    app.seek_preview(13_000);
    while app.pump_events() > 0 {}
    let active_line = app.player_bar.active_lrc_line().expect("active lrc line");
    assert_eq!(active_line.0, 1);
    assert_eq!(active_line.1.text, "Second lyric");

    // Headless render of mini player bar, synced lyrics window, and SearchTab inspector succeeds.
    app.player_bar.lyrics_panel_open = true;
    let egui_ctx = egui::Context::default();
    let _ = egui_ctx.run(egui::RawInput::default(), |ctx| {
        app.player_bar.show_bottom_bar(ctx, &app.service);
        egui::CentralPanel::default().show(ctx, |ui| {
            let _ = app
                .search_tab
                .ui_with_player(ui, &app.service, Some(&app.player_bar));
        });
        app.player_bar.show_lyrics_window(ctx, &app.service);
    });

    // Pausing preview immediately drops GUI back to strict 0 Hz idle repaint.
    app.toggle_preview_pause();
    while app.pump_events() > 0 {}
    assert_eq!(app.player_bar.snapshot.status, PlaybackStatus::Paused);
    assert!(!app.has_active_async_work());
    assert_eq!(app.next_repaint_hint(), None);

    app.shutdown();
}

#[test]
fn test_table_sort_filter_and_filtered_selection_preserve_indices() {
    use crate::table_utils::{SortOrder, TrackSortColumn};

    let mut s1 = make_song("NeteaseMusicClient", "Zebra Song", "1", "https://a/1.mp3");
    s1.singers = Some("Charlie".to_string());
    s1.duration_s = Some(240);
    s1.file_size_bytes = Some(4_000_000);
    s1.ext = Some("mp3".to_string());

    let mut s2 = make_song("QQMusicClient", "Alpha Song", "2", "https://a/2.flac");
    s2.singers = Some("Alice".to_string());
    s2.duration_s = Some(180);
    s2.file_size_bytes = Some(30_000_000);
    s2.ext = Some("flac".to_string());

    let mut s3 = make_song("NeteaseMusicClient", "Beta Track", "3", "https://a/3.flac");
    s3.singers = Some("Bob".to_string());
    s3.duration_s = Some(300);
    s3.file_size_bytes = Some(20_000_000);
    s3.ext = Some("flac".to_string());

    let mut tab = crate::SearchTab::new();
    tab.set_results(vec![s1, s2, s3], "test".to_string());

    // Sort by Size: Asc -> Desc -> Default
    tab.sort.toggle(TrackSortColumn::Size);
    assert_eq!(tab.sort.order, SortOrder::Asc);
    assert_eq!(tab.visible_indices(), vec![0, 2, 1]);

    tab.sort.toggle(TrackSortColumn::Size);
    assert_eq!(tab.sort.order, SortOrder::Desc);
    assert_eq!(tab.visible_indices(), vec![1, 2, 0]);

    tab.sort.toggle(TrackSortColumn::Size);
    assert_eq!(tab.sort.column, TrackSortColumn::Default);
    // Default sort is now Smart Ranking: among equal-relevance rank-0 tracks, lossless s2 (idx 1)
    // leads mp3 s1 (idx 0), followed by rank-1 s3 (idx 2).
    assert_eq!(tab.visible_indices(), vec![1, 0, 2]);

    // Live filter by format "flac" + select_all only checks visible matching tracks
    tab.filter_text = "FLAC".to_string();
    assert_eq!(tab.visible_indices(), vec![1, 2]);
    tab.select_all();
    assert_eq!(tab.checked, vec![false, true, true]);
    assert_eq!(tab.selected_count(), 2);

    // Filter by Chinese source display name
    tab.filter_text = "网易云".to_string();
    assert_eq!(tab.visible_indices(), vec![0, 2]);
}

#[test]
fn test_clipboard_playlist_detection_dark_theme_and_global_shortcuts() {
    use zusic_core::ThemeMode;

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.json");
    let transport = Arc::new(MockTransport::new(|req| {
        Ok(TransportResponse::from_bytes(
            200,
            &req.url,
            BTreeMap::new(),
            b"{}".to_vec(),
        ))
    }));
    let service = Arc::new(
        ZusicAppService::builder()
            .config(AppConfig {
                work_dir: tmp.path().join("out").to_string_lossy().into_owned(),
                auto_supplement_tags: false,
                ..Default::default()
            })
            .config_path(&cfg_path)
            .transport(transport)
            .env_search_exe_dir(false)
            .env_search_system_path(false)
            .env_verify_exec(false)
            .build(),
    );

    let mut app = GuiApp::new_headless(Arc::clone(&service));
    let egui_ctx = egui::Context::default();

    // Dark Obsidian Liquid Glass toggle persists to config.json and renders cleanly at 0 Hz idle.
    assert_eq!(app.theme_mode, ThemeMode::Light);
    app.toggle_theme_mode(Some(&egui_ctx));
    assert_eq!(app.theme_mode, ThemeMode::Dark);
    assert_eq!(crate::theme::active_theme_mode(), ThemeMode::Dark);
    assert_eq!(app.settings_tab.theme_mode, ThemeMode::Dark);
    assert_eq!(AppConfig::load(Some(&cfg_path)).theme_mode, ThemeMode::Dark);

    // Detect playlist URL from Chinese share blurb, ignore ordinary search keywords.
    assert!(app.inspect_pasted_text("周杰伦 晴天").is_none());
    let shared = "分享歌单 https://music.163.com/#/playlist?id=998877 （来自@网易云音乐）";
    assert_eq!(
        app.inspect_pasted_text(shared).as_deref(),
        Some("https://music.163.com/#/playlist?id=998877")
    );
    app.dismiss_detected_playlist_url();
    assert!(app.detected_playlist_url.is_none());
    // Same dismissed URL does not re-nag immediately.
    assert!(app.inspect_pasted_text(shared).is_none());

    // Paste event via global shortcuts detects new playlist URL and accepts into Playlist tab.
    let paste_input = egui::RawInput {
        events: vec![egui::Event::Paste(
            "https://y.qq.com/n/ryqq/playlist/123456".to_string(),
        )],
        ..Default::default()
    };
    let _ = egui_ctx.run(paste_input, |ctx| {
        app.handle_global_shortcuts(ctx);
        crate::theme::paint_liquid_backdrop(ctx);
        egui::CentralPanel::default().show(ctx, |ui| {
            let _ = app
                .search_tab
                .ui_with_player(ui, &app.service, Some(&app.player_bar));
            let _ = app
                .playlist_tab
                .ui_with_player(ui, &app.service, Some(&app.player_bar));
            app.downloads_tab.ui(ui, &app.service);
            let _ = app.settings_tab.ui(ui, &app.service);
        });
    });
    assert_eq!(
        app.detected_playlist_url.as_deref(),
        Some("https://y.qq.com/n/ryqq/playlist/123456")
    );

    // Ctrl+A selects all visible songs in Search tab when no text input has focus; Esc clears filter.
    app.search_tab.set_results(
        vec![
            make_song("NeteaseMusicClient", "Moonlight", "1", "https://a/1.mp3"),
            make_song("NeteaseMusicClient", "Starlight", "2", "https://a/2.mp3"),
        ],
        "q".to_string(),
    );
    app.search_tab.filter_text = "Moon".to_string();
    let ctrl_a_input = egui::RawInput {
        modifiers: egui::Modifiers::CTRL,
        events: vec![egui::Event::Key {
            key: egui::Key::A,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::CTRL,
        }],
        ..Default::default()
    };
    let _ = egui_ctx.run(ctrl_a_input, |ctx| {
        app.handle_global_shortcuts(ctx);
    });
    assert_eq!(app.search_tab.checked, vec![true, false]);

    let esc_input = egui::RawInput {
        events: vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
        ..Default::default()
    };
    let _ = egui_ctx.run(esc_input, |ctx| {
        app.handle_global_shortcuts(ctx);
    });
    assert!(app.search_tab.filter_text.is_empty());

    // Restore light theme for parallel tests sharing process-wide active_theme_mode.
    app.set_theme_mode(ThemeMode::Light, Some(&egui_ctx));
    assert!(!app.has_active_async_work());
    assert_eq!(app.next_repaint_hint(), None);

    app.shutdown();
}

#[test]
fn test_modern_accent_persistence_playback_queue_and_immersive_lyrics_render() {
    use crate::player_bar::PlayMode;
    use zusic_core::{AccentColor, PlaybackSnapshot, PlaybackStatus, ThemeMode};

    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    let service = Arc::new(
        ZusicAppService::builder()
            .config_path(&cfg_path)
            .config(AppConfig {
                work_dir: tmp.path().join("out").to_string_lossy().into_owned(),
                ..Default::default()
            })
            .mock_audio_player(true)
            .env_search_exe_dir(false)
            .env_search_system_path(false)
            .env_verify_exec(false)
            .build(),
    );

    let mut app = GuiApp::new_headless(Arc::clone(&service));
    let egui_ctx = egui::Context::default();
    assert_eq!(app.accent_color, AccentColor::Ocean);

    app.set_accent_color(AccentColor::Rose, Some(&egui_ctx));
    assert_eq!(app.accent_color, AccentColor::Rose);
    assert_eq!(crate::theme::active_accent_color(), AccentColor::Rose);
    let reloaded = AppConfig::load(Some(&cfg_path));
    assert_eq!(reloaded.accent_color, AccentColor::Rose);

    // Queue + play mode transitions (ListLoop -> SingleLoop -> Shuffle)
    let songs = vec![
        make_song("NeteaseMusicClient", "Track A", "a", "https://t/a.mp3"),
        make_song("QQMusicClient", "Track B", "b", "https://t/b.mp3"),
        make_song("KugouMusicClient", "Track C", "c", "https://t/c.mp3"),
    ];
    app.player_bar.set_queue(songs.clone(), 0);
    assert_eq!(app.player_bar.play_mode, PlayMode::ListLoop);
    let next1 = app.player_bar.next_song(true).unwrap();
    assert_eq!(next1.song_name.as_deref(), Some("Track B"));
    let prev1 = app.player_bar.prev_song().unwrap();
    assert_eq!(prev1.song_name.as_deref(), Some("Track A"));

    app.player_bar.cycle_play_mode();
    assert_eq!(app.player_bar.play_mode, PlayMode::SingleLoop);
    let auto_same = app.player_bar.next_song(false).unwrap();
    assert_eq!(auto_same.song_name.as_deref(), Some("Track A"));

    app.player_bar.cycle_play_mode();
    assert_eq!(app.player_bar.play_mode, PlayMode::Shuffle);
    let shuf = app.player_bar.next_song(true).unwrap();
    assert_ne!(shuf.song_name.as_deref(), Some("Track A"));

    // Headless render of unified bottom bar + immersive lyrics stage in Dark Rose theme
    app.set_theme_mode(ThemeMode::Dark, Some(&egui_ctx));
    let mut active_song = songs[0].clone();
    active_song.lyric = Some("[00:00.00]First line\n[00:05.00]Second line".to_string());
    app.player_bar.sync_snapshot(PlaybackSnapshot {
        status: PlaybackStatus::Paused,
        song: Some(active_song),
        position_ms: 5200,
        duration_ms: Some(180_000),
        volume: 0.75,
        muted: false,
        can_seek: true,
        ended_naturally: false,
        spectrum: [0.0; 16],
        error: None,
    });
    app.player_bar.lyrics_panel_open = true;
    app.player_bar.queue_popup_open = true;
    let _ = egui_ctx.run(egui::RawInput::default(), |ctx| {
        let _ = app.player_bar.show_unified_bar(ctx, &app.service, None);
        egui::CentralPanel::default().show(ctx, |ui| {
            let _ = app.player_bar.show_immersive_view(ui, &app.service, None);
        });
    });
    assert_eq!(app.next_repaint_hint(), None);

    app.set_theme_mode(ThemeMode::Light, Some(&egui_ctx));
    app.set_accent_color(AccentColor::Ocean, Some(&egui_ctx));
    app.shutdown();
}

#[test]
fn test_p0_auto_advance_on_natural_end_and_gui_p1_regressions() {
    use crate::player_bar::PlayMode;
    use zusic_core::{AppEvent, PlaybackSnapshot, PlaybackStatus};

    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    let service = Arc::new(
        ZusicAppService::builder()
            .config_path(&cfg_path)
            .config(AppConfig {
                work_dir: tmp.path().join("out").to_string_lossy().into_owned(),
                ..Default::default()
            })
            .mock_audio_player(true)
            .env_search_exe_dir(false)
            .env_search_system_path(false)
            .env_verify_exec(false)
            .build(),
    );
    let songs = vec![
        make_song(
            "NeteaseMusicClient",
            "Track One",
            "auto_1",
            "https://t/1.mp3",
        ),
        make_song("QQMusicClient", "Track Two", "auto_2", "https://t/2.mp3"),
    ];
    let mut app = GuiApp::new_headless(Arc::clone(&service));
    app.search_tab
        .set_results(songs.clone(), "test".to_string());
    app.player_bar.set_queue(songs.clone(), 0);
    app.player_bar.play_mode = PlayMode::ListLoop;

    // 1. Playing -> natural Idle (with position_ms reset to 0 by AudioPlayer!) via EventBus
    app.handle_event(AppEvent::PlaybackStateChanged {
        timestamp: 1.0,
        snapshot: Box::new(PlaybackSnapshot {
            status: PlaybackStatus::Playing,
            song: Some(songs[0].clone()),
            position_ms: 179_500,
            duration_ms: Some(180_000),
            volume: 0.85,
            muted: false,
            can_seek: true,
            ended_naturally: false,
            spectrum: [0.0; 16],
            error: None,
        }),
    });
    assert!(!app.player_bar.take_pending_auto_advance());

    app.handle_event(AppEvent::PlaybackStateChanged {
        timestamp: 2.0,
        snapshot: Box::new(PlaybackSnapshot {
            status: PlaybackStatus::Idle,
            song: Some(songs[0].clone()),
            position_ms: 0,
            duration_ms: Some(180_000),
            volume: 0.85,
            muted: false,
            can_seek: false,
            ended_naturally: true,
            spectrum: [0.0; 16],
            error: None,
        }),
    });
    assert!(
        app.player_bar.take_pending_auto_advance(),
        "natural EOF via EventBus must latch auto-advance even when position_ms resets to 0"
    );
    // Repeated sync with same ended snapshot must not double-fire
    assert!(!app.player_bar.sync_snapshot(PlaybackSnapshot {
        status: PlaybackStatus::Idle,
        song: Some(songs[0].clone()),
        position_ms: 0,
        duration_ms: Some(180_000),
        volume: 0.85,
        muted: false,
        can_seek: false,
        ended_naturally: true,
        spectrum: [0.0; 16],
        error: None,
    }));
    let next = app.player_bar.next_song(false).unwrap();
    assert_eq!(next.song_name.as_deref(), Some("Track Two"));

    // 2. Manual stop must NEVER latch auto-advance
    app.player_bar.sync_snapshot(PlaybackSnapshot {
        status: PlaybackStatus::Playing,
        song: Some(songs[1].clone()),
        position_ms: 50_000,
        duration_ms: Some(180_000),
        volume: 0.85,
        muted: false,
        can_seek: true,
        ended_naturally: false,
        spectrum: [0.0; 16],
        error: None,
    });
    app.stop_preview();
    assert!(!app.player_bar.take_pending_auto_advance());

    // 3. Esc Z-Order: closes queue_popup_open BEFORE lyrics_panel_open, and closes source_picker_open
    let egui_ctx = egui::Context::default();
    app.player_bar.lyrics_panel_open = true;
    app.player_bar.queue_popup_open = true;
    app.source_picker_open = true;
    let esc_input = egui::RawInput {
        events: vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
        ..Default::default()
    };
    let _ = egui_ctx.run(esc_input.clone(), |ctx| {
        app.handle_global_shortcuts(ctx);
    });
    assert!(!app.player_bar.queue_popup_open);
    assert!(app.source_picker_open);
    assert!(app.player_bar.lyrics_panel_open);

    let _ = egui_ctx.run(esc_input.clone(), |ctx| {
        app.handle_global_shortcuts(ctx);
    });
    assert!(!app.source_picker_open);
    assert!(app.player_bar.lyrics_panel_open);

    let _ = egui_ctx.run(esc_input, |ctx| {
        app.handle_global_shortcuts(ctx);
    });
    assert!(!app.player_bar.lyrics_panel_open);

    // 4. Failed cover fetch removes identifier from requested_covers so retries can succeed
    app.search_tab.handle_cover_fetched(
        "src:fail1",
        "https://img.test/1.jpg",
        &[],
        Some("timeout"),
    );
    let song_with_cover = SongInfo {
        source: Some("NeteaseMusicClient".to_string()),
        identifier: Some("fail1".to_string()),
        cover_url: Some("https://img.test/1.jpg".to_string()),
        ..Default::default()
    };
    let _ = app
        .search_tab
        .ensure_cover_for_song(&egui_ctx, &app.service, &song_with_cover);
    app.search_tab.handle_cover_fetched(
        "NeteaseMusicClient:fail1",
        "https://img.test/1.jpg",
        &[],
        Some("timeout"),
    );
    assert!(app
        .search_tab
        .cover_texture_for_song(&song_with_cover)
        .is_none());

    app.shutdown();
}

#[test]
fn test_lx_motion_zero_hz_settlement_play_next_favorites_and_cover_palette() {
    use crate::motion::{extract_cover_palette, UiMotionState};

    // 1. Motion engine animates at 16ms during transition and settles cleanly back to 0 Hz idle
    let mut motion = UiMotionState::new();
    assert!(!motion.is_animating());
    motion.immersive.set_target(1.0);
    motion.trigger_tab_fade();
    assert!(motion.is_animating());
    let mut t = 1.0_f64;
    for _ in 0..80 {
        t += 0.016;
        motion.advance(t);
    }
    assert!(
        !motion.is_animating(),
        "motion engine must converge cleanly to exact target so idle GUI returns to 0 Hz"
    );
    assert!((motion.immersive.value() - 1.0).abs() < 1e-4);

    // 2. Dominant cover palette extracts vibrant color from RGBA thumbnail
    let mut rgba = Vec::with_capacity(16 * 16 * 4);
    for _ in 0..(16 * 16) {
        rgba.extend_from_slice(&[240, 72, 110, 255]);
    }
    let (primary, _secondary) = extract_cover_palette(&rgba, 16, 16);
    assert!(primary.r() > 200 && primary.g() < 110);

    // 3. Play Next insertion, per-item queue removal, Favorites & Desktop Lyrics toggle in GuiApp
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    let service = Arc::new(
        ZusicAppService::builder()
            .config_path(&cfg_path)
            .config(AppConfig {
                work_dir: tmp.path().join("out").to_string_lossy().into_owned(),
                ..Default::default()
            })
            .mock_audio_player(true)
            .env_search_exe_dir(false)
            .env_search_system_path(false)
            .env_verify_exec(false)
            .build(),
    );
    let mut app = GuiApp::new_headless(Arc::clone(&service));
    let s1 = make_song("NeteaseMusicClient", "Song A", "a1", "https://t/a.mp3");
    let s2 = make_song("QQMusicClient", "Song B", "b2", "https://t/b.mp3");
    let s3 = make_song("KugouMusicClient", "Song C", "c3", "https://t/c.mp3");

    app.player_bar.set_queue(vec![s1.clone(), s2.clone()], 0);
    app.enqueue_play_next(s3.clone());
    assert_eq!(app.player_bar.queue.len(), 3);
    assert_eq!(
        app.player_bar.queue[1].song_name.as_deref(),
        Some("Song C"),
        "Play Next must insert directly after current index"
    );
    app.player_bar.remove_from_queue(1);
    assert_eq!(app.player_bar.queue.len(), 2);
    assert_eq!(app.player_bar.queue_index, Some(0));

    // Toggle favorite and render LocalPlaylistTab headlessly
    assert!(app.toggle_favorite_song(&s1));
    assert!(app.favorite_keys_cache.len() == 1);
    let fav_pl = app.local_playlists_cache[0].clone();
    let egui_ctx = egui::Context::default();
    let _ = egui_ctx.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            let _ = app.local_playlist_tab.ui(
                ui,
                &fav_pl,
                &app.local_playlists_cache,
                &app.favorite_keys_cache,
                &app.search_tab.downloaded_keys,
                Some(&app.player_bar),
            );
        });
    });

    // Motion transition triggers 16ms repaint hint and returns to None once settled
    app.motion.trigger_tab_fade();
    assert_eq!(app.next_repaint_hint(), Some(Duration::from_millis(16)));
    let mut ts = 1.0_f64;
    for _ in 0..80 {
        ts += 0.016;
        app.motion.advance(ts);
    }
    assert_eq!(app.next_repaint_hint(), None);

    app.shutdown();
}

#[test]
fn test_default_three_sources_standard_preview_download_modal_and_click_outside_dismiss() {
    use zusic_core::QualityPreference;
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    let service = Arc::new(
        ZusicAppService::builder()
            .config_path(&cfg_path)
            .config(AppConfig {
                work_dir: tmp.path().join("out").to_string_lossy().into_owned(),
                ..Default::default()
            })
            .mock_audio_player(true)
            .env_search_exe_dir(false)
            .env_search_system_path(false)
            .env_verify_exec(false)
            .build(),
    );
    let mut app = GuiApp::new_headless(Arc::clone(&service));

    // 1. Default enabled sources are strictly the 3 core sources (Netease, QQ, Kuwo)
    //    and default preview quality is Standard (128k).
    assert_eq!(
        app.selected_sources(),
        vec![
            "NeteaseMusicClient".to_string(),
            "QQMusicClient".to_string(),
            "KuwoMusicClient".to_string(),
        ]
    );
    assert_eq!(
        app.service.config().preview_quality,
        QualityPreference::Standard
    );
    assert_eq!(
        app.settings_tab.preview_quality,
        QualityPreference::Standard
    );

    // Switching to all sources then clicking "默认三源" restores the exact 3 sources.
    app.select_all_sources();
    assert!(app.selected_sources().len() > 3);
    app.select_default_three();
    assert_eq!(
        app.selected_sources(),
        vec![
            "NeteaseMusicClient".to_string(),
            "QQMusicClient".to_string(),
            "KuwoMusicClient".to_string(),
        ]
    );

    // 2. Source picker popover closes immediately on clicking outside blank area.
    let egui_ctx = egui::Context::default();
    let mut frame_input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::pos2(0.0, 0.0),
            egui::vec2(1280.0, 760.0),
        )),
        ..Default::default()
    };
    app.source_picker_open = true;
    let _ = egui_ctx.run(frame_input.clone(), |ctx| {
        app.show_source_picker_popover(ctx);
    });
    assert!(
        app.source_picker_open,
        "source picker stays open without outside click"
    );

    // Simulate a primary pointer press at (40, 400) — well outside the top-right popover.
    frame_input.events = vec![egui::Event::PointerButton {
        pos: egui::pos2(40.0, 400.0),
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    }];
    let _ = egui_ctx.run(frame_input.clone(), |ctx| {
        app.show_source_picker_popover(ctx);
    });
    assert!(
        !app.source_picker_open,
        "clicking outside the source picker must dismiss it immediately"
    );

    // 3. Download request opens the quality modal and clicking outside dismisses it;
    //    re-opening and confirming with Standard updates preference & dispatches cleanly.
    let song = make_song(
        "NeteaseMusicClient",
        "Download Modal Song",
        "dm-1",
        "https://cdn.test/song.mp3",
    );
    app.request_download_with_quality_dialog(vec![song.clone()], "kw".to_string(), false, false);
    assert!(app.pending_download.is_some());

    // First frame renders modal (`opened_this_frame` protects against immediate dismissal)
    frame_input.events.clear();
    let _ = egui_ctx.run(frame_input.clone(), |ctx| {
        app.show_download_quality_dialog(ctx);
    });
    assert!(app.pending_download.is_some());

    // Second frame clicking outside at (20, 20) dismisses the download quality modal
    frame_input.events = vec![egui::Event::PointerButton {
        pos: egui::pos2(20.0, 20.0),
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    }];
    let _ = egui_ctx.run(frame_input, |ctx| {
        app.show_download_quality_dialog(ctx);
    });
    assert!(
        app.pending_download.is_none(),
        "clicking outside download quality modal must dismiss it"
    );

    // Re-open, select Standard, and confirm
    app.request_download_with_quality_dialog(vec![song], "kw".to_string(), false, false);
    if let Some(ref mut req) = app.pending_download {
        req.selected_quality = QualityPreference::Standard;
    }
    app.confirm_pending_download();
    assert!(app.pending_download.is_none());
    assert_eq!(app.quality_preference, QualityPreference::Standard);

    app.shutdown();
}

#[test]
fn test_smart_ranking_match_popularity_original_and_cross_source() {
    use crate::table_utils::{compute_smart_ranked_indices, TableSortState};

    // 0: Cover version
    let mut cover = make_song("KuwoMusicClient", "晴天 (翻唱版)", "c1", "https://t/c.mp3");
    cover.singers = Some("某翻唱歌手".to_string());
    cover.duration_s = Some(260);
    cover.ext = Some("mp3".to_string());

    // 1: Instrumental accompaniment
    let mut inst = make_song("NeteaseMusicClient", "晴天 (伴奏)", "i1", "https://t/i.mp3");
    inst.singers = Some("周杰伦".to_string());
    inst.duration_s = Some(269);
    inst.ext = Some("flac".to_string());

    // 2: 30s VIP preview clip
    let mut clip = make_song("QQMusicClient", "晴天", "cl1", "https://t/cl.mp3");
    clip.singers = Some("周杰伦".to_string());
    clip.duration_s = Some(30);
    clip.ext = Some("mp3".to_string());

    // 3: Studio original with high NetEase pop=100 + lossless + cross-source consensus
    let mut orig_wy = make_song("NeteaseMusicClient", "晴天", "w1", "https://t/w.flac");
    orig_wy.singers = Some("周杰伦".to_string());
    orig_wy.album = Some("叶惠美".to_string());
    orig_wy.duration_s = Some(269);
    orig_wy.ext = Some("flac".to_string());
    orig_wy.raw_data = serde_json::json!({ "search": { "pop": 100 } });

    // 4: Live version
    let mut live = make_song("KuwoMusicClient", "晴天 (Live)", "l1", "https://t/l.flac");
    live.singers = Some("周杰伦".to_string());
    live.duration_s = Some(290);
    live.ext = Some("flac".to_string());

    // 5: Studio original on QQ (creates cross-source consensus with orig_wy)
    let mut orig_qq = make_song("QQMusicClient", "晴天", "q1", "https://t/q.flac");
    orig_qq.singers = Some("周杰伦".to_string());
    orig_qq.album = Some("叶惠美".to_string());
    orig_qq.duration_s = Some(269);
    orig_qq.ext = Some("flac".to_string());

    let songs = vec![cover, inst, clip, orig_wy, live, orig_qq];
    let ranked = compute_smart_ranked_indices(&songs, "晴天", "", TableSortState::default());

    // Studio originals (idx 3 & 5) must lead; Live (idx 4) above 30s clip / cover / instrumental!
    assert_eq!(ranked[0], 3, "high-pop studio original should rank #1");
    assert_eq!(ranked[1], 5, "cross-source studio original should rank #2");
    assert_eq!(
        ranked[2], 4,
        "official Live should outrank 30s clip, cover & instrumental"
    );
    let pos_live = ranked.iter().position(|&i| i == 4).unwrap();
    let pos_cover = ranked.iter().position(|&i| i == 0).unwrap();
    let pos_inst = ranked.iter().position(|&i| i == 1).unwrap();
    assert!(pos_live < pos_cover && pos_live < pos_inst);

    // When the user explicitly searches for "晴天 伴奏", the accompaniment must jump to #1!
    let ranked_inst =
        compute_smart_ranked_indices(&songs, "晴天 伴奏", "", TableSortState::default());
    assert_eq!(
        ranked_inst[0], 1,
        "explicit '伴奏' query should rank accompaniment #1"
    );

    // Real-world regression: NetEase pop=100 covers must NOT outrank Kuwo studio lossless original
    // when covers cite `(原唱 周杰伦)` and the original has a distinct studio album (`叶惠美`).
    let mut wy_cover_1 = make_song("NeteaseMusicClient", "晴天", "wc1", "https://t/wc1.mp3");
    wy_cover_1.singers = Some("Lucky小爱".to_string());
    wy_cover_1.album = Some("晴天".to_string());
    wy_cover_1.duration_s = Some(279);
    wy_cover_1.ext = Some("mp3".to_string());
    wy_cover_1.raw_data = serde_json::json!({ "search": { "pop": 100 } });

    let mut wy_cover_2 = make_song(
        "NeteaseMusicClient",
        "晴天 (原唱 周杰伦)",
        "wc2",
        "https://t/wc2.mp3",
    );
    wy_cover_2.singers = Some("RyaVocal".to_string());
    wy_cover_2.album = Some("晴天".to_string());
    wy_cover_2.duration_s = Some(271);
    wy_cover_2.ext = Some("mp3".to_string());
    wy_cover_2.raw_data = serde_json::json!({ "search": { "pop": 100 } });

    let mut kw_orig = make_song("KuwoMusicClient", "晴天", "ko1", "https://t/ko1.flac");
    kw_orig.singers = Some("周杰伦".to_string());
    kw_orig.album = Some("叶惠美".to_string());
    kw_orig.duration_s = Some(269);
    kw_orig.ext = Some("flac".to_string());

    let mut wy_female = make_song(
        "NeteaseMusicClient",
        "晴天 (女声版)",
        "wf1",
        "https://t/wf1.mp3",
    );
    wy_female.singers = Some("GYBeat".to_string());
    wy_female.duration_s = Some(269);
    wy_female.ext = Some("mp3".to_string());

    let rw = vec![wy_cover_1, wy_cover_2, kw_orig, wy_female];
    let rw_ranked = compute_smart_ranked_indices(&rw, "晴天", "", TableSortState::default());
    assert_eq!(
        rw_ranked[0], 2,
        "Kuwo studio lossless original by 周杰伦 (叶惠美) must rank #1 over NetEase pop=100 covers"
    );
    assert!(
        rw_ranked.iter().position(|&i| i == 1).unwrap() > 1
            && rw_ranked.iter().position(|&i| i == 3).unwrap() > 1,
        "`(原唱 周杰伦)` and `(女声版)` covers must be downranked below original tracks"
    );
}

#[test]
fn test_visible_indices_cache_and_native_episode_picker_render() {
    use crate::dialogs::EpisodePickerDialog;
    use crate::playlist_tab::PlaylistTab;
    use crate::search_tab::SearchTab;
    use crate::table_utils::{SortOrder, TableSortState, TrackSortColumn};

    let mut search = SearchTab::new();
    let mut s1 = make_song("NeteaseMusicClient", "晴天", "id1", "");
    s1.download_url = None;
    s1.singers = Some("周杰伦".to_string());
    s1.album = Some("叶惠美".to_string());
    s1.duration_s = Some(269);
    s1.ext = Some("flac".to_string());

    let mut s2 = make_song("KuwoMusicClient", "晴天 (翻唱版)", "id2", "");
    s2.download_url = None;
    s2.singers = Some("翻唱".to_string());
    s2.duration_s = Some(260);
    s2.ext = Some("mp3".to_string());

    search.set_results(vec![s2.clone(), s1.clone()], "晴天".to_string());
    let first = search.visible_indices();
    let cached = search.visible_indices();
    assert_eq!(first, vec![1, 0], "metadata-only original should rank #1");
    assert_eq!(cached, first);

    search.source_filter = Some("KuwoMusicClient".to_string());
    assert_eq!(search.visible_indices(), vec![0]);

    search.source_filter = None;
    search.filter_text = "叶惠美".to_string();
    assert_eq!(search.visible_indices(), vec![1]);

    search.filter_text.clear();
    search.sort = TableSortState {
        column: TrackSortColumn::Title,
        order: SortOrder::Asc,
    };
    assert_eq!(search.visible_indices(), vec![1, 0]);
    search.sort.order = SortOrder::Desc;
    assert_eq!(search.visible_indices(), vec![0, 1]);

    let mut pl = PlaylistTab::new();
    pl.set_tracks(vec![s2.clone(), s1.clone()]);
    assert_eq!(pl.visible_indices(), vec![0, 1]);
    pl.filter_text = "周杰伦".to_string();
    assert_eq!(pl.visible_indices(), vec![1]);

    // Verify native ScrollArea EpisodePickerDialog renders cleanly without egui_extras
    let parent = SongInfo {
        source: Some("XimalayaMusicClient".to_string()),
        song_name: Some("Native Picker Album".to_string()),
        singers: Some("Host".to_string()),
        episodes: Some(vec![s1, s2]),
        ..Default::default()
    };
    let mut picker = EpisodePickerDialog::new(parent);
    let ctx = egui::Context::default();
    let _ = ctx.run(egui::RawInput::default(), |ctx| {
        let _ = picker.show(ctx);
    });
    assert_eq!(picker.selected_count(), 2);
}

#[test]
fn test_v070_session_restore_export_sanitization_and_desktop_lyrics_geometry() {
    use crate::player_bar::PlayMode;
    use zusic_core::{DesktopLyricsSession, LocalTrackEntry, PlaybackSession, PlaybackStatus};

    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    let service = Arc::new(
        ZusicAppService::builder()
            .config_path(&cfg_path)
            .config(AppConfig {
                work_dir: tmp.path().join("out").to_string_lossy().into_owned(),
                ..Default::default()
            })
            .mock_audio_player(true)
            .env_search_exe_dir(false)
            .env_search_system_path(false)
            .env_verify_exec(false)
            .build(),
    );

    let mut s1 = make_song(
        "NeteaseMusicClient",
        "晴天",
        "song_1",
        "https://secret.signed.example/token=abc123.flac",
    );
    s1.duration_s = Some(269);
    s1.raw_data = serde_json::json!({ "secret_cookie": "MUSIC_U=leak" });
    let mut s2 = make_song(
        "KuwoMusicClient",
        "七里香",
        "song_2",
        "https://secret.signed.example/token=xyz789.mp3",
    );
    s2.duration_s = Some(299);

    let initial_session = PlaybackSession {
        queue: vec![
            LocalTrackEntry::from_song(&s1, 100.0),
            LocalTrackEntry::from_song(&s2, 101.0),
        ],
        queue_index: Some(1),
        position_ms: 83_000,
        volume: 0.62,
        muted: true,
        play_mode: "shuffle".to_string(),
        lyrics_offset_ms: -450,
        lyrics_font_size: 18.0,
        desktop_lyrics: DesktopLyricsSession {
            open: true,
            locked: true,
            font_size: 28.0,
            pos_x: Some(320.0),
            pos_y: Some(740.0),
            width: Some(720.0),
            height: Some(130.0),
            ..Default::default()
        },
    };
    service.save_session(&initial_session).unwrap();

    // Launch normal GuiApp: restores queue, position, volume/mute, lyrics & desktop lyrics without auto-playing
    let mut app = GuiApp::new_headless(Arc::clone(&service));
    assert_eq!(app.player_bar.queue.len(), 2);
    assert_eq!(app.player_bar.queue_index, Some(1));
    assert_eq!(app.player_bar.play_mode, PlayMode::Shuffle);
    assert_eq!(app.player_bar.lyrics_offset_ms, -450);
    assert!((app.player_bar.lyrics_font_size - 18.0).abs() < 0.01);
    assert_eq!(app.player_bar.snapshot.status, PlaybackStatus::Idle);
    assert_eq!(app.player_bar.snapshot.position_ms, 83_000);
    assert_eq!(app.player_bar.pending_resume_position_ms, Some(83_000));
    assert!((app.player_bar.snapshot.volume - 0.62).abs() < 0.02);
    assert!(app.player_bar.snapshot.muted);
    assert!(app.desktop_lyrics.open);
    assert!(app.desktop_lyrics.locked);
    assert_eq!(app.desktop_lyrics.pos, Some([320.0, 740.0]));
    assert_eq!(app.desktop_lyrics.size, Some([720.0, 130.0]));

    // Ensure session persistence strictly sanitizes signed URLs & raw_data
    app.player_bar.queue[0] = s1.clone();
    app.save_playback_session();
    let session_raw = std::fs::read_to_string(tmp.path().join("session.json")).unwrap();
    assert!(!session_raw.contains("token=abc123"));
    assert!(!session_raw.contains("MUSIC_U=leak"));
    assert!(!session_raw.contains("raw_data"));

    // Withdraw mode must suppress desktop lyrics viewport auto-open
    let withdraw_app = GuiApp::new(Arc::clone(&service), true);
    assert!(!withdraw_app.desktop_lyrics.open);
    assert!(!withdraw_app.desktop_lyrics.locked);

    app.shutdown();
}

#[test]
fn test_v070_close_to_tray_state_machine_and_force_quit() {
    use crate::desktop_shell::DesktopCommand;
    use std::sync::atomic::Ordering;

    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    let service = Arc::new(
        ZusicAppService::builder()
            .config_path(&cfg_path)
            .config(AppConfig {
                work_dir: tmp.path().join("out").to_string_lossy().into_owned(),
                close_to_tray: true,
                ..Default::default()
            })
            .mock_audio_player(true)
            .env_search_exe_dir(false)
            .env_search_system_path(false)
            .env_verify_exec(false)
            .build(),
    );

    let mut app = GuiApp::new_headless(Arc::clone(&service));
    let ctx = egui::Context::default();

    // 1. Close button intercepts and minimizes to tray
    assert!(app.handle_close_requested(&ctx));
    assert!(app.hidden_to_tray.load(Ordering::Acquire));
    assert!(!app.force_quit_requested);

    // 2. Tray click restores main window
    app.handle_desktop_command(DesktopCommand::ShowMainWindow, &ctx);
    assert!(!app.hidden_to_tray.load(Ordering::Acquire));

    // 3. Hotkey/Tray toggle desktop lyrics unlocks first when locked
    app.desktop_lyrics.open = true;
    app.desktop_lyrics.locked = true;
    app.handle_desktop_command(DesktopCommand::ToggleDesktopLyrics, &ctx);
    assert!(app.desktop_lyrics.open);
    assert!(!app.desktop_lyrics.locked);
    app.handle_desktop_command(DesktopCommand::ToggleDesktopLyrics, &ctx);
    assert!(!app.desktop_lyrics.open);

    // 4. Tray "QuitApp" sets force_quit_requested so OS close proceeds immediately
    app.handle_desktop_command(DesktopCommand::QuitApp, &ctx);
    assert!(app.force_quit_requested);
    assert!(!app.handle_close_requested(&ctx));

    // 5. When close_to_tray is disabled, close is never intercepted
    app.force_quit_requested = false;
    let mut cfg = service.config();
    cfg.close_to_tray = false;
    service.update_config(cfg, true).unwrap();
    assert!(!app.handle_close_requested(&ctx));

    app.shutdown();
}

#[test]
fn test_v070_consecutive_play_error_auto_skip_circuit_breaker() {
    use zusic_core::{AppEvent, PlaybackSnapshot, PlaybackStatus};

    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    let service = Arc::new(
        ZusicAppService::builder()
            .config_path(&cfg_path)
            .config(AppConfig {
                work_dir: tmp.path().join("out").to_string_lossy().into_owned(),
                auto_skip_on_play_error: true,
                ..Default::default()
            })
            .mock_audio_player(true)
            .env_search_exe_dir(false)
            .env_search_system_path(false)
            .env_verify_exec(false)
            .build(),
    );

    let songs = vec![
        make_song("NeteaseMusicClient", "Bad 1", "b1", "https://t/1.mp3"),
        make_song("QQMusicClient", "Bad 2", "b2", "https://t/2.mp3"),
        make_song("KuwoMusicClient", "Bad 3", "b3", "https://t/3.mp3"),
    ];
    let mut app = GuiApp::new_headless(Arc::clone(&service));
    app.player_bar.set_queue(songs.clone(), 0);

    let push_err = |app: &mut GuiApp, song: &SongInfo| {
        app.handle_event(AppEvent::PlaybackStateChanged {
            timestamp: 1.0,
            snapshot: Box::new(PlaybackSnapshot {
                status: PlaybackStatus::Loading,
                song: Some(song.clone()),
                ..Default::default()
            }),
        });
        app.handle_event(AppEvent::PlaybackStateChanged {
            timestamp: 2.0,
            snapshot: Box::new(PlaybackSnapshot {
                status: PlaybackStatus::Error,
                song: Some(song.clone()),
                error: Some("network error".to_string()),
                ..Default::default()
            }),
        });
    };

    // Up to 3 consecutive failures skip forward cleanly
    push_err(&mut app, &songs[0]);
    assert_eq!(app.player_bar.take_pending_error_skip(3), Some(true));
    assert_eq!(app.player_bar.consecutive_play_errors, 1);

    push_err(&mut app, &songs[1]);
    assert_eq!(app.player_bar.take_pending_error_skip(3), Some(true));
    assert_eq!(app.player_bar.consecutive_play_errors, 2);

    push_err(&mut app, &songs[2]);
    assert_eq!(app.player_bar.take_pending_error_skip(3), Some(true));
    assert_eq!(app.player_bar.consecutive_play_errors, 3);

    // 4th consecutive failure trips the circuit breaker (stops infinite skip loop)
    push_err(&mut app, &songs[0]);
    assert_eq!(app.player_bar.take_pending_error_skip(3), Some(false));
    assert_eq!(app.player_bar.consecutive_play_errors, 4);

    // A successful Playing state resets the consecutive error counter
    app.handle_event(AppEvent::PlaybackStateChanged {
        timestamp: 3.0,
        snapshot: Box::new(PlaybackSnapshot {
            status: PlaybackStatus::Playing,
            song: Some(songs[0].clone()),
            ..Default::default()
        }),
    });
    assert_eq!(app.player_bar.consecutive_play_errors, 0);

    app.shutdown();
}

#[test]
fn test_v070_settings_tab_resident_and_cache_config_roundtrip() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    let service = Arc::new(
        ZusicAppService::builder()
            .config_path(&cfg_path)
            .config(AppConfig {
                work_dir: tmp.path().join("out").to_string_lossy().into_owned(),
                ..Default::default()
            })
            .mock_audio_player(true)
            .env_search_exe_dir(false)
            .env_search_system_path(false)
            .env_verify_exec(false)
            .build(),
    );

    let mut app = GuiApp::new_headless(Arc::clone(&service));
    assert!(app.settings_tab.close_to_tray);
    assert!(app.settings_tab.enable_global_hotkeys);
    assert!(app.settings_tab.enable_smtc);
    assert_eq!(app.settings_tab.preview_cache_max_mb, 512);
    assert!(app.settings_tab.auto_switch_source_on_fail);
    assert!(app.settings_tab.auto_skip_on_play_error);

    app.settings_tab.close_to_tray = false;
    app.settings_tab.enable_global_hotkeys = false;
    app.settings_tab.enable_smtc = false;
    app.settings_tab.preview_cache_max_mb = 1024;
    app.settings_tab.auto_switch_source_on_fail = false;
    app.settings_tab.auto_skip_on_play_error = false;
    let saved = app.save_settings().unwrap();
    assert!(!saved.close_to_tray);
    assert!(!saved.enable_global_hotkeys);
    assert!(!saved.enable_smtc);
    assert_eq!(saved.preview_cache_max_mb, 1024);
    assert!(!saved.auto_switch_source_on_fail);
    assert!(!saved.auto_skip_on_play_error);

    let reloaded = AppConfig::load(Some(&cfg_path));
    assert!(!reloaded.close_to_tray);
    assert!(!reloaded.enable_global_hotkeys);
    assert!(!reloaded.enable_smtc);
    assert_eq!(reloaded.preview_cache_max_mb, 1024);
    assert!(!reloaded.auto_switch_source_on_fail);
    assert!(!reloaded.auto_skip_on_play_error);

    // Verify SettingsTab UI renders cleanly in headless mode without panic or spinners
    let ctx = egui::Context::default();
    let _ = ctx.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            let _ = app.settings_tab.ui(ui, &app.service);
        });
    });

    app.shutdown();
}

#[test]
fn test_v075_v080_discover_bilingual_lyrics_playlist_io_and_phase3_settings() {
    use zusic_core::{
        CustomResolverConfig, FilenameConflictPolicy, PlaybackSnapshot, PlaybackStatus,
    };

    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    let service = Arc::new(
        ZusicAppService::builder()
            .config_path(&cfg_path)
            .config(AppConfig {
                work_dir: tmp.path().join("out").to_string_lossy().into_owned(),
                ..Default::default()
            })
            .mock_audio_player(true)
            .env_search_exe_dir(false)
            .env_search_system_path(false)
            .env_verify_exec(false)
            .build(),
    );

    let mut app = GuiApp::new_headless(Arc::clone(&service));

    // 1. Bilingual LRC parsing & desktop lyrics customization persistence
    let mut song = make_song(
        "NeteaseMusicClient",
        "Lemon",
        "536622304",
        "https://t/1.mp3",
    );
    song.lyric = Some(
        "[00:01.00]夢ならばどれほどよかったでしょう\n[00:05.00]未だにあなたのことを夢にみる"
            .to_string(),
    );
    song.lyric_translation =
        Some("[00:01.00]如果这一切都是梦境该有多好\n[00:05.00]至今仍会在梦中见到你".to_string());
    app.player_bar.sync_snapshot(PlaybackSnapshot {
        status: PlaybackStatus::Paused,
        song: Some(song.clone()),
        position_ms: 1500,
        duration_ms: Some(255_000),
        volume: 0.85,
        muted: false,
        can_seek: true,
        ended_naturally: false,
        spectrum: [0.0; 16],
        error: None,
    });
    assert_eq!(app.player_bar.parsed_lrc.len(), 2);
    assert_eq!(
        app.player_bar.parsed_lrc[0].translation.as_deref(),
        Some("如果这一切都是梦境该有多好")
    );

    app.desktop_lyrics.open = true;
    app.desktop_lyrics.show_translation = false;
    app.desktop_lyrics.dual_line = false;
    app.desktop_lyrics.cycle_color_preset();
    app.desktop_lyrics.cycle_opacity();
    app.save_playback_session();

    let reloaded_app = GuiApp::new_headless(Arc::clone(&service));
    assert!(!reloaded_app.desktop_lyrics.show_translation);
    assert!(!reloaded_app.desktop_lyrics.dual_line);
    assert_eq!(reloaded_app.desktop_lyrics.color_preset, "pure_white");
    assert!((reloaded_app.desktop_lyrics.opacity - 0.88).abs() < 0.02);

    // 2. Playlist save + export/import (.lxmc & .m3u8) round-trip through service
    let saved_pl = service
        .save_tracks_as_local_playlist("榜单收藏", &[song.clone()])
        .unwrap();
    let lxmc_path = tmp.path().join("export.lxmc");
    let exported_cnt = service
        .export_local_playlist_to_path(&saved_pl.id, &lxmc_path)
        .unwrap();
    assert_eq!(exported_cnt, 1);
    let imported_pl = service.import_local_playlist_from_path(&lxmc_path).unwrap();
    assert_eq!(imported_pl.tracks.len(), 1);
    assert_eq!(imported_pl.tracks[0].song_name, "Lemon");

    // 3. Phase 2 & Phase 3 settings round-trip (naming template, conflict policy, custom resolver, health reset)
    app.settings_tab.download_filename_template = "{artist}/{title} - {album}".to_string();
    app.settings_tab.filename_conflict_policy = FilenameConflictPolicy::Skip;
    app.settings_tab.show_bilingual_lyrics = false;
    app.settings_tab.audio_output_device = Some("Test Headphones".to_string());
    app.settings_tab
        .custom_resolvers
        .push(CustomResolverConfig {
            name: "SelfHosted".to_string(),
            url_template: "https://self.test/api?id={id}".to_string(),
            url_json_path: "data.url".to_string(),
            ..Default::default()
        });
    let saved_cfg = app.save_settings().unwrap();
    assert_eq!(
        saved_cfg.download_filename_template,
        "{artist}/{title} - {album}"
    );
    assert_eq!(
        saved_cfg.filename_conflict_policy,
        FilenameConflictPolicy::Skip
    );
    assert!(!saved_cfg.show_bilingual_lyrics);
    assert_eq!(
        saved_cfg.audio_output_device.as_deref(),
        Some("Test Headphones")
    );
    assert_eq!(saved_cfg.custom_resolvers.len(), 1);

    // EndpointHealthTracker snapshot & manual circuit reset
    let _ = service.endpoint_health_snapshots();
    service.reset_endpoint_health(None);

    // Headless render of Discover tab + Settings tab with populated tracks/resolvers
    app.discover_tab.tracks = vec![song];
    let ctx = egui::Context::default();
    let _ = ctx.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            let _ = app.discover_tab.ui(
                ui,
                &app.service,
                &app.favorite_keys_cache,
                &app.search_tab.downloaded_keys,
                Some(&app.player_bar),
            );
            let _ = app.settings_tab.ui(ui, &app.service);
        });
    });

    app.shutdown();
}

#[test]
fn discover_tab_renders_compact_multi_row_list_without_vertical_explosion() {
    use std::collections::HashMap;

    fn collect_text_positions(shape: &egui::Shape, out: &mut HashMap<String, Vec<(f32, f32)>>) {
        match shape {
            egui::Shape::Text(t) => {
                out.entry(t.galley.text().to_string())
                    .or_default()
                    .push((t.pos.x, t.pos.y));
            }
            egui::Shape::Vec(shapes) => {
                for s in shapes {
                    collect_text_positions(s, out);
                }
            }
            _ => {}
        }
    }

    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    let service = Arc::new(
        ZusicAppService::builder()
            .config_path(&cfg_path)
            .config(AppConfig {
                work_dir: tmp.path().join("out").to_string_lossy().into_owned(),
                ..Default::default()
            })
            .mock_audio_player(true)
            .env_search_exe_dir(false)
            .env_search_system_path(false)
            .env_verify_exec(false)
            .build(),
    );
    let mut app = GuiApp::new_headless(Arc::clone(&service));

    app.discover_tab.tracks = (1..=20)
        .map(|i| SongInfo {
            source: Some("NeteaseMusicClient".to_string()),
            identifier: Some(format!("chart_id_{i}")),
            song_name: Some(format!("榜单热曲 {i}")),
            singers: Some(format!("歌手 {i}")),
            album: Some(format!("专辑 {i}")),
            duration_s: Some(200 + i as u64),
            duration: Some(format!("00:03:{:02}", 20 + i)),
            ..Default::default()
        })
        .collect();

    let ctx = egui::Context::default();
    let screen_rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960.0, 640.0));

    // Advance several frames so ScrollArea measurements and scrollbar fade settle cleanly.
    let mut out = None;
    for frame in 0..4 {
        let raw = egui::RawInput {
            screen_rect: Some(screen_rect),
            time: Some(frame as f64 * 0.5),
            ..Default::default()
        };
        out = Some(ctx.run(raw, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let _ = app.discover_tab.ui(
                    ui,
                    &app.service,
                    &app.favorite_keys_cache,
                    &app.search_tab.downloaded_keys,
                    Some(&app.player_bar),
                );
            });
        }));
    }
    let out = out.unwrap();

    let mut positions: HashMap<String, Vec<(f32, f32)>> = HashMap::new();
    for clipped in &out.shapes {
        collect_text_positions(&clipped.shape, &mut positions);
    }

    // Verify multiple consecutive rows render visibly inside the 640px viewport (not 1 giant row)
    let mut rank_ys = Vec::new();
    for rank in 1..=6 {
        let label = format!("{rank:02}");
        let coords = positions.get(&label).unwrap_or_else(|| {
            panic!("expected discover row rank `{label}` to be rendered in viewport")
        });
        rank_ys.push(coords[0].1);
    }

    // Row 01 must start cleanly below the switcher card + header, not vertically centered mid-screen
    assert!(
        rank_ys[0] < 240.0,
        "row 01 y={} was pushed too far down (possible vertical centering explosion)",
        rank_ys[0]
    );

    // Consecutive row stride must match ~44px row_h + vertical item_spacing
    for pair in rank_ys.windows(2) {
        let dy = pair[1] - pair[0];
        assert!(
            (40.0..=56.0).contains(&dy),
            "unexpected vertical stride between consecutive discover rows: dy={dy} (ys={rank_ys:?})"
        );
    }

    // Verify 0 Hz idle repaint contract is preserved
    let repaint_delay = out
        .viewport_output
        .get(&egui::ViewportId::ROOT)
        .map(|v| v.repaint_delay)
        .unwrap_or_default();
    assert!(
        !repaint_delay.is_zero(),
        "discover tab should stay 0 Hz idle when not animating, got repaint_delay={repaint_delay:?}"
    );

    app.shutdown();
}
