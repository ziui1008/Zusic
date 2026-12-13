use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{BlockEncryptMut, KeyIvInit, StreamCipher};
use lofty::config::ParseOptions;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::flac::FlacFile;
use lofty::id3::v2::{Frame, FrameId, Id3v2Tag};
use lofty::mp4::{AtomIdent, Mp4File};
use lofty::ogg::{OggPictureStorage, VorbisComments, VorbisFile};
use lofty::tag::TagType;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use zusic_core::{
    AppConfig, AppError, AppEvent, AudioProbeResult, ErrorCode, EventBus, SongInfo, TaskStatus,
};
use zusic_download::{
    asf_fallback, audio_readable, check_environment_with_options, find_ffmpeg_in_path,
    install_ffmpeg_with_options, parse_m3u8_text, resolve_ffmpeg_path_with_search,
    run_cancellable_command, safe_edit_audio, DownloadManager, EnvProgressCallback, HlsDownloader,
    TagWriter, CREATE_NO_WINDOW,
};
use zusic_net::{HttpClient, HttpTransport, MockTransport, TransportRequest, TransportResponse};

async fn wait_until<F>(mut pred: F, timeout_ms: u64) -> bool
where
    F: FnMut() -> bool,
{
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    while tokio::time::Instant::now() < deadline {
        if pred() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    pred()
}

fn make_sample_audio_file(target: &Path) -> bool {
    let Some(ffmpeg) = find_ffmpeg_in_path() else {
        return false;
    };
    let status = Command::new(ffmpeg)
        .args([
            "-v",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=44100:cl=stereo",
            "-t",
            "0.2",
        ])
        .arg(target)
        .status();
    matches!(status, Ok(s) if s.success())
        && target.exists()
        && std::fs::metadata(target).map(|m| m.len()).unwrap_or(0) > 0
}

fn encrypt_aes_128_cbc(key: &[u8; 16], iv: &[u8; 16], plain: &[u8]) -> Vec<u8> {
    let mut buf = vec![0u8; plain.len() + 16];
    buf[..plain.len()].copy_from_slice(plain);
    let ct = cbc::Encryptor::<aes::Aes128>::new(key.into(), iv.into())
        .encrypt_padded_mut::<Pkcs7>(&mut buf, plain.len())
        .unwrap();
    ct.to_vec()
}

fn fake_jpeg_bytes() -> Vec<u8> {
    let mut v = vec![0xFF, 0xD8, 0xFF, 0xE0];
    v.extend(std::iter::repeat_n(0u8, 64));
    v
}

// ---------------------------------------------------------------------------
// 1. Dependency Boundary Rules
// ---------------------------------------------------------------------------

#[test]
fn test_dependency_boundaries() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let metadata = cargo_metadata::MetadataCommand::new()
        .manifest_path(manifest_dir.join("Cargo.toml"))
        .no_deps()
        .exec()
        .expect("cargo metadata failed");

    let pkg = metadata
        .packages
        .iter()
        .find(|p| p.name == "zusic-download")
        .expect("zusic-download package missing");

    for dep in &pkg.dependencies {
        assert_ne!(dep.name, "zusic-sources");
        assert_ne!(dep.name, "zusic-app");
        assert_ne!(dep.name, "zusic-gui");
        assert!(
            !matches!(
                dep.name.as_str(),
                "ratatui"
                    | "crossterm"
                    | "cursive"
                    | "dialoguer"
                    | "indicatif"
                    | "axum"
                    | "actix-web"
                    | "warp"
                    | "rocket"
                    | "tiny_http"
                    | "wry"
                    | "tao"
                    | "tauri"
                    | "webview2-com"
                    | "cef"
            ),
            "forbidden crate dependency: {}",
            dep.name
        );
    }
}

// ---------------------------------------------------------------------------
// 2, 3, 4, 16. HlsDownloader Tests
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_hls_master_and_aes128_cbc_decrypt_with_real_and_fallback_ffmpeg() {
    let tmp = tempfile::tempdir().unwrap();
    let key_bytes = *b"0123456789abcdef";
    let iv_bytes =
        <[u8; 16]>::try_from(hex::decode("00112233445566778899aabbccddeeff").unwrap()).unwrap();
    let plain_seg0 = b"SEG0_AUDIO_DATA_".repeat(3);
    let plain_seg1 = b"SEG1_AUDIO_FINAL".to_vec();

    let enc0 = encrypt_aes_128_cbc(&key_bytes, &iv_bytes, &plain_seg0);
    let enc1 = encrypt_aes_128_cbc(&key_bytes, &iv_bytes, &plain_seg1);

    let master_m3u8 = concat!(
        "#EXTM3U\n",
        "#EXT-X-STREAM-INF:BANDWIDTH=128000,CODECS=\"mp4a.40.2\"\n",
        "low/media.m3u8\n",
        "#EXT-X-STREAM-INF:BANDWIDTH=320000,CODECS=\"mp4a.40.2\"\n",
        "high/media.m3u8\n"
    );
    let media_m3u8 = concat!(
        "#EXTM3U\n",
        "#EXT-X-TARGETDURATION:5\n",
        "#EXT-X-MEDIA-SEQUENCE:10\n",
        "#EXT-X-KEY:METHOD=AES-128,URI=\"https://cdn.test/key.bin\",IV=0x00112233445566778899aabbccddeeff\n",
        "#EXTINF:5.0,\n",
        "seg0.ts\n",
        "#EXTINF:5.0,\n",
        "seg1.ts\n",
        "#EXT-X-ENDLIST\n"
    );

    let transport = Arc::new(MockTransport::new(
        move |req: &TransportRequest| match req.url.as_str() {
            "https://cdn.test/master.m3u8" => Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                BTreeMap::new(),
                master_m3u8.as_bytes().to_vec(),
            )),
            "https://cdn.test/high/media.m3u8" => Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                BTreeMap::new(),
                media_m3u8.as_bytes().to_vec(),
            )),
            "https://cdn.test/key.bin" => Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                BTreeMap::new(),
                key_bytes.to_vec(),
            )),
            "https://cdn.test/high/seg0.ts" => Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                BTreeMap::new(),
                enc0.clone(),
            )),
            "https://cdn.test/high/seg1.ts" => Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                BTreeMap::new(),
                enc1.clone(),
            )),
            _ => Ok(TransportResponse::from_bytes(
                404,
                &req.url,
                BTreeMap::new(),
                Vec::new(),
            )),
        },
    ));

    let client = Arc::new(HttpClient::with_transport(AppConfig::default(), transport));
    let hls = HlsDownloader::new(client, tmp.path())
        .with_concurrency(2)
        .with_ffmpeg_path(None);

    let out_file = tmp.path().join("track.m4a.part");
    let progress_updates = Arc::new(Mutex::new(Vec::<(usize, usize, u64)>::new()));
    let prog_clone = Arc::clone(&progress_updates);

    let cancel = CancellationToken::new();
    let report = hls
        .download(
            "https://cdn.test/master.m3u8",
            Some(&out_file),
            "best",
            false,
            true,
            "auto",
            &cancel,
            Some(Arc::new(move |d, t, b| {
                prog_clone.lock().unwrap().push((d, t, b));
            })),
        )
        .await
        .expect("HLS download failed");

    assert_eq!(
        report.selected_variant.as_ref().unwrap().bandwidth,
        Some(320_000)
    );
    assert_eq!(report.segment_count, 2);
    let mut expected = plain_seg0.clone();
    expected.extend_from_slice(&plain_seg1);
    assert_eq!(std::fs::read(&out_file).unwrap(), expected);
    assert_eq!(
        progress_updates.lock().unwrap().last().map(|x| (x.0, x.1)),
        Some((2, 2))
    );
    let leftover_temps: Vec<_> = std::fs::read_dir(tmp.path())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("zusic_hls_"))
        .collect();
    assert!(leftover_temps.is_empty());

    // Verify ffmpeg args and CREATE_NO_WINDOW constant
    assert_eq!(CREATE_NO_WINDOW, 0x0800_0000);
    let args = HlsDownloader::build_ffmpeg_args(Path::new("merged.aac"), Path::new("remuxed.m4a"));
    assert_eq!(
        args,
        vec![
            "-v",
            "error",
            "-y",
            "-i",
            "merged.aac",
            "-vn",
            "-map",
            "0:a:0",
            "-c:a",
            "copy",
            "remuxed.m4a"
        ]
    );

    // Also verify real ffmpeg remux on real AAC ADTS audio if ffmpeg is installed
    if let Some(ffmpeg) = find_ffmpeg_in_path() {
        let aac_src = tmp.path().join("sample.aac");
        assert!(make_sample_audio_file(&aac_src));
        let aac_bytes = std::fs::read(&aac_src).unwrap();
        let half = aac_bytes.len() / 2;
        let seg0 = aac_bytes[..half].to_vec();
        let seg1 = aac_bytes[half..].to_vec();
        let m3u8 = "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:1.0,\nhttps://cdn.test/s0.aac\n#EXTINF:1.0,\nhttps://cdn.test/s1.aac\n#EXT-X-ENDLIST\n";
        let tr2 = Arc::new(MockTransport::new(move |req: &TransportRequest| {
            let body = match req.url.as_str() {
                "https://cdn.test/aac.m3u8" => m3u8.as_bytes().to_vec(),
                "https://cdn.test/s0.aac" => seg0.clone(),
                "https://cdn.test/s1.aac" => seg1.clone(),
                _ => Vec::new(),
            };
            Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                BTreeMap::new(),
                body,
            ))
        }));
        let client2 = Arc::new(HttpClient::with_transport(AppConfig::default(), tr2));
        let hls2 = HlsDownloader::new(client2, tmp.path()).with_ffmpeg_path(Some(ffmpeg));
        let m4a_part = tmp.path().join("real_remux.m4a.part");
        let rep2 = hls2
            .download(
                "https://cdn.test/aac.m3u8",
                Some(&m4a_part),
                "best",
                false,
                true,
                "auto",
                &CancellationToken::new(),
                None,
            )
            .await
            .unwrap();
        assert!(rep2.used_ffmpeg);
        assert!(m4a_part.exists());
        assert!(std::fs::metadata(&m4a_part).unwrap().len() > 0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_hls_byterange_ext_x_map_ctr_and_drm_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let key_bytes = *b"fedcba9876543210";
    let iv_bytes = [0x12u8; 16];
    let full_media = b"HEADER_0123456789_SEGMENT_A_PAYLOAD_SEGMENT_B_PAYLOAD".to_vec();

    // Encrypt full_media with AES-128-CTR
    let mut encrypted = full_media.clone();
    ctr::Ctr128BE::<aes::Aes128>::new(&key_bytes.into(), &iv_bytes.into())
        .apply_keystream(&mut encrypted);

    let init_bytes = b"FTYP_INIT_BOX".to_vec();
    let data_uri_key = format!(
        "data:application/octet-stream;base64,{}",
        base64::Engine::encode(&base64::engine::general_purpose::STANDARD, key_bytes)
    );

    let media_m3u8 = format!(
        "#EXTM3U\n\
         #EXT-X-VERSION:7\n\
         #EXT-X-TARGETDURATION:4\n\
         #EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"13@0\"\n\
         #EXT-X-KEY:METHOD=AES-128-CTR,URI=\"{data_uri_key}\",IV=0x12121212121212121212121212121212\n\
         #EXTINF:2.0,\n\
         #EXT-X-BYTERANGE:18@0\n\
         media.bin\n\
         #EXTINF:2.0,\n\
         #EXT-X-BYTERANGE:35\n\
         media.bin\n\
         #EXT-X-ENDLIST\n"
    );

    let transport = Arc::new(MockTransport::new(
        move |req: &TransportRequest| match req.url.as_str() {
            "https://cdn.test/ctr.m3u8" => Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                BTreeMap::new(),
                media_m3u8.as_bytes().to_vec(),
            )),
            "https://cdn.test/init.mp4" => Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                BTreeMap::new(),
                init_bytes.clone(),
            )),
            "https://cdn.test/media.bin" => {
                let range = req.headers.get("Range").cloned().unwrap_or_default();
                let body = if let Some(spec) = range.strip_prefix("bytes=") {
                    let (s, e) = spec.split_once('-').unwrap();
                    let start: usize = s.parse().unwrap();
                    let end: usize = e.parse::<usize>().unwrap().min(encrypted.len() - 1);
                    encrypted[start..=end].to_vec()
                } else {
                    encrypted.clone()
                };
                Ok(TransportResponse::from_bytes(
                    206,
                    &req.url,
                    BTreeMap::new(),
                    body,
                ))
            }
            _ => Ok(TransportResponse::from_bytes(
                404,
                &req.url,
                BTreeMap::new(),
                Vec::new(),
            )),
        },
    ));

    let client = Arc::new(HttpClient::with_transport(AppConfig::default(), transport));
    let hls = HlsDownloader::new(client.clone(), tmp.path()).with_ffmpeg_path(None);

    let out = tmp.path().join("ctr_out.m4a");
    let rep = hls
        .download(
            "https://cdn.test/ctr.m3u8",
            Some(&out),
            "best",
            false,
            false,
            "auto",
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(rep.segment_count, 2);
    let mut expected = b"FTYP_INIT_BOX".to_vec();
    expected.extend_from_slice(&full_media);
    assert_eq!(std::fs::read(&out).unwrap(), expected);

    // Check variant selection ("lowest" & bitrate)
    let master = parse_m3u8_text(
        "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=64000\nlow.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=192000\nmid.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=320000\nhigh.m3u8\n",
        None,
    )
    .unwrap();
    if let m3u8_rs::Playlist::MasterPlaylist(m) = master {
        let variants = HlsDownloader::list_variants(&m, "https://cdn.test/m.m3u8");
        assert_eq!(
            HlsDownloader::select_variant(&variants, "lowest")
                .unwrap()
                .bandwidth,
            Some(64_000)
        );
        assert_eq!(
            HlsDownloader::select_variant(&variants, "180000")
                .unwrap()
                .bandwidth,
            Some(192_000)
        );
    } else {
        panic!("expected master playlist");
    }

    // Check skd:// DRM error
    let err = hls
        .get_key_bytes("skd://drm.example.com/key1", &CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::DownloadFailed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_hls_cancel_during_ffmpeg_terminates_process_and_cleans_temp() {
    let tmp = tempfile::tempdir().unwrap();
    let cancel = CancellationToken::new();
    let cancel_trigger = cancel.clone();

    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        cancel_trigger.cancel();
    });

    // Spawn a real long-running single child process and verify cancel kills it immediately
    let mut cmd = tokio::process::Command::new("powershell");
    cmd.args(["-NoProfile", "-Command", "Start-Sleep -Seconds 30"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let start = tokio::time::Instant::now();
    let err = run_cancellable_command(cmd, &cancel, Some("TestSource"))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Cancelled);
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "child kill took too long: {:?}",
        start.elapsed()
    );

    // Also verify HlsDownloader::download cleans temp when cancelled before ffmpeg
    let m3u8 = "#EXTM3U\n#EXT-X-TARGETDURATION:5\n#EXTINF:5.0,\nhttps://cdn.test/seg0.ts\n#EXT-X-ENDLIST\n";
    let tr = Arc::new(MockTransport::new(move |req: &TransportRequest| {
        if req.url.ends_with(".m3u8") {
            Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                BTreeMap::new(),
                m3u8.as_bytes().to_vec(),
            ))
        } else {
            Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                BTreeMap::new(),
                b"TS".to_vec(),
            ))
        }
    }));
    let client = Arc::new(HttpClient::with_transport(AppConfig::default(), tr));
    let hls = HlsDownloader::new(client, tmp.path());
    let pre_cancelled = CancellationToken::new();
    pre_cancelled.cancel();
    let out_file = tmp.path().join("cancelled.m4a");
    let err2 = hls
        .download(
            "https://cdn.test/media.m3u8",
            Some(&out_file),
            "best",
            false,
            true,
            "auto",
            &pre_cancelled,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err2.code, ErrorCode::Cancelled);
    assert!(!out_file.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_hls_cancel_during_segment_download_cleans_temp() {
    let tmp = tempfile::tempdir().unwrap();
    let m3u8 = "#EXTM3U\n#EXT-X-TARGETDURATION:5\n#EXTINF:5.0,\nhttps://cdn.test/seg0.ts\n#EXTINF:5.0,\nhttps://cdn.test/seg1.ts\n#EXT-X-ENDLIST\n";
    let cancel = CancellationToken::new();
    let cancel_in_handler = cancel.clone();

    let tr = Arc::new(MockTransport::new(move |req: &TransportRequest| {
        if req.url.ends_with(".m3u8") {
            Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                BTreeMap::new(),
                m3u8.as_bytes().to_vec(),
            ))
        } else {
            cancel_in_handler.cancel();
            Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                BTreeMap::new(),
                b"SEG_DATA".to_vec(),
            ))
        }
    }));

    let client = Arc::new(HttpClient::with_transport(AppConfig::default(), tr));
    let hls = HlsDownloader::new(client, tmp.path()).with_ffmpeg_path(None);
    let out = tmp.path().join("out.ts");
    let err = hls
        .download(
            "https://cdn.test/media.m3u8",
            Some(&out),
            "best",
            false,
            false,
            "auto",
            &cancel,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Cancelled);

    let leftover_temps: Vec<_> = std::fs::read_dir(tmp.path())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("zusic_hls_"))
        .collect();
    assert!(leftover_temps.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_hls_cancel_mid_segment_stream_error_raises_cancelled() {
    let tmp = tempfile::tempdir().unwrap();
    let m3u8 = "#EXTM3U\n#EXT-X-TARGETDURATION:5\n#EXTINF:5.0,\nhttps://cdn.test/seg0.ts\n#EXT-X-ENDLIST\n";
    let cancel = CancellationToken::new();
    let cancel_in_transport = cancel.clone();

    struct AbortingTransport {
        m3u8: String,
        cancel: CancellationToken,
    }
    #[async_trait::async_trait]
    impl HttpTransport for AbortingTransport {
        async fn send(
            &self,
            req: TransportRequest,
            _cancel: CancellationToken,
        ) -> Result<TransportResponse, AppError> {
            if req.url.ends_with(".m3u8") {
                return Ok(TransportResponse::from_bytes(
                    200,
                    req.url,
                    BTreeMap::new(),
                    self.m3u8.as_bytes().to_vec(),
                ));
            }
            self.cancel.cancel();
            Err(AppError::new(
                ErrorCode::NetworkError,
                "IncompleteRead / connection reset",
            ))
        }
    }

    let cfg = AppConfig {
        max_retries: 1,
        ..AppConfig::default()
    };
    let client = Arc::new(HttpClient::with_transport(
        cfg,
        Arc::new(AbortingTransport {
            m3u8: m3u8.to_string(),
            cancel: cancel_in_transport,
        }),
    ));
    let hls = HlsDownloader::new(client, tmp.path()).with_ffmpeg_path(None);
    let err = hls
        .download(
            "https://cdn.test/media.m3u8",
            Some(&tmp.path().join("aborted.ts")),
            "best",
            false,
            false,
            "auto",
            &cancel,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Cancelled);
    let leftover_temps: Vec<_> = std::fs::read_dir(tmp.path())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("zusic_hls_"))
        .collect();
    assert!(leftover_temps.is_empty());
}

