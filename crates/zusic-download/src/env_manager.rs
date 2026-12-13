//! Runtime environment checks and automatic FFmpeg dependency installer.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use zusic_core::{
    default_log_dir, default_tools_dir, AppError, DependencyItem, DependencyStatus,
    EnvironmentReport, ErrorCode, RequestOverrides, RequestPhase,
};
use zusic_net::{HttpClient, HttpRequestOptions};

use crate::hls::{find_ffmpeg_in_path, CREATE_NO_WINDOW};

pub const DEFAULT_FFMPEG_MIRRORS: &[&str] = &[
    "https://registry.npmmirror.com/-/binary/ffmpeg-static/b6.0/ffmpeg-win32-x64",
    "https://github.com/eugeneware/ffmpeg-static/releases/download/b6.0/ffmpeg-win32-x64",
];

/// Pinned SHA-256 digests for version-immutable FFmpeg mirror URLs.
pub fn pinned_sha256_for_url(url: &str) -> Option<&'static str> {
    match url.trim() {
        "https://registry.npmmirror.com/-/binary/ffmpeg-static/b6.0/ffmpeg-win32-x64"
        | "https://github.com/eugeneware/ffmpeg-static/releases/download/b6.0/ffmpeg-win32-x64" => {
            Some("e9fd5e711debab9d680955fc1e38a2c1160fd280b144476cc3f62bc43ef49db1")
        }
        _ => None,
    }
}

fn sha256_file_hex(path: &Path) -> Result<String, AppError> {
    let mut f = fs::File::open(path).map_err(|e| {
        AppError::new(
            ErrorCode::DownloadFailed,
            format!(
                "Failed opening {} for SHA-256 verification: {e}",
                path.display()
            ),
        )
    })?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = io::Read::read(&mut f, &mut buf).map_err(|e| {
            AppError::new(
                ErrorCode::DownloadFailed,
                format!(
                    "Failed reading {} for SHA-256 verification: {e}",
                    path.display()
                ),
            )
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

pub type EnvProgressCallback = Arc<dyn Fn(&str, u64, u64, f64) + Send + Sync>;

fn ffmpeg_binary_name() -> &'static str {
    if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    }
}

/// Resolve `ffmpeg` across managed `tools_dir`, executable directory, and `PATH`.
pub fn resolve_ffmpeg_path(tools_dir: Option<&Path>) -> Option<PathBuf> {
    resolve_ffmpeg_path_with_search(tools_dir, true, true)
}

/// Resolve `ffmpeg` with explicit search toggles (supports isolated tests).
pub fn resolve_ffmpeg_path_with_search(
    tools_dir: Option<&Path>,
    search_exe_dir: bool,
    search_path: bool,
) -> Option<PathBuf> {
    let exe_name = ffmpeg_binary_name();
    let owned_default;
    let managed_dir = match tools_dir {
        Some(dir) => dir,
        None => {
            owned_default = default_tools_dir();
            owned_default.as_path()
        }
    };

    let managed_candidate = managed_dir.join(exe_name);
    if managed_candidate.is_file() {
        return Some(managed_candidate);
    }

    if search_exe_dir {
        if let Ok(current_exe) = std::env::current_exe() {
            if let Some(parent) = current_exe.parent() {
                let bin_candidate = parent.join("bin").join(exe_name);
                if bin_candidate.is_file() {
                    return Some(bin_candidate);
                }
                let sibling_candidate = parent.join(exe_name);
                if sibling_candidate.is_file() {
                    return Some(sibling_candidate);
                }
            }
        }
    }

    if search_path {
        if let Some(in_path) = find_ffmpeg_in_path() {
            return Some(in_path);
        }
    }

    None
}

/// Run `ffmpeg -version` silently (`CREATE_NO_WINDOW`) with a bounded 5s timeout and parse its version token.
pub fn probe_ffmpeg_version(ffmpeg_path: &Path) -> Option<String> {
    if !ffmpeg_path.is_file() {
        return None;
    }

    let mut cmd = Command::new(ffmpeg_path);
    cmd.arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd.spawn().ok()?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                break;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }

    let mut stdout_buf = Vec::new();
    let mut stderr_buf = Vec::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = io::Read::read_to_end(&mut out, &mut stdout_buf);
    }
    if let Some(mut err) = child.stderr.take() {
        let _ = io::Read::read_to_end(&mut err, &mut stderr_buf);
    }

    let stdout = String::from_utf8_lossy(&stdout_buf);
    let stderr = String::from_utf8_lossy(&stderr_buf);
    let combined = if stdout.trim().is_empty() {
        stderr.as_ref()
    } else {
        stdout.as_ref()
    };

    let first_line = combined.lines().next()?.trim();
    if first_line.is_empty() {
        return None;
    }
    let version = first_line
        .strip_prefix("ffmpeg version ")
        .and_then(|rest| rest.split_whitespace().next())
        .map(|tok| tok.split('-').next().unwrap_or(tok))
        .filter(|tok| !tok.is_empty())
        .unwrap_or(first_line);
    Some(version.to_string())
}

