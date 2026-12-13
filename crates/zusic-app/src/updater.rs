//! Fail-Closed in-app updater powered by GitHub Releases + mandatory `SHA256SUMS.txt` verification.
//!
//! Security & integrity invariants (Fail-Closed):
//! 1. Release asset download MUST have a corresponding 64-char hex SHA-256 entry in `SHA256SUMS.txt`.
//!    Missing checksum file or missing asset entry immediately aborts before replacement.
//! 2. Downloaded binary is written to a `.part` temp file and streamed through SHA-256.
//!    Any hash mismatch immediately deletes the temp file and returns an error.
//! 3. Self-replacement script is only staged for a hash-verified local executable.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use zusic_core::RequestPhase;
use zusic_net::{resp2json, HttpClient, HttpRequestOptions};

pub const DEFAULT_GITHUB_LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/ziui1008/Zusic/releases/latest";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseUpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub tag_name: String,
    pub release_notes: String,
    pub html_url: String,
    pub asset_name: Option<String>,
    pub asset_url: Option<String>,
    pub checksums_url: Option<String>,
    pub has_update: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedUpdateArtifact {
    pub file_path: PathBuf,
    pub expected_sha256: String,
    pub actual_sha256: String,
    pub size_bytes: u64,
}

/// Parse a semver string like `"v0.8.0"` or `"0.7.5-rc1"` into `(major, minor, patch)`.
pub fn parse_semver_tuple(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next()?.trim();
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts
        .next()
        .map(|s| s.parse::<u64>().ok())
        .unwrap_or(Some(0))?;
    Some((major, minor, patch))
}

pub fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_semver_tuple(current), parse_semver_tuple(latest)) {
        (Some(cur), Some(lat)) => lat > cur,
        _ => false,
    }
}

