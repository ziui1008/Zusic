//! HLS (M3U8) playlist parser, AES-128/192/256 CBC/CTR segment downloader, and cancellable `ffmpeg` remuxer.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use aes::cipher::block_padding::NoPadding;
use aes::cipher::{BlockDecryptMut, KeyIvInit, StreamCipher};
use base64::Engine as _;
use m3u8_rs::{AlternativeMediaType, ByteRange, MediaPlaylist, Playlist};
use tokio::sync::{Mutex, Semaphore};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use url::Url;

use zusic_core::{AppError, CookieInput, ErrorCode, RequestOverrides, RequestPhase};
use zusic_net::{HttpClient, HttpRequestOptions};

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeySpec {
    pub method: Option<String>,
    pub uri: Option<String>,
    pub iv: Option<String>,
    pub keyformat: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapSpec {
    pub uri: String,
    pub byterange: Option<(u64, u64)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentSpec {
    pub index: usize,
    pub uri: String,
    pub byterange: Option<(u64, u64)>,
    pub key: Option<KeySpec>,
    pub init_map: Option<MapSpec>,
    pub media_sequence: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VariantInfo {
    pub index: usize,
    pub uri: String,
    pub absolute_uri: String,
    pub bandwidth: Option<u64>,
    pub average_bandwidth: Option<u64>,
    pub resolution: Option<String>,
    pub codecs: Option<String>,
    pub frame_rate: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct DownloadReport {
    pub playlist_url: String,
    pub media_playlist_url: String,
    pub segment_count: usize,
    pub temp_dir: Option<PathBuf>,
    pub merged_path: Option<PathBuf>,
    pub final_path: PathBuf,
    pub source_extension: String,
    pub final_extension: String,
    pub used_ffmpeg: bool,
    pub selected_variant: Option<VariantInfo>,
}

pub type HlsProgressCallback = Arc<dyn Fn(usize, usize, u64) + Send + Sync>;

struct TempDirCleanup {
    dir: PathBuf,
    keep: bool,
}

impl TempDirCleanup {
    fn new(dir: PathBuf) -> Self {
        Self { dir, keep: false }
    }
}

impl Drop for TempDirCleanup {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

#[derive(Clone)]
pub struct HlsDownloader {
    pub http_client: Arc<HttpClient>,
    pub output_dir: PathBuf,
    pub source_id: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub cookies: BTreeMap<String, String>,
    pub proxies: BTreeMap<String, String>,
    pub request_overrides: Option<RequestOverrides>,
    pub concurrency: usize,
    pub chunk_size: usize,
    pub strict_key_length: bool,
    pub ffmpeg_path: Option<PathBuf>,
    key_cache: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    map_cache: Arc<Mutex<HashMap<String, Vec<u8>>>>,
}

impl HlsDownloader {
    pub fn new(http_client: Arc<HttpClient>, output_dir: impl AsRef<Path>) -> Self {
        Self {
            http_client,
            output_dir: output_dir.as_ref().to_path_buf(),
            source_id: None,
            headers: BTreeMap::new(),
            cookies: BTreeMap::new(),
            proxies: BTreeMap::new(),
            request_overrides: None,
            concurrency: 8,
            chunk_size: 256 * 1024,
            strict_key_length: false,
            ffmpeg_path: crate::env_manager::resolve_ffmpeg_path(None),
            key_cache: Arc::new(Mutex::new(HashMap::new())),
            map_cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn with_source_id(mut self, source_id: Option<String>) -> Self {
        self.source_id = source_id;
        self
    }

    pub fn with_headers(mut self, headers: BTreeMap<String, String>) -> Self {
        self.headers = headers;
        self
    }

    pub fn with_cookies(mut self, cookies: BTreeMap<String, String>) -> Self {
        self.cookies = cookies;
        self
    }

    pub fn with_proxies(mut self, proxies: BTreeMap<String, String>) -> Self {
        self.proxies = proxies;
        self
    }

    pub fn with_request_overrides(mut self, overrides: Option<RequestOverrides>) -> Self {
        self.request_overrides = overrides;
        self
    }

    pub fn with_concurrency(mut self, concurrency: usize) -> Self {
        self.concurrency = concurrency.max(1);
        self
    }

    pub fn with_strict_key_length(mut self, strict: bool) -> Self {
        self.strict_key_length = strict;
        self
    }

    pub fn with_ffmpeg_path(mut self, ffmpeg_path: Option<PathBuf>) -> Self {
        self.ffmpeg_path = ffmpeg_path;
        self
    }

    fn check_cancelled(&self, cancel: &CancellationToken) -> Result<(), AppError> {
        if cancel.is_cancelled() {
            return Err(AppError::cancelled(
                "HLS download cancelled.",
                self.source_id.as_deref(),
            ));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn download(
        &self,
        m3u8_url: &str,
        output_path: Option<&Path>,
        quality: &str,
        keep_temp: bool,
        remux: bool,
        output_format: &str,
        cancel: &CancellationToken,
        on_progress: Option<HlsProgressCallback>,
    ) -> Result<DownloadReport, AppError> {
        self.check_cancelled(cancel)?;
        let playlist = self.load_m3u8(m3u8_url, cancel).await?;
        let (media_playlist, media_url, selected_variant) = self
            .resolve_media_playlist(playlist, m3u8_url, quality, cancel)
            .await?;

        let segments = self.build_segment_plan(&media_playlist, &media_url);
        if segments.is_empty() {
            return Err(AppError::with_source(
                ErrorCode::DownloadFailed,
                "HLS playlist has no downloadable segments.",
                self.source_id.as_deref(),
            ));
        }

        let base_parent = match output_path {
            Some(p) => p
                .parent()
                .filter(|d| !d.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| self.output_dir.clone()),
            None => self.output_dir.clone(),
        };
        tokio::fs::create_dir_all(&base_parent).await.map_err(|e| {
            AppError::with_cause(
                ErrorCode::DownloadFailed,
                format!(
                    "Failed creating HLS parent dir {}: {e}",
                    base_parent.display()
                ),
                self.source_id.as_deref(),
                e,
            )
        })?;

        let temp_dir_obj = tempfile::Builder::new()
            .prefix("zusic_hls_")
            .tempdir_in(&base_parent)
            .map_err(|e| {
                AppError::with_cause(
                    ErrorCode::DownloadFailed,
                    format!("Failed creating HLS temp dir: {e}"),
                    self.source_id.as_deref(),
                    e,
                )
            })?;
        let temp_dir = temp_dir_obj.keep();
        let mut cleanup_guard = TempDirCleanup::new(temp_dir.clone());

        let segment_dir = temp_dir.join("segments");
        tokio::fs::create_dir_all(&segment_dir).await.map_err(|e| {
            AppError::with_cause(
                ErrorCode::DownloadFailed,
                format!("Failed creating segments dir: {e}"),
                self.source_id.as_deref(),
                e,
            )
        })?;

        let segment_paths = self
            .download_segments(&segments, &segment_dir, cancel, on_progress)
            .await?;
        self.check_cancelled(cancel)?;

        let source_extension = Self::guess_source_extension(&segments, selected_variant.as_ref());
        let merged_path = temp_dir.join(format!("merged{source_extension}"));
        self.merge_segments(&segments, &segment_paths, &merged_path, cancel)
            .await?;
        self.check_cancelled(cancel)?;

        let (final_path, used_ffmpeg, final_extension) = self
            .finalize_output(
                &merged_path,
                &temp_dir,
                &segments,
                selected_variant.as_ref(),
                output_path,
                output_format,
                remux,
                cancel,
            )
            .await?;

        if keep_temp {
            cleanup_guard.keep = true;
        }

        Ok(DownloadReport {
            playlist_url: m3u8_url.to_string(),
            media_playlist_url: media_url,
            segment_count: segments.len(),
            temp_dir: if keep_temp { Some(temp_dir) } else { None },
            merged_path: if keep_temp { Some(merged_path) } else { None },
            final_path,
            source_extension,
            final_extension,
            used_ffmpeg,
            selected_variant,
        })
    }

    pub async fn load_m3u8(
        &self,
        url: &str,
        cancel: &CancellationToken,
    ) -> Result<Playlist, AppError> {
        let text = self.fetch_text(url, cancel).await?;
        parse_m3u8_text(&text, self.source_id.as_deref())
    }

    pub async fn resolve_media_playlist(
        &self,
        playlist: Playlist,
        original_url: &str,
        quality: &str,
        cancel: &CancellationToken,
    ) -> Result<(MediaPlaylist, String, Option<VariantInfo>), AppError> {
        self.check_cancelled(cancel)?;
        match playlist {
            Playlist::MediaPlaylist(media) => Ok((media, original_url.to_string(), None)),
            Playlist::MasterPlaylist(master) => {
                let variants = Self::list_variants(&master, original_url);
                if !variants.is_empty() {
                    let selected = Self::select_variant(&variants, quality)?.clone();
                    let next = self.load_m3u8(&selected.absolute_uri, cancel).await?;
                    return match next {
                        Playlist::MediaPlaylist(media) => {
                            Ok((media, selected.absolute_uri.clone(), Some(selected)))
                        }
                        Playlist::MasterPlaylist(_) => Err(AppError::with_source(
                            ErrorCode::ParseFailed,
                            "Nested master M3U8 playlist is not supported.",
                            self.source_id.as_deref(),
                        )),
                    };
                }

                for alt in &master.alternatives {
                    if alt.media_type == AlternativeMediaType::Audio {
                        if let Some(ref uri) = alt.uri {
                            let abs = resolve_url(original_url, uri);
                            let next = self.load_m3u8(&abs, cancel).await?;
                            if let Playlist::MediaPlaylist(media) = next {
                                return Ok((media, abs, None));
                            }
                        }
                    }
                }

                Err(AppError::with_source(
                    ErrorCode::ParseFailed,
                    "Could not resolve a downloadable media playlist from M3U8.",
                    self.source_id.as_deref(),
                ))
            }
        }
    }

    pub fn list_variants(master: &m3u8_rs::MasterPlaylist, base_url: &str) -> Vec<VariantInfo> {
        master
            .variants
            .iter()
            .enumerate()
            .filter(|(_, v)| !v.is_i_frame)
            .map(|(i, v)| VariantInfo {
                index: i,
                uri: v.uri.clone(),
                absolute_uri: resolve_url(base_url, &v.uri),
                bandwidth: Some(v.bandwidth),
                average_bandwidth: v.average_bandwidth,
                resolution: v.resolution.map(|r| r.to_string()),
                codecs: v.codecs.clone(),
                frame_rate: v.frame_rate,
            })
            .collect()
    }

    pub fn select_variant<'a>(
        variants: &'a [VariantInfo],
        quality: &str,
    ) -> Result<&'a VariantInfo, AppError> {
        if variants.is_empty() {
            return Err(AppError::new(
                ErrorCode::ParseFailed,
                "Master playlist has no variants.",
            ));
        }

        let bw = |v: &VariantInfo| -> u64 { v.average_bandwidth.or(v.bandwidth).unwrap_or(0) };
        let q = quality.trim().to_ascii_lowercase();

        if q == "best" || q.is_empty() {
            return Ok(variants.iter().max_by_key(|v| bw(v)).unwrap());
        }
        if q == "lowest" {
            return Ok(variants.iter().min_by_key(|v| bw(v)).unwrap());
        }
        if let Ok(target) = q.parse::<u64>() {
            return Ok(variants
                .iter()
                .min_by_key(|v| bw(v).abs_diff(target))
                .unwrap());
        }
        if let Some(digits) = q
            .split(|c: char| !c.is_ascii_digit())
            .find(|s| !s.is_empty())
            .and_then(|s| s.parse::<u64>().ok())
        {
            return Ok(variants
                .iter()
                .min_by_key(|v| bw(v).abs_diff(digits))
                .unwrap());
        }

        Ok(variants.iter().max_by_key(|v| bw(v)).unwrap())
    }

    pub fn build_segment_plan(&self, playlist: &MediaPlaylist, base_url: &str) -> Vec<SegmentSpec> {
        let media_sequence = playlist.media_sequence;
        let mut current_key: Option<KeySpec> = None;
        let mut current_map: Option<MapSpec> = None;
        let mut range_cursors: HashMap<String, u64> = HashMap::new();
        let mut map_range_cursors: HashMap<String, u64> = HashMap::new();
        let mut segments = Vec::with_capacity(playlist.segments.len());

        for (i, seg) in playlist.segments.iter().enumerate() {
            if let Some(ref k) = seg.key {
                let uri = k.uri.as_ref().map(|u| {
                    if u.starts_with("data:") || u.starts_with("skd://") {
                        u.clone()
                    } else {
                        resolve_url(base_url, u)
                    }
                });
                current_key = Some(KeySpec {
                    method: Some(k.method.to_string()),
                    uri,
                    iv: k.iv.clone(),
                    keyformat: k.keyformat.clone(),
                });
            }

            if let Some(ref m) = seg.map {
                let map_uri = resolve_url(base_url, &m.uri);
                let map_range = m
                    .byte_range
                    .as_ref()
                    .map(|br| Self::resolve_byterange(&map_uri, br, &mut map_range_cursors));
                current_map = Some(MapSpec {
                    uri: map_uri,
                    byterange: map_range,
                });
            }

            let seg_uri = resolve_url(base_url, &seg.uri);
            let seg_byterange = seg
                .byte_range
                .as_ref()
                .map(|br| Self::resolve_byterange(&seg_uri, br, &mut range_cursors));

            segments.push(SegmentSpec {
                index: i,
                uri: seg_uri,
                byterange: seg_byterange,
                key: current_key.clone(),
                init_map: current_map.clone(),
                media_sequence,
            });
        }

        segments
    }

    pub fn resolve_byterange(
        uri: &str,
        br: &ByteRange,
        cursor: &mut HashMap<String, u64>,
    ) -> (u64, u64) {
        let offset = match br.offset {
            Some(off) => off,
            None => *cursor.get(uri).unwrap_or(&0),
        };
        cursor.insert(uri.to_string(), offset + br.length);
        (br.length, offset)
    }

    pub async fn download_segments(
        &self,
        segments: &[SegmentSpec],
        segment_dir: &Path,
        cancel: &CancellationToken,
        on_progress: Option<HlsProgressCallback>,
    ) -> Result<Vec<PathBuf>, AppError> {
        let total = segments.len();
        let mut segment_paths: Vec<Option<PathBuf>> = vec![None; total];
        let max_workers = self.concurrency.min(total.max(1)).max(1);
        let semaphore = Arc::new(Semaphore::new(max_workers));
        let mut join_set: JoinSet<Result<(usize, PathBuf, u64), AppError>> = JoinSet::new();

        for spec in segments.iter().cloned() {
            self.check_cancelled(cancel)?;
            let sem = Arc::clone(&semaphore);
            let dl = self.clone();
            let dir = segment_dir.to_path_buf();
            let tok = cancel.clone();
            join_set.spawn(async move {
                let _permit = tokio::select! {
                    _ = tok.cancelled() => {
                        return Err(AppError::cancelled(
                            "HLS segment download cancelled.",
                            dl.source_id.as_deref(),
                        ));
                    }
                    res = sem.acquire() => res.map_err(|_| {
                        AppError::cancelled("HLS semaphore closed.", dl.source_id.as_deref())
                    })?,
                };
                dl.check_cancelled(&tok)?;
                let out_file = dir.join(format!("seg_{:06}.bin", spec.index));
                if let Ok(meta) = tokio::fs::metadata(&out_file).await {
                    if meta.len() > 0 {
                        return Ok((spec.index, out_file, meta.len()));
                    }
                }
                let payload = dl.download_segment_payload(&spec, &tok).await?;
                dl.check_cancelled(&tok)?;
                let payload_len = payload.len() as u64;
                atomic_write_bytes(&out_file, &payload).await.map_err(|e| {
                    AppError::with_cause(
                        ErrorCode::DownloadFailed,
                        format!("Failed writing segment {}: {e}", out_file.display()),
                        dl.source_id.as_deref(),
                        e,
                    )
                })?;
                Ok((spec.index, out_file, payload_len))
            });
        }

        let mut completed_count = 0usize;
        let mut total_bytes = 0u64;

        loop {
            let next = tokio::select! {
                _ = cancel.cancelled() => {
                    join_set.abort_all();
                    return Err(AppError::cancelled(
                        "HLS segment download cancelled.",
                        self.source_id.as_deref(),
                    ));
                }
                res = join_set.join_next() => res,
            };

            let Some(join_res) = next else {
                break;
            };

            match join_res {
                Ok(Ok((idx, path, seg_len))) => {
                    segment_paths[idx] = Some(path);
                    completed_count += 1;
                    total_bytes += seg_len;
                    if let Some(ref cb) = on_progress {
                        cb(completed_count, total, total_bytes);
                    }
                }
                Ok(Err(err)) => {
                    join_set.abort_all();
                    if err.code == ErrorCode::Cancelled || cancel.is_cancelled() {
                        return Err(AppError::cancelled(err.message, self.source_id.as_deref()));
                    }
                    return Err(err);
                }
                Err(join_err) => {
                    join_set.abort_all();
                    if cancel.is_cancelled() {
                        return Err(AppError::cancelled(
                            "HLS segment download cancelled.",
                            self.source_id.as_deref(),
                        ));
                    }
                    return Err(AppError::with_source(
                        ErrorCode::DownloadFailed,
                        format!("HLS segment worker failed: {join_err}"),
                        self.source_id.as_deref(),
                    ));
                }
            }
        }

        Ok(segment_paths.into_iter().flatten().collect())
    }

    pub async fn download_segment_payload(
        &self,
        spec: &SegmentSpec,
        cancel: &CancellationToken,
    ) -> Result<Vec<u8>, AppError> {
        self.check_cancelled(cancel)?;
        let raw = self.fetch_encrypted_or_plain_segment(spec, cancel).await?;
        let Some(ref key_spec) = spec.key else {
            return Ok(raw);
        };
        let method = key_spec.method.as_deref().unwrap_or("NONE");
        if method.eq_ignore_ascii_case("NONE") || method.trim().is_empty() {
            return Ok(raw);
        }
        self.decrypt_segment(spec, &raw, cancel).await
    }

    async fn fetch_encrypted_or_plain_segment(
        &self,
        spec: &SegmentSpec,
        cancel: &CancellationToken,
    ) -> Result<Vec<u8>, AppError> {
        let Some(ref key_spec) = spec.key else {
            return self.fetch_bytes(&spec.uri, spec.byterange, cancel).await;
        };
        let method = key_spec.method.as_deref().unwrap_or("NONE");
        if method.eq_ignore_ascii_case("NONE") || method.trim().is_empty() {
            return self.fetch_bytes(&spec.uri, spec.byterange, cancel).await;
        }
        let mode = Self::classify_encryption_method(method);
        if matches!(mode, "DRM" | "UNSUPPORTED") {
            return Err(AppError::with_source(
                ErrorCode::DownloadFailed,
                format!("Unsupported encryption method: {method}"),
                self.source_id.as_deref(),
            ));
        }
        let Some((length, offset)) = spec.byterange else {
            return self.fetch_bytes(&spec.uri, None, cancel).await;
        };
        let block = 16u64;
        let aligned_start = (offset / block) * block;
        let aligned_end = (offset + length).div_ceil(block) * block;
        if mode == "CTR" {
            return self
                .fetch_bytes(
                    &spec.uri,
                    Some((aligned_end - aligned_start, aligned_start)),
                    cancel,
                )
                .await;
        }
        let fetch_start = if aligned_start > 0 {
            aligned_start - block
        } else {
            aligned_start
        };
        self.fetch_bytes(
            &spec.uri,
            Some((aligned_end - fetch_start, fetch_start)),
            cancel,
        )
        .await
    }

    pub async fn decrypt_segment(
        &self,
        spec: &SegmentSpec,
        raw_ciphertext: &[u8],
        cancel: &CancellationToken,
    ) -> Result<Vec<u8>, AppError> {
        let key_spec = spec.key.as_ref().ok_or_else(|| {
            AppError::with_source(
                ErrorCode::DownloadFailed,
                "Missing key spec for encrypted segment",
                self.source_id.as_deref(),
            )
        })?;

        let keyformat = key_spec
            .keyformat
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if !keyformat.is_empty() && keyformat != "identity" {
            return Err(AppError::with_source(
                ErrorCode::DownloadFailed,
                format!("Unsupported KEYFORMAT={keyformat} (likely DRM)."),
                self.source_id.as_deref(),
            ));
        }

        let key_uri = key_spec.uri.as_deref().ok_or_else(|| {
            AppError::with_source(
                ErrorCode::DownloadFailed,
                format!(
                    "Encrypted segment is missing key URI at index {}",
                    spec.index
                ),
                self.source_id.as_deref(),
            )
        })?;
        let method = key_spec.method.as_deref().unwrap_or("AES-128");
        let mode = Self::classify_encryption_method(method);
        if matches!(mode, "DRM" | "UNSUPPORTED") {
            return Err(AppError::with_source(
                ErrorCode::DownloadFailed,
                format!("Unsupported encryption method: {method}"),
                self.source_id.as_deref(),
            ));
        }

        let raw_key = self.get_key_bytes(key_uri, cancel).await?;
        let key_bytes = self.prepare_aes_key(method, &raw_key)?;
        let base_iv = Self::derive_iv(
            key_spec.iv.as_deref(),
            spec.media_sequence + spec.index as u64,
        );

        let Some((length, offset)) = spec.byterange else {
            let plaintext =
                Self::decrypt_whole_segment(raw_ciphertext, mode, &key_bytes, &base_iv)?;
            return Ok(if mode == "CBC" {
                Self::maybe_remove_pkcs7_padding(&plaintext)
            } else {
                plaintext
            });
        };

        let block = 16usize;
        let offset_usize = offset as usize;
        let length_usize = length as usize;
        let aligned_start = (offset_usize / block) * block;

        if mode == "CTR" {
            let base_num = u128::from_be_bytes(base_iv);
            let ctr_iv = base_num
                .wrapping_add((aligned_start / block) as u128)
                .to_be_bytes();
            let plain = Self::aes_ctr_crypt(raw_ciphertext, &key_bytes, &ctr_iv)?;
            let start = offset_usize - aligned_start;
            let end = (start + length_usize).min(plain.len());
            return Ok(plain[start..end].to_vec());
        }

        let (iv, drop_bytes) = if aligned_start > 0 {
            ([0u8; 16], offset_usize - aligned_start + block)
        } else {
            (base_iv, offset_usize - aligned_start)
        };
        let plain = Self::aes_cbc_decrypt(raw_ciphertext, &key_bytes, &iv)?;
        let start = drop_bytes.min(plain.len());
        let end = (start + length_usize).min(plain.len());
        Ok(plain[start..end].to_vec())
    }

    pub async fn merge_segments(
        &self,
        segments: &[SegmentSpec],
        segment_paths: &[PathBuf],
        merged_path: &Path,
        cancel: &CancellationToken,
    ) -> Result<(), AppError> {
        let mut last_map_key: Option<String> = None;
        let mut map_payloads: Vec<Option<Vec<u8>>> = Vec::with_capacity(segments.len());
        for spec in segments {
            self.check_cancelled(cancel)?;
            if let Some(ref init_map) = spec.init_map {
                let map_key = match init_map.byterange {
                    Some((l, o)) => format!("{}|{l}@{o}", init_map.uri),
                    None => format!("{}|", init_map.uri),
                };
                if last_map_key.as_deref() != Some(map_key.as_str()) {
                    let bytes = self.get_map_bytes(init_map, cancel).await?;
                    last_map_key = Some(map_key);
                    map_payloads.push(Some(bytes));
                    continue;
                }
            }
            map_payloads.push(None);
        }

        let out_path = merged_path.to_path_buf();
        let seg_paths = segment_paths.to_vec();
        let cancel_clone = cancel.clone();
        let source_id = self.source_id.clone();

        tokio::task::spawn_blocking(move || -> Result<(), AppError> {
            let file = fs::File::create(&out_path).map_err(|e| {
                AppError::with_cause(
                    ErrorCode::DownloadFailed,
                    format!("Failed creating merged file {}: {e}", out_path.display()),
                    source_id.as_deref(),
                    e,
                )
            })?;
            let mut writer = BufWriter::new(file);
            for (seg_path, maybe_map) in seg_paths.iter().zip(map_payloads.iter()) {
                if cancel_clone.is_cancelled() {
                    return Err(AppError::cancelled(
                        "HLS merge cancelled.",
                        source_id.as_deref(),
                    ));
                }
                if let Some(map_bytes) = maybe_map {
                    writer.write_all(map_bytes).map_err(|e| {
                        AppError::with_cause(
                            ErrorCode::DownloadFailed,
                            format!("Failed writing init map: {e}"),
                            source_id.as_deref(),
                            e,
                        )
                    })?;
                }
                let mut reader = fs::File::open(seg_path).map_err(|e| {
                    AppError::with_cause(
                        ErrorCode::DownloadFailed,
                        format!("Failed reading segment {}: {e}", seg_path.display()),
                        source_id.as_deref(),
                        e,
                    )
                })?;
                std::io::copy(&mut reader, &mut writer).map_err(|e| {
                    AppError::with_cause(
                        ErrorCode::DownloadFailed,
                        format!("Failed merging segment {}: {e}", seg_path.display()),
                        source_id.as_deref(),
                        e,
                    )
                })?;
            }
            writer.flush().map_err(|e| {
                AppError::with_cause(
                    ErrorCode::DownloadFailed,
                    format!("Failed flushing merged file: {e}"),
                    source_id.as_deref(),
                    e,
                )
            })?;
            Ok(())
        })
        .await
        .map_err(|e| {
            AppError::with_source(
                ErrorCode::DownloadFailed,
                format!("HLS merge task failed: {e}"),
                self.source_id.as_deref(),
            )
        })?
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn finalize_output(
        &self,
        merged_path: &Path,
        temp_dir: &Path,
        segments: &[SegmentSpec],
        selected_variant: Option<&VariantInfo>,
        requested_output_path: Option<&Path>,
        output_format: &str,
        remux: bool,
        cancel: &CancellationToken,
    ) -> Result<(PathBuf, bool, String), AppError> {
        self.check_cancelled(cancel)?;
        let target_extension = Self::guess_target_extension(
            segments,
            selected_variant,
            output_format,
            requested_output_path,
        );
        let destination =
            Self::build_destination_path(requested_output_path, merged_path, &target_extension);
        if let Some(parent) = destination.parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent).await.map_err(|e| {
                    AppError::with_cause(
                        ErrorCode::DownloadFailed,
                        format!("Failed creating destination dir: {e}"),
                        self.source_id.as_deref(),
                        e,
                    )
                })?;
            }
        }

        if remux {
            if let Some(ref ffmpeg) = self.ffmpeg_path {
                let remux_temp = temp_dir.join(format!("remuxed{target_extension}"));
                match self
                    .ffmpeg_copy_audio(ffmpeg, merged_path, &remux_temp, cancel)
                    .await
                {
                    Ok(()) => {
                        atomic_replace_file(&remux_temp, &destination)
                            .await
                            .map_err(|e| {
                                AppError::with_cause(
                                    ErrorCode::DownloadFailed,
                                    format!(
                                        "Failed moving remuxed file to {}: {e}",
                                        destination.display()
                                    ),
                                    self.source_id.as_deref(),
                                    e,
                                )
                            })?;
                        return Ok((destination, true, target_extension));
                    }
                    Err(err) if err.code == ErrorCode::Cancelled => return Err(err),
                    Err(err) => {
                        self.check_cancelled(cancel)?;
                        tracing::warn!("ffmpeg remux failed, falling back to direct copy: {err}");
                    }
                }
            }
        }

        self.check_cancelled(cancel)?;
        atomic_replace_file(merged_path, &destination)
            .await
            .map_err(|e| {
                AppError::with_cause(
                    ErrorCode::DownloadFailed,
                    format!(
                        "Failed moving merged file to {}: {e}",
                        destination.display()
                    ),
                    self.source_id.as_deref(),
                    e,
                )
            })?;

        let mut dest_suffix = destination
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy().to_ascii_lowercase()))
            .unwrap_or_else(|| target_extension.clone());
        if dest_suffix == ".part" {
            dest_suffix = destination
                .file_stem()
                .and_then(|s| Path::new(s).extension())
                .map(|e| format!(".{}", e.to_string_lossy().to_ascii_lowercase()))
                .unwrap_or(target_extension);
        }

        Ok((destination, false, dest_suffix))
    }

    pub fn build_ffmpeg_args(input_path: &Path, output_path: &Path) -> Vec<String> {
        vec![
            "-v".to_string(),
            "error".to_string(),
            "-y".to_string(),
            "-i".to_string(),
            input_path.to_string_lossy().into_owned(),
            "-vn".to_string(),
            "-map".to_string(),
            "0:a:0".to_string(),
            "-c:a".to_string(),
            "copy".to_string(),
            output_path.to_string_lossy().into_owned(),
        ]
    }

    pub async fn ffmpeg_copy_audio(
        &self,
        executable: &Path,
        input_path: &Path,
        output_path: &Path,
        cancel: &CancellationToken,
    ) -> Result<(), AppError> {
        self.check_cancelled(cancel)?;
        if let Some(parent) = output_path.parent() {
            if !parent.as_os_str().is_empty() {
                tokio::fs::create_dir_all(parent).await.map_err(|e| {
                    AppError::with_cause(
                        ErrorCode::DownloadFailed,
                        format!("Failed creating ffmpeg output dir: {e}"),
                        self.source_id.as_deref(),
                        e,
                    )
                })?;
            }
        }

        let args = Self::build_ffmpeg_args(input_path, output_path);
        let mut cmd = tokio::process::Command::new(executable);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        run_cancellable_command(cmd, cancel, self.source_id.as_deref()).await?;

        let meta = tokio::fs::metadata(output_path).await;
        if meta.map(|m| m.len()).unwrap_or(0) == 0 {
            return Err(AppError::with_source(
                ErrorCode::DownloadFailed,
                "ffmpeg produced an empty output file.",
                self.source_id.as_deref(),
            ));
        }

        Ok(())
    }

    pub fn guess_source_extension(
        segments: &[SegmentSpec],
        variant: Option<&VariantInfo>,
    ) -> String {
        if segments.iter().any(|s| s.init_map.is_some()) {
            if let Some(v) = variant {
                if let Some(ref codecs) = v.codecs {
                    if codecs.to_ascii_lowercase().contains("mp4a") {
                        return ".m4a".to_string();
                    }
                }
            }
            return ".mp4".to_string();
        }
        let exts: Vec<String> = segments
            .iter()
            .take(10)
            .filter_map(|s| {
                let clean = s.uri.split('?').next().unwrap_or(&s.uri);
                Path::new(clean)
                    .extension()
                    .map(|e| format!(".{}", e.to_string_lossy().to_ascii_lowercase()))
            })
            .collect();
        let codecs = variant
            .and_then(|v| v.codecs.as_deref())
            .unwrap_or("")
            .to_ascii_lowercase();

        if exts.iter().any(|e| e == ".aac" || e == ".adts") {
            return ".aac".to_string();
        }
        if exts.iter().any(|e| e == ".mp3") {
            return ".mp3".to_string();
        }
        if exts.iter().any(|e| e == ".ts") {
            return ".ts".to_string();
        }
        if codecs.contains("mp4a") {
            return ".m4a".to_string();
        }
        if codecs.contains("mp3") {
            return ".mp3".to_string();
        }
        ".bin".to_string()
    }

    pub fn guess_target_extension(
        segments: &[SegmentSpec],
        variant: Option<&VariantInfo>,
        output_format: &str,
        requested_output_path: Option<&Path>,
    ) -> String {
        let fmt = output_format.trim();
        if !fmt.is_empty() && !fmt.eq_ignore_ascii_case("auto") {
            return format!(".{}", fmt.to_ascii_lowercase().trim_start_matches('.'));
        }
        if let Some(req_path) = requested_output_path {
            let mut suffix = req_path
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy().to_ascii_lowercase()))
                .unwrap_or_default();
            if suffix == ".part" {
                suffix = req_path
                    .file_stem()
                    .and_then(|s| Path::new(s).extension())
                    .map(|e| format!(".{}", e.to_string_lossy().to_ascii_lowercase()))
                    .unwrap_or_default();
            }
            if !suffix.is_empty() && suffix != ".bin" {
                return suffix;
            }
        }
        let codecs = variant
            .and_then(|v| v.codecs.as_deref())
            .unwrap_or("")
            .to_ascii_lowercase();
        if codecs.contains("mp4a") {
            return ".m4a".to_string();
        }
        if codecs.contains("mp3") {
            return ".mp3".to_string();
        }
        if codecs.contains("opus") {
            return ".opus".to_string();
        }
        if codecs.contains("vorbis") {
            return ".ogg".to_string();
        }
        Self::guess_source_extension(segments, variant)
    }

    pub fn build_destination_path(
        requested_output_path: Option<&Path>,
        merged_path: &Path,
        target_extension: &str,
    ) -> PathBuf {
        if let Some(req) = requested_output_path {
            if req.extension().is_some() {
                return req.to_path_buf();
            }
            let ext_clean = target_extension.trim_start_matches('.');
            return req.with_extension(ext_clean);
        }
        let stem = merged_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("merged");
        let parent = merged_path.parent().unwrap_or_else(|| Path::new("."));
        parent.join(format!("{stem}{target_extension}"))
    }

    fn make_http_options(
        &self,
        extra_headers: Option<BTreeMap<String, String>>,
    ) -> HttpRequestOptions {
        let mut base_headers = self.headers.clone();
        if let Some(extra) = extra_headers {
            for (k, v) in extra {
                base_headers.insert(k, v);
            }
        }
        HttpRequestOptions {
            source_id: self.source_id.clone(),
            phase: RequestPhase::Download,
            base_headers,
            base_cookies: if self.cookies.is_empty() {
                None
            } else {
                Some(CookieInput::Map(self.cookies.clone()))
            },
            base_proxies: self.proxies.clone(),
            request_overrides: self.request_overrides.clone(),
            tls_fallback: true,
            ..Default::default()
        }
    }

    async fn fetch_text(&self, url: &str, cancel: &CancellationToken) -> Result<String, AppError> {
        self.check_cancelled(cancel)?;
        let opts = self.make_http_options(None);
        let resp = self.http_client.get(url, opts, cancel.clone()).await?;
        resp.text().await
    }

    async fn fetch_bytes(
        &self,
        url: &str,
        byterange: Option<(u64, u64)>,
        cancel: &CancellationToken,
    ) -> Result<Vec<u8>, AppError> {
        self.check_cancelled(cancel)?;
        let extra = byterange.map(|(length, offset)| {
            let mut m = BTreeMap::new();
            m.insert(
                "Range".to_string(),
                format!("bytes={offset}-{}", offset + length.saturating_sub(1)),
            );
            m
        });
        let opts = self.make_http_options(extra);
        let mut resp = self
            .http_client
            .get_stream(url, opts, cancel.clone())
            .await?;
        let resp_status = resp.status_code;
        let mut out = Vec::new();
        loop {
            self.check_cancelled(cancel)?;
            let chunk = tokio::select! {
                _ = cancel.cancelled() => {
                    return Err(AppError::cancelled(
                        "HLS stream read cancelled.",
                        self.source_id.as_deref(),
                    ));
                }
                res = resp.next_chunk() => {
                    match res {
                        Ok(opt) => opt,
                        Err(e) => {
                            if cancel.is_cancelled() || e.code == ErrorCode::Cancelled {
                                return Err(AppError::cancelled(
                                    "HLS stream read cancelled.",
                                    self.source_id.as_deref(),
                                ));
                            }
                            return Err(e);
                        }
                    }
                }
            };
            let Some(bytes) = chunk else {
                break;
            };
            out.extend_from_slice(&bytes);
        }
        // If server ignored the Range header and returned 200 OK with full body, slice requested range.
        if let Some((length, offset)) = byterange {
            if resp_status == 200 {
                let start = (offset as usize).min(out.len());
                let end = start.saturating_add(length as usize).min(out.len());
                return Ok(out[start..end].to_vec());
            }
        }
        Ok(out)
    }

    pub async fn get_key_bytes(
        &self,
        key_uri: &str,
        cancel: &CancellationToken,
    ) -> Result<Vec<u8>, AppError> {
        self.check_cancelled(cancel)?;
        if let Some(rest) = key_uri.strip_prefix("data:") {
            if let Some((_, b64)) = rest.split_once("base64,") {
                return base64::engine::general_purpose::STANDARD
                    .decode(b64.trim())
                    .map_err(|e| {
                        AppError::with_cause(
                            ErrorCode::DownloadFailed,
                            format!("Invalid base64 data: key URI: {e}"),
                            self.source_id.as_deref(),
                            e,
                        )
                    });
            }
            if let Some((_, raw)) = rest.split_once(',') {
                return Ok(raw.as_bytes().to_vec());
            }
            return Err(AppError::with_source(
                ErrorCode::DownloadFailed,
                "Unsupported data: key URI",
                self.source_id.as_deref(),
            ));
        }

        if key_uri.starts_with("skd://") {
            return Err(AppError::with_source(
                ErrorCode::DownloadFailed,
                "skd:// indicates DRM and is not supported.",
                self.source_id.as_deref(),
            ));
        }

        {
            let guard = self.key_cache.lock().await;
            if let Some(cached) = guard.get(key_uri) {
                return Ok(cached.clone());
            }
        }

        let data = self.fetch_bytes(key_uri, None, cancel).await?;
        let mut guard = self.key_cache.lock().await;
        guard.insert(key_uri.to_string(), data.clone());
        Ok(data)
    }

    pub async fn get_map_bytes(
        &self,
        map_spec: &MapSpec,
        cancel: &CancellationToken,
    ) -> Result<Vec<u8>, AppError> {
        self.check_cancelled(cancel)?;
        let cache_key = match map_spec.byterange {
            Some((l, o)) => format!("{}|{l}@{o}", map_spec.uri),
            None => format!("{}|", map_spec.uri),
        };
        {
            let guard = self.map_cache.lock().await;
            if let Some(cached) = guard.get(&cache_key) {
                return Ok(cached.clone());
            }
        }
        let data = self
            .fetch_bytes(&map_spec.uri, map_spec.byterange, cancel)
            .await?;
        let mut guard = self.map_cache.lock().await;
        guard.insert(cache_key, data.clone());
        Ok(data)
    }

    pub fn classify_encryption_method(method: &str) -> &'static str {
        let normalized = method.trim().to_ascii_uppercase().replace('_', "-");
        match normalized.as_str() {
            "AES-128" | "AES-128-CBC" | "AES-192-CBC" | "AES-256-CBC" | "AES-CBC" | "CBC" => "CBC",
            "AES-CTR" | "AES-128-CTR" | "AES-192-CTR" | "AES-256-CTR" => "CTR",
            _ if normalized.starts_with("SAMPLE-AES") || normalized.contains("SKD") => "DRM",
            _ => "UNSUPPORTED",
        }
    }

    pub fn decode_key_guess(key_bytes: &[u8]) -> Vec<u8> {
        let trimmed = trim_ascii_whitespace(key_bytes);
        if trimmed.contains(&0u8) {
            return trimmed.to_vec();
        }
        let hex_candidate =
            if trimmed.len() >= 2 && (trimmed.starts_with(b"0x") || trimmed.starts_with(b"0X")) {
                &trimmed[2..]
            } else {
                trimmed
            };
        if matches!(hex_candidate.len(), 32 | 48 | 64)
            && hex_candidate.iter().all(|b| b.is_ascii_hexdigit())
        {
            if let Ok(decoded) = hex::decode(hex_candidate) {
                return decoded;
            }
        }
        if !trimmed.is_empty()
            && trimmed.len().is_multiple_of(4)
            && trimmed.iter().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'\r' | b'\n')
            })
        {
            let cleaned: Vec<u8> = trimmed
                .iter()
                .copied()
                .filter(|b| !matches!(b, b'\r' | b'\n'))
                .collect();
            if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(&cleaned) {
                if matches!(decoded.len(), 16 | 24 | 32) {
                    return decoded;
                }
            }
        }
        trimmed.to_vec()
    }

    pub fn expected_key_length(method: &str) -> usize {
        let upper = method.to_ascii_uppercase();
        if upper.contains("256") {
            32
        } else if upper.contains("192") {
            24
        } else {
            16
        }
    }

    pub fn prepare_aes_key(&self, method: &str, key_bytes: &[u8]) -> Result<Vec<u8>, AppError> {
        let key = Self::decode_key_guess(key_bytes);
        let expected = Self::expected_key_length(method);
        if key.len() == expected {
            return Ok(key);
        }
        if self.strict_key_length {
            return Err(AppError::with_source(
                ErrorCode::DownloadFailed,
                format!(
                    "Bad key length for {method}: got {} bytes, expected {expected}",
                    key.len()
                ),
                self.source_id.as_deref(),
            ));
        }
        tracing::warn!(
            "Key length mismatch for {method}: got {}, expected {expected}. Using best-effort fix.",
            key.len()
        );
        if key.len() > expected {
            Ok(key[..expected].to_vec())
        } else {
            let mut padded = key;
            padded.resize(expected, 0u8);
            Ok(padded)
        }
    }

    pub fn derive_iv(iv_string: Option<&str>, sequence_number: u64) -> [u8; 16] {
        let Some(raw) = iv_string else {
            return (sequence_number as u128).to_be_bytes();
        };
        let text = raw.trim().to_ascii_lowercase();
        let stripped = text.strip_prefix("0x").unwrap_or(&text);
        let bytes = if !stripped.is_empty() && stripped.bytes().all(|b| b.is_ascii_hexdigit()) {
            let even = if stripped.len() % 2 == 1 {
                format!("0{stripped}")
            } else {
                stripped.to_string()
            };
            hex::decode(&even).unwrap_or_else(|_| stripped.as_bytes().to_vec())
        } else {
            stripped.as_bytes().to_vec()
        };
        let mut out = [0u8; 16];
        if bytes.len() >= 16 {
            out.copy_from_slice(&bytes[bytes.len() - 16..]);
        } else {
            out[16 - bytes.len()..].copy_from_slice(&bytes);
        }
        out
    }

    pub fn decrypt_whole_segment(
        ciphertext: &[u8],
        mode: &str,
        key: &[u8],
        iv: &[u8; 16],
    ) -> Result<Vec<u8>, AppError> {
        match mode {
            "CBC" => Self::aes_cbc_decrypt(ciphertext, key, iv),
            "CTR" => Self::aes_ctr_crypt(ciphertext, key, iv),
            _ => Err(AppError::new(
                ErrorCode::DownloadFailed,
                format!("Unsupported decrypt mode: {mode}"),
            )),
        }
    }

    pub fn aes_cbc_decrypt(
        ciphertext: &[u8],
        key: &[u8],
        iv: &[u8; 16],
    ) -> Result<Vec<u8>, AppError> {
        if !ciphertext.len().is_multiple_of(16) {
            return Err(AppError::new(
                ErrorCode::DownloadFailed,
                format!(
                    "CBC ciphertext length is not a multiple of 16: {}",
                    ciphertext.len()
                ),
            ));
        }
        let mut buf = ciphertext.to_vec();
        match key.len() {
            16 => {
                cbc::Decryptor::<aes::Aes128>::new_from_slices(key, iv)
                    .map_err(|e| {
                        AppError::new(
                            ErrorCode::DownloadFailed,
                            format!("AES-128-CBC init error: {e}"),
                        )
                    })?
                    .decrypt_padded_mut::<NoPadding>(&mut buf)
                    .map_err(|e| {
                        AppError::new(
                            ErrorCode::DownloadFailed,
                            format!("AES-128-CBC decrypt error: {e}"),
                        )
                    })?;
            }
            24 => {
                cbc::Decryptor::<aes::Aes192>::new_from_slices(key, iv)
                    .map_err(|e| {
                        AppError::new(
                            ErrorCode::DownloadFailed,
                            format!("AES-192-CBC init error: {e}"),
                        )
                    })?
                    .decrypt_padded_mut::<NoPadding>(&mut buf)
                    .map_err(|e| {
                        AppError::new(
                            ErrorCode::DownloadFailed,
                            format!("AES-192-CBC decrypt error: {e}"),
                        )
                    })?;
            }
            32 => {
                cbc::Decryptor::<aes::Aes256>::new_from_slices(key, iv)
                    .map_err(|e| {
                        AppError::new(
                            ErrorCode::DownloadFailed,
                            format!("AES-256-CBC init error: {e}"),
                        )
                    })?
                    .decrypt_padded_mut::<NoPadding>(&mut buf)
                    .map_err(|e| {
                        AppError::new(
                            ErrorCode::DownloadFailed,
                            format!("AES-256-CBC decrypt error: {e}"),
                        )
                    })?;
            }
            other => {
                return Err(AppError::new(
                    ErrorCode::DownloadFailed,
                    format!("Unsupported AES key length: {other}"),
                ));
            }
        }
        Ok(buf)
    }

    pub fn aes_ctr_crypt(data: &[u8], key: &[u8], iv: &[u8; 16]) -> Result<Vec<u8>, AppError> {
        let mut buf = data.to_vec();
        match key.len() {
            16 => {
                ctr::Ctr128BE::<aes::Aes128>::new_from_slices(key, iv)
                    .map_err(|e| {
                        AppError::new(
                            ErrorCode::DownloadFailed,
                            format!("AES-128-CTR init error: {e}"),
                        )
                    })?
                    .apply_keystream(&mut buf);
            }
            24 => {
                ctr::Ctr128BE::<aes::Aes192>::new_from_slices(key, iv)
                    .map_err(|e| {
                        AppError::new(
                            ErrorCode::DownloadFailed,
                            format!("AES-192-CTR init error: {e}"),
                        )
                    })?
                    .apply_keystream(&mut buf);
            }
            32 => {
                ctr::Ctr128BE::<aes::Aes256>::new_from_slices(key, iv)
                    .map_err(|e| {
                        AppError::new(
                            ErrorCode::DownloadFailed,
                            format!("AES-256-CTR init error: {e}"),
                        )
                    })?
                    .apply_keystream(&mut buf);
            }
            other => {
                return Err(AppError::new(
                    ErrorCode::DownloadFailed,
                    format!("Unsupported AES key length: {other}"),
                ));
            }
        }
        Ok(buf)
    }

    pub fn maybe_remove_pkcs7_padding(plaintext: &[u8]) -> Vec<u8> {
        if plaintext.is_empty() {
            return Vec::new();
        }
        let pad_len = *plaintext.last().unwrap() as usize;
        if !(1..=16).contains(&pad_len) || pad_len > plaintext.len() {
            return plaintext.to_vec();
        }
        if plaintext[plaintext.len() - pad_len..]
            .iter()
            .all(|&b| b as usize == pad_len)
        {
            plaintext[..plaintext.len() - pad_len].to_vec()
        } else {
            plaintext.to_vec()
        }
    }
}