fn probe_dir_writable(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let probe_path = dir.join(format!(".zusic_write_probe_{}", fastrand::u64(..)));
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe_path)
    {
        Ok(_) => {
            let _ = fs::remove_file(&probe_path);
            true
        }
        Err(_) => false,
    }
}

fn directory_writable_or_creatable(dir: &Path) -> bool {
    if dir.exists() {
        return probe_dir_writable(dir);
    }
    let mut cursor = dir.parent();
    while let Some(parent) = cursor {
        if parent.exists() {
            return probe_dir_writable(parent);
        }
        cursor = parent.parent();
    }
    false
}

/// Inspect runtime environment, output directories, and `FFmpeg` availability.
pub fn check_environment(
    work_dir: &Path,
    config_path: Option<&Path>,
    tools_dir: Option<&Path>,
) -> EnvironmentReport {
    check_environment_with_verify(work_dir, config_path, tools_dir, true, true, true)
}

/// Inspect environment with explicit search toggles (supports isolated tests).
pub fn check_environment_with_options(
    work_dir: &Path,
    config_path: Option<&Path>,
    tools_dir: Option<&Path>,
    search_exe_dir: bool,
    search_path: bool,
) -> EnvironmentReport {
    check_environment_with_verify(
        work_dir,
        config_path,
        tools_dir,
        search_exe_dir,
        search_path,
        false,
    )
}