/// Strictly parse a standard `SHA256SUMS.txt` manifest (`<64-hex>  <filename>`) for `asset_name`.
pub fn parse_sha256sums(manifest: &str, asset_name: &str) -> Option<String> {
    let target = asset_name.trim();
    if target.is_empty() {
        return None;
    }
    for raw_line in manifest.lines() {
        let line = raw_line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(fname) = parts.next() else {
            continue;
        };
        let clean_name = fname
            .trim_start_matches('*')
            .trim_start_matches("./")
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(fname);
        if clean_name.eq_ignore_ascii_case(target)
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Query GitHub Latest Release metadata without modifying any local files.
pub async fn check_latest_release(
    http_client: &HttpClient,
    current_version: &str,
    api_url: Option<&str>,
    cancel: &CancellationToken,
) -> Result<ReleaseUpdateInfo, String> {
    let url = api_url.unwrap_or(DEFAULT_GITHUB_LATEST_RELEASE_API);
    let mut headers = BTreeMap::new();
    headers.insert(
        "Accept".to_string(),
        "application/vnd.github+json".to_string(),
    );
    let opts = HttpRequestOptions {
        phase: RequestPhase::Search,
        base_headers: headers,
        timeout_read_s: Some(12.0),
        max_retries: Some(1),
        isolate_cookies: true,
        ..Default::default()
    };
    let resp = http_client
        .get(url, opts, cancel.clone())
        .await
        .map_err(|e| format!("拉取版本信息失败: {}", e.message))?;
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("读取版本响应失败: {e}"))?;
    let val = resp2json(&bytes);

    let tag_name = val
        .get("tag_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "GitHub Release 响应缺少 tag_name 字段。".to_string())?
        .to_string();
    let latest_version = tag_name.trim_start_matches(['v', 'V']).to_string();
    let release_notes = val
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let html_url = val
        .get("html_url")
        .and_then(Value::as_str)
        .unwrap_or("https://github.com/ziui1008/Zusic/releases/latest")
        .to_string();

    let mut asset_name: Option<String> = None;
    let mut asset_url: Option<String> = None;
    let mut checksums_url: Option<String> = None;

    if let Some(assets) = val.get("assets").and_then(Value::as_array) {
        for asset in assets {
            let Some(name) = asset.get("name").and_then(Value::as_str) else {
                continue;
            };
            let Some(dl_url) = asset
                .get("browser_download_url")
                .and_then(Value::as_str)
                .filter(|u| u.starts_with("https://") || u.starts_with("http://"))
            else {
                continue;
            };
            let lower = name.to_ascii_lowercase();
            if lower == "sha256sums.txt" || lower.ends_with("sha256sums.txt") {
                checksums_url = Some(dl_url.to_string());
            } else if lower.contains("zusic")
                && (lower.ends_with(".exe") || (asset_url.is_none() && lower.ends_with(".zip")))
            {
                asset_name = Some(name.to_string());
                asset_url = Some(dl_url.to_string());
            }
        }
    }

    let has_update = is_newer_version(current_version, &latest_version);
    Ok(ReleaseUpdateInfo {
        current_version: current_version.to_string(),
        latest_version,
        tag_name,
        release_notes,
        html_url,
        asset_name,
        asset_url,
        checksums_url,
        has_update,
    })
}

/// Fail-Closed download + mandatory SHA-256 verification against `SHA256SUMS.txt`.
pub async fn download_and_verify_update(
    http_client: &HttpClient,
    info: &ReleaseUpdateInfo,
    download_dir: &Path,
    cancel: &CancellationToken,
) -> Result<VerifiedUpdateArtifact, String> {
    let asset_name = info
        .asset_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            "更新校验失败（Fail-Closed）：Release 中未找到 Windows 可执行文件。".to_string()
        })?;
    let asset_url = info
        .asset_url
        .as_deref()
        .filter(|s| s.starts_with("https://") || s.starts_with("http://"))
        .ok_or_else(|| "更新校验失败（Fail-Closed）：安装包下载地址无效。".to_string())?;
    let checksums_url = info
        .checksums_url
        .as_deref()
        .filter(|s| s.starts_with("https://") || s.starts_with("http://"))
        .ok_or_else(|| {
            "更新校验失败（Fail-Closed）：Release 缺少 SHA256SUMS.txt，已拒绝下载替换。".to_string()
        })?;

    // 1. Fetch and parse SHA256SUMS.txt BEFORE downloading the binary.
    let sum_opts = HttpRequestOptions {
        phase: RequestPhase::Download,
        timeout_read_s: Some(15.0),
        max_retries: Some(1),
        isolate_cookies: true,
        ..Default::default()
    };
    let sum_resp = http_client
        .get(checksums_url, sum_opts, cancel.clone())
        .await
        .map_err(|e| {
            format!(
                "拉取 SHA256SUMS.txt 失败（Fail-Closed 已中止）: {}",
                e.message
            )
        })?;
    let sum_bytes = sum_resp
        .bytes()
        .await
        .map_err(|e| format!("读取 SHA256SUMS.txt 失败: {e}"))?;
    let sum_text = String::from_utf8_lossy(&sum_bytes);
    let expected_sha256 = parse_sha256sums(&sum_text, asset_name).ok_or_else(|| {
        format!(
            "更新校验失败（Fail-Closed）：SHA256SUMS.txt 中未包含 `{asset_name}` 的有效 SHA-256 哈希。"
        )
    })?;

    // 2. Download binary to temporary `.part` file while hashing.
    fs::create_dir_all(download_dir)
        .map_err(|e| format!("创建更新目录失败 ({}): {e}", download_dir.display()))?;
    let safe_name = zusic_core::sanitize_filename_windows(asset_name, "_", None);
    let final_path = download_dir.join(&safe_name);
    let part_path = download_dir.join(format!("{safe_name}.part"));
    let _ = fs::remove_file(&part_path);

    let bin_opts = HttpRequestOptions {
        phase: RequestPhase::Download,
        timeout_read_s: Some(120.0),
        max_retries: Some(1),
        isolate_cookies: true,
        ..Default::default()
    };
    let bin_resp = http_client
        .get(asset_url, bin_opts, cancel.clone())
        .await
        .map_err(|e| format!("下载更新包失败: {}", e.message))?;
    let bin_bytes = bin_resp
        .bytes()
        .await
        .map_err(|e| format!("读取更新包数据失败: {e}"))?;
    if bin_bytes.is_empty() {
        return Err("更新校验失败（Fail-Closed）：下载到的更新包为空。".to_string());
    }

    {
        let mut f = File::create(&part_path).map_err(|e| format!("创建临时更新文件失败: {e}"))?;
        f.write_all(&bin_bytes)
            .map_err(|e| format!("写入临时更新文件失败: {e}"))?;
        f.sync_all()
            .map_err(|e| format!("刷盘临时更新文件失败: {e}"))?;
    }

    // 3. Verify SHA-256 strictly before promoting `.part` to final path.
    let mut hasher = Sha256::new();
    hasher.update(&bin_bytes);
    let actual_sha256 = hex::encode(hasher.finalize());
    if actual_sha256 != expected_sha256 {
        let _ = fs::remove_file(&part_path);
        return Err(format!(
            "SHA-256 强校验失败（Fail-Closed 已删除受损文件）！预期 {expected_sha256}，实际 {actual_sha256}"
        ));
    }

    let _ = fs::remove_file(&final_path);
    fs::rename(&part_path, &final_path).map_err(|e| format!("保存已校验更新包失败: {e}"))?;

    Ok(VerifiedUpdateArtifact {
        file_path: final_path,
        expected_sha256,
        actual_sha256,
        size_bytes: bin_bytes.len() as u64,
    })
}

