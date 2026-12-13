//! Real-network latency and availability benchmark for all 8 built-in sources.
//!
//! Marked `#[ignore]` so `cargo test --workspace` stays offline and fast by default.
//! Run explicitly via:
//!   `cargo test -p zusic-app --test live_source_benchmark -- --ignored --nocapture`

use std::collections::BTreeMap;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use zusic_app::ZusicAppService;
use zusic_core::{AppConfig, AppEvent, SearchRequest, SongInfo};

const SOURCES: &[(&str, &str)] = &[
    ("netease", "NeteaseMusicClient"),
    ("qq", "QQMusicClient"),
    ("kugou", "KugouMusicClient"),
    ("kuwo", "KuwoMusicClient"),
    ("migu", "MiguMusicClient"),
    ("qianqian", "QianqianMusicClient"),
    ("bilibili", "BilibiliMusicClient"),
    ("ximalaya", "XimalayaMusicClient"),
];

const KEYWORD: &str = "周杰伦";
const SEARCH_SIZE_PER_SOURCE: usize = 5;
const PER_SOURCE_TIMEOUT: Duration = Duration::from_secs(45);
const CONCURRENT_TIMEOUT: Duration = Duration::from_secs(60);

fn format_sample_track(song: &SongInfo) -> String {
    let title = song.song_name.as_deref().unwrap_or("<none>");
    let artist = song.singers.as_deref().unwrap_or("<none>");
    let bitrate = song
        .bitrate
        .map(|b| format!("{b}kbps"))
        .unwrap_or_else(|| "N/A".to_string());
    let ext = song.ext.as_deref().unwrap_or("<none>");
    let probe_ok = song
        .download_url_status
        .as_ref()
        .map(|s| s.ok)
        .unwrap_or(false);
    let url_present = song
        .download_url
        .as_deref()
        .is_some_and(|u| !u.trim().is_empty());
    let dur = song.duration.as_deref().unwrap_or("<none>");
    let dur_s = song.duration_s.unwrap_or(0);
    format!(
        "title={title:?} artist={artist:?} dur={dur}({dur_s}s) bitrate={bitrate} ext={ext:?} url={url_present} probe_ok={probe_ok}"
    )
}