/// Inspect environment with explicit search and executable-verification toggles.
pub fn check_environment_with_verify(
    work_dir: &Path,
    config_path: Option<&Path>,
    tools_dir: Option<&Path>,
    search_exe_dir: bool,
    search_path: bool,
    verify_exec: bool,
) -> EnvironmentReport {
    let mut items = Vec::with_capacity(5);

    items.push(DependencyItem {
        id: "native_runtime".to_string(),
        name: "原生运行环境与 TLS".to_string(),
        required: true,
        installable: false,
        status: DependencyStatus::Ready,
        version: Some(env!("CARGO_PKG_VERSION").to_string()),
        path: std::env::current_exe()
            .ok()
            .map(|p| p.to_string_lossy().into_owned()),
        detail: "纯 Rust 原生界面 + rustls/ring 加密通信（无需 WebView2 或控制台）".to_string(),
    });

    items.push(DependencyItem {
        id: "audio_tagger".to_string(),
        name: "音频标签与歌词引擎".to_string(),
        required: true,
        installable: false,
        status: DependencyStatus::Ready,
        version: Some("内置".to_string()),
        path: None,
        detail: "lofty 标签封面写入 + 纯 Rust ASF/WMA 回退 + LRC 歌词清洗".to_string(),
    });

    let work_ok = directory_writable_or_creatable(work_dir);
    items.push(DependencyItem {
        id: "work_dir".to_string(),
        name: "下载输出目录".to_string(),
        required: true,
        installable: false,
        status: if work_ok {
            DependencyStatus::Ready
        } else {
            DependencyStatus::Warning
        },
        version: None,
        path: Some(work_dir.to_string_lossy().into_owned()),
        detail: if work_ok {
            "输出目录可正常读写。".to_string()
        } else {
            "输出目录或其父目录不存在或不可写。".to_string()
        },
    });

    let cfg_parent = config_path
        .and_then(|p| p.parent())
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(default_log_dir);
    let cfg_ok = directory_writable_or_creatable(&cfg_parent);
    items.push(DependencyItem {
        id: "config_dir".to_string(),
        name: "配置与日志目录".to_string(),
        required: true,
        installable: false,
        status: if cfg_ok {
            DependencyStatus::Ready
        } else {
            DependencyStatus::Warning
        },
        version: None,
        path: Some(cfg_parent.to_string_lossy().into_owned()),
        detail: if cfg_ok {
            "配置文件与运行日志目录可正常访问。".to_string()
        } else {
            "配置或日志父目录不可访问。".to_string()
        },
    });

    let ffmpeg_found = resolve_ffmpeg_path_with_search(tools_dir, search_exe_dir, search_path);
    let ffmpeg_non_empty = ffmpeg_found
        .as_deref()
        .and_then(|p| fs::metadata(p).ok())
        .is_some_and(|m| m.len() > 0);
    let ffmpeg_version = if ffmpeg_non_empty {
        ffmpeg_found.as_deref().and_then(probe_ffmpeg_version)
    } else {
        None
    };
    let ffmpeg_path_str = ffmpeg_found
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned());

    let ffmpeg_ready = if verify_exec {
        ffmpeg_found.is_some() && ffmpeg_non_empty && ffmpeg_version.is_some()
    } else {
        ffmpeg_found.is_some() && ffmpeg_non_empty
    };
    let ffmpeg_status = if ffmpeg_ready {
        DependencyStatus::Ready
    } else {
        DependencyStatus::Missing
    };
    let ffmpeg_detail = match (&ffmpeg_path_str, &ffmpeg_version, ffmpeg_ready) {
        (Some(_), Some(ver), true) => {
            format!("FFmpeg {ver} 已就绪，可用于无损 HLS（.m3u8）流混流。")
        }
        (Some(_), None, true) => {
            "已检测到 FFmpeg 可执行文件，可用于 HLS（.m3u8）流混流。".to_string()
        }
        (Some(_), _, false) => {
            "检测到 FFmpeg 文件但运行校验失败（文件可能损坏），可点击重新下载修复。".to_string()
        }
        (None, _, _) => {
            "常规音频下载不强制依赖；用于 HLS（.m3u8）无损混流，可点击自动下载安装。".to_string()
        }
    };

    items.push(DependencyItem {
        id: "ffmpeg".to_string(),
        name: "FFmpeg（HLS 无损混流组件）".to_string(),
        required: false,
        installable: true,
        status: ffmpeg_status,
        version: ffmpeg_version.clone(),
        path: ffmpeg_path_str.clone(),
        detail: ffmpeg_detail,
    });

    let missing_installable_ids: Vec<String> = items
        .iter()
        .filter(|item| item.installable && item.status == DependencyStatus::Missing)
        .map(|item| item.id.clone())
        .collect();
    let all_ready = items
        .iter()
        .all(|item| item.status == DependencyStatus::Ready);

    EnvironmentReport {
        items,
        ffmpeg_path: ffmpeg_path_str,
        ffmpeg_version,
        all_ready,
        missing_installable_ids,
    }
}