// ---------------------------------------------------------------------------
// 5, 6, 7. TagWriter & ASF/WMA Tests
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_tagwriter_real_mp3_flac_m4a_tags_cover_lrc_and_readback() {
    let tmp = tempfile::tempdir().unwrap();
    let jpeg = fake_jpeg_bytes();
    let jpeg_clone = jpeg.clone();

    let tr = Arc::new(MockTransport::new(move |req: &TransportRequest| {
        if req.url == "https://img.test/cover.jpg" {
            let mut headers = BTreeMap::new();
            headers.insert("Content-Type".to_string(), "image/jpeg".to_string());
            Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                headers,
                jpeg_clone.clone(),
            ))
        } else {
            Ok(TransportResponse::from_bytes(
                404,
                &req.url,
                BTreeMap::new(),
                Vec::new(),
            ))
        }
    }));
    let client = Arc::new(HttpClient::with_transport(AppConfig::default(), tr));
    let writer = TagWriter::new(client);

    let mp3_path = tmp.path().join("song.mp3");
    let flac_path = tmp.path().join("song.flac");
    let m4a_path = tmp.path().join("song.m4a");
    assert!(make_sample_audio_file(&mp3_path));
    assert!(make_sample_audio_file(&flac_path));
    assert!(make_sample_audio_file(&m4a_path));

    for (ext, path) in [("mp3", &mp3_path), ("flac", &flac_path), ("m4a", &m4a_path)] {
        let mut song = SongInfo {
            source: Some("NeteaseMusicClient".to_string()),
            song_name: Some("My Song".to_string()),
            singers: Some("Artist A".to_string()),
            album: Some("My Album".to_string()),
            ext: Some(ext.to_string()),
            lyric: Some("[00:01.00]Hello World".to_string()),
            cover_url: Some("https://img.test/cover.jpg".to_string()),
            identifier: Some(format!("id_{ext}")),
            ..SongInfo::default()
        };
        let res = writer
            .process(&mut song, path, true, true, &CancellationToken::new())
            .await;
        assert!(res.lrc_saved, "lrc_saved failed for {ext}");
        assert!(res.lyrics_embedded, "lyrics_embedded failed for {ext}");
        assert!(
            res.basic_tags_embedded,
            "basic_tags_embedded failed for {ext}"
        );
        assert!(res.cover_embedded, "cover_embedded failed for {ext}");
        assert!(
            res.warnings.is_empty(),
            "warnings for {ext}: {:?}",
            res.warnings
        );
        assert_eq!(
            song.file_size_bytes,
            Some(std::fs::metadata(path).unwrap().len())
        );
        let lrc_path = path.with_extension("lrc");
        assert!(lrc_path.exists());
        assert!(std::fs::read_to_string(&lrc_path)
            .unwrap()
            .contains("[00:01.00]Hello World"));
    }

    // Verify MP3 via lofty Id3v2Tag (ID3v2.3)
    let mpeg_file = lofty::mpeg::MpegFile::read_from(
        &mut std::io::BufReader::new(std::fs::File::open(&mp3_path).unwrap()),
        ParseOptions::new(),
    )
    .unwrap();
    let tagged_mp3: lofty::file::TaggedFile = mpeg_file.into();
    let id3: Id3v2Tag = tagged_mp3.tag(TagType::Id3v2).unwrap().clone().into();
    assert_eq!(
        id3.get_text(&FrameId::Valid("TIT2".into())),
        Some("My Song")
    );
    assert_eq!(
        id3.get_text(&FrameId::Valid("TPE1".into())),
        Some("Artist A")
    );
    assert_eq!(
        id3.get_text(&FrameId::Valid("TALB".into())),
        Some("My Album")
    );
    assert!((&id3)
        .into_iter()
        .any(|f| matches!(f, Frame::UnsynchronizedText(_))));
    assert!((&id3).into_iter().any(|f| matches!(f, Frame::Picture(_))));

    // Verify FLAC via lofty FlacFile
    let flac_file = FlacFile::read_from(
        &mut std::io::BufReader::new(std::fs::File::open(&flac_path).unwrap()),
        ParseOptions::new(),
    )
    .unwrap();
    let tagged_flac: lofty::file::TaggedFile = flac_file.into();
    let vc: VorbisComments = tagged_flac
        .tag(TagType::VorbisComments)
        .unwrap()
        .clone()
        .into();
    assert_eq!(vc.get("TITLE"), Some("My Song"));
    assert_eq!(vc.get_all("ARTIST").collect::<Vec<_>>(), vec!["Artist A"]);
    assert_eq!(vc.get("LYRICS"), Some("[00:01.00]Hello World"));
    assert_eq!(vc.pictures().len(), 1);

    // Verify M4A via lofty Mp4File
    let mp4_file = Mp4File::read_from(
        &mut std::io::BufReader::new(std::fs::File::open(&m4a_path).unwrap()),
        ParseOptions::new(),
    )
    .unwrap();
    let tagged_mp4: lofty::file::TaggedFile = mp4_file.into();
    let ilst: lofty::mp4::Ilst = tagged_mp4.tag(TagType::Mp4Ilst).unwrap().clone().into();
    assert_eq!(
        ilst.get(&AtomIdent::Fourcc(*b"\xa9nam"))
            .and_then(|a| a.data().next()),
        Some(&lofty::mp4::AtomData::UTF8("My Song".to_string()))
    );
    assert_eq!(
        ilst.get(&AtomIdent::Fourcc(*b"\xa9ART"))
            .and_then(|a| a.data().next()),
        Some(&lofty::mp4::AtomData::UTF8("Artist A".to_string()))
    );
    assert_eq!(
        ilst.get(&AtomIdent::Fourcc(*b"\xa9lyr"))
            .and_then(|a| a.data().next()),
        Some(&lofty::mp4::AtomData::UTF8(
            "[00:01.00]Hello World".to_string()
        ))
    );
    assert_eq!(ilst.pictures().unwrap().count(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_tagwriter_ogg_multi_artist_and_real_asf_wma() {
    let tmp = tempfile::tempdir().unwrap();
    let ogg_path = tmp.path().join("track.ogg");
    let wma_path = tmp.path().join("track.wma");
    assert!(make_sample_audio_file(&ogg_path));
    assert!(make_sample_audio_file(&wma_path));

    let jpeg = fake_jpeg_bytes();

    // 1) Ogg Vorbis multi-artist + lyrics + cover
    assert!(safe_edit_audio(&ogg_path, |p| {
        TagWriter::embed_basic_tags(
            p,
            true,
            Some("Ogg Track"),
            Some("Ogg Album"),
            Some(&["Solo Singer".to_string(), "Featured Artist".to_string()]),
        )
    })
    .unwrap());
    assert!(safe_edit_audio(&ogg_path, |p| TagWriter::embed_lyrics(
        p,
        true,
        "[00:05.00]Ogg Lyric"
    ))
    .unwrap());
    assert!(safe_edit_audio(&ogg_path, |p| TagWriter::embed_cover(
        p,
        true,
        &jpeg,
        "image/jpeg"
    ))
    .unwrap());

    let vf = VorbisFile::read_from(
        &mut std::io::BufReader::new(std::fs::File::open(&ogg_path).unwrap()),
        ParseOptions::new(),
    )
    .unwrap();
    let vc = vf.vorbis_comments();
    assert_eq!(
        vc.get_all("ARTIST").collect::<Vec<_>>(),
        vec!["Solo Singer", "Featured Artist"]
    );
    assert_eq!(vc.get("LYRICS"), Some("[00:05.00]Ogg Lyric"));
    assert_eq!(vc.pictures().len(), 1);

    // 2) Real ASF/WMA container via TagWriter + asf_fallback
    assert!(audio_readable(&wma_path));
    let cover_file = tmp.path().join("cover.jpg");
    std::fs::write(&cover_file, &jpeg).unwrap();

    let client = Arc::new(HttpClient::with_transport(
        AppConfig::default(),
        Arc::new(MockTransport::from_responses(vec![])),
    ));
    let writer = TagWriter::new(client);
    let mut wma_song = SongInfo {
        source: Some("KuwoMusicClient".to_string()),
        song_name: Some("WMA Track".to_string()),
        singers: Some("WMA Artist".to_string()),
        album: Some("WMA Album".to_string()),
        ext: Some("wma".to_string()),
        lyric: Some("[00:02.00]WMA Lyric".to_string()),
        cover_url: Some(cover_file.to_string_lossy().into_owned()),
        ..SongInfo::default()
    };

    let res = writer
        .process(
            &mut wma_song,
            &wma_path,
            true,
            true,
            &CancellationToken::new(),
        )
        .await;
    assert!(res.lrc_saved);
    assert!(res.lyrics_embedded);
    assert!(res.basic_tags_embedded);
    assert!(res.cover_embedded);
    assert!(res.warnings.is_empty(), "WMA warnings: {:?}", res.warnings);
    assert!(audio_readable(&wma_path));

    let asf_info = asf_fallback::read_asf_info(&wma_path).unwrap();
    assert_eq!(asf_info.title.as_deref(), Some("WMA Track"));
    assert_eq!(asf_info.author.as_deref(), Some("WMA Artist"));
    assert_eq!(asf_info.album.as_deref(), Some("WMA Album"));
    assert_eq!(asf_info.lyrics.as_deref(), Some("[00:02.00]WMA Lyric"));
    assert!(asf_info.has_picture);
    assert!(asf_info.samplerate.is_some());
    assert!(asf_info.channels.is_some());

    // Verify safe_edit_audio rolls back cleanly if temp becomes unreadable
    let before_bytes = std::fs::read(&wma_path).unwrap();
    let rollback_err = safe_edit_audio(&wma_path, |p| {
        std::fs::write(p, b"NOT_AN_ASF_FILE").unwrap();
        Ok(true)
    });
    assert!(rollback_err.is_err());
    assert_eq!(std::fs::read(&wma_path).unwrap(), before_bytes);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_tagwriter_cover_failure_is_nonfatal_warning() {
    let tmp = tempfile::tempdir().unwrap();
    let mp3_path = tmp.path().join("song.mp3");
    assert!(make_sample_audio_file(&mp3_path));

    let tr = Arc::new(MockTransport::new(|req: &TransportRequest| {
        Ok(TransportResponse::from_bytes(
            500,
            &req.url,
            BTreeMap::new(),
            Vec::new(),
        ))
    }));
    let client = Arc::new(HttpClient::with_transport(
        AppConfig {
            max_retries: 1,
            ..AppConfig::default()
        },
        tr,
    ));
    let writer = TagWriter::new(client);

    let mut song = SongInfo {
        source: Some("NeteaseMusicClient".to_string()),
        song_name: Some("Resilient Song".to_string()),
        singers: Some("Singer".to_string()),
        album: Some("Album".to_string()),
        ext: Some("mp3".to_string()),
        lyric: Some("[00:00.00]Line".to_string()),
        cover_url: Some("https://img.test/broken.jpg".to_string()),
        ..SongInfo::default()
    };

    let res = writer
        .process(&mut song, &mp3_path, true, true, &CancellationToken::new())
        .await;

    assert!(res.lrc_saved);
    assert!(res.basic_tags_embedded);
    assert!(!res.cover_embedded);
    assert_eq!(res.warnings.len(), 1);
    assert!(res.warnings[0].contains(ErrorCode::TaggingFailed.as_str()));
    assert!(mp3_path.exists() && std::fs::metadata(&mp3_path).unwrap().len() > 0);
}

// ---------------------------------------------------------------------------
// 8, 9, 10, 11, 12, 15, 17. DownloadManager Tests
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_download_manager_dynamic_path_lazy_dir_concurrent_collisions_and_invalid_items() {
    let tmp = tempfile::tempdir().unwrap();
    let mut audio_bytes = b"ID3\x03\x00\x00\x00\x00\x00\x00".to_vec();
    audio_bytes.extend(b"AUDIO".repeat(100));
    let audio_clone = audio_bytes.clone();

    let tr = Arc::new(MockTransport::new(move |req: &TransportRequest| {
        let mut h = BTreeMap::new();
        h.insert("Content-Length".to_string(), audio_clone.len().to_string());
        Ok(TransportResponse::from_bytes(
            200,
            &req.url,
            h,
            audio_clone.clone(),
        ))
    }));

    let old_cfg = AppConfig {
        work_dir: tmp.path().join("old_dir").to_string_lossy().into_owned(),
        organize_by_source_and_query: true,
        default_threads: 3,
        auto_supplement_tags: false,
        ..AppConfig::default()
    };
    let client = Arc::new(HttpClient::with_transport(old_cfg.clone(), tr));
    let bus = Arc::new(EventBus::new());
    let mgr = DownloadManager::new(old_cfg, Arc::clone(&bus), client);

    // Update config AFTER search results were created with old_dir
    let new_dir = tmp.path().join("new_dir");
    let new_cfg = AppConfig {
        work_dir: new_dir.to_string_lossy().into_owned(),
        organize_by_source_and_query: false,
        default_threads: 5,
        auto_supplement_tags: false,
        ..AppConfig::default()
    };
    mgr.update_config(new_cfg.clone());
    assert_eq!(mgr.semaphore_limits(), (5, 5));

    // Shrink semaphore dynamically and verify
    let shrink_cfg = AppConfig {
        default_threads: 2,
        ..new_cfg
    };
    mgr.update_config(shrink_cfg);
    assert_eq!(mgr.semaphore_limits(), (2, 2));

    let mut songs = (0..3)
        .map(|_| SongInfo {
            source: Some("NeteaseMusicClient".to_string()),
            song_name: Some("Duplicate Track".to_string()),
            singers: Some("Artist".to_string()),
            ext: Some("mp3".to_string()),
            identifier: Some("dup1".to_string()),
            work_dir: tmp.path().join("old_dir").to_string_lossy().into_owned(),
            download_url: Some("https://cdn.test/audio.mp3".to_string()),
            download_url_status: Some(AudioProbeResult {
                ok: true,
                ..AudioProbeResult::default()
            }),
            ..SongInfo::default()
        })
        .collect::<Vec<_>>();

    // Include one invalid song in the batch: must fail per-item without aborting the batch!
    songs.push(SongInfo {
        source: Some("NeteaseMusicClient".to_string()),
        song_name: Some("NoUrl".to_string()),
        ext: Some("mp3".to_string()),
        ..SongInfo::default()
    });

    let tasks = mgr.enqueue(&songs, "ignored_when_false").unwrap();
    assert_eq!(tasks.len(), 4);
    assert_eq!(tasks[3].status, TaskStatus::Failed);
    assert!(tasks[3].error_message.is_some());

    let valid_paths: Vec<PathBuf> = tasks[..3]
        .iter()
        .map(|t| PathBuf::from(t.output_path.as_ref().unwrap()))
        .collect();
    let unique_set: std::collections::HashSet<_> = valid_paths.iter().collect();
    assert_eq!(unique_set.len(), 3);
    for p in &valid_paths {
        assert_eq!(p.parent().unwrap(), new_dir);
    }

    assert!(
        wait_until(
            || {
                let list = mgr.list_tasks();
                list.iter()
                    .filter(|t| t.status == TaskStatus::Completed)
                    .count()
                    == 3
            },
            5000
        )
        .await
    );

    for p in &valid_paths {
        assert!(p.exists());
        assert_eq!(std::fs::read(p).unwrap(), audio_bytes);
        assert!(!PathBuf::from(format!("{}.part", p.display())).exists());
    }

    mgr.shutdown_and_wait(true).await;
    // Enqueue after shutdown returns Err(Cancelled)
    let after_shutdown = mgr.enqueue(&songs[..1], "");
    assert_eq!(after_shutdown.unwrap_err().code, ErrorCode::Cancelled);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_download_manager_queued_cancellation_does_not_create_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let first_started = Arc::new(Notify::new());
    let release_first = Arc::new(Notify::new());

    struct GatedTransport {
        first_started: Arc<Notify>,
        release_first: Arc<Notify>,
    }

    #[async_trait::async_trait]
    impl HttpTransport for GatedTransport {
        async fn send(
            &self,
            req: TransportRequest,
            _cancel: CancellationToken,
        ) -> Result<TransportResponse, AppError> {
            if req.url.contains("first") {
                self.first_started.notify_one();
                self.release_first.notified().await;
            }
            let mut h = BTreeMap::new();
            h.insert("Content-Length".to_string(), "4".to_string());
            Ok(TransportResponse::from_bytes(
                200,
                req.url,
                h,
                b"DATA".to_vec(),
            ))
        }
    }

    let out_dir = tmp.path().join("lazy_check");
    let cfg = AppConfig {
        work_dir: out_dir.to_string_lossy().into_owned(),
        organize_by_source_and_query: true,
        default_threads: 1,
        auto_supplement_tags: false,
        ..AppConfig::default()
    };
    let client = Arc::new(HttpClient::with_transport(
        cfg.clone(),
        Arc::new(GatedTransport {
            first_started: Arc::clone(&first_started),
            release_first: Arc::clone(&release_first),
        }),
    ));
    let bus = Arc::new(EventBus::new());
    let mgr = DownloadManager::new(cfg, Arc::clone(&bus), client);

    let s1 = SongInfo {
        source: Some("QQMusicClient".to_string()),
        song_name: Some("First".to_string()),
        ext: Some("mp3".to_string()),
        identifier: Some("1".to_string()),
        download_url: Some("https://cdn.test/first.mp3".to_string()),
        ..SongInfo::default()
    };
    let s2 = SongInfo {
        source: Some("QQMusicClient".to_string()),
        song_name: Some("QueuedSecond".to_string()),
        ext: Some("mp3".to_string()),
        identifier: Some("2".to_string()),
        download_url: Some("https://cdn.test/second.mp3".to_string()),
        ..SongInfo::default()
    };

    let tasks = mgr.enqueue(&[s1, s2], "query").unwrap();
    let t1_id = tasks[0].task_id.clone();
    let t2_id = tasks[1].task_id.clone();
    let t2_path = PathBuf::from(tasks[1].output_path.as_ref().unwrap());

    first_started.notified().await;
    assert!(
        wait_until(
            || mgr.get_task(&t1_id).unwrap().status == TaskStatus::Downloading,
            2000
        )
        .await
    );
    assert_eq!(mgr.get_task(&t2_id).unwrap().status, TaskStatus::Queued);

    // Cancel queued t2 immediately
    assert!(mgr.cancel_task(&t2_id));
    assert_eq!(mgr.get_task(&t2_id).unwrap().status, TaskStatus::Cancelled);

    release_first.notify_one();
    assert!(
        wait_until(
            || mgr.get_task(&t1_id).unwrap().status == TaskStatus::Completed,
            3000
        )
        .await
    );
    assert_eq!(mgr.get_task(&t2_id).unwrap().status, TaskStatus::Cancelled);
    assert!(!t2_path.exists());
    assert!(!PathBuf::from(format!("{}.part", t2_path.display())).exists());

    // Also test a pure queued-cancel when folder doesn't exist yet -> mkdir never called
    let isolated_dir = tmp.path().join("never_created");
    let cfg_iso = AppConfig {
        work_dir: isolated_dir.to_string_lossy().into_owned(),
        organize_by_source_and_query: true,
        default_threads: 1,
        auto_supplement_tags: false,
        ..AppConfig::default()
    };
    let gate_started = Arc::new(Notify::new());
    let gate_release = Arc::new(Notify::new());
    let client_iso = Arc::new(HttpClient::with_transport(
        cfg_iso.clone(),
        Arc::new(GatedTransport {
            first_started: Arc::clone(&gate_started),
            release_first: Arc::clone(&gate_release),
        }),
    ));
    let mgr_iso = DownloadManager::new(cfg_iso, Arc::new(EventBus::new()), client_iso);
    let blocker = SongInfo {
        source: Some("SourceA".to_string()),
        song_name: Some("Blocker".to_string()),
        ext: Some("mp3".to_string()),
        download_url: Some("https://cdn.test/first.mp3".to_string()),
        ..SongInfo::default()
    };
    let never_dl = SongInfo {
        source: Some("SourceB".to_string()),
        song_name: Some("NeverCreated".to_string()),
        ext: Some("mp3".to_string()),
        download_url: Some("https://cdn.test/second.mp3".to_string()),
        ..SongInfo::default()
    };
    let ts = mgr_iso.enqueue(&[blocker, never_dl], "q").unwrap();
    gate_started.notified().await;
    assert!(mgr_iso.cancel_task(&ts[1].task_id));
    gate_release.notify_one();
    assert!(
        wait_until(
            || mgr_iso.get_task(&ts[0].task_id).unwrap().status == TaskStatus::Completed,
            3000
        )
        .await
    );
    assert!(!isolated_dir.join("SourceB").exists());

    let events = bus.drain(100);
    assert!(events.iter().any(|e| matches!(
        e,
        AppEvent::DownloadStateChanged { task_id, status: TaskStatus::Cancelled, .. } if task_id == &t2_id
    )));

    mgr.shutdown_and_wait(true).await;
    mgr_iso.shutdown_and_wait(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_download_manager_active_cancel_deletes_part_and_episodes_preserve_parent_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let chunk_written = Arc::new(Notify::new());
    let allow_finish = Arc::new(Notify::new());

    struct SlowChunkTransport {
        chunk_written: Arc<Notify>,
        allow_finish: Arc<Notify>,
    }

    #[async_trait::async_trait]
    impl HttpTransport for SlowChunkTransport {
        async fn send(
            &self,
            req: TransportRequest,
            _cancel: CancellationToken,
        ) -> Result<TransportResponse, AppError> {
            // Return first chunk immediately, then wait? Wait: TransportResponse::from_chunks returns all chunks immediately.
            // To guarantee .part exists on disk before cancel, notify on send? No: we can wait until .part exists!
            self.chunk_written.notify_one();
            self.allow_finish.notified().await;
            let mut h = BTreeMap::new();
            h.insert("Content-Length".to_string(), "12".to_string());
            Ok(TransportResponse::from_chunks(
                200,
                req.url,
                h,
                vec![b"PART1_".to_vec(), b"PART2_".to_vec()],
            ))
        }
    }

    let cfg = AppConfig {
        work_dir: tmp.path().to_string_lossy().into_owned(),
        organize_by_source_and_query: true,
        auto_supplement_tags: false,
        ..AppConfig::default()
    };
    let client = Arc::new(HttpClient::with_transport(
        cfg.clone(),
        Arc::new(SlowChunkTransport {
            chunk_written: Arc::clone(&chunk_written),
            allow_finish: Arc::clone(&allow_finish),
        }),
    ));
    let mgr = DownloadManager::new(cfg.clone(), Arc::new(EventBus::new()), client);

    let s = SongInfo {
        source: Some("KuwoMusicClient".to_string()),
        song_name: Some("LongTrack".to_string()),
        ext: Some("mp3".to_string()),
        identifier: Some("99".to_string()),
        download_url: Some("https://cdn.test/long.mp3".to_string()),
        ..SongInfo::default()
    };
    let t = mgr.enqueue(&[s], "search").unwrap().pop().unwrap();
    let out_path = PathBuf::from(t.output_path.as_ref().unwrap());
    let part_file = PathBuf::from(format!("{}.part", out_path.display()));
    chunk_written.notified().await;
    assert!(mgr.cancel_task(&t.task_id));
    allow_finish.notify_one();
    assert!(
        wait_until(
            || mgr.get_task(&t.task_id).unwrap().status == TaskStatus::Cancelled,
            3000
        )
        .await
    );
    assert!(!part_file.exists());
    assert!(!out_path.exists());
    mgr.shutdown_and_wait(true).await;

    // 2) Multi-episode expansion + individually picked episode parent_folder preservation
    let tr2 = Arc::new(MockTransport::new(|req: &TransportRequest| {
        let mut h = BTreeMap::new();
        h.insert("Content-Length".to_string(), "8".to_string());
        Ok(TransportResponse::from_bytes(
            200,
            &req.url,
            h,
            b"EP_AUDIO".to_vec(),
        ))
    }));
    let client2 = Arc::new(HttpClient::with_transport(cfg.clone(), tr2));
    let mgr2 = DownloadManager::new(cfg, Arc::new(EventBus::new()), client2);

    let ep1 = SongInfo {
        source: Some("XimalayaMusicClient".to_string()),
        song_name: Some("Ep 1".to_string()),
        ext: Some("m4a".to_string()),
        identifier: Some("e1".to_string()),
        download_url: Some("https://cdn.test/e1.m4a".to_string()),
        ..SongInfo::default()
    };
    let ep2 = SongInfo {
        source: Some("XimalayaMusicClient".to_string()),
        song_name: Some("Ep 2".to_string()),
        ext: Some("m4a".to_string()),
        identifier: Some("e2".to_string()),
        download_url: Some("https://cdn.test/e2.m4a".to_string()),
        ..SongInfo::default()
    };
    let parent = SongInfo {
        source: Some("XimalayaMusicClient".to_string()),
        song_name: Some("Podcast Show".to_string()),
        singers: Some("Host".to_string()),
        episodes: Some(vec![ep1, ep2]),
        ..SongInfo::default()
    };
    let picked = SongInfo {
        source: Some("XimalayaMusicClient".to_string()),
        song_name: Some("Ep 3".to_string()),
        ext: Some("m4a".to_string()),
        identifier: Some("e3".to_string()),
        parent_folder: Some("Podcast Show - Host".to_string()),
        download_url: Some("https://cdn.test/e3.m4a".to_string()),
        ..SongInfo::default()
    };

    let tasks2 = mgr2.enqueue(&[parent, picked], "podcast").unwrap();
    assert_eq!(tasks2.len(), 3);
    for tk in &tasks2 {
        assert_eq!(
            Path::new(tk.output_path.as_ref().unwrap())
                .parent()
                .unwrap()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap(),
            "Podcast Show - Host"
        );
    }
    assert!(
        wait_until(
            || mgr2
                .list_tasks()
                .iter()
                .all(|t| t.status == TaskStatus::Completed),
            5000
        )
        .await
    );
    mgr2.shutdown_and_wait(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_download_manager_tls_fallback_throttled_progress_retry_and_clear() {
    let tmp = tempfile::tempdir().unwrap();
    let verify_calls = Arc::new(Mutex::new(Vec::<bool>::new()));
    let fail_first = Arc::new(AtomicBool::new(true));

    let verify_clone = Arc::clone(&verify_calls);
    let fail_clone = Arc::clone(&fail_first);

    let tr = Arc::new(MockTransport::new(move |req: &TransportRequest| {
        verify_clone.lock().unwrap().push(req.verify_tls);
        if req.verify_tls {
            return Err(AppError::new(
                ErrorCode::NetworkError,
                "TLS certificate verify failed",
            ));
        }
        if fail_clone.swap(false, Ordering::SeqCst) && req.url.contains("retry") {
            return Ok(TransportResponse::from_bytes(
                503,
                &req.url,
                BTreeMap::new(),
                Vec::new(),
            ));
        }
        let chunks = vec![vec![b'A'; 1024]; 50];
        let mut h = BTreeMap::new();
        h.insert("Content-Length".to_string(), (50 * 1024).to_string());
        Ok(TransportResponse::from_chunks(200, &req.url, h, chunks))
    }));

    let cfg = AppConfig {
        work_dir: tmp.path().to_string_lossy().into_owned(),
        verify_tls: true,
        max_retries: 1,
        auto_supplement_tags: false,
        ..AppConfig::default()
    };
    let client = Arc::new(HttpClient::with_transport(cfg.clone(), tr));
    let bus = Arc::new(EventBus::new());
    let mgr = DownloadManager::new(cfg, Arc::clone(&bus), client);

    let s = SongInfo {
        source: Some("MiguMusicClient".to_string()),
        song_name: Some("Retry Song".to_string()),
        ext: Some("mp3".to_string()),
        identifier: Some("r1".to_string()),
        download_url: Some("https://cdn.test/retry.mp3".to_string()),
        ..SongInfo::default()
    };

    let t = mgr.enqueue(&[s], "").unwrap().pop().unwrap();
    let tid = t.task_id.clone();
    assert!(
        wait_until(
            || mgr.get_task(&tid).unwrap().status == TaskStatus::Failed,
            3000
        )
        .await
    );
    assert!(verify_calls.lock().unwrap().contains(&false));

    let retried = mgr.retry_failed();
    assert_eq!(retried.len(), 1);
    assert!(
        wait_until(
            || mgr.get_task(&tid).unwrap().status == TaskStatus::Completed,
            3000
        )
        .await
    );
    let final_task = mgr.get_task(&tid).unwrap();
    assert_eq!(
        std::fs::read(final_task.output_path.as_ref().unwrap()).unwrap(),
        vec![b'A'; 50 * 1024]
    );

    let events = bus.drain(200);
    let prog_events: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, AppEvent::DownloadProgress { task_id, .. } if task_id == &tid))
        .collect();
    assert!(!prog_events.is_empty() && prog_events.len() <= 10);

    let removed = mgr.clear_completed(false);
    assert_eq!(removed, 1);
    assert!(mgr.list_tasks().is_empty());
    mgr.shutdown_and_wait(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_download_manager_tagging_failure_still_completes() {
    let tmp = tempfile::tempdir().unwrap();
    let mp3_src = tmp.path().join("src.mp3");
    assert!(make_sample_audio_file(&mp3_src));
    let mp3_bytes = std::fs::read(&mp3_src).unwrap();

    let tr = Arc::new(MockTransport::new(move |req: &TransportRequest| {
        if req.url.contains("cover") {
            Ok(TransportResponse::from_bytes(
                500,
                &req.url,
                BTreeMap::new(),
                Vec::new(),
            ))
        } else {
            let mut h = BTreeMap::new();
            h.insert("Content-Length".to_string(), mp3_bytes.len().to_string());
            Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                h,
                mp3_bytes.clone(),
            ))
        }
    }));

    let cfg = AppConfig {
        work_dir: tmp.path().join("dl").to_string_lossy().into_owned(),
        max_retries: 1,
        auto_supplement_tags: true,
        ..AppConfig::default()
    };
    let client = Arc::new(HttpClient::with_transport(cfg.clone(), tr));
    let bus = Arc::new(EventBus::new());
    let mgr = DownloadManager::new(cfg, Arc::clone(&bus), client);

    let s = SongInfo {
        source: Some("NeteaseMusicClient".to_string()),
        song_name: Some("Good Audio Bad Cover".to_string()),
        singers: Some("Singer".to_string()),
        ext: Some("mp3".to_string()),
        identifier: Some("t1".to_string()),
        cover_url: Some("https://img.test/cover.jpg".to_string()),
        download_url: Some("https://cdn.test/audio.mp3".to_string()),
        ..SongInfo::default()
    };

    let t = mgr.enqueue(&[s], "").unwrap().pop().unwrap();
    assert!(
        wait_until(
            || mgr.get_task(&t.task_id).unwrap().status == TaskStatus::Completed,
            5000
        )
        .await
    );
    let done = mgr.get_task(&t.task_id).unwrap();
    assert!(Path::new(done.output_path.as_ref().unwrap()).exists());
    let events = bus.drain(100);
    let comp_warnings: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            AppEvent::DownloadStateChanged {
                status: TaskStatus::Completed,
                warning_message,
                ..
            } => Some(warning_message.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(comp_warnings.len(), 1);
    assert!(comp_warnings[0]
        .as_deref()
        .is_some_and(|w| w.contains(ErrorCode::TaggingFailed.as_str())));

    mgr.shutdown_and_wait(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_download_manager_hls_integration() {
    let tmp = tempfile::tempdir().unwrap();
    let media_m3u8 = "#EXTM3U\n#EXT-X-TARGETDURATION:5\n#EXTINF:5.0,\nhttps://cdn.test/seg0.aac\n#EXT-X-ENDLIST\n";

    let tr = Arc::new(MockTransport::new(move |req: &TransportRequest| {
        if req.url.ends_with(".m3u8") {
            Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                BTreeMap::new(),
                media_m3u8.as_bytes().to_vec(),
            ))
        } else {
            Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                BTreeMap::new(),
                b"AAC_BYTES".to_vec(),
            ))
        }
    }));

    let cfg = AppConfig {
        work_dir: tmp.path().to_string_lossy().into_owned(),
        auto_supplement_tags: false,
        ..AppConfig::default()
    };
    let client = Arc::new(HttpClient::with_transport(cfg.clone(), tr));
    // Force fallback copy via custom HlsDownloader with ffmpeg_path = None so dummy AAC_BYTES don't fail ffmpeg
    let hls = Arc::new(HlsDownloader::new(Arc::clone(&client), tmp.path()).with_ffmpeg_path(None));
    let mgr = DownloadManager::new(cfg, Arc::new(EventBus::new()), client).with_hls_downloader(hls);

    let s = SongInfo {
        source: Some("BilibiliMusicClient".to_string()),
        song_name: Some("HLS Audio".to_string()),
        ext: Some("aac".to_string()),
        identifier: Some("h1".to_string()),
        protocol: "HLS".to_string(),
        download_url: Some("https://cdn.test/audio.m3u8".to_string()),
        ..SongInfo::default()
    };

    let t = mgr.enqueue(&[s], "").unwrap().pop().unwrap();
    assert!(
        wait_until(
            || mgr.get_task(&t.task_id).unwrap().status == TaskStatus::Completed,
            3000
        )
        .await
    );
    let done = mgr.get_task(&t.task_id).unwrap();
    let out_path = done.output_path.unwrap();
    assert_eq!(std::fs::read(&out_path).unwrap(), b"AAC_BYTES");
    assert!(!Path::new(&format!("{out_path}.part")).exists());
    mgr.shutdown_and_wait(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_queued_cancel_then_identical_enqueue_does_not_release_new_reservation() {
    let tmp = tempfile::tempdir().unwrap();
    let blocker_started = Arc::new(Notify::new());
    let blocker_release = Arc::new(Notify::new());
    let second_started = Arc::new(Notify::new());
    let second_release = Arc::new(Notify::new());

    struct RaceTransport {
        blocker_started: Arc<Notify>,
        blocker_release: Arc<Notify>,
        second_started: Arc<Notify>,
        second_release: Arc<Notify>,
    }

    #[async_trait::async_trait]
    impl HttpTransport for RaceTransport {
        async fn send(
            &self,
            req: TransportRequest,
            _cancel: CancellationToken,
        ) -> Result<TransportResponse, AppError> {
            if req.url.contains("blocker") {
                self.blocker_started.notify_one();
                self.blocker_release.notified().await;
            } else if req.url.contains("second_attempt") {
                self.second_started.notify_one();
                self.second_release.notified().await;
            }
            let mut h = BTreeMap::new();
            h.insert("Content-Length".to_string(), "8".to_string());
            Ok(TransportResponse::from_bytes(
                200,
                req.url,
                h,
                b"OK_BYTES".to_vec(),
            ))
        }
    }

    let cfg = AppConfig {
        work_dir: tmp.path().to_string_lossy().into_owned(),
        organize_by_source_and_query: false,
        default_threads: 1,
        auto_supplement_tags: false,
        ..AppConfig::default()
    };
    let client = Arc::new(HttpClient::with_transport(
        cfg.clone(),
        Arc::new(RaceTransport {
            blocker_started: Arc::clone(&blocker_started),
            blocker_release: Arc::clone(&blocker_release),
            second_started: Arc::clone(&second_started),
            second_release: Arc::clone(&second_release),
        }),
    ));
    let bus = Arc::new(EventBus::new());
    let mgr = Arc::new(DownloadManager::new(cfg, Arc::clone(&bus), client));

    // Listener calling list_tasks() verifies EventBus::publish is NEVER called while holding state mutex
    let observed_counts = Arc::new(Mutex::new(Vec::<usize>::new()));
    let obs_clone = Arc::clone(&observed_counts);
    let mgr_clone = Arc::clone(&mgr);
    bus.add_listener(Arc::new(move |_ev| {
        obs_clone.lock().unwrap().push(mgr_clone.list_tasks().len());
    }));

    let blocker = SongInfo {
        source: Some("QQMusicClient".to_string()),
        song_name: Some("Blocker".to_string()),
        ext: Some("mp3".to_string()),
        identifier: Some("b0".to_string()),
        download_url: Some("https://cdn.test/blocker.mp3".to_string()),
        ..SongInfo::default()
    };
    let t_first = SongInfo {
        source: Some("QQMusicClient".to_string()),
        song_name: Some("TargetTrack".to_string()),
        ext: Some("mp3".to_string()),
        identifier: Some("same".to_string()),
        download_url: Some("https://cdn.test/first_attempt.mp3".to_string()),
        ..SongInfo::default()
    };

    let pair = mgr.enqueue(&[blocker, t_first], "").unwrap();
    let blocker_id = pair[0].task_id.clone();
    let cancelled_id = pair[1].task_id.clone();
    let cancelled_path = pair[1].output_path.clone().unwrap();

    blocker_started.notified().await;
    assert!(
        wait_until(
            || mgr.get_task(&blocker_id).unwrap().status == TaskStatus::Downloading,
            2000
        )
        .await
    );
    assert_eq!(
        mgr.get_task(&cancelled_id).unwrap().status,
        TaskStatus::Queued
    );

    // Cancel queued t_first -> releases reservation owned by cancelled_id
    assert!(mgr.cancel_task(&cancelled_id));
    assert_eq!(
        mgr.get_task(&cancelled_id).unwrap().status,
        TaskStatus::Cancelled
    );

    // Immediately enqueue identical track
    let t_second_song = SongInfo {
        source: Some("QQMusicClient".to_string()),
        song_name: Some("TargetTrack".to_string()),
        ext: Some("mp3".to_string()),
        identifier: Some("same".to_string()),
        download_url: Some("https://cdn.test/second_attempt.mp3".to_string()),
        ..SongInfo::default()
    };
    let t_second = mgr.enqueue(&[t_second_song], "").unwrap().pop().unwrap();
    assert_eq!(
        t_second.output_path.as_deref(),
        Some(cancelled_path.as_str())
    );

    // Unblock blocker: cancelled task exits without releasing t_second's reservation
    blocker_release.notify_one();
    second_started.notified().await;

    // Enqueue third identical track while t_second is running: MUST NOT collide!
    let t_third_song = SongInfo {
        source: Some("QQMusicClient".to_string()),
        song_name: Some("TargetTrack".to_string()),
        ext: Some("mp3".to_string()),
        identifier: Some("same".to_string()),
        download_url: Some("https://cdn.test/third_attempt.mp3".to_string()),
        ..SongInfo::default()
    };
    let t_third = mgr.enqueue(&[t_third_song], "").unwrap().pop().unwrap();
    assert_ne!(t_third.output_path, t_second.output_path);

    second_release.notify_one();
    assert!(
        wait_until(
            || {
                mgr.get_task(&t_second.task_id).unwrap().status == TaskStatus::Completed
                    && mgr.get_task(&t_third.task_id).unwrap().status == TaskStatus::Completed
            },
            5000
        )
        .await
    );
    assert!(Path::new(t_second.output_path.as_ref().unwrap()).exists());
    assert!(Path::new(t_third.output_path.as_ref().unwrap()).exists());
    assert!(!observed_counts.lock().unwrap().is_empty());

    // Keep unused imports anchored cleanly
    let _ = (AtomicUsize::new(0), VecDeque::<u8>::new());
    mgr.shutdown_and_wait(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_download_manager_long_path_prev_legalized_hash_suffix_guard() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = AppConfig {
        work_dir: tmp.path().to_string_lossy().into_owned(),
        organize_by_source_and_query: false,
        default_threads: 2,
        auto_supplement_tags: false,
        ..AppConfig::default()
    };
    let client = Arc::new(HttpClient::with_transport(
        cfg.clone(),
        Arc::new(MockTransport::new(|req: &TransportRequest| {
            Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                BTreeMap::new(),
                b"LONG_AUDIO".to_vec(),
            ))
        })),
    ));
    let mgr = DownloadManager::new(cfg, Arc::new(EventBus::new()), client);

    let very_long_name = "A".repeat(260);
    let songs = vec![
        SongInfo {
            source: Some("NeteaseMusicClient".to_string()),
            song_name: Some(very_long_name.clone()),
            ext: Some("mp3".to_string()),
            downloaded_contents: Some(b"LONG_1".to_vec()),
            ..SongInfo::default()
        },
        SongInfo {
            source: Some("NeteaseMusicClient".to_string()),
            song_name: Some(very_long_name),
            ext: Some("mp3".to_string()),
            downloaded_contents: Some(b"LONG_2".to_vec()),
            ..SongInfo::default()
        },
    ];

    let tasks = mgr.enqueue(&songs, "").unwrap();
    assert_eq!(tasks.len(), 2);
    assert_ne!(tasks[0].output_path, tasks[1].output_path);
    assert!(tasks[0].output_path.as_ref().unwrap().len() <= 245);
    assert!(tasks[1].output_path.as_ref().unwrap().len() <= 245);

    assert!(
        wait_until(
            || mgr
                .list_tasks()
                .iter()
                .all(|t| t.status == TaskStatus::Completed),
            3000
        )
        .await
    );
    mgr.shutdown_and_wait(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_hls_failing_ffmpeg_falls_back_gracefully_to_direct_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let media_m3u8 = "#EXTM3U\n#EXT-X-TARGETDURATION:5\n#EXTINF:5.0,\nhttps://cdn.test/seg0.aac\n#EXT-X-ENDLIST\n";
    let tr = Arc::new(MockTransport::new(move |req: &TransportRequest| {
        if req.url.ends_with(".m3u8") {
            Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                BTreeMap::new(),
                media_m3u8.as_bytes().to_vec(),
            ))
        } else {
            Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                BTreeMap::new(),
                b"NOT_REAL_AAC_SO_FFMPEG_FAILS".to_vec(),
            ))
        }
    }));
    let client = Arc::new(HttpClient::with_transport(AppConfig::default(), tr));
    // Point to real ffmpeg if available: invalid AAC bytes cause ffmpeg exit != 0, triggering graceful fallback
    let hls = HlsDownloader::new(client, tmp.path()).with_ffmpeg_path(find_ffmpeg_in_path());
    let out = tmp.path().join("fallback.aac.part");
    let rep = hls
        .download(
            "https://cdn.test/media.m3u8",
            Some(&out),
            "best",
            false,
            true,
            "auto",
            &CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert!(!rep.used_ffmpeg);
    assert_eq!(
        std::fs::read(&out).unwrap(),
        b"NOT_REAL_AAC_SO_FFMPEG_FAILS"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_asf_crafted_u64_max_subobject_size_does_not_panic() {
    let tmp = tempfile::tempdir().unwrap();
    let crafted_wma = tmp.path().join("crafted_u64_max.wma");

    // 60-byte crafted ASF file with sub-object size = u64::MAX
    let mut data = Vec::with_capacity(60);
    data.extend_from_slice(&asf_fallback::ASF_HEADER_GUID);
    data.extend_from_slice(&60u64.to_le_bytes()); // header_size = 60
    data.extend_from_slice(&1u32.to_le_bytes()); // num_objects = 1
    data.extend_from_slice(&[0x01, 0x02]); // reserved1, reserved2
    data.extend_from_slice(&[0xAA; 16]); // sub-object GUID
    data.extend_from_slice(&u64::MAX.to_le_bytes()); // sub-object size = u64::MAX
    data.extend_from_slice(&[0xBB; 6]); // remaining bytes to total 60
    assert_eq!(data.len(), 60);
    std::fs::write(&crafted_wma, &data).unwrap();

    assert!(!asf_fallback::validate_asf_file(&crafted_wma));
    let read_err = asf_fallback::read_asf_info(&crafted_wma).unwrap_err();
    assert_eq!(read_err.code, ErrorCode::TaggingFailed);

    let edit_err = asf_fallback::edit_asf_tags(
        &crafted_wma,
        &asf_fallback::AsfTagUpdate {
            overwrite: true,
            title: Some("ShouldNotPanic".to_string()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_eq!(edit_err.code, ErrorCode::TaggingFailed);

    let client = Arc::new(HttpClient::with_transport(
        AppConfig::default(),
        Arc::new(MockTransport::from_responses(vec![])),
    ));
    let writer = TagWriter::new(client);
    let mut song = SongInfo {
        source: Some("KuwoMusicClient".to_string()),
        song_name: Some("Crafted".to_string()),
        ext: Some("wma".to_string()),
        ..SongInfo::default()
    };
    let res = writer
        .process(
            &mut song,
            &crafted_wma,
            true,
            true,
            &CancellationToken::new(),
        )
        .await;
    assert!(!res.warnings.is_empty());
    assert!(res.warnings[0].contains(ErrorCode::TaggingFailed.as_str()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_asf_oversized_wm_picture_triggers_nonfatal_rollback_and_warning() {
    let tmp = tempfile::tempdir().unwrap();
    let wma_path = tmp.path().join("oversized_cover.wma");
    assert!(make_sample_audio_file(&wma_path));
    assert!(audio_readable(&wma_path));

    let mut huge_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0];
    huge_jpeg.resize(70_000, 0x42);
    let cover_path = tmp.path().join("huge_cover.jpg");
    std::fs::write(&cover_path, &huge_jpeg).unwrap();

    let client = Arc::new(HttpClient::with_transport(
        AppConfig::default(),
        Arc::new(MockTransport::from_responses(vec![])),
    ));
    let writer = TagWriter::new(client);
    let mut song = SongInfo {
        source: Some("KuwoMusicClient".to_string()),
        song_name: Some("Oversized Cover WMA".to_string()),
        singers: Some("WMA Singer".to_string()),
        album: Some("WMA Album".to_string()),
        ext: Some("wma".to_string()),
        cover_url: Some(cover_path.to_string_lossy().into_owned()),
        ..SongInfo::default()
    };

    let res = writer
        .process(&mut song, &wma_path, true, true, &CancellationToken::new())
        .await;
    assert!(res.basic_tags_embedded);
    assert!(!res.cover_embedded);
    assert_eq!(res.warnings.len(), 1);
    assert!(res.warnings[0].contains(ErrorCode::TaggingFailed.as_str()));
    assert!(res.warnings[0].contains("65535"));
    assert!(audio_readable(&wma_path));
    assert!(!tmp.path().join("oversized_cover.wma.bak").exists());

    let info = asf_fallback::read_asf_info(&wma_path).unwrap();
    assert_eq!(info.title.as_deref(), Some("Oversized Cover WMA"));
    assert!(!info.has_picture);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_download_manager_unicode_ntfs_case_collision_reserves_distinct_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = AppConfig {
        work_dir: tmp.path().to_string_lossy().into_owned(),
        organize_by_source_and_query: false,
        default_threads: 2,
        auto_supplement_tags: false,
        ..AppConfig::default()
    };
    let client = Arc::new(HttpClient::with_transport(
        cfg.clone(),
        Arc::new(MockTransport::from_responses(vec![])),
    ));
    let mgr = DownloadManager::new(cfg, Arc::new(EventBus::new()), client);

    let songs = vec![
        SongInfo {
            source: Some("NeteaseMusicClient".to_string()),
            song_name: Some("Été".to_string()),
            ext: Some("mp3".to_string()),
            downloaded_contents: Some(b"UPPER_ETE_PAYLOAD".to_vec()),
            ..SongInfo::default()
        },
        SongInfo {
            source: Some("NeteaseMusicClient".to_string()),
            song_name: Some("été".to_string()),
            ext: Some("mp3".to_string()),
            downloaded_contents: Some(b"LOWER_ETE_PAYLOAD".to_vec()),
            ..SongInfo::default()
        },
    ];

    let tasks = mgr.enqueue(&songs, "").unwrap();
    assert_eq!(tasks.len(), 2);

    let p0 = PathBuf::from(tasks[0].output_path.as_ref().unwrap());
    let p1 = PathBuf::from(tasks[1].output_path.as_ref().unwrap());
    assert_ne!(
        p0.to_string_lossy().to_lowercase(),
        p1.to_string_lossy().to_lowercase(),
        "Unicode case variants must reserve distinct paths on Windows NTFS"
    );

    assert!(
        wait_until(
            || mgr
                .list_tasks()
                .iter()
                .all(|t| t.status == TaskStatus::Completed),
            3000
        )
        .await
    );

    assert!(p0.exists());
    assert!(p1.exists());
    assert_eq!(std::fs::read(&p0).unwrap(), b"UPPER_ETE_PAYLOAD");
    assert_eq!(std::fs::read(&p1).unwrap(), b"LOWER_ETE_PAYLOAD");
    mgr.shutdown_and_wait(true).await;
}

fn build_mock_ffmpeg_zip_bytes(payload: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let cursor = std::io::Cursor::new(Vec::new());
    let mut writer = zip::ZipWriter::new(cursor);
    let opts = zip::write::SimpleFileOptions::default();
    let entry_name = if cfg!(windows) {
        "ffmpeg-7.1-essentials_build/bin/ffmpeg.exe"
    } else {
        "ffmpeg-7.1/bin/ffmpeg"
    };
    writer.start_file(entry_name, opts).unwrap();
    writer.write_all(payload).unwrap();
    writer.finish().unwrap().into_inner()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_env_check_and_ffmpeg_mirror_fallback_and_cancel() {
    let tmp = tempfile::tempdir().unwrap();
    let tools_dir = tmp.path().join("tools");
    let work_dir = tmp.path().join("outputs");
    std::fs::create_dir_all(&work_dir).unwrap();

    // 1. Initially missing in isolated tools_dir
    let report_missing =
        check_environment_with_options(&work_dir, None, Some(&tools_dir), false, false);
    assert!(!report_missing.all_ready);
    assert_eq!(
        report_missing.missing_installable_ids,
        vec!["ffmpeg".to_string()]
    );
    assert!(resolve_ffmpeg_path_with_search(Some(&tools_dir), false, false).is_none());

    // 2. Mirror 1 returns 500, mirror 2 serves valid ZIP
    let fake_bin = b"MZ_MOCK_FFMPEG_BINARY_DATA";
    let zip_bytes = build_mock_ffmpeg_zip_bytes(fake_bin);
    let mut hdrs = BTreeMap::new();
    hdrs.insert("content-length".to_string(), zip_bytes.len().to_string());
    let transport = Arc::new(MockTransport::from_responses(vec![
        Ok(TransportResponse::from_bytes(
            500,
            "https://mirror1.test/ffmpeg.zip",
            BTreeMap::new(),
            vec![],
        )),
        Ok(TransportResponse::from_bytes(
            200,
            "https://mirror2.test/ffmpeg.zip",
            hdrs,
            zip_bytes,
        )),
    ]));
    let client = Arc::new(HttpClient::with_transport(AppConfig::default(), transport));

    let stages = Arc::new(Mutex::new(Vec::<String>::new()));
    let stages_clone = Arc::clone(&stages);
    let cb: EnvProgressCallback = Arc::new(move |stage, _, _, _| {
        stages_clone.lock().unwrap().push(stage.to_string());
    });

    let urls = vec![
        "https://mirror1.test/ffmpeg.zip".to_string(),
        "https://mirror2.test/ffmpeg.zip".to_string(),
    ];
    let (installed_path, _) = install_ffmpeg_with_options(
        client,
        tools_dir.clone(),
        &urls,
        CancellationToken::new(),
        false,
        Some(cb),
    )
    .await
    .expect("mirror 2 should succeed");

    assert!(installed_path.exists());
    assert_eq!(std::fs::read(&installed_path).unwrap(), fake_bin);
    let recorded_stages = stages.lock().unwrap().clone();
    assert!(recorded_stages.iter().any(|s| s == "downloading"));
    assert!(recorded_stages.iter().any(|s| s == "extracting"));
    assert!(recorded_stages.iter().any(|s| s == "verifying"));

    let resolved = resolve_ffmpeg_path_with_search(Some(&tools_dir), false, false);
    assert_eq!(resolved.as_deref(), Some(installed_path.as_path()));

    let report_ready =
        check_environment_with_options(&work_dir, None, Some(&tools_dir), false, false);
    assert!(report_ready.all_ready);
    assert!(report_ready.missing_installable_ids.is_empty());

    // 3. Cancellation leaves no .part or installed binary
    let tools_cancel = tmp.path().join("tools_cancel");
    let cancel_tok = CancellationToken::new();
    cancel_tok.cancel();
    let cancel_client = Arc::new(HttpClient::with_transport(
        AppConfig::default(),
        Arc::new(MockTransport::from_responses(vec![])),
    ));
    let cancel_res = install_ffmpeg_with_options(
        cancel_client,
        tools_cancel.clone(),
        &urls,
        cancel_tok,
        false,
        None,
    )
    .await;
    assert_eq!(cancel_res.unwrap_err().code, ErrorCode::Cancelled);
    assert!(!tools_cancel.join("ffmpeg.exe").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_install_ffmpeg_direct_pe_binary_payload() {
    let tmp = tempfile::tempdir().unwrap();
    let tools_dir = tmp.path().join("tools_pe");
    let fake_pe = b"MZ\x90\x00\x03\x00\x00\x00DIRECT_FFMPEG_BINARY".to_vec();
    let mut hdrs = BTreeMap::new();
    hdrs.insert("content-length".to_string(), fake_pe.len().to_string());
    let transport = Arc::new(MockTransport::from_responses(vec![Ok(
        TransportResponse::from_bytes(
            200,
            "https://mirror.test/ffmpeg-win32-x64",
            hdrs,
            fake_pe.clone(),
        ),
    )]));
    let client = Arc::new(HttpClient::with_transport(AppConfig::default(), transport));
    let urls = vec!["https://mirror.test/ffmpeg-win32-x64".to_string()];

    let (installed, _) = install_ffmpeg_with_options(
        client,
        tools_dir.clone(),
        &urls,
        CancellationToken::new(),
        false,
        None,
    )
    .await
    .expect("direct PE binary install should succeed");

    assert!(installed.exists());
    assert_eq!(std::fs::read(&installed).unwrap(), fake_pe);
    assert!(std::fs::read_dir(&tools_dir)
        .unwrap()
        .flatten()
        .all(|e| !e.file_name().to_string_lossy().ends_with(".part")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_p0_env_verify_corrupted_ffmpeg_and_truncated_download_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let work_dir = tmp.path().join("work");
    let tools_dir = tmp.path().join("tools");
    std::fs::create_dir_all(&work_dir).unwrap();
    std::fs::create_dir_all(&tools_dir).unwrap();

    // 1. Corrupted / non-executable ffmpeg.exe must be reported as Missing when verify_exec = true
    let bin_name = if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    std::fs::write(tools_dir.join(bin_name), b"not-a-valid-executable").unwrap();
    let report = zusic_download::check_environment_with_verify(
        &work_dir,
        None,
        Some(&tools_dir),
        false,
        false,
        true,
    );
    assert!(!report.all_ready);
    assert_eq!(report.missing_installable_ids, vec!["ffmpeg".to_string()]);

    // 2. Truncated FFmpeg download (Content-Length mismatch) is rejected and leaves existing binary intact
    let existing_bytes = b"MZ_EXISTING_GOOD_BINARY".to_vec();
    std::fs::write(tools_dir.join(bin_name), &existing_bytes).unwrap();
    let mut hdrs = BTreeMap::new();
    hdrs.insert("content-length".to_string(), "1000".to_string());
    let transport = Arc::new(MockTransport::from_responses(vec![Ok(
        TransportResponse::from_bytes(
            200,
            "https://mirror.test/truncated-ffmpeg",
            hdrs,
            b"MZ_SHORT".to_vec(),
        ),
    )]));
    let client = Arc::new(HttpClient::with_transport(AppConfig::default(), transport));
    let res = install_ffmpeg_with_options(
        client,
        tools_dir.clone(),
        &["https://mirror.test/truncated-ffmpeg".to_string()],
        CancellationToken::new(),
        false,
        None,
    )
    .await;
    assert!(res.is_err(), "truncated payload must be rejected");
    assert_eq!(
        std::fs::read(tools_dir.join(bin_name)).unwrap(),
        existing_bytes,
        "existing binary must not be destroyed on failed install"
    );

    // 3. Pinned SHA-256 digest exists for immutable npmmirror b6.0 URL
    assert!(zusic_download::pinned_sha256_for_url(
        "https://registry.npmmirror.com/-/binary/ffmpeg-static/b6.0/ffmpeg-win32-x64"
    )
    .is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_download_pause_keeps_part_and_resumes_via_http_range_206() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    type ObservedRangeHeaders = Arc<std::sync::Mutex<Vec<(Option<String>, Option<String>)>>>;

    let tmp = tempfile::tempdir().unwrap();
    let second_req_reached = Arc::new(Notify::new());
    let release_second_req = Arc::new(Notify::new());
    let observed_ranges: ObservedRangeHeaders = Arc::new(std::sync::Mutex::new(Vec::new()));
    let calls = Arc::new(AtomicUsize::new(0));

    struct PauseResumeTransport {
        calls: Arc<AtomicUsize>,
        second_req_reached: Arc<Notify>,
        release_second_req: Arc<Notify>,
        observed_ranges: ObservedRangeHeaders,
    }

    #[async_trait::async_trait]
    impl HttpTransport for PauseResumeTransport {
        async fn send(
            &self,
            req: TransportRequest,
            cancel: CancellationToken,
        ) -> Result<TransportResponse, AppError> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            let range_hdr = req
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("range"))
                .map(|(_, v)| v.clone());
            let if_range_hdr = req
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("if-range"))
                .map(|(_, v)| v.clone());
            self.observed_ranges
                .lock()
                .unwrap()
                .push((range_hdr.clone(), if_range_hdr));

            if n == 0 {
                // First request delivers the first 8 of 16 bytes with ETag, then disconnects
                // so the stream retries and enters request #1 while .part has 8 bytes flushed.
                let mut h = BTreeMap::new();
                h.insert("Content-Length".to_string(), "16".to_string());
                h.insert("ETag".to_string(), "\"etag-v1\"".to_string());
                return Ok(TransportResponse::from_chunks(
                    200,
                    req.url,
                    h,
                    vec![b"ABCDEFGH".to_vec()],
                ));
            }
            if n == 1 {
                // Hold here until test invokes pause_task(), simulating an in-flight pause.
                self.second_req_reached.notify_one();
                tokio::select! {
                    _ = cancel.cancelled() => {
                        return Err(AppError::cancelled("Cancelled while paused", None));
                    }
                    _ = self.release_second_req.notified() => {}
                }
            }

            // Resumed request should carry Range: bytes=8- and receive 206 Partial Content.
            if range_hdr.as_deref() == Some("bytes=8-") {
                let mut h = BTreeMap::new();
                h.insert("Content-Length".to_string(), "8".to_string());
                h.insert("Content-Range".to_string(), "bytes 8-15/16".to_string());
                h.insert("ETag".to_string(), "\"etag-v1\"".to_string());
                return Ok(TransportResponse::from_bytes(
                    206,
                    req.url,
                    h,
                    b"IJKLMNOP".to_vec(),
                ));
            }

            let mut h = BTreeMap::new();
            h.insert("Content-Length".to_string(), "16".to_string());
            Ok(TransportResponse::from_bytes(
                200,
                req.url,
                h,
                b"ABCDEFGHIJKLMNOP".to_vec(),
            ))
        }
    }

    let cfg = AppConfig {
        work_dir: tmp.path().to_string_lossy().into_owned(),
        auto_supplement_tags: false,
        max_retries: 3,
        ..AppConfig::default()
    };
    let client = Arc::new(HttpClient::with_transport(
        cfg.clone(),
        Arc::new(PauseResumeTransport {
            calls: Arc::clone(&calls),
            second_req_reached: Arc::clone(&second_req_reached),
            release_second_req: Arc::clone(&release_second_req),
            observed_ranges: Arc::clone(&observed_ranges),
        }),
    ));
    let mgr = DownloadManager::new(cfg, Arc::new(EventBus::new()), client);

    let song = SongInfo {
        source: Some("NeteaseMusicClient".to_string()),
        song_name: Some("ResumeTrack".to_string()),
        ext: Some("mp3".to_string()),
        identifier: Some("res-1".to_string()),
        download_url: Some("https://cdn.test/resume.mp3".to_string()),
        ..SongInfo::default()
    };
    let task = mgr.enqueue(&[song], "q").unwrap().pop().unwrap();
    let out_path = PathBuf::from(task.output_path.as_ref().unwrap());
    let part_path = PathBuf::from(format!("{}.part", out_path.display()));

    // Wait until first 8 bytes are flushed and retry enters transport #1, then pause.
    second_req_reached.notified().await;
    assert!(mgr.pause_task(&task.task_id));
    assert!(
        wait_until(
            || mgr
                .get_task(&task.task_id)
                .is_some_and(|t| t.status == TaskStatus::Paused),
            5000,
        )
        .await,
        "task should transition to Paused"
    );

    // .part must remain on disk with the 8 bytes already downloaded.
    assert!(
        part_path.exists(),
        ".part file must be preserved while paused"
    );
    assert_eq!(std::fs::read(&part_path).unwrap(), b"ABCDEFGH");
    assert!(!out_path.exists());

    // Resume and verify HTTP Range 206 completion.
    let resumed = mgr
        .resume_task(&task.task_id)
        .expect("resume_task should re-queue paused task");
    assert_eq!(resumed.status, TaskStatus::Queued);

    assert!(
        wait_until(
            || mgr
                .get_task(&task.task_id)
                .is_some_and(|t| t.status == TaskStatus::Completed),
            5000,
        )
        .await,
        "resumed task should complete cleanly"
    );

    assert_eq!(std::fs::read(&out_path).unwrap(), b"ABCDEFGHIJKLMNOP");
    assert!(!part_path.exists(), ".part should be renamed to final file");

    let seen = observed_ranges.lock().unwrap().clone();
    assert!(
        seen.iter()
            .any(|(r, ir)| r.as_deref() == Some("bytes=8-") && ir.as_deref() == Some("\"etag-v1\"")),
        "Expected Range: bytes=8- with If-Range: \"etag-v1\", got {:?}",
        seen
    );

    mgr.shutdown_and_wait(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_download_mid_stream_auto_resume_200_fallback_and_cancel_paused_cleans_part() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let tmp = tempfile::tempdir().unwrap();

    // 1. Mid-stream truncated stream auto-resumes inside the same task; when server ignores
    //    Range and replies 200 OK, DownloadManager truncates and writes a clean full file.
    let calls = Arc::new(AtomicUsize::new(0));
    struct Fallback200Transport {
        calls: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl HttpTransport for Fallback200Transport {
        async fn send(
            &self,
            req: TransportRequest,
            _cancel: CancellationToken,
        ) -> Result<TransportResponse, AppError> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            let mut h = BTreeMap::new();
            h.insert("Content-Length".to_string(), "16".to_string());
            if n == 0 {
                return Ok(TransportResponse::from_chunks(
                    200,
                    req.url,
                    h,
                    vec![b"ABCDEFGH".to_vec()],
                ));
            }
            // Server ignores Range and sends 200 OK full payload
            Ok(TransportResponse::from_bytes(
                200,
                req.url,
                h,
                b"0123456789ABCDEF".to_vec(),
            ))
        }
    }

    let cfg = AppConfig {
        work_dir: tmp.path().to_string_lossy().into_owned(),
        auto_supplement_tags: false,
        max_retries: 3,
        ..AppConfig::default()
    };
    let client = Arc::new(HttpClient::with_transport(
        cfg.clone(),
        Arc::new(Fallback200Transport {
            calls: Arc::clone(&calls),
        }),
    ));
    let mgr = DownloadManager::new(cfg.clone(), Arc::new(EventBus::new()), client);

    let song = SongInfo {
        source: Some("QQMusicClient".to_string()),
        song_name: Some("Fallback200".to_string()),
        ext: Some("mp3".to_string()),
        identifier: Some("fb-200".to_string()),
        download_url: Some("https://cdn.test/fb200.mp3".to_string()),
        ..SongInfo::default()
    };
    let task = mgr.enqueue(&[song], "q").unwrap().pop().unwrap();
    let out_path = PathBuf::from(task.output_path.as_ref().unwrap());
    assert!(
        wait_until(
            || mgr
                .get_task(&task.task_id)
                .is_some_and(|t| t.status == TaskStatus::Completed),
            5000,
        )
        .await
    );
    assert_eq!(
        std::fs::read(&out_path).unwrap(),
        b"0123456789ABCDEF",
        "200 OK fallback must truncate and rewrite instead of appending corrupt data"
    );
    assert!(calls.load(Ordering::SeqCst) >= 2);
    mgr.shutdown_and_wait(true).await;

    // 2. Cancelling a Paused task deletes its leftover .part file immediately.
    let reached = Arc::new(Notify::new());
    struct HoldTransport {
        reached: Arc<Notify>,
    }
    #[async_trait::async_trait]
    impl HttpTransport for HoldTransport {
        async fn send(
            &self,
            _req: TransportRequest,
            cancel: CancellationToken,
        ) -> Result<TransportResponse, AppError> {
            self.reached.notify_one();
            cancel.cancelled().await;
            Err(AppError::cancelled("Cancelled", None))
        }
    }
    let client2 = Arc::new(HttpClient::with_transport(
        cfg.clone(),
        Arc::new(HoldTransport {
            reached: Arc::clone(&reached),
        }),
    ));
    let mgr2 = DownloadManager::new(cfg, Arc::new(EventBus::new()), client2);
    let song2 = SongInfo {
        source: Some("QQMusicClient".to_string()),
        song_name: Some("CancelPaused".to_string()),
        ext: Some("mp3".to_string()),
        identifier: Some("cp-1".to_string()),
        download_url: Some("https://cdn.test/cp.mp3".to_string()),
        ..SongInfo::default()
    };
    let task2 = mgr2.enqueue(&[song2], "q").unwrap().pop().unwrap();
    let out_path2 = PathBuf::from(task2.output_path.as_ref().unwrap());
    let part_path2 = PathBuf::from(format!("{}.part", out_path2.display()));
    reached.notified().await;
    std::fs::create_dir_all(out_path2.parent().unwrap()).unwrap();
    std::fs::write(&part_path2, b"PARTIAL_DATA").unwrap();

    assert!(mgr2.pause_task(&task2.task_id));
    assert!(
        wait_until(
            || mgr2
                .get_task(&task2.task_id)
                .is_some_and(|t| t.status == TaskStatus::Paused),
            5000,
        )
        .await
    );
    assert!(part_path2.exists());

    assert!(mgr2.cancel_task(&task2.task_id));
    assert_eq!(
        mgr2.get_task(&task2.task_id).unwrap().status,
        TaskStatus::Cancelled
    );
    assert!(
        !part_path2.exists(),
        "cancelling a paused task must remove its .part file"
    );
    mgr2.shutdown_and_wait(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_p0_ffmpeg_fail_closed_and_force_tls_verify() {
    // 1. Every built-in default mirror must have a pinned SHA-256 and never use gh-proxy.com
    assert!(!zusic_download::DEFAULT_FFMPEG_MIRRORS.is_empty());
    for mirror in zusic_download::DEFAULT_FFMPEG_MIRRORS {
        assert!(
            !mirror.contains("gh-proxy.com"),
            "default mirrors must not include unverified gh-proxy.com: {mirror}"
        );
        assert!(
            zusic_download::pinned_sha256_for_url(mirror).is_some(),
            "every default FFmpeg mirror must have a pinned SHA-256: {mirror}"
        );
    }

    // 2. verify_exec = true refuses unverified mirror without making any HTTP request
    let tmp = tempfile::tempdir().unwrap();
    let tools_dir = tmp.path().join("tools");
    let seen_reqs = Arc::new(Mutex::new(Vec::<TransportRequest>::new()));
    let seen_reqs_c = Arc::clone(&seen_reqs);
    let transport = Arc::new(MockTransport::new(move |req: &TransportRequest| {
        seen_reqs_c.lock().unwrap().push(req.clone());
        Ok(TransportResponse::from_bytes(
            200,
            &req.url,
            BTreeMap::new(),
            b"MZ_UNTRUSTED".to_vec(),
        ))
    }));
    let client = Arc::new(HttpClient::with_transport(
        AppConfig {
            verify_tls: false,
            ..AppConfig::default()
        },
        transport,
    ));
    let res = install_ffmpeg_with_options(
        Arc::clone(&client),
        tools_dir.clone(),
        &["https://untrusted.example/ffmpeg-latest.zip".to_string()],
        CancellationToken::new(),
        true,
        None,
    )
    .await;
    assert!(
        res.is_err(),
        "production FFmpeg install must refuse unverified mirror"
    );
    assert!(
        seen_reqs.lock().unwrap().is_empty(),
        "unverified mirror must be rejected before downloading"
    );

    // 3. Even when AppConfig.verify_tls == false, FFmpeg download forces verify_tls == true
    let pinned_url = zusic_download::DEFAULT_FFMPEG_MIRRORS[0].to_string();
    let _ = install_ffmpeg_with_options(
        client,
        tools_dir,
        &[pinned_url],
        CancellationToken::new(),
        true,
        None,
    )
    .await;
    let recorded = seen_reqs.lock().unwrap().clone();
    assert_eq!(recorded.len(), 1);
    assert!(
        recorded[0].verify_tls,
        "FFmpeg executable download must always enforce verify_tls = true"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_p0_queued_pause_resume_never_spawns_duplicate_concurrent_workers() {
    use std::sync::atomic::AtomicUsize;

    struct BlockerTransport {
        blocker_started: Arc<tokio::sync::Notify>,
        release_blocker: Arc<tokio::sync::Notify>,
        task2_calls: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl HttpTransport for BlockerTransport {
        async fn send(
            &self,
            req: TransportRequest,
            _cancel: CancellationToken,
        ) -> Result<TransportResponse, AppError> {
            if req.url.contains("blocker") {
                self.blocker_started.notify_one();
                self.release_blocker.notified().await;
                return Ok(TransportResponse::from_bytes(
                    200,
                    &req.url,
                    BTreeMap::new(),
                    b"BLOCKER_OK".to_vec(),
                ));
            }
            self.task2_calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
            Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                BTreeMap::new(),
                b"TARGET_PAYLOAD_OK".to_vec(),
            ))
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let blocker_started = Arc::new(tokio::sync::Notify::new());
    let release_blocker = Arc::new(tokio::sync::Notify::new());
    let task2_calls = Arc::new(AtomicUsize::new(0));

    let cfg = AppConfig {
        work_dir: tmp.path().to_string_lossy().into_owned(),
        default_threads: 1, // single concurrency slot so task 2 stays Queued while blocker runs
        auto_supplement_tags: false,
        ..AppConfig::default()
    };
    let client = Arc::new(HttpClient::with_transport(
        cfg.clone(),
        Arc::new(BlockerTransport {
            blocker_started: Arc::clone(&blocker_started),
            release_blocker: Arc::clone(&release_blocker),
            task2_calls: Arc::clone(&task2_calls),
        }),
    ));
    let mgr = DownloadManager::new(cfg.clone(), Arc::new(EventBus::new()), client);

    let s1 = SongInfo {
        source: Some("QQMusicClient".to_string()),
        song_name: Some("Blocker".to_string()),
        ext: Some("mp3".to_string()),
        identifier: Some("blk-1".to_string()),
        download_url: Some("https://cdn.test/blocker.mp3".to_string()),
        ..SongInfo::default()
    };
    let s2 = SongInfo {
        source: Some("QQMusicClient".to_string()),
        song_name: Some("Target".to_string()),
        ext: Some("mp3".to_string()),
        identifier: Some("tgt-2".to_string()),
        download_url: Some("https://cdn.test/target.mp3".to_string()),
        ..SongInfo::default()
    };

    let t1 = mgr.enqueue(&[s1], "q").unwrap().pop().unwrap();
    blocker_started.notified().await;

    let t2 = mgr.enqueue(&[s2], "q").unwrap().pop().unwrap();
    assert_eq!(
        mgr.get_task(&t2.task_id).unwrap().status,
        TaskStatus::Queued
    );

    // Rapid Queued -> pause -> resume -> pause -> resume pushes duplicate IDs into queue_rx
    assert!(mgr.pause_task(&t2.task_id));
    assert!(mgr.resume_task(&t2.task_id).is_some());
    assert!(mgr.pause_task(&t2.task_id));
    assert!(mgr.resume_task(&t2.task_id).is_some());

    // Now unblock task 1 and allow 2 threads so duplicate queue items would race if unguarded
    let mut cfg2 = cfg.clone();
    cfg2.default_threads = 2;
    mgr.update_config(cfg2);
    release_blocker.notify_one();

    assert!(
        wait_until(
            || mgr
                .get_task(&t1.task_id)
                .is_some_and(|t| t.status == TaskStatus::Completed)
                && mgr
                    .get_task(&t2.task_id)
                    .is_some_and(|t| t.status == TaskStatus::Completed),
            5000,
        )
        .await
    );
    assert_eq!(
        task2_calls.load(Ordering::SeqCst),
        1,
        "Queued -> pause -> resume must execute target task exactly once"
    );
    let out2 = PathBuf::from(mgr.get_task(&t2.task_id).unwrap().output_path.unwrap());
    assert_eq!(std::fs::read(&out2).unwrap(), b"TARGET_PAYLOAD_OK");
    mgr.shutdown_and_wait(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_phase_b_hls_aes256_odd_iv_and_weak_etag_resume_retry() {
    use std::sync::atomic::AtomicUsize;

    // 1. HLS AES-192/256-CBC classification and odd-length hex IV padding
    assert_eq!(
        HlsDownloader::classify_encryption_method("AES-192-CBC"),
        "CBC"
    );
    assert_eq!(
        HlsDownloader::classify_encryption_method("AES-256-CBC"),
        "CBC"
    );
    let iv = HlsDownloader::derive_iv(Some("0x1"), 0);
    assert_eq!(iv[15], 0x01);
    assert!(iv[..15].iter().all(|&b| b == 0));

    // 2. Weak ETag must NOT be sent in If-Range (falls back to Last-Modified), and 503 during resume retries cleanly
    let seen_if_ranges = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
    let seen_if_ranges_c = Arc::clone(&seen_if_ranges);
    let call_num = Arc::new(AtomicUsize::new(0));
    let call_num_c = Arc::clone(&call_num);

    let transport = Arc::new(MockTransport::new(move |req: &TransportRequest| {
        let n = call_num_c.fetch_add(1, Ordering::SeqCst);
        let if_range = req
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("if-range"))
            .map(|(_, v)| v.clone());
        seen_if_ranges_c.lock().unwrap().push(if_range);

        match n {
            0 => {
                // First partial attempt returns weak ETag + Last-Modified + truncated body
                let mut h = BTreeMap::new();
                h.insert("etag".to_string(), "W/\"weak-123\"".to_string());
                h.insert(
                    "last-modified".to_string(),
                    "Wed, 21 Oct 2026 07:28:00 GMT".to_string(),
                );
                h.insert("content-length".to_string(), "10".to_string());
                Ok(TransportResponse::from_bytes(
                    200,
                    &req.url,
                    h,
                    b"01234".to_vec(),
                ))
            }
            1 => {
                // Transient 503 on resume must be retried instead of failing immediately
                Ok(TransportResponse::from_bytes(
                    503,
                    &req.url,
                    BTreeMap::new(),
                    Vec::new(),
                ))
            }
            _ => {
                let mut h = BTreeMap::new();
                h.insert("content-range".to_string(), "bytes 5-9/10".to_string());
                h.insert("content-length".to_string(), "5".to_string());
                Ok(TransportResponse::from_bytes(
                    206,
                    &req.url,
                    h,
                    b"56789".to_vec(),
                ))
            }
        }
    }));

    let tmp = tempfile::tempdir().unwrap();
    let cfg = AppConfig {
        work_dir: tmp.path().to_string_lossy().into_owned(),
        auto_supplement_tags: false,
        ..AppConfig::default()
    };
    let client = Arc::new(HttpClient::with_transport(cfg.clone(), transport));
    let mgr = DownloadManager::new(cfg, Arc::new(EventBus::new()), client);

    let song = SongInfo {
        source: Some("QQMusicClient".to_string()),
        song_name: Some("WeakEtagResume".to_string()),
        ext: Some("mp3".to_string()),
        identifier: Some("we-1".to_string()),
        download_url: Some("https://cdn.test/we.mp3".to_string()),
        ..SongInfo::default()
    };
    let task = mgr.enqueue(&[song], "q").unwrap().pop().unwrap();
    assert!(
        wait_until(
            || mgr
                .get_task(&task.task_id)
                .is_some_and(|t| t.status == TaskStatus::Completed),
            5000,
        )
        .await
    );
    let out = PathBuf::from(mgr.get_task(&task.task_id).unwrap().output_path.unwrap());
    assert_eq!(std::fs::read(&out).unwrap(), b"0123456789");

    let recorded_if_ranges = seen_if_ranges.lock().unwrap().clone();
    assert!(recorded_if_ranges.len() >= 3);
    assert_eq!(
        recorded_if_ranges[1].as_deref(),
        Some("Wed, 21 Oct 2026 07:28:00 GMT"),
        "If-Range must skip weak ETag and use Last-Modified"
    );
    mgr.shutdown_and_wait(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_v075_download_filename_template_and_conflict_policies() {
    use zusic_core::FilenameConflictPolicy;

    let tmp = tempfile::tempdir().unwrap();
    let make_track = |bytes: &'static [u8]| SongInfo {
        source: Some("NeteaseMusicClient".to_string()),
        song_name: Some("晴天".to_string()),
        singers: Some("周杰伦".to_string()),
        album: Some("叶惠美".to_string()),
        ext: Some("mp3".to_string()),
        identifier: Some("186016".to_string()),
        downloaded_contents: Some(bytes.to_vec()),
        ..SongInfo::default()
    };

    // 1. Custom template `{artist}/{title} - {album}` + Skip conflict policy
    let cfg_skip = AppConfig {
        work_dir: tmp.path().to_string_lossy().into_owned(),
        organize_by_source_and_query: false,
        auto_supplement_tags: false,
        download_filename_template: "{artist}/{title} - {album}".to_string(),
        filename_conflict_policy: FilenameConflictPolicy::Skip,
        ..AppConfig::default()
    };
    let transport = Arc::new(MockTransport::from_responses(vec![]));
    let client = Arc::new(HttpClient::with_transport(cfg_skip.clone(), transport));
    let mgr = DownloadManager::new(cfg_skip, Arc::new(EventBus::new()), client);

    let t1 = mgr
        .enqueue(&[make_track(b"ORIGINAL_AUDIO_DATA")], "")
        .unwrap()
        .pop()
        .unwrap();
    assert!(
        wait_until(
            || mgr
                .get_task(&t1.task_id)
                .is_some_and(|t| t.status == TaskStatus::Completed),
            5000
        )
        .await
    );
    let p1 = PathBuf::from(mgr.get_task(&t1.task_id).unwrap().output_path.unwrap());
    assert!(p1.ends_with(Path::new("周杰伦").join("晴天 - 叶惠美.mp3")));
    assert_eq!(std::fs::read(&p1).unwrap(), b"ORIGINAL_AUDIO_DATA");

    // Second enqueue with Skip policy preserves original bytes immediately
    let t2 = mgr
        .enqueue(&[make_track(b"NEW_DATA_SHOULD_BE_SKIPPED")], "")
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(t2.status, TaskStatus::Completed);
    assert!(t2.warning_message.as_deref().unwrap_or("").contains("跳过"));
    assert_eq!(std::fs::read(&p1).unwrap(), b"ORIGINAL_AUDIO_DATA");

    // 2. Switch to Overwrite policy -> replaces file safely with new bytes
    let mut cfg_overwrite = mgr.config();
    cfg_overwrite.filename_conflict_policy = FilenameConflictPolicy::Overwrite;
    mgr.update_config(cfg_overwrite);
    let t3 = mgr
        .enqueue(&[make_track(b"OVERWRITTEN_BYTES")], "")
        .unwrap()
        .pop()
        .unwrap();
    assert!(
        wait_until(
            || mgr
                .get_task(&t3.task_id)
                .is_some_and(|t| t.status == TaskStatus::Completed),
            5000
        )
        .await
    );
    assert_eq!(std::fs::read(&p1).unwrap(), b"OVERWRITTEN_BYTES");

    // 3. Switch to Rename policy -> creates `晴天 - 叶惠美 (1).mp3`
    let mut cfg_rename = mgr.config();
    cfg_rename.filename_conflict_policy = FilenameConflictPolicy::Rename;
    mgr.update_config(cfg_rename);
    let t4 = mgr
        .enqueue(&[make_track(b"RENAMED_COPY")], "")
        .unwrap()
        .pop()
        .unwrap();
    assert!(
        wait_until(
            || mgr
                .get_task(&t4.task_id)
                .is_some_and(|t| t.status == TaskStatus::Completed),
            5000
        )
        .await
    );
    let p4 = PathBuf::from(mgr.get_task(&t4.task_id).unwrap().output_path.unwrap());
    assert!(p4.ends_with(Path::new("周杰伦").join("晴天 - 叶惠美 (1).mp3")));
    assert_eq!(std::fs::read(&p4).unwrap(), b"RENAMED_COPY");
    assert_eq!(std::fs::read(&p1).unwrap(), b"OVERWRITTEN_BYTES");

    mgr.shutdown_and_wait(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_v080_hls_fallback_extension_and_mp4_webp_cover_transcode() {
    // 1. HLS fallback without FFmpeg writes real `.ts` extension instead of `.m3u8`
    let tmp = tempfile::tempdir().unwrap();
    let m3u8_body = "#EXTM3U\n#EXT-X-VERSION:3\n#EXTINF:5.0,\nseg0.ts\n#EXT-X-ENDLIST\n";
    let seg_bytes = b"\x47FAKE_TS_PACKET_BYTES".to_vec();
    let transport = Arc::new(MockTransport::from_responses(vec![
        Ok(TransportResponse::from_bytes(
            200,
            "https://hls.test/track.m3u8",
            BTreeMap::new(),
            m3u8_body.as_bytes().to_vec(),
        )),
        Ok(TransportResponse::from_bytes(
            200,
            "https://hls.test/seg0.ts",
            BTreeMap::new(),
            seg_bytes.clone(),
        )),
    ]));
    let cfg = AppConfig {
        work_dir: tmp.path().to_string_lossy().into_owned(),
        organize_by_source_and_query: false,
        auto_supplement_tags: false,
        ..AppConfig::default()
    };
    let client = Arc::new(HttpClient::with_transport(cfg.clone(), transport));
    let hls = Arc::new(HlsDownloader::new(Arc::clone(&client), tmp.path()).with_ffmpeg_path(None));
    let mgr = DownloadManager::new(cfg, Arc::new(EventBus::new()), client).with_hls_downloader(hls);

    let song = SongInfo {
        source: Some("MiguMusicClient".to_string()),
        song_name: Some("HlsFallback".to_string()),
        singers: Some("Tester".to_string()),
        ext: Some("m3u8".to_string()),
        protocol: "HLS".to_string(),
        identifier: Some("hls1".to_string()),
        download_url: Some("https://hls.test/track.m3u8".to_string()),
        ..SongInfo::default()
    };
    let task = mgr.enqueue(&[song], "").unwrap().pop().unwrap();
    assert!(
        wait_until(
            || mgr
                .get_task(&task.task_id)
                .is_some_and(|t| t.status == TaskStatus::Completed),
            5000
        )
        .await
    );
    let done = mgr.get_task(&task.task_id).unwrap();
    let out_path = PathBuf::from(done.output_path.unwrap());
    assert_eq!(
        out_path.extension().and_then(|e| e.to_str()),
        Some("ts"),
        "HLS fallback without FFmpeg must save real `.ts` extension rather than `.m3u8`"
    );
    assert_eq!(std::fs::read(&out_path).unwrap(), seg_bytes);
    mgr.shutdown_and_wait(true).await;

    // 2. Verify valid WebP bytes can be transcoded to PNG cleanly for MP4 `covr` embedding
    let mut webp_buf = std::io::Cursor::new(Vec::new());
    let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 64, 128, 255]));
    img.write_to(&mut webp_buf, image::ImageFormat::WebP)
        .unwrap();
    let decoded = image::load_from_memory(webp_buf.get_ref()).unwrap();
    let mut png_buf = std::io::Cursor::new(Vec::new());
    decoded
        .write_to(&mut png_buf, image::ImageFormat::Png)
        .unwrap();
    assert!(png_buf.get_ref().starts_with(b"\x89PNG\r\n\x1a\n"));
}