#[test]
#[ignore = "live network benchmark across all 8 built-in sources"]
fn live_benchmark_all_8_sources() {
    println!(
        "=== ZUSIC LIVE SOURCE BENCHMARK (keyword={KEYWORD:?}, limit={SEARCH_SIZE_PER_SOURCE}) ==="
    );
    println!();
    println!("--- Part A: Individual search_sync (45s per-source guard) ---");

    for &(short_name, source_id) in SOURCES {
        let cfg = AppConfig {
            enabled_sources: vec![source_id.to_string()],
            search_size_per_source: SEARCH_SIZE_PER_SOURCE,
            auto_check_env_on_startup: false,
            ..Default::default()
        };

        let service = Arc::new(ZusicAppService::builder().config(cfg).build());
        let svc_clone = Arc::clone(&service);
        let req = SearchRequest {
            keyword: KEYWORD.to_string(),
            sources: vec![source_id.to_string()],
            search_size_per_source: Some(SEARCH_SIZE_PER_SOURCE),
            ..Default::default()
        };

        let (tx, rx) = mpsc::channel();
        let started = Instant::now();
        std::thread::spawn(move || {
            let res = svc_clone.search_sync(req);
            let _ = tx.send(res);
        });

        match rx.recv_timeout(PER_SOURCE_TIMEOUT) {
            Ok(Ok(songs)) => {
                let elapsed_ms = started.elapsed().as_millis();
                let count = songs.len();
                let status = if count > 0 { "OK" } else { "EMPTY" };
                let sample = songs
                    .first()
                    .map(format_sample_track)
                    .unwrap_or_else(|| "-".to_string());
                println!(
                    "source={short_name} ({source_id}) | elapsed_ms={elapsed_ms} | result_count={count} | status={status} | err=- | sample: {sample}"
                );
            }
            Ok(Err(err)) => {
                let elapsed_ms = started.elapsed().as_millis();
                println!(
                    "source={short_name} ({source_id}) | elapsed_ms={elapsed_ms} | result_count=0 | status=ERR | err={err} | sample: -"
                );
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let elapsed_ms = started.elapsed().as_millis();
                println!(
                    "source={short_name} ({source_id}) | elapsed_ms={elapsed_ms} | result_count=0 | status=TIMEOUT | err=exceeded {}s guard | sample: -",
                    PER_SOURCE_TIMEOUT.as_secs()
                );
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let elapsed_ms = started.elapsed().as_millis();
                println!(
                    "source={short_name} ({source_id}) | elapsed_ms={elapsed_ms} | result_count=0 | status=ERR | err=worker thread disconnected | sample: -"
                );
            }
        }

        service.shutdown(true);
    }

    println!();
    println!("--- Part B: Concurrent all-8-source start_search (60s guard) ---");

    let all_ids: Vec<String> = SOURCES.iter().map(|(_, id)| (*id).to_string()).collect();
    let cfg = AppConfig {
        enabled_sources: all_ids.clone(),
        search_size_per_source: SEARCH_SIZE_PER_SOURCE,
        auto_check_env_on_startup: false,
        ..Default::default()
    };
    println!(
        "Config: default_threads={}, timeout_connect_s={}, timeout_read_s={}, max_retries={}",
        cfg.default_threads, cfg.timeout_connect_s, cfg.timeout_read_s, cfg.max_retries
    );

    let service = ZusicAppService::builder().config(cfg).build();
    let req = SearchRequest {
        keyword: KEYWORD.to_string(),
        sources: all_ids,
        search_size_per_source: Some(SEARCH_SIZE_PER_SOURCE),
        ..Default::default()
    };

    let started = Instant::now();
    let op_id = service
        .start_search(req)
        .expect("start_search should succeed");
    let mut completed = false;
    let mut completed_results: Vec<SongInfo> = Vec::new();
    let mut completed_errors: BTreeMap<String, String> = BTreeMap::new();
    let mut progress_timings: Vec<String> = Vec::new();
    let mut failed_events: Vec<String> = Vec::new();

    while started.elapsed() < CONCURRENT_TIMEOUT {
        let events = service.event_bus().drain(256);
        for ev in events {
            let ms = started.elapsed().as_millis();
            match ev {
                AppEvent::SearchStarted { sources, .. } => {
                    println!("[{ms}ms] SearchStarted: {} sources", sources.len());
                }
                AppEvent::SearchProgress {
                    search_id,
                    source,
                    completed: c,
                    total,
                    message,
                    ..
                } if search_id == op_id => {
                    let line = format!("[{ms}ms] SearchProgress {source}: {c}/{total} ({message})");
                    println!("{line}");
                    progress_timings.push(line);
                }
                AppEvent::SearchSourceCompleted {
                    search_id,
                    source,
                    results,
                    error,
                    timed_out,
                    completed_sources,
                    total_sources,
                    elapsed_ms,
                    ..
                } if search_id == op_id => {
                    let err_txt = error.as_deref().unwrap_or("-");
                    println!(
                        "[{ms}ms] SearchSourceCompleted {source} ({completed_sources}/{total_sources}): count={}, source_elapsed_ms={elapsed_ms}, timed_out={timed_out}, err={err_txt}",
                        results.len()
                    );
                }
                AppEvent::SearchFailed {
                    search_id,
                    source,
                    error_message,
                    error_code,
                    ..
                } if search_id == op_id => {
                    let line =
                        format!("[{ms}ms] SearchFailed {source} [{error_code}]: {error_message}");
                    println!("{line}");
                    failed_events.push(line);
                }
                AppEvent::SearchCompleted {
                    search_id,
                    results,
                    errors,
                    cancelled,
                    ..
                } if search_id == op_id => {
                    println!(
                        "[{ms}ms] SearchCompleted: total_results={}, error_sources={}, cancelled={cancelled}",
                        results.len(),
                        errors.len()
                    );
                    completed = true;
                    completed_results = results;
                    completed_errors = errors;
                }
                _ => {}
            }
        }
        if completed {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    if !completed {
        let ms = started.elapsed().as_millis();
        println!(
            "[{ms}ms] CONCURRENT TIMEOUT: SearchCompleted not received within {}s",
            CONCURRENT_TIMEOUT.as_secs()
        );
        let _ = service.cancel_operation(&op_id);
    }

    let mut per_source_counts: BTreeMap<String, usize> = BTreeMap::new();
    for s in &completed_results {
        let src = s.source.clone().unwrap_or_else(|| "<unknown>".to_string());
        *per_source_counts.entry(src).or_insert(0) += 1;
    }

    println!();
    println!("Concurrent summary:");
    for &(short_name, source_id) in SOURCES {
        let cnt = per_source_counts.get(source_id).copied().unwrap_or(0);
        let err = completed_errors
            .get(source_id)
            .map(String::as_str)
            .unwrap_or("-");
        println!("  {short_name} ({source_id}): count={cnt}, error={err}");
    }

    service.shutdown(true);
}

#[test]
#[ignore = "live network check for NetEase instrumental track durations"]
fn live_netease_instrumental_durations() {
    let cfg = AppConfig {
        enabled_sources: vec!["NeteaseMusicClient".to_string()],
        search_size_per_source: 5,
        auto_check_env_on_startup: false,
        ..Default::default()
    };
    let service = ZusicAppService::builder().config(cfg).build();
    let req = SearchRequest {
        keyword: "Richard Clayderman".to_string(),
        sources: vec!["NeteaseMusicClient".to_string()],
        search_size_per_source: Some(5),
        ..Default::default()
    };
    let songs = service.search_sync(req).expect("live netease search");
    assert!(!songs.is_empty(), "expected at least one NetEase result");
    for s in &songs {
        println!("LIVE INSTRUMENTAL: {}", format_sample_track(s));
        assert_ne!(
            s.duration_s,
            Some(5),
            "instrumental track {:?} regressed to 5s duration",
            s.song_name
        );
        assert!(
            s.duration_s.unwrap_or(0) >= 60,
            "expected full duration >= 60s for {:?}, got {:?}",
            s.song_name,
            s.duration
        );
    }
    service.shutdown(true);
}

#[test]
#[ignore = "live network benchmark for default 3 sources (Netease, QQ, Kuwo) + Standard preview"]
fn live_benchmark_default_three_sources() {
    use zusic_core::QualityPreference;

    let three = zusic_core::default_enabled_sources();
    println!("=== DEFAULT 3-SOURCE CONCURRENT BENCHMARK ({three:?}, keyword=\"晴天\") ===");
    let cfg = AppConfig {
        enabled_sources: three.clone(),
        search_size_per_source: 5,
        auto_check_env_on_startup: false,
        ..Default::default()
    };
    let service = ZusicAppService::builder().config(cfg).build();
    let req = SearchRequest {
        keyword: "晴天".to_string(),
        sources: three,
        search_size_per_source: Some(5),
        ..Default::default()
    };

    let started = Instant::now();
    let op_id = service.start_search(req).expect("start_search");
    let mut results = Vec::new();
    let mut done = false;
    while started.elapsed() < Duration::from_secs(30) {
        for ev in service.event_bus().drain(128) {
            let ms = started.elapsed().as_millis();
            match ev {
                AppEvent::SearchSourceCompleted {
                    search_id,
                    source,
                    results: src_res,
                    elapsed_ms,
                    error,
                    ..
                } if search_id == op_id => {
                    println!(
                        "[{ms}ms] {source}: count={} elapsed={elapsed_ms}ms err={}",
                        src_res.len(),
                        error.as_deref().unwrap_or("-")
                    );
                }
                AppEvent::SearchCompleted {
                    search_id,
                    results: all,
                    errors,
                    ..
                } if search_id == op_id => {
                    println!(
                        "[{ms}ms] SearchCompleted: total={} errors={}",
                        all.len(),
                        errors.len()
                    );
                    results = all;
                    done = true;
                    break;
                }
                _ => {}
            }
        }
        if done {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(done, "3-source concurrent search did not finish in 30s");

    // Measure Standard preview resolution on the first song from each source
    for src in ["NeteaseMusicClient", "QQMusicClient", "KuwoMusicClient"] {
        if let Some(song) = results
            .iter()
            .find(|s| s.source.as_deref() == Some(src))
            .cloned()
        {
            let t0 = Instant::now();
            match service.resolve_playable_sync(&song, Some(QualityPreference::Standard), None) {
                Ok(resolved) => {
                    println!(
                        "Preview Standard resolve ({src}): {}ms | ext={:?} | size={:?}",
                        t0.elapsed().as_millis(),
                        resolved.ext,
                        resolved.file_size_bytes
                    );
                }
                Err(err) => {
                    println!(
                        "Preview Standard resolve ({src}): {}ms | ERR={err}",
                        t0.elapsed().as_millis()
                    );
                }
            }
        }
    }
    service.shutdown(true);
}

#[test]
#[ignore = "live two-stage lazy benchmark for default 3 sources (NetEase + QQ + Kuwo)"]
fn live_benchmark_lazy_default_three_sources() {
    use zusic_core::{default_enabled_sources, QualityPreference};

    let three = default_enabled_sources();
    let cfg = AppConfig {
        enabled_sources: three.clone(),
        search_size_per_source: 5,
        auto_check_env_on_startup: false,
        ..Default::default()
    };
    let service = ZusicAppService::builder().config(cfg).build();
    let req = SearchRequest {
        keyword: "晴天".to_string(),
        sources: three,
        search_size_per_source: Some(5),
        metadata_only: true,
        ..Default::default()
    };
    let started = Instant::now();
    let op_id = service
        .start_search(req)
        .expect("start lazy 3-source search");
    let mut results = Vec::new();
    let mut done = false;
    while started.elapsed() < Duration::from_secs(15) {
        for ev in service.event_bus().drain(128) {
            let ms = started.elapsed().as_millis();
            match ev {
                AppEvent::SearchSourceCompleted {
                    search_id,
                    source,
                    results: sr,
                    error,
                    elapsed_ms,
                    ..
                } if search_id == op_id => {
                    println!(
                        "[LAZY {ms}ms] {source}: count={} source_elapsed_ms={elapsed_ms} err={}",
                        sr.len(),
                        error.as_deref().unwrap_or("-")
                    );
                }
                AppEvent::SearchCompleted {
                    search_id,
                    results: all,
                    errors,
                    ..
                } if search_id == op_id => {
                    println!(
                        "[LAZY {ms}ms] SearchCompleted: total={} errors={}",
                        all.len(),
                        errors.len()
                    );
                    results = all;
                    done = true;
                    break;
                }
                _ => {}
            }
        }
        if done {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    assert!(done, "lazy 3-source search did not finish in 15s");

    for src in ["NeteaseMusicClient", "QQMusicClient", "KuwoMusicClient"] {
        if let Some(song) = results
            .iter()
            .find(|s| s.source.as_deref() == Some(src))
            .cloned()
        {
            assert!(
                song.download_url.is_none(),
                "{src} lazy song should not pre-resolve URL"
            );
            let t0 = Instant::now();
            match service.resolve_playable_sync(&song, Some(QualityPreference::Standard), None) {
                Ok(resolved) => {
                    println!(
                        "Lazy -> Standard resolve ({src}): {}ms | ext={:?} | size={:?} | lyric={}",
                        t0.elapsed().as_millis(),
                        resolved.ext,
                        resolved.file_size_bytes,
                        resolved.lyric.is_some()
                    );
                }
                Err(err) => {
                    println!(
                        "Lazy -> Standard resolve ({src}): {}ms | ERR={err}",
                        t0.elapsed().as_millis()
                    );
                }
            }
        }
    }
    service.shutdown(true);
}