fn is_safe_zip_relative_path(name: &str) -> bool {
    let p = Path::new(name);
    if p.is_absolute() {
        return false;
    }
    !p.components().any(|c| {
        matches!(
            c,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    })
}

fn extract_ffmpeg_from_zip(zip_path: &Path, dest_exe: &Path) -> Result<PathBuf, AppError> {
    let file = fs::File::open(zip_path).map_err(|e| {
        AppError::new(
            ErrorCode::DownloadFailed,
            format!("Failed to open downloaded FFmpeg archive: {e}"),
        )
    })?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| {
        AppError::new(
            ErrorCode::DownloadFailed,
            format!("Invalid FFmpeg ZIP archive: {e}"),
        )
    })?;

    let target_name = ffmpeg_binary_name().to_ascii_lowercase();
    let preferred_suffix = format!("/bin/{target_name}");
    let fallback_suffix = format!("/{target_name}");

    let mut chosen_index: Option<usize> = None;
    for idx in 0..archive.len() {
        let entry = archive.by_index(idx).map_err(|e| {
            AppError::new(
                ErrorCode::DownloadFailed,
                format!("Failed to read ZIP entry #{idx}: {e}"),
            )
        })?;
        if entry.is_dir() {
            continue;
        }
        let raw_name = entry.name().replace('\\', "/");
        if !is_safe_zip_relative_path(&raw_name) {
            continue;
        }
        let lower = raw_name.to_ascii_lowercase();
        if lower.ends_with(&preferred_suffix) || lower == format!("bin/{target_name}") {
            chosen_index = Some(idx);
            break;
        }
        if chosen_index.is_none() && (lower == target_name || lower.ends_with(&fallback_suffix)) {
            chosen_index = Some(idx);
        }
    }

    let idx = chosen_index.ok_or_else(|| {
        AppError::new(
            ErrorCode::DownloadFailed,
            format!("Archive does not contain `{target_name}`."),
        )
    })?;

    if let Some(parent) = dest_exe.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| {
                AppError::new(
                    ErrorCode::DownloadFailed,
                    format!("Failed to create tools directory: {e}"),
                )
            })?;
        }
    }

    let part_path = dest_exe.with_file_name(format!(
        "{}.part",
        dest_exe
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("ffmpeg.exe")
    ));

    let copy_res = (|| -> Result<(), AppError> {
        let mut entry = archive.by_index(idx).map_err(|e| {
            AppError::new(
                ErrorCode::DownloadFailed,
                format!("Failed to open FFmpeg entry in archive: {e}"),
            )
        })?;
        let mut out = fs::File::create(&part_path).map_err(|e| {
            AppError::new(
                ErrorCode::DownloadFailed,
                format!("Failed to create {}: {e}", part_path.display()),
            )
        })?;
        io::copy(&mut entry, &mut out).map_err(|e| {
            AppError::new(
                ErrorCode::DownloadFailed,
                format!("Failed to extract FFmpeg binary: {e}"),
            )
        })?;
        out.sync_all().map_err(|e| {
            AppError::new(
                ErrorCode::DownloadFailed,
                format!("Failed to flush extracted FFmpeg binary: {e}"),
            )
        })?;
        Ok(())
    })();

    if let Err(err) = copy_res {
        let _ = fs::remove_file(&part_path);
        return Err(err);
    }

    if dest_exe.exists() {
        let _ = fs::remove_file(dest_exe);
    }
    if let Err(err) = fs::rename(&part_path, dest_exe) {
        let _ = fs::remove_file(&part_path);
        return Err(AppError::new(
            ErrorCode::DownloadFailed,
            format!(
                "Failed to place FFmpeg binary at {}: {err}",
                dest_exe.display()
            ),
        ));
    }

    Ok(dest_exe.to_path_buf())
}

fn install_downloaded_payload(payload_path: &Path, dest_exe: &Path) -> Result<PathBuf, AppError> {
    let mut header = [0u8; 4];
    let n = {
        let mut f = fs::File::open(payload_path).map_err(|e| {
            AppError::new(
                ErrorCode::DownloadFailed,
                format!("Failed to inspect downloaded FFmpeg payload: {e}"),
            )
        })?;
        io::Read::read(&mut f, &mut header).map_err(|e| {
            AppError::new(
                ErrorCode::DownloadFailed,
                format!("Failed to read FFmpeg payload header: {e}"),
            )
        })?
    };

    if n >= 2 && &header[..2] == b"PK" {
        return extract_ffmpeg_from_zip(payload_path, dest_exe);
    }
    if (n >= 2 && &header[..2] == b"MZ") || (n >= 4 && &header[..4] == b"\x7fELF") {
        if let Some(parent) = dest_exe.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|e| {
                    AppError::new(
                        ErrorCode::DownloadFailed,
                        format!("Failed to create tools directory: {e}"),
                    )
                })?;
            }
        }
        if dest_exe.exists() {
            let _ = fs::remove_file(dest_exe);
        }
        if fs::rename(payload_path, dest_exe).is_err() {
            fs::copy(payload_path, dest_exe).map_err(|e| {
                AppError::new(
                    ErrorCode::DownloadFailed,
                    format!(
                        "Failed to copy FFmpeg binary to {}: {e}",
                        dest_exe.display()
                    ),
                )
            })?;
            let _ = fs::remove_file(payload_path);
        }
        return Ok(dest_exe.to_path_buf());
    }

    Err(AppError::new(
        ErrorCode::DownloadFailed,
        "Downloaded FFmpeg payload is neither a ZIP archive nor an executable binary.",
    ))
}