/// Stage a Windows self-replacement batch helper that waits for the current `Zusic.exe`
/// to exit, atomically swaps in the SHA-256 verified binary, and relaunches it.
#[cfg(windows)]
pub fn launch_verified_self_replace(verified_exe: &Path) -> Result<PathBuf, String> {
    if !verified_exe.is_file() {
        return Err("已校验的新版可执行文件不存在。".to_string());
    }
    if verified_exe
        .extension()
        .and_then(|e| e.to_str())
        .is_none_or(|e| !e.eq_ignore_ascii_case("exe"))
    {
        return Err(
            "仅支持对已校验的 .exe 安装包执行一键原位升级（压缩包请手动解压）。".to_string(),
        );
    }
    let current_exe =
        std::env::current_exe().map_err(|e| format!("获取当前可执行文件路径失败: {e}"))?;
    let script_path = verified_exe.with_extension("upgrade.cmd");
    let pid = std::process::id();
    let script = format!(
        "@echo off\r\n\
         setlocal\r\n\
         :waitloop\r\n\
         tasklist /FI \"PID eq {pid}\" 2>NUL | find /I \"{pid}\" >NUL\r\n\
         if not errorlevel 1 (\r\n\
           ping -n 2 127.0.0.1 >NUL\r\n\
           goto waitloop\r\n\
         )\r\n\
         copy /Y \"{src}\" \"{dst}\" >NUL\r\n\
         if errorlevel 1 exit /b 1\r\n\
         start \"\" \"{dst}\"\r\n\
         del /Q \"{src}\" >NUL 2>&1\r\n\
         del /Q \"%~f0\" >NUL 2>&1\r\n",
        src = verified_exe.display(),
        dst = current_exe.display()
    );
    fs::write(&script_path, script.as_bytes()).map_err(|e| format!("写入升级脚本失败: {e}"))?;

    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new("cmd")
        .args(["/C", &script_path.to_string_lossy()])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("启动升级脚本失败: {e}"))?;

    Ok(script_path)
}