pub fn parse_m3u8_text(text: &str, source_id: Option<&str>) -> Result<Playlist, AppError> {
    let (_, playlist) = m3u8_rs::parse_playlist(text.as_bytes()).map_err(|e| {
        AppError::with_source(
            ErrorCode::ParseFailed,
            format!("Failed to parse M3U8 playlist: {e}"),
            source_id,
        )
    })?;
    Ok(playlist)
}

pub async fn run_cancellable_command(
    mut cmd: tokio::process::Command,
    cancel: &CancellationToken,
    source_id: Option<&str>,
) -> Result<(), AppError> {
    if cancel.is_cancelled() {
        return Err(AppError::cancelled("ffmpeg remux cancelled.", source_id));
    }
    let mut child = cmd.spawn().map_err(|e| {
        AppError::with_cause(
            ErrorCode::DownloadFailed,
            format!("Failed spawning ffmpeg: {e}"),
            source_id,
            e,
        )
    })?;

    let mut stderr_handle = child.stderr.take();
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(ref mut stderr) = stderr_handle {
            let _ = tokio::io::AsyncReadExt::read_to_end(stderr, &mut buf).await;
        }
        buf
    });

    let status = tokio::select! {
        _ = cancel.cancelled() => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            stderr_task.abort();
            return Err(AppError::cancelled("ffmpeg remux cancelled.", source_id));
        }
        _ = tokio::time::sleep(std::time::Duration::from_secs(120)) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            stderr_task.abort();
            return Err(AppError::with_source(
                ErrorCode::DownloadFailed,
                "ffmpeg remux timed out after 120s.",
                source_id,
            ));
        }
        res = child.wait() => {
            res.map_err(|e| {
                AppError::with_cause(
                    ErrorCode::DownloadFailed,
                    format!("Failed waiting on ffmpeg: {e}"),
                    source_id,
                    e,
                )
            })?
        }
    };

    let stderr_bytes = stderr_task.await.unwrap_or_default();
    if !status.success() {
        let err_msg = String::from_utf8_lossy(&stderr_bytes).trim().to_string();
        return Err(AppError::with_source(
            ErrorCode::DownloadFailed,
            if err_msg.is_empty() {
                format!("ffmpeg remux failed with exit status {status}")
            } else {
                err_msg
            },
            source_id,
        ));
    }

    Ok(())
}