async fn download_archive_to_part(
    http_client: &HttpClient,
    url: &str,
    zip_part: &Path,
    cancel: &CancellationToken,
    on_progress: Option<&EnvProgressCallback>,
) -> Result<(), AppError> {
    if cancel.is_cancelled() {
        return Err(AppError::cancelled("FFmpeg download cancelled.", None));
    }

    let opts = HttpRequestOptions {
        phase: RequestPhase::Download,
        request_overrides: Some(RequestOverrides {
            verify: Some(true),
            ..Default::default()
        }),
        allow_redirects: true,
        stream: true,
        raise_for_status: true,
        tls_fallback: false,
        max_retries: Some(2),
        isolate_cookies: true,
        ..Default::default()
    };

    let mut resp = http_client.get_stream(url, opts, cancel.clone()).await?;
    let total_bytes = resp
        .header("content-length")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(0);

    let mut file = tokio::fs::File::create(zip_part).await.map_err(|e| {
        AppError::new(
            ErrorCode::DownloadFailed,
            format!(
                "Failed to create temporary archive {}: {e}",
                zip_part.display()
            ),
        )
    })?;

    let mut downloaded: u64 = 0;
    let mut last_emit = Instant::now() - Duration::from_millis(200);

    if let Some(cb) = on_progress {
        cb("downloading", 0, total_bytes, 0.0);
    }

    loop {
        let chunk_res = tokio::select! {
            _ = cancel.cancelled() => {
                drop(file);
                let _ = tokio::fs::remove_file(zip_part).await;
                return Err(AppError::cancelled("FFmpeg download cancelled.", None));
            }
            res = resp.next_chunk() => res,
        };

        match chunk_res {
            Ok(Some(chunk)) => {
                if let Err(err) = file.write_all(&chunk).await {
                    drop(file);
                    let _ = tokio::fs::remove_file(zip_part).await;
                    return Err(AppError::new(
                        ErrorCode::DownloadFailed,
                        format!("Failed writing FFmpeg archive: {err}"),
                    ));
                }
                downloaded = downloaded.saturating_add(chunk.len() as u64);
                if let Some(cb) = on_progress {
                    if last_emit.elapsed() >= Duration::from_millis(100) {
                        let raw_pct = if total_bytes > 0 {
                            (downloaded as f64 / total_bytes as f64 * 100.0).min(100.0)
                        } else {
                            0.0
                        };
                        let pct = (raw_pct * 0.90).clamp(0.0, 90.0);
                        cb("downloading", downloaded, total_bytes, pct);
                        last_emit = Instant::now();
                    }
                }
            }
            Ok(None) => break,
            Err(err) => {
                drop(file);
                let _ = tokio::fs::remove_file(zip_part).await;
                return Err(err);
            }
        }
    }

    file.flush().await.map_err(|e| {
        AppError::new(
            ErrorCode::DownloadFailed,
            format!("Failed flushing FFmpeg archive: {e}"),
        )
    })?;
    drop(file);

    if total_bytes > 0 && downloaded != total_bytes {
        let _ = tokio::fs::remove_file(zip_part).await;
        return Err(AppError::new(
            ErrorCode::DownloadFailed,
            format!(
                "FFmpeg download truncated: expected {total_bytes} bytes, received {downloaded} bytes."
            ),
        ));
    }

    if let Some(cb) = on_progress {
        let raw_pct = if total_bytes > 0 {
            (downloaded as f64 / total_bytes as f64 * 100.0).min(100.0)
        } else {
            100.0
        };
        let pct = (raw_pct * 0.90).clamp(0.0, 90.0);
        cb("downloading", downloaded, total_bytes.max(downloaded), pct);
    }

    Ok(())
}

