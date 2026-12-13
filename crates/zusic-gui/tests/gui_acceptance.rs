//! Black-box GUI acceptance tests, workspace dependency/source audits, PE header audit, and live CLI smoke checks.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tempfile::TempDir;

use zusic_app::{HttpTransport, MockTransport, TransportResponse, ZusicAppService};
use zusic_core::{
    build_logging_subscriber, has_valid_stderr_handle, now_epoch_seconds, AppConfig, AppEvent,
    AudioProbeResult, CookieInput, EventBus, LoggingConfig, SongInfo, TaskStatus,
};
use zusic_gui::{
    ActiveTab, CookieHelpDialog, CoverDisplayState, GuiApp, TrackDetailDialog, ValidationKind,
    GLOBAL_OVERRIDE_KEY, MAX_COVER_CACHE, MAX_LOG_LINES,
};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root")
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_rs_files(&p, out);
        } else if p.extension().is_some_and(|e| e == "rs") {
            out.push(p);
        }
    }
}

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

// ============================================================================
// 1. Cargo Metadata Dependency Boundary & Compliance Audit
// ============================================================================

#[test]
fn test_cargo_metadata_dependency_boundaries_and_compliance_audit() {
    let root = workspace_root();
    let root_manifest = root.join("Cargo.toml");
    let metadata = cargo_metadata::MetadataCommand::new()
        .manifest_path(&root_manifest)
        .exec()
        .expect("cargo_metadata exec failed");

    let normal_deps = |pkg_name: &str| -> HashSet<String> {
        let pkg = metadata
            .packages
            .iter()
            .find(|p| p.name == pkg_name)
            .unwrap_or_else(|| panic!("missing workspace package {pkg_name}"));
        pkg.dependencies
            .iter()
            .filter(|d| d.kind == cargo_metadata::DependencyKind::Normal)
            .map(|d| d.name.clone())
            .collect()
    };

    // Crate DAG boundary invariants (SPEC §2.2)
    let core_deps = normal_deps("zusic-core");
    for forbidden in [
        "zusic-net",
        "zusic-sources",
        "zusic-download",
        "zusic-app",
        "zusic-gui",
        "reqwest",
        "eframe",
        "egui",
    ] {
        assert!(
            !core_deps.contains(forbidden),
            "zusic-core must not depend on {forbidden}"
        );
    }

    let net_deps = normal_deps("zusic-net");
    for forbidden in ["zusic-sources", "zusic-download", "zusic-app", "zusic-gui"] {
        assert!(
            !net_deps.contains(forbidden),
            "zusic-net must not depend on {forbidden}"
        );
    }

    let sources_deps = normal_deps("zusic-sources");
    for forbidden in ["zusic-download", "zusic-app", "zusic-gui"] {
        assert!(
            !sources_deps.contains(forbidden),
            "zusic-sources must not depend on {forbidden}"
        );
    }

    let download_deps = normal_deps("zusic-download");
    for forbidden in ["zusic-sources", "zusic-app", "zusic-gui"] {
        assert!(
            !download_deps.contains(forbidden),
            "zusic-download must not depend on {forbidden}"
        );
    }

    let gui_deps = normal_deps("zusic-gui");
    assert!(gui_deps.contains("zusic-core"));
    assert!(gui_deps.contains("zusic-app"));
    for forbidden in [
        "zusic-sources",
        "zusic-net",
        "zusic-download",
        "reqwest",
        "wreq",
        "lofty",
        "m3u8-rs",
    ] {
        assert!(
            !gui_deps.contains(forbidden),
            "zusic-gui must not directly depend on {forbidden}"
        );
    }

    // Workspace-wide forbidden crate scan (zero TUI, HTTP server, WebView/Tauri/Electron)
    let forbidden_crates: HashSet<&str> = [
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

    let mut saw_ring = false;
    let mut saw_aws_lc = false;
    for pkg in &metadata.packages {
        let name = pkg.name.as_str();
        assert!(
            !forbidden_crates.contains(name),
            "Forbidden TUI/server/WebView crate in workspace graph: {name}"
        );
        if name == "ring" {
            saw_ring = true;
        }
        if name == "aws-lc-rs" || name == "aws-lc-sys" {
            saw_aws_lc = true;
        }
    }
    assert!(saw_ring, "Expected `ring` crypto provider in Cargo graph");
    assert!(!saw_aws_lc, "aws-lc-rs / aws-lc-sys must NOT be present");

    // Verify `hyper` does NOT enable the `"server"` feature
    if let Some(resolve) = &metadata.resolve {
        for node in &resolve.nodes {
            if let Some(pkg) = metadata.packages.iter().find(|p| p.id == node.id) {
                if pkg.name == "hyper" {
                    assert!(
                        !node.features.iter().any(|f| f == "server"),
                        "hyper must not enable 'server' feature; features={:?}",
                        node.features
                    );
                }
            }
        }
    }

    // Also audit Cargo.lock directly
    let lock_text = fs::read_to_string(root.join("Cargo.lock")).expect("read Cargo.lock");
    assert!(lock_text.contains("name = \"ring\""));
    assert!(!lock_text.contains("name = \"aws-lc-rs\""));
    assert!(!lock_text.contains("name = \"aws-lc-sys\""));
    for forbidden in forbidden_crates {
        let needle = format!("name = \"{forbidden}\"");
        assert!(
            !lock_text.contains(&needle),
            "Forbidden crate {forbidden} found in Cargo.lock"
        );
    }
}

// ============================================================================
// 2. Workspace Source Audit
// ============================================================================

#[test]
fn test_workspace_source_audit_no_tui_web_webview_and_create_no_window() {
    let root = workspace_root();
    let crates_dir = root.join("crates");
    let mut rs_files = Vec::new();
    for entry in fs::read_dir(&crates_dir).unwrap().flatten() {
        let src_dir = entry.path().join("src");
        if src_dir.is_dir() {
            collect_rs_files(&src_dir, &mut rs_files);
        }
    }
    assert!(
        rs_files.len() >= 20,
        "Expected >=20 workspace source files, found {}",
        rs_files.len()
    );

    let forbidden_tokens = [
        "ratatui::",
        "crossterm::",
        "cursive::",
        "dialoguer::",
        "indicatif::",
        "axum::",
        "actix_web::",
        "tiny_http::",
        "warp::",
        "rocket::",
        "wry::",
        "tauri::",
        "webview2_com::",
    ];
    for path in &rs_files {
        let content = fs::read_to_string(path).unwrap();
        for tok in forbidden_tokens {
            assert!(
                !content.contains(tok),
                "Forbidden token `{tok}` found in {}",
                path.display()
            );
        }
    }

    // Verify CREATE_NO_WINDOW (0x08000000) is set on ffmpeg Command in zusic-download
    let hls_rs = fs::read_to_string(crates_dir.join("zusic-download/src/hls.rs")).unwrap();
    assert!(
        hls_rs.contains("0x0800_0000") || hls_rs.contains("0x08000000"),
        "hls.rs must define CREATE_NO_WINDOW = 0x08000000"
    );
    assert!(
        hls_rs.contains("creation_flags(CREATE_NO_WINDOW)"),
        "hls.rs must apply creation_flags(CREATE_NO_WINDOW) to ffmpeg Command"
    );

    // Verify unconditional #![windows_subsystem = "windows"] in main.rs
    let main_rs = fs::read_to_string(crates_dir.join("zusic-gui/src/main.rs")).unwrap();
    assert!(
        main_rs.contains("#![windows_subsystem = \"windows\"]"),
        "main.rs must declare unconditional #![windows_subsystem = \"windows\"]"
    );
}

// ============================================================================
// 3. Headless GuiApp Full E2E Workflow
// ============================================================================

#[test]
fn test_headless_gui_app_full_e2e_workflow() {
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
        global_cookies: CookieInput::Raw("SESSION=initial_cookie".to_string()),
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

    // 1. Trigger Search & inspect SearchTab results
    app.keyword = "blue".to_string();
    let op_id = app.trigger_search().expect("search should start");
    assert!(pump_until(
        &mut app,
        |a| a.active_search_id.is_none(),
        Duration::from_secs(5),
    ));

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

    app.handle_event(AppEvent::SearchCompleted {
        timestamp: now_epoch_seconds(),
        search_id: op_id,
        keyword: "blue".to_string(),
        results: vec![single_track.clone(), podcast_parent],
        errors: BTreeMap::new(),
        cancelled: false,
    });
    assert_eq!(app.search_tab.songs.len(), 2);

    // 2. Inspect row 0 -> cover fetch + TrackDetailDialog
    app.search_tab.select_row(0, &service);
    assert!(pump_until(
        &mut app,
        |a| matches!(a.search_tab.cover_display, CoverDisplayState::Loaded { .. }),
        Duration::from_secs(5),
    ));
    assert!(app.open_focused_track_detail());
    assert_eq!(app.track_detail.as_ref().unwrap().metadata_rows().len(), 14);
    app.close_dialogs();
    assert!(app.track_detail.is_none());

    // Switch to row 1 (no cover) & verify stale cover event is ignored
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

    // 3. EpisodePickerDialog -> pick Episode Two -> Download completes
    assert!(app.open_episode_picker());
    {
        let picker = app.episode_picker.as_mut().unwrap();
        assert_eq!(picker.episodes.len(), 2);
        picker.set_checked_indices(&[1]);
    }
    let ep_tasks = app.confirm_episode_picker().unwrap();
    assert_eq!(ep_tasks.len(), 1);
    let ep_tid = ep_tasks[0].task_id.clone();
    assert!(pump_until(
        &mut app,
        |a| a
            .downloads_tab
            .tasks
            .get(&ep_tid)
            .is_some_and(|t| t.status == TaskStatus::Completed),
        Duration::from_secs(5),
    ));

    let ep_out = PathBuf::from(
        service
            .get_download_task(&ep_tid)
            .unwrap()
            .output_path
            .unwrap(),
    );
    assert_eq!(fs::read(&ep_out).unwrap(), audio_bytes);
    assert_eq!(
        ep_out.parent().unwrap().file_name().unwrap(),
        "Tech Podcast - Host Alice"
    );

    // DownloadsTab stale DownloadProgress guard on Completed task
    app.handle_event(AppEvent::DownloadProgress {
        timestamp: now_epoch_seconds(),
        task_id: ep_tid.clone(),
        bytes_downloaded: 10,
        total_bytes: 100,
        speed_bps: 1.0,
        progress_pct: 10.0,
    });
    assert_eq!(
        app.downloads_tab.tasks[&ep_tid].status,
        TaskStatus::Completed
    );
    assert_eq!(app.downloads_tab.tasks[&ep_tid].progress_pct, 100.0);

    // 4. PlaylistTab -> load tracks (checked by default) & download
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

    let pl_tasks = app.enqueue_selected_playlist_tracks().unwrap();
    assert_eq!(pl_tasks.len(), 1);
    let pl_tid = pl_tasks[0].task_id.clone();
    assert!(pump_until(
        &mut app,
        |a| a
            .downloads_tab
            .tasks
            .get(&pl_tid)
            .is_some_and(|t| t.status == TaskStatus::Completed),
        Duration::from_secs(5),
    ));
    let removed = app.downloads_tab.clear_completed(&service);
    assert_eq!(removed, 2);
    assert!(app.downloads_tab.tasks.is_empty());

    // 5. SettingsTab: global cookie clear, invalid JSON inline error, override save/reload, reset
    assert!(app.settings_tab.select_override_target(GLOBAL_OVERRIDE_KEY));
    assert!(app
        .settings_tab
        .ov_search_cookies
        .contains("SESSION=initial_cookie"));
    app.settings_tab.ov_search_cookies.clear();
    app.save_settings().expect("clear global cookies");
    assert!(service.config().global_cookies.is_empty());

    assert!(app
        .settings_tab
        .select_override_target("NeteaseMusicClient"));
    app.settings_tab.ov_headers_json = "{bad".to_string();
    assert!(app.save_settings().is_err());
    assert_eq!(app.settings_tab.validation_kind, ValidationKind::Error);

    let new_out = tmp.path().join("updated_output");
    app.settings_tab.work_dir = new_out.to_string_lossy().into_owned();
    app.settings_tab.organize_by_source_and_query = false;
    app.settings_tab.ov_shared_cookies = "MUSIC_U=gui_val".to_string();
    app.settings_tab.sync_shared_cookies();
    app.settings_tab.ov_headers_json = r#"{"X-Gui": "ok"}"#.to_string();
    app.save_settings().expect("save valid settings");

    let reloaded = AppConfig::load(Some(&cfg_path));
    assert_eq!(reloaded.work_dir, new_out.to_string_lossy());
    assert_eq!(
        reloaded.source_overrides["NeteaseMusicClient"]
            .headers
            .get("X-Gui")
            .map(String::as_str),
        Some("ok")
    );

    // Cookie help dialog state
    app.open_cookie_help();
    assert!(app.cookie_help_open);
    assert!(CookieHelpDialog::HELP_TEXT.contains("支持的 Cookie 格式"));
    app.close_dialogs();
    assert!(!app.cookie_help_open);

    // Reset defaults restores enabled sources
    let reset_cfg = app.reset_settings_defaults().unwrap();
    assert!(reset_cfg
        .enabled_sources
        .contains(&"QQMusicClient".to_string()));
    app.select_all_sources();
    assert_eq!(app.selected_sources().len(), 8);
    app.select_mainstream_five();
    assert_eq!(app.selected_sources().len(), 5);

    // 6. 64-entry cover LRU eviction
    for idx in 0..80 {
        app.handle_event(AppEvent::CoverFetched {
            timestamp: now_epoch_seconds(),
            identifier: format!("NeteaseMusicClient:cov-{idx}"),
            cover_url: format!("https://img.mock.test/{idx}.png"),
            image_bytes: cover_png.clone(),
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

    // Verify TrackDetailDialog holds single_track cleanly
    let detail = TrackDetailDialog::new(single_track);
    assert_eq!(detail.metadata_rows().len(), 14);

    app.shutdown();
    app.shutdown();
    assert!(app.shutdown_called);
}

// ============================================================================
// 4. Null-Handle Logger Safety & RingBufferLayer Forwarding
// ============================================================================

#[test]
fn test_null_handle_logger_safety_and_gui_log_drawer() {
    // Calling has_valid_stderr_handle() must never panic under any Windows handle state
    let _valid: bool = has_valid_stderr_handle();

    let tmp = TempDir::new().unwrap();
    let log_dir = tmp.path().join("logs");
    let bus = Arc::new(EventBus::new());
    let log_cfg = LoggingConfig {
        log_dir: Some(log_dir.clone()),
        enable_file: true,
        enable_stream: true,
        ..Default::default()
    };

    let (subscriber, handle) =
        build_logging_subscriber(&log_cfg, Some(Arc::clone(&bus))).expect("build subscriber");
    tracing::subscriber::with_default(subscriber, || {
        tracing::info!("null-handle safe log line");
    });

    assert_eq!(handle.ring.get_records().len(), 1);
    let log_file = handle.log_file.as_ref().expect("log file created");
    assert!(log_file.exists());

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
        .any(|l| l.contains("null-handle safe log line")));
    app.toggle_logs();
    assert!(app.logs_visible);

    for i in 0..(MAX_LOG_LINES + 50) {
        app.handle_event(AppEvent::Log {
            timestamp: now_epoch_seconds(),
            level: "INFO".to_string(),
            logger_name: "test".to_string(),
            message: format!("entry-{i}"),
        });
    }
    assert_eq!(app.log_lines.len(), MAX_LOG_LINES);
    assert!(!app.log_lines.iter().any(|l| l == "entry-0"));

    app.shutdown();
}

// ============================================================================
// 5. Subprocess --help Smoke Test
// ============================================================================

#[test]
fn test_cli_help_subprocess() {
    let exe = env!("CARGO_BIN_EXE_Zusic");
    let output = Command::new(exe)
        .arg("--help")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("spawn zusic-gui --help");

    assert!(
        output.status.success(),
        "zusic-gui --help failed with {:?}; stderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("--withdraw"),
        "expected --withdraw in --help output, got:\n{stdout}"
    );
    assert!(stdout.contains("--config"));
    assert!(stdout.contains("--log-dir"));
}

// ============================================================================
// 6. Subprocess --config ... --log-dir ... --withdraw Live Smoke Test
// ============================================================================

#[test]
fn test_cli_withdraw_live_smoke_subprocess() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("cfg").join("config.json");
    let log_dir = tmp.path().join("logs");

    let exe = env!("CARGO_BIN_EXE_Zusic");
    let mut child = Command::new(exe)
        .arg("--config")
        .arg(&cfg_path)
        .arg("--log-dir")
        .arg(&log_dir)
        .arg("--withdraw")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn zusic-gui --withdraw");

    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        match child.try_wait().expect("try_wait") {
            Some(st) => break st,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("zusic-gui --withdraw hung past 20s timeout");
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };

    let output = child.wait_with_output().unwrap();
    assert!(
        status.success(),
        "zusic-gui --withdraw failed with {:?}; stderr={}",
        status.code(),
        String::from_utf8_lossy(&output.stderr)
    );

    let log_file = log_dir.join("zusic.log");
    assert!(
        log_file.exists(),
        "Expected log file at {}",
        log_file.display()
    );
}

// ============================================================================
// 7. PE Binary Header Audit
// ============================================================================

#[test]
fn test_pe_binary_header_audit() {
    let exe_path = Path::new(env!("CARGO_BIN_EXE_Zusic"));
    let data =
        fs::read(exe_path).unwrap_or_else(|e| panic!("failed to read {}: {e}", exe_path.display()));

    let read_u16 = |off: usize| -> u16 { u16::from_le_bytes([data[off], data[off + 1]]) };
    let read_u32 = |off: usize| -> u32 {
        u32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]])
    };

    // DOS header "MZ"
    assert_eq!(&data[0..2], b"MZ", "Missing MZ DOS header");
    let e_lfanew = read_u32(0x3c) as usize;
    assert_eq!(
        &data[e_lfanew..e_lfanew + 4],
        b"PE\0\0",
        "Missing PE\\0\\0 signature"
    );

    // COFF File Header (20 bytes starting at e_lfanew + 4)
    let coff_off = e_lfanew + 4;
    let num_sections = read_u16(coff_off + 2) as usize;
    let opt_size = read_u16(coff_off + 16) as usize;
    assert!(opt_size >= 96, "Optional header unexpectedly small");

    // Optional Header (starts at coff_off + 20)
    let opt_off = coff_off + 20;
    let opt_magic = read_u16(opt_off);
    assert_eq!(opt_magic, 0x020b, "Expected PE32+ (0x020b) 64-bit binary");

    // Subsystem at OptionalHeader + 68 (Windows GUI == 2)
    let subsystem = read_u16(opt_off + 68);
    assert_eq!(
        subsystem, 2,
        "Expected IMAGE_SUBSYSTEM_WINDOWS_GUI (2), got {subsystem}"
    );

    // Section Headers (each 40 bytes immediately after Optional Header)
    let sec_table_off = opt_off + opt_size;
    let mut found_rsrc = false;
    for i in 0..num_sections {
        let sec_off = sec_table_off + i * 40;
        let name_bytes = &data[sec_off..sec_off + 8];
        let name = std::str::from_utf8(name_bytes)
            .unwrap_or("")
            .trim_end_matches('\0');
        if name == ".rsrc" {
            let virtual_size = read_u32(sec_off + 8);
            let raw_size = read_u32(sec_off + 16);
            assert!(virtual_size > 0, ".rsrc VirtualSize must be > 0");
            assert!(raw_size > 0, ".rsrc SizeOfRawData must be > 0");
            found_rsrc = true;
            break;
        }
    }
    assert!(
        found_rsrc,
        "Missing non-empty .rsrc PE section (embedded icon/manifest)"
    );
}