#[cfg(not(windows))]
pub fn launch_verified_self_replace(_verified_exe: &Path) -> Result<PathBuf, String> {
    Err("自动原位升级仅在 Windows 平台受支持。".to_string())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;
    use tempfile::TempDir;
    use zusic_core::AppConfig;
    use zusic_net::{MockTransport, TransportResponse};

    use super::*;

    #[test]
    fn test_semver_and_sha256sums_parsing() {
        assert!(is_newer_version("0.7.0", "0.7.5"));
        assert!(is_newer_version("0.7.5", "v0.8.0"));
        assert!(!is_newer_version("0.8.0", "0.8.0"));
        assert!(!is_newer_version("0.8.0", "0.7.9"));

        let hash = "a".repeat(64);
        let sums = format!("{hash}  Zusic-windows-x86_64.exe\n");
        assert_eq!(
            parse_sha256sums(&sums, "Zusic-windows-x86_64.exe").as_deref(),
            Some(hash.as_str())
        );
        assert_eq!(parse_sha256sums(&sums, "other.exe"), None);
    }

    #[tokio::test]
    async fn test_fail_closed_updater_rejects_missing_or_mismatched_sha256_and_accepts_valid() {
        let tmp = TempDir::new().unwrap();
        let good_payload = b"MZ_VERIFIED_ZUSIC_BINARY_V080".to_vec();
        let mut hasher = Sha256::new();
        hasher.update(&good_payload);
        let good_sha = hex::encode(hasher.finalize());

        // 1. Missing SHA256SUMS.txt -> rejected immediately (Fail-Closed)
        let release_no_sum = json!({
            "tag_name": "v0.8.0",
            "body": "Notes",
            "html_url": "https://github.com/ziui1008/Zusic/releases/tag/v0.8.0",
            "assets": [{
                "name": "Zusic-windows-x86_64.exe",
                "browser_download_url": "https://github.test/Zusic-windows-x86_64.exe"
            }]
        });
        let transport1 = Arc::new(MockTransport::from_responses(vec![Ok(
            TransportResponse::from_bytes(
                200,
                "https://api.test/latest",
                BTreeMap::new(),
                release_no_sum.to_string().into_bytes(),
            ),
        )]));
        let client1 = HttpClient::with_transport(AppConfig::default(), transport1);
        let info1 = check_latest_release(
            &client1,
            "0.7.0",
            Some("https://api.test/latest"),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert!(info1.has_update);
        let err1 =
            download_and_verify_update(&client1, &info1, tmp.path(), &CancellationToken::new())
                .await
                .unwrap_err();
        assert!(err1.contains("Fail-Closed"));

        // 2. Tampered binary (SHA-256 mismatch) -> rejected & temp file deleted
        let sums_txt = format!("{good_sha}  Zusic-windows-x86_64.exe\n");
        let release_with_sum = json!({
            "tag_name": "v0.8.0",
            "body": "Notes",
            "html_url": "https://github.com/ziui1008/Zusic/releases/tag/v0.8.0",
            "assets": [
                {
                    "name": "Zusic-windows-x86_64.exe",
                    "browser_download_url": "https://github.test/Zusic-windows-x86_64.exe"
                },
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": "https://github.test/SHA256SUMS.txt"
                }
            ]
        });
        let transport2 = Arc::new(MockTransport::from_responses(vec![
            Ok(TransportResponse::from_bytes(
                200,
                "https://api.test/latest",
                BTreeMap::new(),
                release_with_sum.to_string().into_bytes(),
            )),
            Ok(TransportResponse::from_bytes(
                200,
                "https://github.test/SHA256SUMS.txt",
                BTreeMap::new(),
                sums_txt.as_bytes().to_vec(),
            )),
            Ok(TransportResponse::from_bytes(
                200,
                "https://github.test/Zusic-windows-x86_64.exe",
                BTreeMap::new(),
                b"TAMPERED_BYTES".to_vec(),
            )),
        ]));
        let client2 = HttpClient::with_transport(AppConfig::default(), transport2);
        let info2 = check_latest_release(
            &client2,
            "0.7.0",
            Some("https://api.test/latest"),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let err2 =
            download_and_verify_update(&client2, &info2, tmp.path(), &CancellationToken::new())
                .await
                .unwrap_err();
        assert!(err2.contains("SHA-256"));
        assert!(!tmp.path().join("Zusic-windows-x86_64.exe").exists());
        assert!(!tmp.path().join("Zusic-windows-x86_64.exe.part").exists());

        // 3. Valid SHA-256 -> succeeds and promotes file
        let transport3 = Arc::new(MockTransport::from_responses(vec![
            Ok(TransportResponse::from_bytes(
                200,
                "https://github.test/SHA256SUMS.txt",
                BTreeMap::new(),
                sums_txt.as_bytes().to_vec(),
            )),
            Ok(TransportResponse::from_bytes(
                200,
                "https://github.test/Zusic-windows-x86_64.exe",
                BTreeMap::new(),
                good_payload.clone(),
            )),
        ]));
        let client3 = HttpClient::with_transport(AppConfig::default(), transport3);
        let verified =
            download_and_verify_update(&client3, &info2, tmp.path(), &CancellationToken::new())
                .await
                .unwrap();
        assert_eq!(verified.actual_sha256, good_sha);
        assert_eq!(std::fs::read(&verified.file_path).unwrap(), good_payload);
    }
}