/// Download, extract, and verify `ffmpeg.exe` into `tools_dir` using default mirrors.
pub async fn install_ffmpeg(
    http_client: Arc<HttpClient>,
    tools_dir: PathBuf,
    cancel: CancellationToken,
    on_progress: Option<EnvProgressCallback>,
) -> Result<(PathBuf, Option<String>), AppError> {
    let urls: Vec<String> = DEFAULT_FFMPEG_MIRRORS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    install_ffmpeg_with_options(http_client, tools_dir, &urls, cancel, true, on_progress).await
}

/// Download, extract, and optionally execute-verify `ffmpeg` from explicit candidate URLs.
pub async fn install_ffmpeg_with_options(
    http_client: Arc<HttpClient>,
    tools_dir: PathBuf,
    urls: &[String],
    cancel: CancellationToken,
    verify_exec: bool,
    on_progress: Option<EnvProgressCallback>,
) -> Result<(PathBuf, Option<String>), AppError> {
    if urls.is_empty() {
        return Err(AppError::new(
            ErrorCode::InvalidInput,
            "No FFmpeg download mirrors configured.",
        ));
    }

    tokio::fs::create_dir_all(&tools_dir).await.map_err(|e| {
        AppError::new(
            ErrorCode::DownloadFailed,
            format!(
                "Failed to create tools directory {}: {e}",
                tools_dir.display()
            ),
        )
    })?;

    let zip_part = tools_dir.join(format!("ffmpeg_download_{}.zip.part", fastrand::u64(..)));
    let dest_exe = tools_dir.join(ffmpeg_binary_name());
    let mut last_err: Option<AppError> = None;

    for url in urls {
        if cancel.is_cancelled() {
            let _ = tokio::fs::remove_file(&zip_part).await;
            return Err(AppError::cancelled("FFmpeg installation cancelled.", None));
        }

        let expected_sha256 = pinned_sha256_for_url(url);
        if verify_exec && expected_sha256.is_none() {
            let err = AppError::new(
                ErrorCode::DownloadFailed,
                format!("Refusing unverified FFmpeg mirror without pinned SHA-256: {url}"),
            );
            tracing::warn!("{}", err);
            last_err = Some(err);
            continue;
        }

        tracing::info!("Downloading FFmpeg from {}", url);
        if let Err(err) =
            download_archive_to_part(&http_client, url, &zip_part, &cancel, on_progress.as_ref())
                .await
        {
            if err.code == ErrorCode::Cancelled || cancel.is_cancelled() {
                let _ = tokio::fs::remove_file(&zip_part).await;
                return Err(AppError::cancelled("FFmpeg installation cancelled.", None));
            }
            tracing::warn!("FFmpeg mirror {} failed: {}", url, err);
            last_err = Some(err);
            continue;
        }

        if let Some(expected_sha256) = expected_sha256 {
            let hash_path = zip_part.clone();
            let actual_res = tokio::task::spawn_blocking(move || sha256_file_hex(&hash_path))
                .await
                .map_err(|e| {
                    AppError::new(
                        ErrorCode::DownloadFailed,
                        format!("FFmpeg SHA-256 verification task failed: {e}"),
                    )
                })?;
            match actual_res {
                Ok(actual) if actual.eq_ignore_ascii_case(expected_sha256) => {
                    tracing::info!("Verified FFmpeg SHA-256 ({}) for {}", actual, url);
                }
                Ok(actual) => {
                    let _ = tokio::fs::remove_file(&zip_part).await;
                    let err = AppError::new(
                        ErrorCode::DownloadFailed,
                        format!(
                            "FFmpeg SHA-256 mismatch for {}: expected {}, got {}",
                            url, expected_sha256, actual
                        ),
                    );
                    tracing::warn!("{}", err);
                    last_err = Some(err);
                    continue;
                }
                Err(err) => {
                    let _ = tokio::fs::remove_file(&zip_part).await;
                    last_err = Some(err);
                    continue;
                }
            }
        }

        if let Some(cb) = &on_progress {
            cb("extracting", 0, 0, 95.0);
        }

        let staging_exe = tools_dir.join(format!(
            "ffmpeg_staging_{}_{}",
            fastrand::u64(..),
            ffmpeg_binary_name()
        ));
        let payload_clone = zip_part.clone();
        let staging_clone = staging_exe.clone();
        let extract_res = tokio::task::spawn_blocking(move || {
            install_downloaded_payload(&payload_clone, &staging_clone)
        })
        .await
        .map_err(|e| {
            AppError::new(
                ErrorCode::DownloadFailed,
                format!("FFmpeg installation task failed: {e}"),
            )
        })?;

        let _ = tokio::fs::remove_file(&zip_part).await;

        let staged = match extract_res {
            Ok(path) => path,
            Err(err) => {
                let _ = tokio::fs::remove_file(&staging_exe).await;
                tracing::warn!("FFmpeg extraction from {} failed: {}", url, err);
                last_err = Some(err);
                continue;
            }
        };

        if cancel.is_cancelled() {
            let _ = tokio::fs::remove_file(&staged).await;
            return Err(AppError::cancelled("FFmpeg installation cancelled.", None));
        }

        let len = tokio::fs::metadata(&staged)
            .await
            .map(|m| m.len())
            .unwrap_or(0);
        if len == 0 {
            let _ = tokio::fs::remove_file(&staged).await;
            last_err = Some(AppError::new(
                ErrorCode::DownloadFailed,
                "Extracted FFmpeg file is empty.",
            ));
            continue;
        }

        if let Some(cb) = &on_progress {
            cb("verifying", 0, 0, 98.0);
        }

        let check_path = staged.clone();
        let version = tokio::task::spawn_blocking(move || probe_ffmpeg_version(&check_path))
            .await
            .ok()
            .flatten();

        if verify_exec && version.is_none() {
            let _ = tokio::fs::remove_file(&staged).await;
            last_err = Some(AppError::new(
                ErrorCode::DownloadFailed,
                format!(
                    "Staged {} failed `-version` verification.",
                    staged.display()
                ),
            ));
            continue;
        }

        let backup_exe = tools_dir.join(format!(
            "ffmpeg_backup_{}_{}",
            fastrand::u64(..),
            ffmpeg_binary_name()
        ));
        let had_existing = dest_exe.exists();
        if had_existing {
            if let Err(err) = tokio::fs::rename(&dest_exe, &backup_exe).await {
                let _ = tokio::fs::remove_file(&staged).await;
                last_err = Some(AppError::new(
                    ErrorCode::DownloadFailed,
                    format!(
                        "Failed to stage backup of existing {}: {err}",
                        dest_exe.display()
                    ),
                ));
                continue;
            }
        }
        if let Err(err) = tokio::fs::rename(&staged, &dest_exe).await {
            if had_existing {
                let _ = tokio::fs::rename(&backup_exe, &dest_exe).await;
            }
            let _ = tokio::fs::remove_file(&staged).await;
            last_err = Some(AppError::new(
                ErrorCode::DownloadFailed,
                format!(
                    "Failed to install verified FFmpeg at {}: {err}",
                    dest_exe.display()
                ),
            ));
            continue;
        }
        if had_existing {
            let _ = tokio::fs::remove_file(&backup_exe).await;
        }

        tracing::info!(
            "Installed FFmpeg at {} (version: {:?}, bytes: {})",
            dest_exe.display(),
            version,
            len
        );
        return Ok((dest_exe, version));
    }

    let _ = tokio::fs::remove_file(&zip_part).await;
    Err(last_err.unwrap_or_else(|| {
        AppError::new(
            ErrorCode::DownloadFailed,
            "All FFmpeg download mirrors failed.",
        )
    }))
}