// ============================================================================
// 8. Liquid Glass UI, No-Spinner Audit & Headless Multi-Tab Render Smoke
// ============================================================================

#[test]
fn test_liquid_glass_no_vsync_spinners_and_headless_render_all_tabs() {
    let root = workspace_root();
    let gui_src = root.join("crates/zusic-gui/src");
    let mut rs_files = Vec::new();
    collect_rs_files(&gui_src, &mut rs_files);

    for path in &rs_files {
        if path.file_name().is_some_and(|n| n == "tests.rs") {
            continue;
        }
        let raw = fs::read_to_string(path).unwrap();
        let prod_code: String = raw
            .split("#[cfg(test)]")
            .next()
            .unwrap_or(&raw)
            .lines()
            .map(|line| line.split("//").next().unwrap_or(line))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !prod_code.contains("ui.spinner("),
            "Forbidden vsync-spinning ui.spinner() found in {}",
            path.display()
        );
        assert!(
            !prod_code.contains(".animate(true)"),
            "Forbidden vsync-spinning .animate(true) found in {}",
            path.display()
        );
    }

    // Simplified Chinese labels check
    assert_eq!(
        ActiveTab::ALL.iter().map(|t| t.title()).collect::<Vec<_>>(),
        vec!["搜索结果", "发现榜单", "歌单解析", "下载管理", "设置"]
    );
    assert_eq!(
        zusic_gui::theme::source_display_name_zh("NeteaseMusicClient", "NetEase"),
        "网易云音乐"
    );
    assert_eq!(
        zusic_gui::theme::task_status_zh(TaskStatus::Tagging),
        "写入标签"
    );
    assert_eq!(zusic_gui::theme::env_stage_zh("extracting"), "正在解压安装");

    // Headless egui render pass across all 4 tabs + EnvCheckDialog
    let tmp = TempDir::new().unwrap();
    let service = Arc::new(
        ZusicAppService::builder()
            .config(AppConfig {
                work_dir: tmp.path().join("out").to_string_lossy().into_owned(),
                ..Default::default()
            })
            .env_search_exe_dir(false)
            .env_search_system_path(false)
            .env_verify_exec(false)
            .build(),
    );
    let mut app = GuiApp::new_headless(Arc::clone(&service));
    app.search_tab.set_results(
        vec![make_song(
            "NeteaseMusicClient",
            "Liquid Track",
            "liq-1",
            "https://cdn.test/liq.mp3",
        )],
        "liquid".to_string(),
    );
    app.playlist_tab.active_request_id = Some("pl-render".to_string());
    app.playlist_tab.progress_completed = 3;
    app.playlist_tab.progress_total = 10;
    app.downloads_tab.add_tasks(vec![
        zusic_core::DownloadTask::new(
            "dl-q".to_string(),
            make_song(
                "QQMusicClient",
                "Queued Track",
                "q1",
                "https://cdn.test/q1.mp3",
            ),
        ),
        {
            let mut t = zusic_core::DownloadTask::new(
                "dl-d".to_string(),
                make_song(
                    "MiguMusicClient",
                    "Active Track",
                    "m1",
                    "https://cdn.test/m1.mp3",
                ),
            );
            t.status = TaskStatus::Downloading;
            t.progress_pct = 62.5;
            t
        },
    ]);

    let ctx = egui::Context::default();
    zusic_gui::theme::apply_theme(&ctx);

    for (idx, tab) in ActiveTab::ALL.iter().enumerate() {
        app.active_tab = *tab;
        let raw = egui::RawInput {
            time: Some(idx as f64 * 0.25),
            ..Default::default()
        };
        let out = ctx.run(raw, |ctx| {
            zusic_gui::theme::paint_liquid_backdrop(ctx);
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.fill(egui::Color32::TRANSPARENT))
                .show(ctx, |ui| match app.active_tab {
                    ActiveTab::Search => {
                        let _ = app.search_tab.ui(ui, &app.service);
                    }
                    ActiveTab::Discover => {
                        let _ = app.discover_tab.ui(
                            ui,
                            &app.service,
                            &app.favorite_keys_cache,
                            &app.search_tab.downloaded_keys,
                            Some(&app.player_bar),
                        );
                    }
                    ActiveTab::Playlist => {
                        let _ = app.playlist_tab.ui(ui, &app.service);
                    }
                    ActiveTab::Downloads => {
                        app.downloads_tab.ui(ui, &app.service);
                    }
                    ActiveTab::Settings => {
                        let _ = app.settings_tab.ui(ui, &app.service);
                    }
                });
            let _ = zusic_gui::EnvCheckDialog::show_with_prep(
                ctx,
                app.env_report.as_ref(),
                &app.env_install_state,
                &app.startup_prep,
            );
        });
        assert!(
            !out.shapes.is_empty(),
            "Expected non-empty rendered shapes for tab {:?}",
            tab
        );
    }

    // Clear active work and confirm idle frame does not trigger 0ms vsync repaint
    app.playlist_tab.active_request_id = None;
    app.downloads_tab.tasks.clear();
    for i in 0..3 {
        let raw = egui::RawInput {
            time: Some(2.0 + i as f64 * 0.2),
            ..Default::default()
        };
        let _ = ctx.run(raw, |ctx| {
            zusic_gui::theme::paint_liquid_backdrop(ctx);
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.fill(egui::Color32::TRANSPARENT))
                .show(ctx, |ui| {
                    let _ = app.search_tab.ui(ui, &app.service);
                });
        });
    }
    let raw_idle = egui::RawInput {
        time: Some(3.0),
        ..Default::default()
    };
    let idle_out = ctx.run(raw_idle, |ctx| {
        zusic_gui::theme::paint_liquid_backdrop(ctx);
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(egui::Color32::TRANSPARENT))
            .show(ctx, |ui| {
                let _ = app.search_tab.ui(ui, &app.service);
            });
    });
    let idle_delay = idle_out
        .viewport_output
        .get(&egui::ViewportId::ROOT)
        .map(|v| v.repaint_delay)
        .unwrap_or(Duration::MAX);
    assert!(
        idle_delay >= Duration::from_secs(60),
        "Idle Liquid Glass render must not request continuous repaints, got {:?}",
        idle_delay
    );

    app.shutdown();
}