pub fn find_ffmpeg_in_path() -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    let exe_name = if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    for dir in std::env::split_paths(&path_var) {
        let cand = dir.join(exe_name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn resolve_url(base: &str, rel: &str) -> String {
    if rel.starts_with("http://") || rel.starts_with("https://") {
        return rel.to_string();
    }
    if let Ok(base_url) = Url::parse(base) {
        if let Ok(joined) = base_url.join(rel) {
            return joined.to_string();
        }
    }
    rel.to_string()
}

fn trim_ascii_whitespace(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map(|i| i + 1)
        .unwrap_or(start);
    &bytes[start..end]
}

async fn atomic_write_bytes(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            tokio::fs::create_dir_all(parent).await?;
        }
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = path.with_file_name(format!(
        "{}.tmp.{}.{nanos}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("seg"),
        fastrand::u64(..)
    ));

    {
        let mut f = tokio::fs::File::create(&tmp).await?;
        tokio::io::AsyncWriteExt::write_all(&mut f, data).await?;
        tokio::io::AsyncWriteExt::flush(&mut f).await?;
        let _ = f.sync_all().await;
    }
    if let Err(e) = tokio::fs::rename(&tmp, path).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(e);
    }
    Ok(())
}

async fn atomic_replace_file(src: &Path, dest: &Path) -> std::io::Result<()> {
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            tokio::fs::create_dir_all(parent).await?;
        }
    }
    if tokio::fs::rename(src, dest).await.is_ok() {
        return Ok(());
    }
    let tmp_dest = dest.with_file_name(format!(
        "{}.tmp.{:016x}",
        dest.file_name().and_then(|n| n.to_str()).unwrap_or("out"),
        fastrand::u64(..)
    ));
    tokio::fs::copy(src, &tmp_dest).await?;
    if let Err(e) = tokio::fs::rename(&tmp_dest, dest).await {
        let _ = tokio::fs::remove_file(&tmp_dest).await;
        return Err(e);
    }
    Ok(())
}
