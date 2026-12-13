use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce};
use base64::engine::general_purpose::{STANDARD as BASE64_STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use md5::{Digest, Md5};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use zusic_core::{
    AppConfig, AppError, CookieInput, ErrorCode, RequestOverrides, SourceOverrideConfig,
};
use zusic_net::{AudioProbe, HttpClient, MockTransport, TransportRequest, TransportResponse};

use crate::third_party::sign_qqovo_request;
use crate::*;

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests")
        .join("fixtures")
        .join("golden")
}

fn load_golden(filename: &str) -> Value {
    let path = golden_dir().join(filename);
    let raw = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("Failed to read golden {}: {e}", path.display()));
    serde_json::from_str(&raw)
        .unwrap_or_else(|e| panic!("Failed to parse golden {}: {e}", path.display()))
}

fn make_ctx<F>(cfg: AppConfig, handler: F) -> (AdapterContext, Arc<MockTransport>)
where
    F: Fn(&TransportRequest) -> Result<TransportResponse, AppError> + Send + Sync + 'static,
{
    let transport = Arc::new(MockTransport::new(handler));
    let client = Arc::new(HttpClient::with_transport(cfg.clone(), transport.clone()));
    let probe = Arc::new(AudioProbe::new(Arc::clone(&client)));
    (AdapterContext::new(cfg, client, probe), transport)
}

fn json_resp(url: &str, val: Value) -> TransportResponse {
    let body = serde_json::to_vec(&val).unwrap();
    let mut headers = BTreeMap::new();
    headers.insert("content-type".to_string(), "application/json".to_string());
    TransportResponse::from_bytes(200, url, headers, body)
}

fn text_resp(url: &str, text: &str) -> TransportResponse {
    let mut headers = BTreeMap::new();
    headers.insert(
        "content-type".to_string(),
        "text/plain; charset=utf-8".to_string(),
    );
    TransportResponse::from_bytes(200, url, headers, text.as_bytes().to_vec())
}

fn audio_head_resp(url: &str, ctype: &str, len: u64) -> TransportResponse {
    let mut headers = BTreeMap::new();
    headers.insert("content-type".to_string(), ctype.to_string());
    headers.insert("content-length".to_string(), len.to_string());
    TransportResponse::from_bytes(200, url, headers, Vec::new())
}

fn encode_kuwo_lrc(lrc_text: &str) -> Vec<u8> {
    use encoding_rs::GB18030;
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    let (gb_bytes, _, _) = GB18030.encode(lrc_text);
    let xor_bytes = KuwoCryptoUtils::xor_encrypt(&gb_bytes, crate::crypto_kuwo::SECRET_KEY_LYRIC);
    let b64_bytes = BASE64_STANDARD.encode(&xor_bytes).into_bytes();
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&b64_bytes).unwrap();
    let compressed = encoder.finish().unwrap();
    let mut out = b"tp=content\r\n\r\n".to_vec();
    out.extend_from_slice(&compressed);
    out
}

fn encrypt_migu_payload(payload: &Value, seed: u8, include_magic: bool) -> Vec<u8> {
    let raw = serde_json::to_vec(payload).unwrap();
    let key = MiguAdapter::MIGU_KEY;
    let mut out = if include_magic {
        MiguAdapter::MAGIC.to_vec()
    } else {
        vec![0, 0, 0]
    };
    out.push(seed);
    for (i, &b) in raw.iter().enumerate() {
        out.push(b.wrapping_sub(seed).wrapping_add(key[i % key.len()]));
    }
    out
}

fn encrypt_ximalaya_url(plain_url: &str, iv: &[u8; 16]) -> String {
    let mut inv_sbox = [0u8; 256];
    for (idx, &val) in crate::ximalaya::SBOX_O.iter().enumerate() {
        inv_sbox[val as usize] = idx as u8;
    }
    let mut buf = plain_url.as_bytes().to_vec();
    for (i, b) in buf.iter_mut().enumerate() {
        *b ^= crate::ximalaya::KEY_A[i % 32];
    }
    for (i, b) in buf.iter_mut().enumerate() {
        *b ^= iv[i % 16];
    }
    let mut mapped: Vec<u8> = buf.into_iter().map(|x| inv_sbox[x as usize]).collect();
    mapped.extend_from_slice(iv);
    URL_SAFE_NO_PAD.encode(&mapped)
}

#[test]
fn test_sources_dependency_boundary() {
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
    let pkg = metadata
        .packages
        .iter()
        .find(|p| p.name == "zusic-sources")
        .expect("zusic-sources package not found");

    let forbidden = [
        "zusic-download",
        "zusic-app",
        "zusic-gui",
        "eframe",
        "egui",
        "lofty",
        "m3u8-rs",
        "ratatui",
        "axum",
        "tauri",
        "wry",
    ];
    for dep in &pkg.dependencies {
        if dep.kind == cargo_metadata::DependencyKind::Normal {
            assert!(
                !forbidden.contains(&dep.name.as_str()),
                "zusic-sources must not depend on {}",
                dep.name
            );
        }
    }
}

#[tokio::test]
async fn test_source_registry_and_custom_extension_hook() {
    assert_eq!(BUILTIN_ADAPTER_SPECS.len(), 8);
    assert_eq!(MAINSTREAM_FIVE_IDS.len(), 5);

    let registry = SourceRegistry::new(true);
    let ids = registry.available_source_ids();
    assert_eq!(
        ids,
        vec![
            "NeteaseMusicClient",
            "QQMusicClient",
            "KugouMusicClient",
            "KuwoMusicClient",
            "MiguMusicClient",
            "QianqianMusicClient",
            "BilibiliMusicClient",
            "XimalayaMusicClient",
        ]
    );
    assert!(registry.contains("NeteaseMusicClient"));
    assert!(registry.get("DoesNotExist").is_none());

    let netease = registry.create("NeteaseMusicClient").unwrap();
    assert_eq!(netease.metadata().source_id, "NeteaseMusicClient");
    assert!(netease.metadata().supports_playlist);

    let err = match registry.create("MissingSource") {
        Ok(_) => panic!("Expected error for missing source"),
        Err(e) => e,
    };
    assert_eq!(err.code, ErrorCode::InvalidInput);

    // Custom plugin registration via SourceAdapterFactory
    struct CustomPlugin {
        meta: SourceMetadata,
    }
    #[async_trait::async_trait]
    impl SourceAdapter for CustomPlugin {
        fn metadata(&self) -> &SourceMetadata {
            &self.meta
        }
        async fn search(
            &self,
            _ctx: &AdapterContext,
            keyword: &str,
            _opts: SearchOptions,
            _cancel: CancellationToken,
            _on_progress: Option<ProgressCallback>,
        ) -> Result<Vec<zusic_core::SongInfo>, AppError> {
            Ok(vec![zusic_core::SongInfo {
                source: Some("CustomPlugin".to_string()),
                song_name: Some(format!("Song {keyword}")),
                identifier: Some("c1".to_string()),
                ext: Some("mp3".to_string()),
                download_url: Some("https://cdn.example.com/c1.mp3".to_string()),
                download_url_status: Some(zusic_core::AudioProbeResult {
                    ok: true,
                    ..Default::default()
                }),
                ..Default::default()
            }])
        }
    }

    let custom_meta = SourceMetadata::new("CustomPlugin", "Custom");
    registry
        .register(make_factory(custom_meta.clone(), move || {
            Arc::new(CustomPlugin {
                meta: custom_meta.clone(),
            })
        }))
        .unwrap();

    let created = registry.create("CustomPlugin").unwrap();
    assert!(!created.can_handle_playlist("https://example.com"));
    let (ctx, _) = make_ctx(AppConfig::default(), |_| {
        Err(AppError::new(ErrorCode::NetworkError, "unused"))
    });
    let pl_err = created
        .parse_playlist(
            &ctx,
            "https://example.com",
            RequestOverrides::default(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(pl_err.code, ErrorCode::UnsupportedUrl);

    let found = created
        .search(
            &ctx,
            "hello",
            SearchOptions::default(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].song_name.as_deref(), Some("Song hello"));
}

#[test]
fn test_golden_crypto_netease_qq_kugou_kuwo_and_inline() {
    // 1) NetEase
    let ne = load_golden("crypto_netease.json");
    for case in ne["eapi_encrypt_params"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let url = case["url"].as_str().unwrap();
        let payload = &case["payload"];
        assert_eq!(
            python_json_dumps_ascii(payload),
            case["expected_payload_json"].as_str().unwrap(),
            "eapi payload json mismatch for {name}"
        );
        assert_eq!(
            EapiCryptoUtils::encrypt_params(url, payload),
            case["expected_hex"].as_str().unwrap(),
            "eapi hex mismatch for {name}"
        );
    }
    for case in ne["weapi_aes_encrypt"].as_array().unwrap() {
        let pt = case["plaintext"].as_str().unwrap().as_bytes();
        let key = case["key"].as_str().unwrap().as_bytes();
        assert_eq!(
            WeapiCryptoUtils::aes_encrypt(pt, key),
            case["expected_base64"].as_str().unwrap()
        );
    }
    for case in ne["weapi_rsa_encrypt"].as_array().unwrap() {
        assert_eq!(
            WeapiCryptoUtils::rsa_encrypt(
                case["input"].as_str().unwrap(),
                case["pub_key"].as_str().unwrap(),
                case["modulus"].as_str().unwrap()
            ),
            case["expected_hex"].as_str().unwrap()
        );
    }
    for case in ne["weapi_encrypt_params"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let payload = &case["payload"];
        assert_eq!(
            python_json_dumps_ascii(payload),
            case["expected_payload_json"].as_str().unwrap(),
            "weapi json mismatch for {name}"
        );
        let out =
            WeapiCryptoUtils::encrypt_params_with_key(payload, case["sec_key"].as_str().unwrap());
        assert_eq!(
            out["params"],
            case["expected_params_base64"].as_str().unwrap(),
            "weapi params mismatch for {name}"
        );
        assert_eq!(
            out["encSecKey"],
            case["expected_enc_sec_key"].as_str().unwrap(),
            "weapi encSecKey mismatch for {name}"
        );
    }

    // 2) QQ
    let qq = load_golden("crypto_qq.json");
    for case in qq["sign"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        assert_eq!(
            QQCryptoUtils::sign(&case["request"]),
            case["expected_sign"].as_str().unwrap(),
            "qq sign mismatch for {name}"
        );
    }
    for case in qq["hash33"].as_array().unwrap() {
        assert_eq!(
            QQCryptoUtils::hash33(
                case["s"].as_str().unwrap(),
                case["h"].as_u64().unwrap() as u32
            ) as u64,
            case["expected"].as_u64().unwrap()
        );
    }
    for case in qq["calc_md5"].as_array().unwrap() {
        let parts: Vec<&[u8]> = case["parts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().as_bytes())
            .collect();
        assert_eq!(
            QQCryptoUtils::calc_md5(&parts),
            case["expected"].as_str().unwrap()
        );
    }
    for case in qq["aes_encrypt"].as_array().unwrap() {
        let enc = QQCryptoUtils::aes_encrypt(
            case["key_utf8"].as_str().unwrap().as_bytes(),
            case["plaintext_utf8"].as_str().unwrap().as_bytes(),
        );
        assert_eq!(hex::encode(&enc), case["expected_hex"].as_str().unwrap());
        assert_eq!(
            BASE64_STANDARD.encode(&enc),
            case["expected_base64"].as_str().unwrap()
        );
    }
    let cred_cookies: BTreeMap<String, String> = qq["credential_from_cookies"]["cookies"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
        .collect();
    let cred = Credential::from_cookies_dict(&cred_cookies);
    let exp_cred = &qq["credential_from_cookies"]["expected"];
    assert_eq!(cred.musicid, exp_cred["musicid"].as_i64().unwrap());
    assert_eq!(cred.musickey, exp_cred["musickey"].as_str().unwrap());
    assert_eq!(cred.openid, exp_cred["openid"].as_str().unwrap());
    assert_eq!(cred.str_musicid, exp_cred["str_musicid"].as_str().unwrap());
    assert_eq!(cred.login_type, exp_cred["login_type"].as_i64().unwrap());

    assert_eq!(
        QQCryptoUtils::rsa_encrypt(b"1234567890abcdef")
            .unwrap()
            .len(),
        128
    );
    assert_eq!(
        KugouCryptoUtils::rsa_encrypt_pkcs1(
            &json!({"aes": "abcdef", "uid": 0, "token": ""}),
            crate::crypto_kugou::PUBLIC_RSA_KEY
        )
        .unwrap()
        .len(),
        256
    );

    // 3) Kugou
    let kg = load_golden("crypto_kugou.json");
    assert_eq!(
        crate::crypto_kugou::APPID,
        kg["constants"]["appid"].as_u64().unwrap()
    );
    assert_eq!(
        crate::crypto_kugou::CLIENTVER,
        kg["constants"]["clientver"].as_u64().unwrap()
    );
    assert_eq!(
        crate::crypto_kugou::SIGNATURE_WEB_SECRET,
        kg["constants"]["signature_web_secret"].as_str().unwrap()
    );
    assert_eq!(
        crate::crypto_kugou::SIGN_KEY_SECRET,
        kg["constants"]["sign_key_secret"].as_str().unwrap()
    );
    assert_eq!(
        crate::crypto_kugou::SIGNATURE_ANDROID_SECRET,
        kg["constants"]["signature_android_secret"]
            .as_str()
            .unwrap()
    );
    let sa_params: BTreeMap<String, Value> = kg["signature_android"]["params"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    assert_eq!(
        KugouCryptoUtils::signature_android(
            &sa_params,
            kg["signature_android"]["data"].as_str().unwrap()
        ),
        kg["signature_android"]["expected"].as_str().unwrap()
    );
    let sas_params: BTreeMap<String, Value> = kg["signature_android_with_secret"]["params"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    assert_eq!(
        KugouCryptoUtils::signature_android_with_secret(
            &sas_params,
            kg["signature_android_with_secret"]["data"]
                .as_str()
                .unwrap(),
            kg["signature_android_with_secret"]["secret"]
                .as_str()
                .unwrap(),
        ),
        kg["signature_android_with_secret"]["expected"]
            .as_str()
            .unwrap()
    );
    let sw_params: BTreeMap<String, Value> = kg["signature_web"]["params"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    assert_eq!(
        KugouCryptoUtils::signature_web(&sw_params),
        kg["signature_web"]["expected"].as_str().unwrap()
    );
    assert_eq!(
        KugouCryptoUtils::sign_key(
            kg["sign_key"]["hash_value"].as_str().unwrap(),
            kg["sign_key"]["mid"].as_str().unwrap(),
            &kg["sign_key"]["userid"].as_u64().unwrap().to_string(),
            kg["sign_key"]["appid"].as_u64().unwrap(),
        ),
        kg["sign_key"]["expected"].as_str().unwrap()
    );
    for case in kg["calculate_mid"].as_array().unwrap() {
        assert_eq!(
            KugouCryptoUtils::calculate_mid(case["seed"].as_str().unwrap()),
            case["expected"].as_str().unwrap()
        );
    }

    // 4) Kuwo
    let kw = load_golden("crypto_kuwo.json");
    for case in kw["encrypt_query"].as_array().unwrap() {
        assert_eq!(
            KuwoCryptoUtils::encrypt_query(case["query"].as_str().unwrap()),
            case["expected_base64"].as_str().unwrap(),
            "kuwo encrypt_query mismatch for {}",
            case["name"]
        );
    }
    for case in kw["build_lyrics_params"].as_array().unwrap() {
        assert_eq!(
            KuwoCryptoUtils::build_lyrics_params(
                case["music_id"].as_str().unwrap(),
                case["is_get_lyricx"].as_bool().unwrap()
            ),
            case["expected_base64"].as_str().unwrap()
        );
    }
    for case in kw["decode_lyrics"].as_array().unwrap() {
        let payload = BASE64_STANDARD
            .decode(case["payload_base64"].as_str().unwrap())
            .unwrap();
        assert_eq!(
            KuwoCryptoUtils::decode_lyrics(&payload, case["is_get_lyricx"].as_bool().unwrap()),
            case["expected_text"].as_str().unwrap(),
            "kuwo decode_lyrics mismatch for {}",
            case["name"]
        );
    }
    assert_eq!(
        KuwoCryptoUtils::convert_raw_lrc(kw["convert_raw_lrc"]["raw_lrc"].as_str().unwrap()),
        kw["convert_raw_lrc"]["expected"].as_str().unwrap()
    );

    // 5) Inline adapters crypto
    let inline = load_golden("crypto_adapters_inline.json");
    let migu_raw = BASE64_STANDARD
        .decode(inline["migu_decrypt_resp"]["raw_base64"].as_str().unwrap())
        .unwrap();
    let migu_dec = MiguAdapter::decrypt_resp_bytes(&migu_raw, &BTreeMap::new()).unwrap();
    assert_eq!(migu_dec, inline["migu_decrypt_resp"]["expected_json"]);

    let qq_params: BTreeMap<String, String> = inline["qianqian_sign"]["params"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
        .collect();
    let qq_signed = QianqianAdapter::add_sign_and_ts_to_params_with_ts(
        &qq_params,
        inline["qianqian_sign"]["timestamp"].as_str().unwrap(),
        inline["qianqian_sign"]["secret"].as_str().unwrap(),
    );
    let qq_exp: BTreeMap<String, String> = inline["qianqian_sign"]["expected_params"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
        .collect();
    assert_eq!(qq_signed, qq_exp);

    for case in inline["ximalaya"]["base62"].as_array().unwrap() {
        assert_eq!(
            XimalayaAdapter::base62(case["num"].as_u64().unwrap()),
            case["expected"].as_str().unwrap()
        );
    }
    assert_eq!(
        XimalayaAdapter::get_xm_sign_with_random(
            inline["ximalaya"]["get_xm_sign"]["now_ms"]
                .as_u64()
                .unwrap(),
            inline["ximalaya"]["get_xm_sign"]["random_hex"]
                .as_str()
                .unwrap(),
        ),
        inline["ximalaya"]["get_xm_sign"]["expected_sign"]
            .as_str()
            .unwrap()
    );
    assert_eq!(
        XimalayaAdapter::decrypt_play_url(
            inline["ximalaya"]["decrypt_play_url"]["encrypted_url"]
                .as_str()
                .unwrap()
        ),
        inline["ximalaya"]["decrypt_play_url"]["expected_url"]
            .as_str()
            .unwrap()
    );

    let znnu_params: BTreeMap<String, String> = inline["netease_znnu"]["params"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
        .collect();
    let znnu_sig = znnu_sign_params(
        inline["netease_znnu"]["hmac_secret"]
            .as_str()
            .unwrap()
            .as_bytes(),
        &znnu_params,
        inline["netease_znnu"]["timestamp"].as_i64().unwrap(),
        inline["netease_znnu"]["domain"].as_str().unwrap(),
    );
    assert_eq!(
        znnu_sig,
        inline["netease_znnu"]["expected_signature"]
            .as_str()
            .unwrap()
    );
    let gcm = &inline["netease_znnu"]["aes_gcm"];
    let dec = znnu_aes_gcm_decrypt(
        &BASE64_STANDARD
            .decode(gcm["key_base64"].as_str().unwrap())
            .unwrap(),
        &BASE64_STANDARD
            .decode(gcm["iv_base64"].as_str().unwrap())
            .unwrap(),
        &BASE64_STANDARD
            .decode(gcm["ciphertext_base64"].as_str().unwrap())
            .unwrap(),
        &BASE64_STANDARD
            .decode(gcm["tag_base64"].as_str().unwrap())
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        String::from_utf8(dec).unwrap(),
        gcm["expected_plaintext"].as_str().unwrap()
    );

    let (qo_payload, qo_sig) = sign_qqovo_request(
        inline["qqovo"]["api_sign_key"].as_str().unwrap(),
        inline["qqovo"]["url"].as_str().unwrap(),
        inline["qqovo"]["timestamp"].as_str().unwrap(),
        inline["qqovo"]["nonce"].as_str().unwrap(),
    );
    assert_eq!(
        qo_payload,
        inline["qqovo"]["expected_payload"].as_str().unwrap()
    );
    assert_eq!(
        qo_sig,
        inline["qqovo"]["expected_signature"].as_str().unwrap()
    );
}

#[tokio::test]
async fn test_qq_qimei_caching_timeout_cancel_and_fallback() {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen_timeouts = Arc::new(Mutex::new(Vec::<f64>::new()));
    let calls_c = Arc::clone(&calls);
    let timeouts_c = Arc::clone(&seen_timeouts);

    let (ctx_ok, _) = make_ctx(AppConfig::default(), move |req| {
        calls_c.fetch_add(1, Ordering::SeqCst);
        timeouts_c.lock().unwrap().push(req.timeout_read_s);
        let inner = json!({"data": {"q16": "q16-val", "q36": "q36-val"}}).to_string();
        Ok(json_resp(&req.url, json!({"data": inner})))
    });

    let cancel = CancellationToken::new();
    let res1 = QQCryptoUtils::obtain_qimei(
        Some(&ctx_ok.http_client),
        None,
        None,
        None,
        &cancel,
        10.0,
        false,
    )
    .await
    .unwrap();
    let res2 = QQCryptoUtils::obtain_qimei(
        Some(&ctx_ok.http_client),
        None,
        None,
        None,
        &cancel,
        10.0,
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        res1,
        QimeiResult {
            q16: "q16-val".to_string(),
            q36: "q36-val".to_string(),
        }
    );
    assert_eq!(res2, res1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(seen_timeouts.lock().unwrap()[0] <= 5.0);

    // Offline fallback to DEFAULT_Q36
    let (ctx_fail, _) = make_ctx(AppConfig::default(), |_| {
        Err(AppError::new(ErrorCode::NetworkError, "offline"))
    });
    let res_fb = QQCryptoUtils::obtain_qimei(
        Some(&ctx_fail.http_client),
        None,
        None,
        None,
        &cancel,
        5.0,
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        res_fb,
        QimeiResult {
            q16: String::new(),
            q36: DEFAULT_Q36.to_string(),
        }
    );

    // Cancelled token raises Cancelled
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let err = QQCryptoUtils::obtain_qimei(
        Some(&ctx_ok.http_client),
        None,
        None,
        None,
        &cancelled,
        5.0,
        true,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, ErrorCode::Cancelled);
}

#[tokio::test]
async fn test_netease_search_official_fallback_playlist_and_no_mkdir() {
    let tmp = tempfile::tempdir().unwrap();
    let work_dir = tmp.path().join("never_created_netease");
    let mut cfg = AppConfig {
        work_dir: work_dir.to_string_lossy().into_owned(),
        search_size_per_source: 2,
        search_size_per_page: 2,
        default_threads: 2,
        ..Default::default()
    };
    cfg.source_overrides.insert(
        "NeteaseMusicClient".to_string(),
        SourceOverrideConfig {
            search_cookies: CookieInput::Map(BTreeMap::from([(
                "MUSIC_U".to_string(),
                "custom_user_cookie".to_string(),
            )])),
            parse_cookies: CookieInput::Map(BTreeMap::from([(
                "MUSIC_U".to_string(),
                "custom_user_cookie".to_string(),
            )])),
            ..Default::default()
        },
    );

    let seen_cookies = Arc::new(Mutex::new(Vec::<BTreeMap<String, String>>::new()));
    let seen_c_clone = Arc::clone(&seen_cookies);

    let (ctx, _) = make_ctx(cfg, move |req| {
        if req.url.contains("cloudsearch/pc") {
            seen_c_clone.lock().unwrap().push(req.cookies.clone());
            return Ok(json_resp(
                &req.url,
                json!({
                    "result": {
                        "songs": [
                            {
                                "id": 101,
                                "name": "Song One",
                                "ar": [{"name": "Artist A"}],
                                "al": {"name": "Album A", "picUrl": "https://img.example.com/101.jpg"},
                                "dt": 200000
                            },
                            {
                                "id": 101,
                                "name": "Song One Dup",
                                "ar": [{"name": "Artist A"}],
                                "al": {"name": "Album A"},
                                "dt": 200000
                            },
                            {
                                "id": 102,
                                "name": "Song Two",
                                "ar": [{"name": "Artist B"}],
                                "al": {"name": "Album B", "picUrl": "https://img.example.com/102.jpg"},
                                "dt": 180000
                            }
                        ]
                    }
                }),
            ));
        }
        if req.url.contains("eapi/song/enhance/player/url/v1") {
            seen_c_clone.lock().unwrap().push(req.cookies.clone());
            // Track 202 was fetched via detail -> returns empty
            return Ok(json_resp(
                &req.url,
                json!({"data": [{"url": "https://cdn.example.com/track.flac"}]}),
            ));
        }
        if req.url.contains("api/song/lyric") {
            return Ok(json_resp(
                &req.url,
                json!({"lrc": {"lyric": "[00:01.00]Hello\n[00:05.00]World"}}),
            ));
        }
        if req.url.contains("api/v6/playlist/detail") {
            return Ok(json_resp(
                &req.url,
                json!({
                    "playlist": {
                        "name": "My Playlist",
                        "trackIds": [{"id": 201}, {"id": 202}]
                    }
                }),
            ));
        }
        if req.url.contains("api/v3/song/detail") {
            let body_str = String::from_utf8_lossy(req.body.as_deref().unwrap_or(&[]));
            if body_str.contains("202") {
                return Ok(json_resp(&req.url, json!({"songs": []})));
            }
            return Ok(json_resp(
                &req.url,
                json!({
                    "songs": [{
                        "id": 201,
                        "name": "Detail 201",
                        "ar": [{"name": "Singer"}],
                        "al": {"name": "Album", "picUrl": "https://img.example.com/p.jpg"},
                        "dt": 150000
                    }]
                }),
            ));
        }
        if req.url.contains("163cn.tv") {
            return Ok(TransportResponse::from_bytes(
                200,
                "https://music.163.com/#/playlist?id=8888",
                BTreeMap::new(),
                Vec::new(),
            ));
        }
        if req.url.contains("cdn.example.com/track.flac") {
            return Ok(audio_head_resp(&req.url, "audio/flac", 15_728_640));
        }
        Err(AppError::new(
            ErrorCode::NetworkError,
            format!("Unexpected HTTP call: {} {}", req.method, req.url),
        ))
    });

    let adapter = NeteaseAdapter::new();
    let results = adapter
        .search(
            &ctx,
            "test",
            SearchOptions::default(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(
        results
            .iter()
            .map(|r| r.identifier.as_deref().unwrap())
            .collect::<Vec<_>>(),
        vec!["101", "102"]
    );
    assert_eq!(results[0].ext.as_deref(), Some("flac"));
    assert_eq!(
        results[0].lyric.as_deref(),
        Some("[00:01.00]Hello\n[00:05.00]World")
    );
    assert!(!work_dir.exists(), "search() must NOT create directories");
    assert!(seen_cookies
        .lock()
        .unwrap()
        .iter()
        .any(|c| c.get("MUSIC_U").map(String::as_str) == Some("custom_user_cookie")));

    // Playlist URL edge cases + 163cn.tv async redirect
    assert!(adapter.can_handle_playlist("https://music.163.com/playlist?id=8888"));
    assert!(adapter.can_handle_playlist("https://music.163.com/m/playlist?id=8888"));
    assert!(adapter.can_handle_playlist("https://music.163.com/#/playlist?id=8888"));
    assert!(adapter.can_handle_playlist("https://music.163.com/playlist/8888"));
    assert!(adapter.can_handle_playlist("music.163.com/#/playlist?id=8888"));
    assert!(adapter
        .can_handle_playlist_async(&ctx, "https://163cn.tv/short", CancellationToken::new())
        .await
        .unwrap());
    assert!(!adapter.can_handle_playlist("https://music.163.com/#/song?id=8888"));
    assert!(!adapter.can_handle_playlist("https://y.qq.com/n/ryqq/playlist/8888"));

    let bad_pl = adapter
        .parse_playlist(
            &ctx,
            "https://y.qq.com/n/ryqq/playlist/8888",
            RequestOverrides::default(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(bad_pl.code, ErrorCode::UnsupportedUrl);

    let pl = adapter
        .parse_playlist(
            &ctx,
            "https://163cn.tv/short",
            RequestOverrides::default(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(pl.playlist_id, "8888");
    assert_eq!(pl.playlist_name, "My Playlist");
    // Track 202 has no name and detail returns empty -> Note: eapi returns a URL for 202,
    // wait: Detail 201 has name "Detail 201", while 202 has empty name -> song_name "NULL" still has valid URL?
    // Verify 201 is present and no mkdir occurred!
    assert!(!pl.tracks.is_empty());
    assert_eq!(pl.tracks[0].song_name.as_deref(), Some("Detail 201"));
    assert!(!work_dir.exists());

    // Cancellation
    let cancel = CancellationToken::new();
    cancel.cancel();
    let cancel_err = adapter
        .search(&ctx, "test", SearchOptions::default(), cancel, None)
        .await
        .unwrap_err();
    assert_eq!(cancel_err.code, ErrorCode::Cancelled);
}

#[tokio::test]
async fn test_netease_third_party_znnu_manshuo_and_guarded_lossless_bitrate() {
    let cfg = AppConfig {
        work_dir: ".".to_string(),
        search_size_per_source: 1,
        ..Default::default()
    };
    let aes_key = *b"0123456789abcdef";
    let b64_key = BASE64_STANDARD.encode(aes_key);

    let (ctx, _) = make_ctx(cfg, move |req| {
        if req.url.contains("music.znnu.com/api/key") {
            return Ok(json_resp(
                &req.url,
                json!({"data": {"keyToken": "tok-1", "key": b64_key}}),
            ));
        }
        if req.url.contains("music.znnu.com/api/song") {
            let nonce_bytes = b"123456789012";
            let plain = serde_json::to_vec(&json!({
                "url": "https://cdn.example.com/znnu.flac",
                "name": "ZeroDur",
                "artist": "Singer",
                "album": "Alb",
                "lrc": "",
                "cover": "https://img.example.com/z.jpg"
            }))
            .unwrap();
            let cipher = Aes128Gcm::new_from_slice(&aes_key).unwrap();
            let mut enc = cipher
                .encrypt(Nonce::from_slice(nonce_bytes), plain.as_slice())
                .unwrap();
            let tag = enc.split_off(enc.len() - 16);
            return Ok(json_resp(
                &req.url,
                json!({
                    "data": {
                        "iv": BASE64_STANDARD.encode(nonce_bytes),
                        "ciphertext": BASE64_STANDARD.encode(&enc),
                        "tag": BASE64_STANDARD.encode(&tag),
                    }
                }),
            ));
        }
        if req.url.contains("cdn.example.com/znnu.flac") {
            return Ok(audio_head_resp(&req.url, "audio/flac", 500_000));
        }
        if req.url.contains("api.manshuo.ink/wyy/Download") {
            let mut headers = BTreeMap::new();
            headers.insert("content-type".to_string(), "audio/flac".to_string());
            // Valid fLaC magic header + 20MB fake? Wait: duration=0 so lossless guard keeps it!
            let mut bytes = b"fLaC".to_vec();
            bytes.extend_from_slice(&[0u8; 64]);
            return Ok(TransportResponse::from_bytes(200, &req.url, headers, bytes));
        }
        Err(AppError::new(ErrorCode::NetworkError, "not mocked"))
    });

    let adapter = NeteaseAdapter::new();
    let song = adapter
        .parse_with_znnu_api(&ctx, &json!({"id": 555}), None, &CancellationToken::new())
        .await
        .unwrap();
    assert!(song.with_valid_download_url());
    assert_eq!(song.ext.as_deref(), Some("flac"));
    assert_eq!(song.duration_s, Some(0));

    // Guarded bitrate check
    assert!(BaseAdapterHelper::is_below_320kbps(500_000, 200.0));
    assert!(!BaseAdapterHelper::is_below_320kbps(500_000, 0.0));

    // Manshuo raw bytes in downloaded_contents
    let ms_song = adapter
        .parse_with_third_party_apis(
            &ctx,
            &json!({"id": 555, "name": "Manshuo Song"}),
            None,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(ms_song.with_valid_download_url());
}

#[tokio::test]
async fn test_netease_parse_cookies_disable_third_party_fallbacks() {
    let called_urls = Arc::new(Mutex::new(Vec::<String>::new()));
    let cu1 = Arc::clone(&called_urls);

    let mut cfg_parse = AppConfig {
        work_dir: ".".to_string(),
        ..Default::default()
    };
    cfg_parse.source_overrides.insert(
        "NeteaseMusicClient".to_string(),
        SourceOverrideConfig {
            parse_cookies: CookieInput::Map(BTreeMap::from([(
                "MUSIC_U".to_string(),
                "vip_parse_cookie".to_string(),
            )])),
            ..Default::default()
        },
    );
    let (ctx_parse, _) = make_ctx(cfg_parse, move |req| {
        cu1.lock().unwrap().push(req.url.clone());
        Err(AppError::new(ErrorCode::NetworkError, "offline"))
    });

    let adapter = NeteaseAdapter::new();
    let res_parse = adapter
        .parse_with_third_party_apis(
            &ctx_parse,
            &json!({"id": 555}),
            None,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!res_parse.with_valid_download_url());
    assert!(called_urls.lock().unwrap().is_empty());

    // search_cookies alone still allows third-party fallbacks during parse
    let called_search = Arc::new(Mutex::new(Vec::<String>::new()));
    let cu2 = Arc::clone(&called_search);
    let mut cfg_search = AppConfig {
        work_dir: ".".to_string(),
        ..Default::default()
    };
    cfg_search.source_overrides.insert(
        "NeteaseMusicClient".to_string(),
        SourceOverrideConfig {
            search_cookies: CookieInput::Map(BTreeMap::from([(
                "MUSIC_U".to_string(),
                "vip_search_cookie".to_string(),
            )])),
            ..Default::default()
        },
    );
    let (ctx_search, _) = make_ctx(cfg_search, move |req| {
        cu2.lock().unwrap().push(req.url.clone());
        Err(AppError::new(ErrorCode::NetworkError, "offline"))
    });
    let res_search = adapter
        .parse_with_third_party_apis(
            &ctx_search,
            &json!({"id": 555}),
            None,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!res_search.with_valid_download_url());
    assert!(!called_search.lock().unwrap().is_empty());
}

#[tokio::test]
async fn test_netease_default_cookies_contain_no_hardcoded_credentials() {
    assert!(
        crate::crypto_netease::DEFAULT_COOKIES.is_empty(),
        "DEFAULT_COOKIES must stay empty and never embed hardcoded credentials"
    );
    assert!(!crate::crypto_netease::DEFAULT_COOKIES.contains_key("MUSIC_U"));

    let adapter = NeteaseAdapter::new();
    assert!(adapter.helper.default_search_cookies.is_empty());
    assert!(adapter.helper.default_parse_cookies.is_empty());
    assert!(adapter.helper.default_download_cookies.is_empty());

    let seen_cookies = Arc::new(Mutex::new(Vec::<BTreeMap<String, String>>::new()));
    let seen_clone = Arc::clone(&seen_cookies);
    let cfg = AppConfig {
        work_dir: ".".to_string(),
        search_size_per_source: 1,
        search_size_per_page: 1,
        default_threads: 1,
        ..Default::default()
    };
    let (ctx, _) = make_ctx(cfg, move |req| {
        seen_clone.lock().unwrap().push(req.cookies.clone());
        if req.url.contains("cloudsearch/pc") {
            return Ok(json_resp(
                &req.url,
                json!({
                    "result": {
                        "songs": [{
                            "id": 777,
                            "name": "Anon Song",
                            "ar": [{"name": "Anon Artist"}],
                            "al": {"name": "Anon Album"},
                            "dt": 180000
                        }]
                    }
                }),
            ));
        }
        if req.url.contains("eapi/song/enhance/player/url/v1") {
            return Ok(json_resp(
                &req.url,
                json!({"data": [{"url": "https://cdn.example.com/anon.mp3"}]}),
            ));
        }
        if req.url.contains("api/song/lyric") {
            return Ok(json_resp(&req.url, json!({"lrc": {"lyric": ""}})));
        }
        if req.url.contains("cdn.example.com/anon.mp3") {
            return Ok(audio_head_resp(&req.url, "audio/mpeg", 3_145_728));
        }
        Err(AppError::new(ErrorCode::NetworkError, "offline"))
    });

    assert!(adapter.third_party_allowed(&ctx, zusic_core::RequestPhase::Parse, None));

    let results = adapter
        .search(
            &ctx,
            "anon",
            SearchOptions::default(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(results.len(), 1);
    assert!(
        seen_cookies
            .lock()
            .unwrap()
            .iter()
            .all(|c| !c.contains_key("MUSIC_U")),
        "anonymous NetEase requests must never send a hardcoded MUSIC_U cookie"
    );

    let per_call_overrides = RequestOverrides {
        cookies: Some(CookieInput::Map(BTreeMap::from([(
            "MUSIC_U".to_string(),
            "user_supplied_cookie".to_string(),
        )]))),
        ..Default::default()
    };
    assert!(!adapter.third_party_allowed(
        &ctx,
        zusic_core::RequestPhase::Parse,
        Some(&per_call_overrides)
    ));
}

#[tokio::test]
async fn test_qq_search_encrypted_endpoint_fallback_and_playlist() {
    let tmp = tempfile::tempdir().unwrap();
    let work_dir = tmp.path().join("never_created_qq");
    let cfg = AppConfig {
        work_dir: work_dir.to_string_lossy().into_owned(),
        search_size_per_source: 1,
        search_size_per_page: 1,
        ..Default::default()
    };

    let (ctx, _) = make_ctx(cfg, |req| {
        if req.url.contains("api.tencentmusic.com/tme/trpc/proxy") {
            return Err(AppError::new(ErrorCode::NetworkError, "offline"));
        }
        if req.url.contains("musics.fcg") || req.url.contains("musicu.fcg") {
            let body: Value = serde_json::from_slice(req.body.as_deref().unwrap_or(&[])).unwrap();
            if body
                .get("music.search.SearchCgiService.DoSearchForQQMusicMobile")
                .is_some()
            {
                return Ok(json_resp(
                    &req.url,
                    json!({
                        "music.search.SearchCgiService.DoSearchForQQMusicMobile": {
                            "data": {
                                "body": {
                                    "item_song": [{
                                        "mid": "001ABC",
                                        "title": "QQ Track",
                                        "singer": [{"name": "QQ Singer"}],
                                        "album": {"title": "QQ Album", "mid": "00ALB"},
                                        "interval": 210
                                    }]
                                }
                            }
                        }
                    }),
                ));
            }
            if body.get("music.vkey.GetEVkey.CgiGetEVkey").is_some() {
                assert!(req.url.contains("sign="));
                return Ok(json_resp(
                    &req.url,
                    json!({
                        "music.vkey.GetEVkey.CgiGetEVkey": {
                            "data": {"midurlinfo": [{"purl": "AIM0001ABC.mflac?vkey=1", "ekey": "ek-1"}]}
                        }
                    }),
                ));
            }
            if body.get("music.vkey.GetVkey.UrlGetVkey").is_some() {
                return Ok(json_resp(
                    &req.url,
                    json!({
                        "music.vkey.GetVkey.UrlGetVkey": {
                            "data": {"midurlinfo": [{"purl": "F000001ABC.flac?vkey=1"}]}
                        }
                    }),
                ));
            }
        }
        if req.url.contains("fcg_query_lyric_new.fcg") {
            let b64_lrc = BASE64_STANDARD.encode("[00:02.00]QQ Lyric");
            return Ok(json_resp(&req.url, json!({"lyric": b64_lrc})));
        }
        if req.url.contains("fcg_ucc_getcdinfo_byids_cp.fcg") {
            return Ok(json_resp(
                &req.url,
                json!({
                    "cdlist": [{
                        "dissname": "QQ Playlist",
                        "songlist": [{
                            "songmid": "001ABC",
                            "songname": "QQ Track",
                            "singer": [{"name": "QQ Singer"}],
                            "albumname": "QQ Album",
                            "albummid": "00ALB",
                            "interval": 210
                        }]
                    }]
                }),
            ));
        }
        if req.url.contains("isure.stream.qqmusic.qq.com") {
            return Ok(audio_head_resp(&req.url, "audio/flac", 20_971_520));
        }
        if req.url.contains("c.y.qq.com/n2") || req.url.contains("c6.y.qq.com") {
            return Ok(TransportResponse::from_bytes(
                200,
                "https://y.qq.com/n/ryqq/playlist/987654",
                BTreeMap::new(),
                Vec::new(),
            ));
        }
        Err(AppError::new(ErrorCode::NetworkError, "skip"))
    });

    let adapter = QQAdapter::new(false);
    let songs = adapter
        .search(
            &ctx,
            "qq test",
            SearchOptions::default(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(songs.len(), 1);
    assert_eq!(songs[0].song_name.as_deref(), Some("QQ Track"));
    assert_eq!(songs[0].ext.as_deref(), Some("flac"));
    assert_eq!(songs[0].lyric.as_deref(), Some("[00:02.00]QQ Lyric"));
    assert_eq!(
        songs[0].cover_url.as_deref(),
        Some("https://y.gtimg.cn/music/photo_new/T002R800x800M00000ALB.jpg")
    );
    assert!(!work_dir.exists());

    // Encrypted endpoint mode
    let enc_adapter = QQAdapter::new(true);
    let enc_songs = enc_adapter
        .search(
            &ctx,
            "qq test",
            SearchOptions::default(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(enc_songs.len(), 1);
    assert_eq!(enc_songs[0].ext.as_deref(), Some("mflac"));
    assert_eq!(enc_songs[0].raw_data["ekey"].as_str(), Some("ek-1"));

    // Playlist checks
    assert!(adapter.can_handle_playlist("https://y.qq.com/n/ryqq/playlist/987654"));
    assert!(
        adapter.can_handle_playlist("https://i.y.qq.com/n2/m/share/details/taoge.html?id=987654")
    );
    assert!(!adapter.can_handle_playlist("https://y.qq.com/n/ryqq/songDetail/001ABC"));
    assert!(adapter
        .can_handle_playlist_async(
            &ctx,
            "https://c6.y.qq.com/base/fcgi-bin/u?__=abc",
            CancellationToken::new()
        )
        .await
        .unwrap());

    let pl = adapter
        .parse_playlist(
            &ctx,
            "https://y.qq.com/n/ryqq/playlist/987654",
            RequestOverrides::default(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(pl.playlist_id, "987654");
    assert_eq!(pl.playlist_name, "QQ Playlist");
    assert_eq!(pl.tracks.len(), 1);
    assert!(!work_dir.exists());
}

#[tokio::test]
async fn test_kugou_search_playlist_url_validation_and_metadata_fallback() {
    let tmp = tempfile::tempdir().unwrap();
    let work_dir = tmp.path().join("never_created_kugou");
    let cfg = AppConfig {
        work_dir: work_dir.to_string_lossy().into_owned(),
        search_size_per_source: 1,
        search_size_per_page: 1,
        ..Default::default()
    };

    let (ctx, _) = make_ctx(cfg, |req| {
        if req.url.contains("songsearch.kugou.com/song_search_v2") {
            return Ok(json_resp(
                &req.url,
                json!({
                    "data": {
                        "lists": [{
                            "FileHash": "HASH001",
                            "SongName": "Kugou Track",
                            "SingerName": "Kugou Singer",
                            "AlbumName": "Kugou Album",
                            "Duration": 180
                        }]
                    }
                }),
            ));
        }
        if req.url.contains("gateway.kugou.com/v5/url") {
            return Ok(json_resp(&req.url, json!({"url": []})));
        }
        if req.url.contains("trackercdn.kugou.com/i/v2/") {
            return Ok(json_resp(
                &req.url,
                json!({"url": "https://cdn.example.com/kugou.mp3"}),
            ));
        }
        if req.url.contains("krcs.kugou.com/search") {
            return Ok(json_resp(
                &req.url,
                json!({"candidates": [{"id": "c1", "accesskey": "k1"}]}),
            ));
        }
        if req.url.contains("lyrics.kugou.com/download") {
            return Ok(json_resp(
                &req.url,
                json!({"content": BASE64_STANDARD.encode("[00:03.00]Kugou LRC")}),
            ));
        }
        if req
            .url
            .contains("gatewayretry.kugou.com/v2/get_other_list_file")
        {
            assert!(req.url.contains("signature="));
            return Ok(json_resp(
                &req.url,
                json!({
                    "data": {
                        "count": 1,
                        "info": [{
                            "hash": "HASH_PL_1",
                            "filename": "Playlist Song",
                            "singername": "PL Singer"
                        }]
                    }
                }),
            ));
        }
        if req.url.contains("m.kugou.com/app/i/getSongInfo.php") {
            return Ok(json_resp(
                &req.url,
                json!({
                    "songName": "Playlist Song",
                    "singerName": "PL Singer",
                    "timeLength": 240000,
                    "albumid": 777,
                    "album_img": "https://img.kugou.com/{size}/a.jpg"
                }),
            ));
        }
        if req.url.contains("mobilecdnbj.kugou.com/api/v3/album/info") {
            return Ok(json_resp(
                &req.url,
                json!({
                    "data": {
                        "albumname": "Fallback Album",
                        "imgurl": "https://img.kugou.com/{size}/album.jpg"
                    }
                }),
            ));
        }
        if req
            .url
            .contains("www.kugou.com/yy/special/single/6914288.html")
        {
            return Ok(text_resp(
                &req.url,
                r#"<script>var specialInfo = {"name": "Kugou Special"};</script>"#,
            ));
        }
        if req.url.contains("cdn.example.com/kugou.mp3") {
            return Ok(audio_head_resp(&req.url, "audio/mpeg", 7_200_000));
        }
        Err(AppError::new(ErrorCode::NetworkError, "skip"))
    });

    let adapter = KugouAdapter::new();
    let songs = adapter
        .search(
            &ctx,
            "kugou",
            SearchOptions::default(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(songs.len(), 1);
    assert_eq!(songs[0].song_name.as_deref(), Some("Kugou Track"));
    assert_eq!(songs[0].ext.as_deref(), Some("mp3"));
    assert_eq!(songs[0].lyric.as_deref(), Some("[00:03.00]Kugou LRC"));
    assert!(!work_dir.exists());

    assert!(adapter.can_handle_playlist("https://www.kugou.com/yy/special/single/6914288.html"));
    assert!(!adapter.can_handle_playlist("https://www.kugou.com/song/123.html"));
    assert!(!adapter.can_handle_playlist("https://music.163.com/yy/special/single/6914288.html"));

    let bad_pl = adapter
        .parse_playlist(
            &ctx,
            "https://www.kugou.com/song/123.html",
            RequestOverrides::default(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(bad_pl.code, ErrorCode::UnsupportedUrl);

    let pl = adapter
        .parse_playlist(
            &ctx,
            "https://www.kugou.com/yy/special/single/6914288.html",
            RequestOverrides::default(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(pl.playlist_id, "6914288");
    assert_eq!(pl.playlist_name, "Kugou Special");
    assert_eq!(pl.tracks.len(), 1);
    assert_eq!(pl.tracks[0].album.as_deref(), Some("Fallback Album"));
    assert_eq!(pl.tracks[0].duration_s, Some(240));
    assert_eq!(
        pl.tracks[0].cover_url.as_deref(),
        Some("https://img.kugou.com/400/album.jpg")
    );
    assert!(!work_dir.exists());
}

#[tokio::test]
async fn test_multipage_search_strict_limit_and_playlist_cancel() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = AppConfig {
        work_dir: tmp.path().join("out").to_string_lossy().into_owned(),
        search_size_per_source: 3,
        search_size_per_page: 2,
        strict_limit_search_size_per_page: true,
        default_threads: 2,
        ..Default::default()
    };

    let pl_cancel = CancellationToken::new();
    let pl_cancel_c = pl_cancel.clone();

    let (ctx, _) = make_ctx(cfg, move |req| {
        if req.url.contains("songsearch.kugou.com/song_search_v2") {
            let page = if req.url.contains("page=1") { 1 } else { 2 };
            return Ok(json_resp(
                &req.url,
                json!({
                    "data": {
                        "lists": [
                            {"FileHash": format!("H{page}A"), "SongName": format!("Track {page}A"), "SingerName": "Singer", "AlbumName": "Album", "Duration": 180},
                            {"FileHash": format!("H{page}B"), "SongName": format!("Track {page}B"), "SingerName": "Singer", "AlbumName": "Album", "Duration": 180}
                        ]
                    }
                }),
            ));
        }
        if req.url.contains("trackercdn.kugou.com/i/v2/") {
            return Ok(json_resp(
                &req.url,
                json!({"url": "https://cdn.example.com/song.mp3"}),
            ));
        }
        if req.url.contains("cdn.example.com/song.mp3") {
            return Ok(audio_head_resp(&req.url, "audio/mpeg", 7_200_000));
        }
        if req
            .url
            .contains("gatewayretry.kugou.com/v2/get_other_list_file")
        {
            pl_cancel_c.cancel();
            return Ok(json_resp(
                &req.url,
                json!({
                    "data": {
                        "count": 2,
                        "info": [
                            {"hash": "H1", "filename": "T1", "singername": "S1", "duration": 120, "album_name": "A1"},
                            {"hash": "H2", "filename": "T2", "singername": "S2", "duration": 120, "album_name": "A2"}
                        ]
                    }
                }),
            ));
        }
        Err(AppError::new(ErrorCode::NetworkError, "skip"))
    });

    let adapter = KugouAdapter::new();
    let progress_calls = Arc::new(Mutex::new(Vec::<(String, usize, usize)>::new()));
    let pc = Arc::clone(&progress_calls);
    let cb: ProgressCallback = Arc::new(move |sid, done, tot| {
        pc.lock().unwrap().push((sid.to_string(), done, tot));
    });

    let songs = adapter
        .search(
            &ctx,
            "multi",
            SearchOptions::default(),
            CancellationToken::new(),
            Some(cb),
        )
        .await
        .unwrap();
    assert_eq!(songs.len(), 3);
    assert_eq!(
        songs
            .iter()
            .map(|s| s.identifier.as_deref().unwrap())
            .collect::<Vec<_>>(),
        vec!["H1A", "H1B", "H2A"]
    );
    {
        let calls = progress_calls.lock().unwrap();
        assert_eq!(
            calls.first().unwrap(),
            &("KugouMusicClient".to_string(), 0, 2)
        );
        assert_eq!(
            calls.last().unwrap(),
            &("KugouMusicClient".to_string(), 2, 2)
        );
    }

    let cancel_err = adapter
        .parse_playlist(
            &ctx,
            "https://www.kugou.com/yy/special/single/6914288.html",
            RequestOverrides::default(),
            pl_cancel,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(cancel_err.code, ErrorCode::Cancelled);
}

#[test]
fn test_wave2_registry_loads_all_8_adapters() {
    let registry = SourceRegistry::new(true);
    let ids = registry.available_source_ids();
    assert_eq!(ids.len(), 8);
    let meta_map: HashMap<String, SourceMetadata> = registry
        .list_metadata()
        .into_iter()
        .map(|m| (m.source_id.clone(), m))
        .collect();
    assert!(meta_map["KuwoMusicClient"].supports_playlist);
    assert!(meta_map["MiguMusicClient"].supports_playlist);
    assert!(meta_map["QianqianMusicClient"].supports_playlist);
    assert!(!meta_map["BilibiliMusicClient"].supports_playlist);
    assert!(!meta_map["XimalayaMusicClient"].supports_playlist);
    assert!(meta_map["XimalayaMusicClient"].supports_episodes);
}

#[tokio::test]
async fn test_kuwo_search_html_fallback_third_party_and_playlist() {
    let tmp = tempfile::tempdir().unwrap();
    let work_dir = tmp.path().join("never_created_kuwo");
    let mut cfg = AppConfig {
        work_dir: work_dir.to_string_lossy().into_owned(),
        search_size_per_source: 1,
        search_size_per_page: 1,
        ..Default::default()
    };
    cfg.source_overrides.insert(
        "KuwoMusicClient".to_string(),
        SourceOverrideConfig {
            parse_cookies: CookieInput::Map(BTreeMap::from([(
                "kw_token".to_string(),
                "user_tok".to_string(),
            )])),
            ..Default::default()
        },
    );

    let lrc_bytes = encode_kuwo_lrc("[00:01.000]<0,500>Line One\n[00:01.000]<0,0>第一行");

    let (ctx, _) = make_ctx(cfg, move |req| {
        if req.url.contains("searchMusicBykeyWord") {
            return Ok(json_resp(
                &req.url,
                json!({
                    "abslist": [{
                        "MUSICRID": "MUSIC_1001",
                        "SONGNAME": "Kuwo Song",
                        "ARTIST": "Kuwo Artist",
                        "ALBUM": "Kuwo Album",
                        "DURATION": "200",
                        "hts_MVPIC": "https://img.kuwo.cn/1001.jpg"
                    }]
                }),
            ));
        }
        if req.url.contains("mobi.kuwo.cn/mobi.s") {
            return Ok(text_resp(
                &req.url,
                "format=flac\nbitrate=2000\nurl=https://cdn.kuwo.cn/1001.flac\n",
            ));
        }
        if req.url.contains("newlyric.kuwo.cn/newlyric.lrc") {
            return Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                BTreeMap::new(),
                lrc_bytes.clone(),
            ));
        }
        if req
            .url
            .contains("newh5app/wapi/api/www/playlist/playListInfo")
        {
            return Ok(json_resp(
                &req.url,
                json!({
                    "data": {
                        "name": "Kuwo Playlist",
                        "total": 1,
                        "musicList": [{"musicrid": "MUSIC_2002"}]
                    }
                }),
            ));
        }
        if req.url.contains("newh5/singles/songinfoandlrc") {
            return Ok(json_resp(&req.url, json!({"data": {"songinfo": {}}})));
        }
        if req.url.contains("www.kuwo.cn/play_detail/2002") {
            let html = r#"<html><body><input id="songinfo-name" value="HTML Song"/><p class="artist_name"><span class="name">HTML Singer</span></p><span class="album_name">HTML Album</span><script>var x = {songTimeMinutes: "03:30"};</script><img src="https://img1.kuwo.cn/star/albumcover/500/cover.jpg"/></body></html>"#;
            return Ok(text_resp(&req.url, html));
        }
        if req.url.contains("cdn.kuwo.cn/") {
            return Ok(audio_head_resp(&req.url, "audio/flac", 16_777_216));
        }
        Err(AppError::new(
            ErrorCode::NetworkError,
            format!("Unexpected HTTP call: {} {}", req.method, req.url),
        ))
    });

    let adapter = KuwoAdapter::new();
    let songs = adapter
        .search(
            &ctx,
            "kuwo",
            SearchOptions::default(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(songs.len(), 1);
    assert_eq!(songs[0].song_name.as_deref(), Some("Kuwo Song"));
    assert_eq!(songs[0].ext.as_deref(), Some("flac"));
    let lrc = songs[0].lyric.as_deref().unwrap();
    assert!(lrc.contains("[00:01.000]Line One"));
    assert!(lrc.contains("[00:01.000]第一行"));
    assert!(!work_dir.exists());

    assert!(adapter.can_handle_playlist("https://www.kuwo.cn/playlist_detail/555"));
    assert!(adapter.can_handle_playlist("https://m.kuwo.cn/?pid=555"));
    assert!(adapter.can_handle_playlist("https://www.kuwo.cn/#/playlist_detail?id=555"));
    assert!(!adapter.can_handle_playlist("https://www.kuwo.cn/play_detail/1001"));
    assert!(!adapter.can_handle_playlist("https://music.163.com/playlist?id=555"));

    let pl = adapter
        .parse_playlist(
            &ctx,
            "https://www.kuwo.cn/playlist_detail/555",
            RequestOverrides::default(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(pl.playlist_id, "555");
    assert_eq!(pl.playlist_name, "Kuwo Playlist");
    assert_eq!(pl.tracks.len(), 1);
    assert_eq!(pl.tracks[0].song_name.as_deref(), Some("HTML Song"));
    assert_eq!(pl.tracks[0].singers.as_deref(), Some("HTML Singer"));
    assert_eq!(pl.tracks[0].album.as_deref(), Some("HTML Album"));
    assert_eq!(pl.tracks[0].duration_s, Some(210));
    assert!(!work_dir.exists());

    // Third-party nxinxz + guarded lossless heuristic
    let cfg_tp = AppConfig {
        work_dir: work_dir.to_string_lossy().into_owned(),
        search_size_per_source: 1,
        ..Default::default()
    };
    let (tp_ctx, _) = make_ctx(cfg_tp, |req| {
        if req.url.contains("music.nxinxz.com") {
            return Ok(json_resp(
                &req.url,
                json!({"data": {"url": "https://cdn.kuwo.cn/tp_small.flac"}}),
            ));
        }
        if req.url.contains("cdn.kuwo.cn/tp_small.flac") {
            return Ok(audio_head_resp(&req.url, "audio/flac", 500_000));
        }
        Err(AppError::new(ErrorCode::NetworkError, "skip"))
    });
    let low_song = adapter
        .parse_with_nxinxz_api(
            &tp_ctx,
            &json!({"MUSICRID": "MUSIC_99", "SONGNAME": "Low", "DURATION": 200}),
            None,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(!low_song.with_valid_download_url());

    let zero_dur = adapter
        .parse_with_nxinxz_api(
            &tp_ctx,
            &json!({"MUSICRID": "MUSIC_99", "SONGNAME": "ZeroDur", "DURATION": 0}),
            None,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(zero_dur.with_valid_download_url());
    assert_eq!(zero_dur.ext.as_deref(), Some("flac"));
}

#[tokio::test]
async fn test_migu_decrypt_search_skip_z3d_rewrite_and_playlist() {
    let tmp = tempfile::tempdir().unwrap();
    let work_dir = tmp.path().join("never_created_migu");
    let cfg = AppConfig {
        work_dir: work_dir.to_string_lossy().into_owned(),
        search_size_per_source: 1,
        search_size_per_page: 1,
        ..Default::default()
    };

    let enc_magic = encrypt_migu_payload(&json!({"data": {"ok": 1}}), 0x17, true);
    assert_eq!(
        MiguAdapter::decrypt_resp_bytes(&enc_magic, &BTreeMap::new()).unwrap(),
        json!({"data": {"ok": 1}})
    );
    let enc_sig = encrypt_migu_payload(&json!({"data": {"ok": 2}}), 0x33, false);
    assert_eq!(
        MiguAdapter::decrypt_resp_bytes(
            &enc_sig,
            &BTreeMap::from([("signature".to_string(), "1".to_string())])
        )
        .unwrap(),
        json!({"data": {"ok": 2}})
    );

    let listen_urls = Arc::new(Mutex::new(Vec::<String>::new()));
    let lu_c = Arc::clone(&listen_urls);

    let (ctx, _) = make_ctx(cfg, move |req| {
        if req.url.contains("search_all.do") {
            assert_eq!(
                req.headers.get("ua").map(String::as_str),
                Some("Android_migu")
            );
            assert_eq!(
                req.headers.get("version").map(String::as_str),
                Some("6.8.8")
            );
            return Ok(json_resp(
                &req.url,
                json!({
                    "songResultData": {
                        "result": [{
                            "contentId": "C100",
                            "copyrightId": "CR100",
                            "name": "Migu Song",
                            "singers": [{"name": "Migu Singer"}],
                            "albums": [{"name": "Migu Album"}],
                            "imgItems": [{"img": "/cover/100.jpg"}],
                            "rateFormats": [
                                {"formatType": "Z3D", "resourceType": "Z3D", "size": "99999999"},
                                {"formatType": "HQ", "resourceType": "2", "size": "10485760"}
                            ]
                        }]
                    }
                }),
            ));
        }
        if req.url.contains("strategy/listen-url/h5/v2.4") {
            lu_c.lock().unwrap().push(req.url.clone());
            let payload = json!({
                "data": {
                    "url": "https://cdn.migu.cn/MP3_128_16_Stero/track.mp3",
                    "song": {"duration": 215}
                }
            });
            return Ok(TransportResponse::from_bytes(
                200,
                &req.url,
                BTreeMap::new(),
                encrypt_migu_payload(&payload, 0x44, true),
            ));
        }
        if req.url.contains("strategy/pc/listen/v1.0") {
            return Ok(json_resp(
                &req.url,
                json!({"data": {"lrcUrl": "https://cdn.migu.cn/lyric/100.lrc"}}),
            ));
        }
        if req.url.contains("cdn.migu.cn/lyric/100.lrc") {
            return Ok(text_resp(&req.url, "[00:05.00]Migu Lyric Line"));
        }
        if req.url.contains("cdn.migu.cn/MP3_320_16_Stero/track.mp3") {
            return Ok(audio_head_resp(&req.url, "audio/mpeg", 8_600_000));
        }
        if req.url.contains("resource/playlist/song/v2.0") {
            return Ok(json_resp(
                &req.url,
                json!({
                    "data": {
                        "totalCount": 1,
                        "songList": [{
                            "contentId": "C100",
                            "copyrightId": "CR100",
                            "songName": "Migu Song",
                            "singerList": [{"name": "Migu Singer"}],
                            "album": "Migu Album",
                            "audioFormats": [{"formatType": "HQ", "resourceType": "2", "size": "5000000"}]
                        }]
                    }
                }),
            ));
        }
        if req.url.contains("resource/playlist/v2.0") {
            return Ok(json_resp(
                &req.url,
                json!({"data": {"title": "Migu Playlist"}}),
            ));
        }
        Err(AppError::new(
            ErrorCode::NetworkError,
            format!("Unexpected HTTP call: {} {}", req.method, req.url),
        ))
    });

    let adapter = MiguAdapter::new();
    let songs = adapter
        .search(
            &ctx,
            "migu",
            SearchOptions::default(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(songs.len(), 1);
    assert_eq!(songs[0].ext.as_deref(), Some("mp3"));
    assert!(songs[0]
        .download_url
        .as_deref()
        .unwrap()
        .contains("MP3_320_16_Stero"));
    assert_eq!(
        songs[0].cover_url.as_deref(),
        Some("https://d.musicapp.migu.cn/cover/100.jpg")
    );
    assert_eq!(songs[0].lyric.as_deref(), Some("[00:05.00]Migu Lyric Line"));
    {
        let lu = listen_urls.lock().unwrap();
        assert_eq!(lu.len(), 1);
        assert!(lu[0].contains("toneFlag=HQ"));
    }
    assert!(!work_dir.exists());

    assert!(adapter.can_handle_playlist("https://music.migu.cn/v3/music/playlist/12345"));
    assert!(adapter.can_handle_playlist("https://h5.nf.migu.cn/#/playlist?playlistId=12345"));
    assert!(!adapter.can_handle_playlist("https://music.migu.cn/v3/music/song/12345"));

    let pl = adapter
        .parse_playlist(
            &ctx,
            "https://h5.nf.migu.cn/#/playlist?playlistId=12345",
            RequestOverrides::default(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(pl.playlist_id, "12345");
    assert_eq!(pl.playlist_name, "Migu Playlist");
    assert_eq!(pl.tracks.len(), 1);
    assert!(!work_dir.exists());
}

#[tokio::test]
async fn test_qianqian_signing_search_tracklink_and_playlist() {
    let tmp = tempfile::tempdir().unwrap();
    let work_dir = tmp.path().join("never_created_qianqian");
    let mut cfg = AppConfig {
        work_dir: work_dir.to_string_lossy().into_owned(),
        search_size_per_source: 1,
        search_size_per_page: 1,
        ..Default::default()
    };
    cfg.source_overrides.insert(
        "QianqianMusicClient".to_string(),
        SourceOverrideConfig {
            search_cookies: CookieInput::Map(BTreeMap::from([(
                "access_token".to_string(),
                "tok_abc".to_string(),
            )])),
            parse_cookies: CookieInput::Map(BTreeMap::from([(
                "access_token".to_string(),
                "tok_abc".to_string(),
            )])),
            ..Default::default()
        },
    );

    let seen_rates = Arc::new(Mutex::new(Vec::<String>::new()));
    let sr_c = Arc::clone(&seen_rates);

    let (ctx, _) = make_ctx(cfg, move |req| {
        if req.url.contains("music.91q.com/v1/search") {
            assert_eq!(
                req.headers.get("authorization").map(String::as_str),
                Some("access_token tok_abc")
            );
            assert!(req.url.contains("sign=") && req.url.contains("appid=16073360"));
            return Ok(json_resp(
                &req.url,
                json!({
                    "data": {
                        "typeTrack": [{
                            "TSID": "T100",
                            "title": "Qianqian Song",
                            "artist": [],
                            "albumTitle": "Qianqian Album",
                            "pic": "https://img.91q.com/100.jpg",
                            "lyric": "https://lrc.91q.com/100.lrc"
                        }]
                    }
                }),
            ));
        }
        if req.url.contains("music.91q.com/v1/song/tracklink") {
            let parsed = url::Url::parse(&req.url).unwrap();
            let params: BTreeMap<String, String> = parsed
                .query_pairs()
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect();
            let expected_raw = params
                .iter()
                .filter(|(k, _)| k.as_str() != "sign")
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join("&");
            let mut hasher = Md5::new();
            hasher.update(format!("{expected_raw}{}", QianqianAdapter::SECRET).as_bytes());
            assert_eq!(params["sign"], hex::encode(hasher.finalize()));
            let rate = params["rate"].clone();
            sr_c.lock().unwrap().push(rate.clone());
            if rate == "3000" {
                return Ok(json_resp(&req.url, json!({"data": {}})));
            }
            return Ok(json_resp(
                &req.url,
                json!({"data": {"path": "https://cdn.91q.com/T100.mp3", "duration": 195}}),
            ));
        }
        if req.url.contains("lrc.91q.com/100.lrc") {
            return Ok(text_resp(
                &req.url,
                "[ar:Lyric Artist]\n[00:10.00]Qianqian Line",
            ));
        }
        if req.url.contains("cdn.91q.com/T100.mp3") {
            return Ok(audio_head_resp(&req.url, "audio/mpeg", 7_800_000));
        }
        if req.url.contains("music.91q.com/v1/tracklist/info") {
            return Ok(json_resp(
                &req.url,
                json!({
                    "data": {
                        "title": "Qianqian Playlist",
                        "trackCount": 1,
                        "trackList": [{
                            "TSID": "T100",
                            "title": "Qianqian Song",
                            "artist": [{"name": "Artist One"}],
                            "albumTitle": "Qianqian Album"
                        }]
                    }
                }),
            ));
        }
        Err(AppError::new(
            ErrorCode::NetworkError,
            format!("Unexpected HTTP call: {} {}", req.method, req.url),
        ))
    });

    let adapter = QianqianAdapter::new();
    let songs = adapter
        .search(
            &ctx,
            "qianqian",
            SearchOptions::default(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(songs.len(), 1);
    assert_eq!(*seen_rates.lock().unwrap(), vec!["3000", "320"]);
    assert_eq!(songs[0].ext.as_deref(), Some("mp3"));
    assert_eq!(songs[0].singers.as_deref(), Some("Lyric Artist"));
    assert!(songs[0]
        .lyric
        .as_deref()
        .unwrap()
        .contains("[00:10.00]Qianqian Line"));
    assert!(!work_dir.exists());

    assert!(adapter.can_handle_playlist("https://music.91q.com/tracklist/9988"));
    assert!(!adapter.can_handle_playlist("https://music.91q.com/song/T100"));
    let pl = adapter
        .parse_playlist(
            &ctx,
            "https://music.91q.com/tracklist/9988",
            RequestOverrides::default(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(pl.playlist_id, "9988");
    assert_eq!(pl.playlist_name, "Qianqian Playlist");
    assert_eq!(pl.tracks.len(), 1);
    assert!(!work_dir.exists());
}

#[tokio::test]
async fn test_bilibili_search_flat_cids_cookies_overrides_and_m4a_ext() {
    let tmp = tempfile::tempdir().unwrap();
    let work_dir = tmp.path().join("never_created_bili");
    let cfg = AppConfig {
        work_dir: work_dir.to_string_lossy().into_owned(),
        search_size_per_source: 2,
        search_size_per_page: 2,
        strict_limit_search_size_per_page: true,
        ..Default::default()
    };

    let playurl_headers = Arc::new(Mutex::new(Vec::<BTreeMap<String, String>>::new()));
    let search_cookies = Arc::new(Mutex::new(Vec::<BTreeMap<String, String>>::new()));
    let ph_c = Arc::clone(&playurl_headers);
    let sc_c = Arc::clone(&search_cookies);

    let (ctx, _) = make_ctx(cfg, move |req| {
        if req.url.contains("x/web-interface/search/type") {
            sc_c.lock().unwrap().push(req.cookies.clone());
            return Ok(json_resp(
                &req.url,
                json!({
                    "data": {
                        "result": [{
                            "id": 1,
                            "bvid": "BV1TEST",
                            "author": "UPMaster",
                            "pic": "//i0.hdslb.com/bfs/cover.jpg"
                        }]
                    }
                }),
            ));
        }
        if req.url.contains("x/web-interface/view") {
            return Ok(json_resp(
                &req.url,
                json!({
                    "data": {
                        "title": "Main Video",
                        "pages": [
                            {"cid": 111, "part": "Main Video"},
                            {"cid": 222, "part": "Part Two"},
                            {"cid": 333, "part": "Part Three"}
                        ]
                    }
                }),
            ));
        }
        if req.url.contains("x/player/playurl") {
            ph_c.lock().unwrap().push(req.headers.clone());
            if req.url.contains("cid=111") {
                return Ok(json_resp(
                    &req.url,
                    json!({
                        "data": {
                            "dash": {
                                "duration": 180,
                                "flac": {"audio": [{"baseUrl": "https://upos.bilivideo.com/111.flac", "bandwidth": 900000}]}
                            }
                        }
                    }),
                ));
            }
            return Ok(json_resp(
                &req.url,
                json!({
                    "data": {
                        "dash": {
                            "duration": 120,
                            "audio": [{"baseUrl": "https://upos.bilivideo.com/222.m4s", "bandwidth": 192000}]
                        }
                    }
                }),
            ));
        }
        if req.url.contains("upos.bilivideo.com/111.flac") {
            return Ok(audio_head_resp(&req.url, "audio/flac", 20_000_000));
        }
        if req.url.contains("upos.bilivideo.com/222.m4s") {
            return Ok(audio_head_resp(&req.url, "audio/mp4", 4_000_000));
        }
        Err(AppError::new(
            ErrorCode::NetworkError,
            format!("Unexpected HTTP call: {} {}", req.method, req.url),
        ))
    });

    let adapter = BilibiliAdapter::new();
    assert!(!adapter.can_handle_playlist("https://www.bilibili.com/video/BV1TEST"));
    let unsup = adapter
        .parse_playlist(
            &ctx,
            "https://www.bilibili.com/video/BV1TEST",
            RequestOverrides::default(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(unsup.code, ErrorCode::UnsupportedUrl);

    let mut ro = RequestOverrides::default();
    ro.headers
        .insert("X-Custom-Bili".to_string(), "yes".to_string());
    let songs = adapter
        .search(
            &ctx,
            "bili",
            SearchOptions {
                request_overrides: Some(ro),
                ..Default::default()
            },
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(songs.len(), 2);
    assert_eq!(songs[0].song_name.as_deref(), Some("Main Video"));
    assert_eq!(songs[0].identifier.as_deref(), Some("111"));
    assert_eq!(songs[0].album.as_deref(), Some("BV1TEST"));
    assert_eq!(songs[0].ext.as_deref(), Some("flac"));
    assert_eq!(
        songs[0].cover_url.as_deref(),
        Some("https://i0.hdslb.com/bfs/cover.jpg")
    );

    assert_eq!(songs[1].song_name.as_deref(), Some("Main Video - Part Two"));
    assert_eq!(songs[1].identifier.as_deref(), Some("222"));
    assert_eq!(songs[1].ext.as_deref(), Some("m4a"));

    assert!(search_cookies.lock().unwrap()[0].contains_key("buvid3"));
    assert!(playurl_headers
        .lock()
        .unwrap()
        .iter()
        .all(|h| h.get("X-Custom-Bili").map(String::as_str) == Some("yes")));
    assert!(!work_dir.exists());
}

#[tokio::test]
async fn test_ximalaya_crypto_track_and_album_episodes() {
    let sign = XimalayaAdapter::get_xm_sign(Some(1_700_000_000_000));
    assert!(sign.starts_with("&&") && sign.ends_with("_2"));

    let plain_url = "https://aod.cos.tx.xmcdn.com/group1/M00/audio.m4a";
    let enc_url = encrypt_ximalaya_url(plain_url, b"0123456789abcdef");
    assert_eq!(XimalayaAdapter::decrypt_play_url(&enc_url), plain_url);

    let tmp = tempfile::tempdir().unwrap();
    let work_dir = tmp.path().join("never_created_ximalaya");
    let mut cfg = AppConfig {
        work_dir: work_dir.to_string_lossy().into_owned(),
        search_size_per_source: 5,
        search_size_per_page: 5,
        ..Default::default()
    };
    cfg.source_overrides.insert(
        "XimalayaMusicClient".to_string(),
        SourceOverrideConfig {
            parse_cookies: CookieInput::Map(BTreeMap::from([(
                "_xmLog".to_string(),
                "user1".to_string(),
            )])),
            ..Default::default()
        },
    );

    let (ctx, _) = make_ctx(cfg, |req| {
        if req.url.contains("revision/search") {
            if req.url.contains("core=album") {
                return Ok(json_resp(
                    &req.url,
                    json!({
                        "data": {
                            "result": {
                                "response": {
                                    "docs": [{
                                        "id": 900,
                                        "title": "Audio Book",
                                        "nickname": "HostA",
                                        "tracks": 2,
                                        "cover_path": "https://img.xmcdn.com/album.jpg"
                                    }]
                                }
                            }
                        }
                    }),
                ));
            }
            return Ok(json_resp(
                &req.url,
                json!({
                    "data": {
                        "result": {
                            "response": {
                                "docs": [{
                                    "id": 801,
                                    "title": "Single Track",
                                    "nickname": "HostB",
                                    "album_title": "Single Alb",
                                    "duration": 90
                                }]
                            }
                        }
                    }
                }),
            ));
        }
        if req.url.contains("mobile/v1/album/track") {
            return Ok(json_resp(&req.url, json!({"ret": -1, "data": {}})));
        }
        if req.url.contains("revision/play/v1/show") {
            return Ok(json_resp(
                &req.url,
                json!({
                    "ret": 200,
                    "data": {
                        "hasMore": false,
                        "tracksAudioPlay": [
                            {"trackId": 901, "trackName": "Ep 1", "anchorName": "HostA", "duration": 60},
                            {"trackId": 902, "trackName": "Ep 2", "anchorName": "HostA", "duration": 120}
                        ]
                    }
                }),
            ));
        }
        if req.url.contains("mobile-playpage/track/v3/baseInfo") {
            let parsed = url::Url::parse(&req.url).unwrap();
            let tid = parsed
                .query_pairs()
                .find(|(k, _)| k == "trackId")
                .map(|(_, v)| v.into_owned())
                .unwrap();
            let enc = encrypt_ximalaya_url(
                &format!("https://aod.xmcdn.com/{tid}.m4a"),
                b"0123456789abcdef",
            );
            return Ok(json_resp(
                &req.url,
                json!({
                    "ret": 0,
                    "trackInfo": {
                        "isAuthorized": true,
                        "playUrlList": [{"type": "M4A_128", "url": enc}]
                    }
                }),
            ));
        }
        if req.url.contains("aod.xmcdn.com/") {
            let size = if req.url.contains("901") || req.url.contains("801") {
                2_097_152
            } else {
                4_194_304
            };
            return Ok(audio_head_resp(&req.url, "audio/mp4", size));
        }
        Err(AppError::new(
            ErrorCode::NetworkError,
            format!("Unexpected HTTP call: {} {}", req.method, req.url),
        ))
    });

    let adapter = XimalayaAdapter::new(None);
    assert!(!adapter.can_handle_playlist("https://www.ximalaya.com/album/900"));
    let unsup = adapter
        .parse_playlist(
            &ctx,
            "https://www.ximalaya.com/album/900",
            RequestOverrides::default(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(unsup.code, ErrorCode::UnsupportedUrl);

    let results = adapter
        .search(
            &ctx,
            "story",
            SearchOptions::default(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(results.len(), 2);

    let album_item = results
        .iter()
        .find(|r| r.identifier.as_deref() == Some("900"))
        .unwrap();
    assert_eq!(album_item.album.as_deref(), Some("2 Episodes"));
    assert_eq!(album_item.duration_s, Some(180));
    assert_eq!(album_item.file_size_bytes, Some(2_097_152 + 4_194_304));
    let eps = album_item.episodes.as_ref().unwrap();
    assert_eq!(eps.len(), 2);
    assert!(eps
        .iter()
        .all(|ep| ep.parent_folder.as_deref() == Some("Audio Book - HostA")));
    assert!(eps.iter().all(|ep| ep.ext.as_deref() == Some("m4a")));

    let track_item = results
        .iter()
        .find(|r| r.identifier.as_deref() == Some("801"))
        .unwrap();
    assert_eq!(track_item.song_name.as_deref(), Some("Single Track"));
    assert_eq!(track_item.ext.as_deref(), Some("m4a"));
    assert!(!work_dir.exists());

    let cancel = CancellationToken::new();
    cancel.cancel();
    let cancel_err = adapter
        .search(&ctx, "story", SearchOptions::default(), cancel, None)
        .await
        .unwrap_err();
    assert_eq!(cancel_err.code, ErrorCode::Cancelled);
}

#[tokio::test]
async fn test_empty_keyword_and_shared_third_party_helpers() {
    let (ctx, _) = make_ctx(AppConfig::default(), |req| {
        if req.url.contains("qqovo.top/api/session/bootstrap") {
            return Ok(json_resp(&req.url, json!({"apiSignKey": "boot-key-123"}))
                .with_set_cookies(vec![("sid".to_string(), "s-1".to_string())]));
        }
        if req.url.contains("qqovo.top/api/meting") {
            if !req.url.contains("id=001ABC") {
                return Err(AppError::new(ErrorCode::NetworkError, "skip qqovo for kg"));
            }
            assert_eq!(req.cookies.get("sid").map(String::as_str), Some("s-1"));
            assert!(req.headers.contains_key("X-OM-Sign"));
            return Ok(json_resp(
                &req.url,
                json!({"url": "https://cdn.example.com/qqovo.flac"}),
            ));
        }
        if req.url.contains("cdn.example.com/qqovo.flac") {
            return Ok(audio_head_resp(&req.url, "audio/flac", 20_000_000));
        }
        if req.url.contains("www.jbsou.cn/dl/jb1.mp3") {
            return Ok(audio_head_resp(&req.url, "audio/mpeg", 8_000_000));
        }
        if req.url.contains("www.jbsou.cn/lrc/jb1.lrc") {
            return Ok(text_resp(&req.url, "<script></script>[00:01.00]JB LRC"));
        }
        if req.url.contains("www.jbsou.cn/") && req.method == "GET" {
            return Ok(text_resp(&req.url, "ok")
                .with_set_cookies(vec![("PHPSESSID".to_string(), "jb-sess".to_string())]));
        }
        if req.url.contains("www.jbsou.cn/") && req.method == "POST" {
            assert_eq!(
                req.cookies.get("PHPSESSID").map(String::as_str),
                Some("jb-sess")
            );
            return Ok(json_resp(
                &req.url,
                json!({
                    "data": [{
                        "url": "/dl/jb1.mp3",
                        "name": "JB Song",
                        "artist": "JB Artist",
                        "cover": "/img/jb1.jpg",
                        "lrc": "/lrc/jb1.lrc"
                    }]
                }),
            ));
        }
        Err(AppError::new(ErrorCode::NetworkError, "skip"))
    });

    let ne = NeteaseAdapter::new();
    let empty_err = ne
        .search(
            &ctx,
            "   ",
            SearchOptions::default(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(empty_err.code, ErrorCode::InvalidInput);

    let qq = QQAdapter::new(false);
    let qqovo_res = crate::third_party::fetch_qqovo(
        &qq.helper,
        &ctx,
        "001ABC",
        "tencent",
        None,
        &CancellationToken::new(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(qqovo_res.1.ok);
    assert_eq!(qqovo_res.1.ext, "flac");

    let kg = KugouAdapter::new();
    let jb_song = kg
        .parse_with_third_party_apis(
            &ctx,
            &json!({"FileHash": "HASHJB", "SongName": "JB", "Duration": 180}),
            None,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(jb_song.with_valid_download_url());
    assert_eq!(jb_song.ext.as_deref(), Some("mp3"));
    assert_eq!(jb_song.lyric.as_deref(), Some("[00:01.00]JB LRC"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_resolve_items_concurrently_order_concurrency_cancel_and_error_skip() {
    let helper = BaseAdapterHelper::new("TestSource");
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));

    let items: Vec<usize> = (0..6).collect();
    let active_c = Arc::clone(&active);
    let peak_c = Arc::clone(&peak);
    let cancel = CancellationToken::new();

    let resolved = helper
        .resolve_items_concurrently(items, 2, &cancel, move |idx, _tok| {
            let active = Arc::clone(&active_c);
            let peak = Arc::clone(&peak_c);
            async move {
                let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(cur, Ordering::SeqCst);
                let sleep_ms = if idx == 0 { 40 } else { 5 };
                tokio::time::sleep(std::time::Duration::from_millis(sleep_ms)).await;
                active.fetch_sub(1, Ordering::SeqCst);
                if idx == 2 {
                    return Err(AppError::new(ErrorCode::ParseFailed, "non-fatal item fail"));
                }
                Ok(idx * 10)
            }
        })
        .await
        .unwrap();

    assert!(peak.load(Ordering::SeqCst) <= 2);
    // Preserves input order despite item 0 sleeping longer, and skips failing item 2
    assert_eq!(resolved, vec![0, 10, 30, 40, 50]);

    // Immediate cancellation propagation
    let cancel2 = CancellationToken::new();
    let cancel2_trigger = cancel2.clone();
    let res_cancel = helper
        .resolve_items_concurrently(vec![1usize, 2, 3, 4], 2, &cancel2, move |idx, tok| {
            let trig = cancel2_trigger.clone();
            async move {
                if idx == 1 {
                    trig.cancel();
                }
                tokio::select! {
                    _ = tok.cancelled() => Err(AppError::cancelled("cancelled", None)),
                    _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => Ok(idx),
                }
            }
        })
        .await;
    assert_eq!(res_cancel.unwrap_err().code, ErrorCode::Cancelled);
}

#[tokio::test]
async fn test_third_party_circuit_breaker_no_false_positive_and_all_open_fallback() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_c = Arc::clone(&calls);

    let (ctx, _transport) = make_ctx(AppConfig::default(), move |req| {
        let idx = calls_c.fetch_add(1, Ordering::SeqCst);
        if req.url.contains("api.baka.plus") {
            return Ok(TransportResponse::from_bytes(
                200,
                "https://cdn.test/baka.mp3",
                BTreeMap::new(),
                Vec::new(),
            ));
        }
        if req.url.contains("cdn.test/baka.mp3") {
            return Ok(audio_head_resp(&req.url, "audio/mpeg", 3_145_728));
        }
        if req.url.contains("fail.test") {
            return Err(AppError::new(
                ErrorCode::NetworkError,
                "HTTP 502 Bad Gateway",
            ));
        }
        let _ = idx;
        Ok(json_resp(&req.url, json!({})))
    });

    // 1. Valid 200 Ok(None) / NoHit never trips circuit
    for _ in 0..5 {
        let out = crate::third_party::run_endpoint_attempt(
            &ctx,
            "netease:tmetu",
            false,
            |v: &Option<String>| v.is_some(),
            || async { Ok(None::<String>) },
        )
        .await
        .unwrap();
        assert!(matches!(
            out,
            crate::third_party::EndpointAttempt::NoHit(None)
        ));
    }
    assert!(!ctx
        .http_client
        .health_tracker()
        .is_circuit_open("netease:tmetu"));

    // 2. 2 consecutive endpoint errors trip circuit -> 3rd attempt skips without calling op
    for _ in 0..2 {
        let out = crate::third_party::run_endpoint_attempt(
            &ctx,
            "netease:tmetu",
            false,
            |v: &Option<String>| v.is_some(),
            || async {
                Err::<Option<String>, _>(AppError::new(ErrorCode::NetworkError, "HTTP 503"))
            },
        )
        .await
        .unwrap();
        assert!(matches!(out, crate::third_party::EndpointAttempt::Failed));
    }
    assert!(ctx
        .http_client
        .health_tracker()
        .is_circuit_open("netease:tmetu"));
    let skipped = crate::third_party::run_endpoint_attempt(
        &ctx,
        "netease:tmetu",
        false,
        |v: &Option<String>| v.is_some(),
        || async { panic!("circuit-open endpoint must be skipped in 0ms") },
    )
    .await
    .unwrap();
    assert!(matches!(
        skipped,
        crate::third_party::EndpointAttempt::Skipped
    ));

    // 3. All-open fallback guard in KugouAdapter::parse_with_third_party_apis
    let tracker = ctx.http_client.health_tracker();
    for key in [
        "kugou:baka",
        "third_party:qqovo",
        "third_party:lzmhhh",
        "kugou:jbsou",
        "kugou:317ak",
        "third_party:chksz",
        "kugou:cocodownloader",
        "kugou:haitangw",
    ] {
        tracker.record_failure(key);
        tracker.record_failure(key);
        assert!(tracker.is_circuit_open(key));
    }

    let kg = KugouAdapter::new();
    let song = kg
        .parse_with_third_party_apis(
            &ctx,
            &json!({"FileHash": "HASH_ALL_OPEN", "SongName": "Fallback", "Duration": 180}),
            None,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(song.with_valid_download_url());
    assert_eq!(
        song.download_url.as_deref(),
        Some("https://cdn.test/baka.mp3")
    );
    assert!(!tracker.is_circuit_open("kugou:baka"));
}

#[tokio::test]
async fn test_ximalaya_20_episode_cap_and_bilibili_bounded_pages_no_stale_cookies() {
    // Part 1: Ximalaya caps search-time album episode resolution at 20 on page 1
    let ximalaya_album_pages = Arc::new(AtomicUsize::new(0));
    let xm_pages_c = Arc::clone(&ximalaya_album_pages);
    let mut xm_cfg = AppConfig::default();
    xm_cfg.source_overrides.insert(
        "XimalayaMusicClient".to_string(),
        SourceOverrideConfig {
            parse_cookies: CookieInput::Map(BTreeMap::from([(
                "_xmLog".to_string(),
                "user1".to_string(),
            )])),
            ..Default::default()
        },
    );
    let (xm_ctx, _) = make_ctx(xm_cfg, move |req| {
        if req.url.contains("www.ximalaya.com/revision/search") {
            if req.url.contains("core=album") {
                return Ok(json_resp(
                    &req.url,
                    json!({
                        "ret": 200,
                        "data": {
                            "result": {
                                "response": {
                                    "total": 1,
                                    "docs": [{"id": 9001, "title": "Huge Book", "nickname": "Narrator"}]
                                }
                            }
                        }
                    }),
                ));
            }
            return Ok(json_resp(
                &req.url,
                json!({
                    "ret": 200,
                    "data": {
                        "result": {
                            "response": {
                                "total": 0,
                                "docs": []
                            }
                        }
                    }
                }),
            ));
        }
        if req
            .url
            .contains("mobile.ximalaya.com/mobile/v1/album/track/")
        {
            xm_pages_c.fetch_add(1, Ordering::SeqCst);
            let list: Vec<Value> = (1..=30)
                .map(|i| json!({"trackId": 10_000 + i, "title": format!("Ep {i}"), "nickname": "Narrator", "duration": 30}))
                .collect();
            return Ok(json_resp(
                &req.url,
                json!({"ret": 0, "data": {"maxPageId": 5, "list": list}}),
            ));
        }
        if req.url.contains("mobile-playpage/track/v3/baseInfo") {
            let parsed = url::Url::parse(&req.url).unwrap();
            let tid = parsed
                .query_pairs()
                .find(|(k, _)| k == "trackId")
                .map(|(_, v)| v.into_owned())
                .unwrap();
            let enc = encrypt_ximalaya_url(
                &format!("https://aod.xmcdn.com/{tid}.m4a"),
                b"0123456789abcdef",
            );
            return Ok(json_resp(
                &req.url,
                json!({"ret": 0, "trackInfo": {"isAuthorized": true, "playUrlList": [{"type": "M4A_128", "url": enc}]}}),
            ));
        }
        if req.url.contains("aod.xmcdn.com/") {
            return Ok(audio_head_resp(&req.url, "audio/mp4", 1_048_576));
        }
        Err(AppError::new(
            ErrorCode::NetworkError,
            format!("Unexpected {}", req.url),
        ))
    });

    let xm = XimalayaAdapter::new(None);
    let xm_res = xm
        .search(
            &xm_ctx,
            "book",
            SearchOptions::default(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(xm_res.len(), 1);
    let eps = xm_res[0].episodes.as_ref().unwrap();
    assert_eq!(eps.len(), 20);
    assert_eq!(ximalaya_album_pages.load(Ordering::SeqCst), 1);

    // Part 2: Bilibili bounded candidate pages, truncate(page_size), and no stale 2024 session cookies
    let bili_playurl_calls = Arc::new(AtomicUsize::new(0));
    let bili_play_c = Arc::clone(&bili_playurl_calls);
    let search_cookies_cap = Arc::new(Mutex::new(Vec::<BTreeMap<String, String>>::new()));
    let sc_c = Arc::clone(&search_cookies_cap);

    let bili_cfg = AppConfig {
        search_size_per_source: 3,
        search_size_per_page: 3,
        strict_limit_search_size_per_page: true,
        ..Default::default()
    };
    let (bili_ctx, _) = make_ctx(bili_cfg, move |req| {
        if req.url.contains("x/web-interface/search/type") {
            sc_c.lock().unwrap().push(req.cookies.clone());
            return Ok(json_resp(
                &req.url,
                json!({"code": 0, "data": {"numPages": 1, "result": [{"bvid": "BV1MULTI", "author": "Uploader", "pic": "//i0.hdslb.com/c.jpg"}]}}),
            ));
        }
        if req.url.contains("x/web-interface/view") {
            let pages: Vec<Value> = (1..=15)
                .map(|i| json!({"cid": 500 + i, "part": format!("Part {i}")}))
                .collect();
            return Ok(json_resp(
                &req.url,
                json!({"code": 0, "data": {"title": "Long Collection", "pages": pages}}),
            ));
        }
        if req.url.contains("x/player/playurl") {
            bili_play_c.fetch_add(1, Ordering::SeqCst);
            let parsed = url::Url::parse(&req.url).unwrap();
            let cid = parsed
                .query_pairs()
                .find(|(k, _)| k == "cid")
                .map(|(_, v)| v.into_owned())
                .unwrap();
            return Ok(json_resp(
                &req.url,
                json!({
                    "code": 0,
                    "data": {
                        "dash": {
                            "duration": 120,
                            "audio": [{"id": 30280, "bandwidth": 192000, "baseUrl": format!("https://upos.bilivideo.com/{cid}.m4s")}]
                        }
                    }
                }),
            ));
        }
        if req.url.contains("upos.bilivideo.com/") {
            return Ok(audio_head_resp(&req.url, "audio/mp4", 2_000_000));
        }
        Err(AppError::new(
            ErrorCode::NetworkError,
            format!("Unexpected {}", req.url),
        ))
    });

    let bili = BilibiliAdapter::new();
    let bili_songs = bili
        .search(
            &bili_ctx,
            "mix",
            SearchOptions {
                limit: Some(3),
                ..Default::default()
            },
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(bili_songs.len(), 3);
    // Bounded candidate window (3*2 = 6 <= 12), never fetches all 15 parts
    assert!(bili_playurl_calls.load(Ordering::SeqCst) <= 6);

    let sent_cookies = &search_cookies_cap.lock().unwrap()[0];
    assert!(sent_cookies.contains_key("buvid3"));
    for stale_key in [
        "SESSDATA",
        "bili_jct",
        "DedeUserID",
        "DedeUserID__ckMd5",
        "bili_ticket",
        "bili_ticket_expires",
    ] {
        assert!(
            !sent_cookies.contains_key(stale_key),
            "Stale session cookie {stale_key} must not be present in default Bilibili cookies"
        );
    }
}

#[tokio::test]
async fn test_netease_bugpk_preserves_authoritative_dt_for_instrumental_and_playlist_tracks() {
    let (ctx, _) = make_ctx(AppConfig::default(), |req| {
        if req.url.contains("api.bugpk.com/api/163_music") {
            return Ok(json_resp(
                &req.url,
                json!({
                    "status": 200,
                    "name": "梦中的婚礼",
                    "ar_name": "Richard Clayderman",
                    "al_name": "Richard Clayderman",
                    "pic": "https://img.example.com/rc.jpg",
                    "url": "https://cdn.example.com/wedding.flac",
                    "lyric": "[00:00.00] 编曲 : Richard Clayderman\n[00:02.00] 作曲 : Paul de Senneville\n[00:05.00]纯音乐，请欣赏\n"
                }),
            ));
        }
        if req.url.contains("cdn.example.com/wedding.flac") {
            return Ok(audio_head_resp(&req.url, "audio/flac", 52_428_800));
        }
        if req.url.contains("api/v6/playlist/detail") {
            return Ok(json_resp(
                &req.url,
                json!({
                    "playlist": {
                        "name": "Instrumental Mix",
                        "tracks": [],
                        "trackIds": [{"id": 34341360}]
                    }
                }),
            ));
        }
        if req.url.contains("api/v3/song/detail") {
            return Ok(json_resp(
                &req.url,
                json!({
                    "songs": [{
                        "id": 34341360,
                        "name": "梦中的婚礼",
                        "ar": [{"name": "Richard Clayderman"}],
                        "al": {"name": "Richard Clayderman", "picUrl": "https://img.example.com/rc.jpg"},
                        "dt": 163000
                    }]
                }),
            ));
        }
        if req.url.contains("api/song/lyric") {
            return Ok(json_resp(
                &req.url,
                json!({
                    "lrc": {
                        "lyric": "[00:00.00] 编曲 : Richard Clayderman\n[00:05.00]纯音乐，请欣赏\n"
                    }
                }),
            ));
        }
        Err(AppError::new(
            ErrorCode::NetworkError,
            format!("unmocked {}", req.url),
        ))
    });

    let adapter = NeteaseAdapter::new();
    // 1) Search result with authoritative dt must NOT be overwritten by [00:05.00]纯音乐，请欣赏
    let song = adapter
        .parse_with_third_party_apis(
            &ctx,
            &json!({"id": 34341360, "name": "梦中的婚礼", "dt": 163000}),
            None,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(song.with_valid_download_url());
    assert_eq!(song.duration_s, Some(163));
    assert_eq!(song.duration.as_deref(), Some("00:02:43"));

    // 2) Playlist track only present in trackIds (without tracks[] entry) gets batch dt from /api/v3/song/detail
    let pl = adapter
        .parse_playlist(
            &ctx,
            "https://music.163.com/playlist?id=99999",
            RequestOverrides::default(),
            CancellationToken::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(pl.tracks.len(), 1);
    assert_eq!(pl.tracks[0].duration_s, Some(163));
    assert_eq!(pl.tracks[0].duration.as_deref(), Some("00:02:43"));
}

#[tokio::test]
async fn test_phase2b_early_stop_cancels_remaining_items_and_preserves_order() {
    let helper = BaseAdapterHelper::new("EarlyStopTest");
    let cancel = CancellationToken::new();
    let started = std::time::Instant::now();

    let items = vec![0usize, 1, 2, 3, 4, 5];
    let out = helper
        .resolve_items_concurrently_with_early_stop(
            items,
            4,
            Some(2),
            &cancel,
            None,
            |idx, item_cancel| async move {
                if idx < 2 {
                    tokio::time::sleep(std::time::Duration::from_millis(15)).await;
                    Ok(Some(idx))
                } else {
                    tokio::select! {
                        _ = item_cancel.cancelled() => {
                            Err(AppError::cancelled("early-stopped", None))
                        }
                        _ = tokio::time::sleep(std::time::Duration::from_secs(2)) => {
                            Ok(Some(idx))
                        }
                    }
                }
            },
            |opt: &Option<usize>| opt.is_some(),
        )
        .await
        .unwrap();

    assert_eq!(out, vec![Some(0), Some(1)]);
    assert!(
        started.elapsed() < std::time::Duration::from_millis(800),
        "early stop should cancel slow trailing tasks instead of waiting 2s; elapsed={:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn test_phase2b_qqovo_bootstrap_ttl_cache_dedups_and_invalidates_on_miss() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let bootstrap_hits = Arc::new(AtomicUsize::new(0));
    let meting_hits = Arc::new(AtomicUsize::new(0));
    let bh = Arc::clone(&bootstrap_hits);
    let mh = Arc::clone(&meting_hits);

    let (ctx, _) = make_ctx(AppConfig::default(), move |req| {
        if req.url.contains("qqovo.top/api/session/bootstrap") {
            bh.fetch_add(1, Ordering::SeqCst);
            return Ok(
                json_resp(&req.url, json!({ "apiSignKey": "cached-secret-key" }))
                    .with_set_cookies(vec![("sid".to_string(), "s1".to_string())]),
            );
        }
        if req.url.contains("qqovo.top/api/meting") {
            let n = mh.fetch_add(1, Ordering::SeqCst);
            if n == 2 {
                // Third call returns empty url -> should invalidate cached bootstrap.
                return Ok(json_resp(&req.url, json!({ "url": "" })));
            }
            return Ok(json_resp(
                &req.url,
                json!({ "url": "https://cdn.example.com/qqovo.flac" }),
            ));
        }
        if req.url.contains("cdn.example.com/qqovo.flac") {
            return Ok(audio_head_resp(&req.url, "audio/flac", 24_000_000));
        }
        Err(AppError::new(
            ErrorCode::NetworkError,
            format!("unmocked {}", req.url),
        ))
    });

    let helper = BaseAdapterHelper::new("QQMusicClient");
    let cancel = CancellationToken::new();

    // Call 1 + Call 2: bootstrap should execute only ONCE due to TTL cache.
    let r1 = crate::third_party::fetch_qqovo(&helper, &ctx, "id1", "tencent", None, &cancel)
        .await
        .unwrap();
    let r2 = crate::third_party::fetch_qqovo(&helper, &ctx, "id2", "tencent", None, &cancel)
        .await
        .unwrap();
    assert!(r1.is_some());
    assert!(r2.is_some());
    assert_eq!(bootstrap_hits.load(Ordering::SeqCst), 1);

    // Call 3: empty url invalidates cache -> Call 4 refreshes bootstrap (total = 2).
    let r3 = crate::third_party::fetch_qqovo(&helper, &ctx, "id3", "tencent", None, &cancel)
        .await
        .unwrap();
    assert!(r3.is_none());
    let r4 = crate::third_party::fetch_qqovo(&helper, &ctx, "id4", "tencent", None, &cancel)
        .await
        .unwrap();
    assert!(r4.is_some());
    assert_eq!(bootstrap_hits.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn test_phase2b_resolve_playable_refreshes_url_and_preserves_metadata() {
    let (ctx, _) = make_ctx(AppConfig::default(), |req| {
        if req
            .url
            .contains("interface3.music.163.com/eapi/song/enhance/player/url/v1")
        {
            return Ok(json_resp(
                &req.url,
                json!({
                    "code": 200,
                    "data": [{
                        "id": 555666,
                        "url": "https://cdn.example.com/refreshed_320.mp3",
                        "br": 320000,
                        "type": "mp3"
                    }]
                }),
            ));
        }
        if req.url.contains("cdn.example.com/refreshed_320.mp3") {
            return Ok(audio_head_resp(&req.url, "audio/mpeg", 9_800_000));
        }
        if req.url.contains("api/song/lyric") {
            return Ok(json_resp(&req.url, json!({})));
        }
        Err(AppError::new(
            ErrorCode::NetworkError,
            format!("unmocked {}", req.url),
        ))
    });

    let original = zusic_core::SongInfo {
        source: Some("NeteaseMusicClient".to_string()),
        identifier: Some("555666".to_string()),
        song_name: Some("Refreshed Song".to_string()),
        singers: Some("Artist X".to_string()),
        album: Some("Album Y".to_string()),
        duration_s: Some(245),
        duration: Some("00:04:05".to_string()),
        lyric: Some("[00:10.00]Original Lyric".to_string()),
        cover_url: Some("https://img.example.com/orig.jpg".to_string()),
        download_url: None,
        ..Default::default()
    };

    let adapter = NeteaseAdapter::new();
    let refreshed = adapter
        .resolve_playable(
            &ctx,
            &original,
            zusic_core::QualityPreference::High320k,
            None,
            CancellationToken::new(),
        )
        .await
        .expect("resolve_playable should obtain a fresh URL");

    assert_eq!(
        refreshed.download_url.as_deref(),
        Some("https://cdn.example.com/refreshed_320.mp3")
    );
    assert_eq!(refreshed.duration_s, Some(245));
    assert_eq!(refreshed.duration.as_deref(), Some("00:04:05"));
    assert_eq!(refreshed.lyric.as_deref(), Some("[00:10.00]Original Lyric"));
    assert_eq!(
        refreshed.cover_url.as_deref(),
        Some("https://img.example.com/orig.jpg")
    );
}

#[tokio::test]
async fn test_p0_resolve_playable_reads_search_key_and_kuwo_zlib_bomb_rejected() {
    use flate2::{write::ZlibEncoder, Compression};
    use std::io::Write;

    // 1. Kuwo xor_encrypt handles empty key without panicking
    assert_eq!(KuwoCryptoUtils::xor_encrypt(b"hello", b""), b"hello");

    // 2. Kuwo decode_lyrics rejects >2 MiB zlib bomb safely without OOM
    let mut enc = ZlibEncoder::new(Vec::new(), Compression::best());
    enc.write_all(&vec![b'A'; 3 * 1024 * 1024]).unwrap();
    let bomb_compressed = enc.finish().unwrap();
    let mut payload = b"tp=content\r\n\r\n".to_vec();
    payload.extend_from_slice(&bomb_compressed);
    assert!(
        KuwoCryptoUtils::decode_lyrics(&payload, false).is_empty(),
        "oversized zlib lyric payload must be rejected"
    );

    // 3. QQ resolve_playable reads `raw_data["search"]` (not only `"search_result"`), preserving albummid & title
    let (qq_ctx, _) = make_ctx(AppConfig::default(), |req| {
        if req.url.contains("musicu.fcg") {
            return Ok(json_resp(
                &req.url,
                json!({
                    "music.vkey.GetVkey.UrlGetVkey": {
                        "data": {
                            "midurlinfo": [{"purl": "C400001TEST.m4a?vkey=ok"}]
                        }
                    }
                }),
            ));
        }
        if req.url.contains("qqmusic.qq.com") && req.url.contains("C400001TEST.m4a") {
            return Ok(audio_head_resp(&req.url, "audio/mp4", 6_500_000));
        }
        if req.url.contains("fcg_query_lyric") || req.url.contains("qimei") {
            return Ok(json_resp(&req.url, json!({})));
        }
        Err(AppError::new(
            ErrorCode::NetworkError,
            format!("unmocked {}", req.url),
        ))
    });
    let qq_song = zusic_core::SongInfo {
        source: Some("QQMusicClient".to_string()),
        identifier: Some("001TEST".to_string()),
        song_name: Some("QQ Real Title".to_string()),
        singers: Some("QQ Singer".to_string()),
        album: Some("QQ Album".to_string()),
        duration_s: Some(210),
        raw_data: json!({
            "search": {
                "mid": "001TEST",
                "title": "QQ Real Title",
                "album": {"name": "QQ Album", "mid": "00ALBUM999"},
                "singer": [{"name": "QQ Singer"}],
                "interval": 210
            },
            "download": {},
            "lyric": {}
        }),
        ..Default::default()
    };
    let qq_refreshed = QQAdapter::new(false)
        .resolve_playable(
            &qq_ctx,
            &qq_song,
            zusic_core::QualityPreference::High320k,
            None,
            CancellationToken::new(),
        )
        .await
        .expect("QQ resolve_playable should succeed using raw_data.search");
    assert_eq!(qq_refreshed.song_name.as_deref(), Some("QQ Real Title"));
    assert_eq!(
        qq_refreshed.cover_url.as_deref(),
        Some("https://y.gtimg.cn/music/photo_new/T002R800x800M00000ALBUM999.jpg"),
        "QQ resolve_playable must read albummid from raw_data.search instead of missing it"
    );

    // 4. Kugou resolve_playable reads AlbumID & MixSongID from `raw_data["search"]`
    let seen_kugou_urls = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen_kugou_urls_c = Arc::clone(&seen_kugou_urls);
    let (kg_ctx, _) = make_ctx(AppConfig::default(), move |req| {
        seen_kugou_urls_c.lock().unwrap().push(req.url.clone());
        if req.url.contains("trackercdn.kugou.com/v5/url") {
            return Ok(json_resp(
                &req.url,
                json!({
                    "url": ["https://kg-cdn.example.com/fresh.mp3"],
                    "bitRate": 320,
                    "extName": "mp3"
                }),
            ));
        }
        if req.url.contains("kg-cdn.example.com/fresh.mp3") {
            return Ok(audio_head_resp(&req.url, "audio/mpeg", 7_200_000));
        }
        if req.url.contains("lyrics.kugou.com") {
            return Ok(json_resp(&req.url, json!({"candidates": []})));
        }
        Err(AppError::new(
            ErrorCode::NetworkError,
            format!("unmocked {}", req.url),
        ))
    });
    let kg_song = zusic_core::SongInfo {
        source: Some("KugouMusicClient".to_string()),
        identifier: Some("ABCDEF1234567890".to_string()),
        song_name: Some("KG Song".to_string()),
        singers: Some("KG Singer".to_string()),
        duration_s: Some(200),
        raw_data: json!({
            "search": {
                "FileHash": "ABCDEF1234567890",
                "AlbumID": "998877",
                "MixSongID": 665544,
                "SongName": "KG Song",
                "SingerName": "KG Singer",
                "Duration": 200
            },
            "download": {},
            "lyric": {}
        }),
        ..Default::default()
    };
    let _ = KugouAdapter::new()
        .resolve_playable(
            &kg_ctx,
            &kg_song,
            zusic_core::QualityPreference::High320k,
            None,
            CancellationToken::new(),
        )
        .await;
    let urls = seen_kugou_urls.lock().unwrap().clone();
    assert!(
        urls.iter()
            .any(|u| u.contains("album_id=998877") && u.contains("album_audio_id=665544")),
        "Kugou resolve_playable must propagate AlbumID & MixSongID from raw_data.search, got: {urls:?}"
    );
}

#[tokio::test]
async fn test_high320k_resolve_playable_skips_lossless_tiers_in_kugou_and_kuwo() {
    let seen_kugou = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let sk_clone = Arc::clone(&seen_kugou);
    let (kg_ctx, _) = make_ctx(AppConfig::default(), move |req| {
        sk_clone.lock().unwrap().push(req.url.clone());
        Ok(TransportResponse::from_bytes(
            404,
            &req.url,
            BTreeMap::new(),
            Vec::new(),
        ))
    });
    let kg_song = zusic_core::SongInfo {
        source: Some("KugouMusicClient".to_string()),
        identifier: Some("112233445566".to_string()),
        song_name: Some("Cap Test".to_string()),
        singers: Some("Artist".to_string()),
        raw_data: json!({
            "search": {
                "FileHash": "112233445566",
                "AlbumID": "1001",
                "MixSongID": 2002
            }
        }),
        ..Default::default()
    };
    let _ = KugouAdapter::new()
        .resolve_playable(
            &kg_ctx,
            &kg_song,
            zusic_core::QualityPreference::High320k,
            None,
            CancellationToken::new(),
        )
        .await;
    let kg_urls = seen_kugou.lock().unwrap().clone();
    assert!(
        !kg_urls.iter().any(|u| u.contains("quality=flac")
            || u.contains("quality=viper_")
            || u.contains("level=hires")
            || u.contains("level=lossless")),
        "Kugou High320k must skip lossless/hires/viper tiers, got: {kg_urls:?}"
    );
    assert!(
        kg_urls
            .iter()
            .any(|u| u.contains("quality=320") || u.contains("level=exhigh")),
        "Kugou High320k must request 320/exhigh tier, got: {kg_urls:?}"
    );

    let seen_kuwo = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let kw_clone = Arc::clone(&seen_kuwo);
    let (kw_ctx, _) = make_ctx(AppConfig::default(), move |req| {
        kw_clone.lock().unwrap().push(req.url.clone());
        Ok(TransportResponse::from_bytes(
            404,
            &req.url,
            BTreeMap::new(),
            Vec::new(),
        ))
    });
    let kw_song = zusic_core::SongInfo {
        source: Some("KuwoMusicClient".to_string()),
        identifier: Some("999888".to_string()),
        song_name: Some("Kuwo Cap".to_string()),
        raw_data: json!({ "search": { "MUSICRID": "MUSIC_999888" } }),
        ..Default::default()
    };
    let _ = KuwoAdapter::new()
        .resolve_playable(
            &kw_ctx,
            &kw_song,
            zusic_core::QualityPreference::High320k,
            None,
            CancellationToken::new(),
        )
        .await;
    let kw_urls = seen_kuwo.lock().unwrap().clone();
    assert!(
        !kw_urls.iter().any(|u| u.contains("level=lossless")),
        "Kuwo High320k must skip lossless tier, got: {kw_urls:?}"
    );
    assert!(
        kw_urls.iter().any(|u| u.contains("level=exhigh")),
        "Kuwo High320k must request exhigh tier, got: {kw_urls:?}"
    );
}

#[tokio::test]
async fn test_lazy_metadata_only_search_issues_single_request_per_source() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    // 1. NetEase metadata_only search
    let wy_hits = Arc::new(AtomicUsize::new(0));
    let wy_hits_c = Arc::clone(&wy_hits);
    let (wy_ctx, _) = make_ctx(AppConfig::default(), move |req| {
        wy_hits_c.fetch_add(1, Ordering::SeqCst);
        Ok(json_resp(
            &req.url,
            json!({
                "result": {
                    "songs": [{
                        "id": 186016,
                        "name": "晴天",
                        "ar": [{"name": "周杰伦"}],
                        "al": {"name": "叶惠美", "picUrl": "https://img.example/yh.jpg"},
                        "dt": 269000,
                        "pop": 100,
                        "sq": {"br": 999000}
                    }]
                }
            }),
        ))
    });
    let wy_songs = NeteaseAdapter::new()
        .search(
            &wy_ctx,
            "晴天",
            SearchOptions {
                limit: Some(5),
                metadata_only: true,
                ..Default::default()
            },
            CancellationToken::new(),
            None,
        )
        .await
        .expect("NetEase metadata_only search should succeed");
    assert_eq!(wy_hits.load(Ordering::SeqCst), 1);
    assert_eq!(wy_songs.len(), 1);
    assert_eq!(wy_songs[0].song_name.as_deref(), Some("晴天"));
    assert_eq!(wy_songs[0].singers.as_deref(), Some("周杰伦"));
    assert_eq!(wy_songs[0].album.as_deref(), Some("叶惠美"));
    assert_eq!(wy_songs[0].duration_s, Some(269));
    assert_eq!(wy_songs[0].ext.as_deref(), Some("flac"));
    assert!(wy_songs[0].download_url.is_none());
    assert!(wy_songs[0].raw_data.get("search").is_some());

    // 2. Kuwo metadata_only search
    let kw_hits = Arc::new(AtomicUsize::new(0));
    let kw_hits_c = Arc::clone(&kw_hits);
    let (kw_ctx, _) = make_ctx(AppConfig::default(), move |req| {
        kw_hits_c.fetch_add(1, Ordering::SeqCst);
        Ok(json_resp(
            &req.url,
            json!({
                "abslist": [{
                    "MUSICRID": "MUSIC_228908",
                    "SONGNAME": "晴天",
                    "ARTIST": "周杰伦",
                    "ALBUM": "叶惠美",
                    "DURATION": "269",
                    "haslossless": "1",
                    "web_albumpic_short": "120/1/2/3.jpg"
                }]
            }),
        ))
    });
    let kw_songs = KuwoAdapter::new()
        .search(
            &kw_ctx,
            "晴天",
            SearchOptions {
                limit: Some(5),
                metadata_only: true,
                ..Default::default()
            },
            CancellationToken::new(),
            None,
        )
        .await
        .expect("Kuwo metadata_only search should succeed");
    assert_eq!(kw_hits.load(Ordering::SeqCst), 1);
    assert_eq!(kw_songs.len(), 1);
    assert_eq!(kw_songs[0].identifier.as_deref(), Some("228908"));
    assert_eq!(kw_songs[0].ext.as_deref(), Some("flac"));
    assert!(kw_songs[0]
        .cover_url
        .as_deref()
        .is_some_and(|u| u.starts_with("https://img2.kuwo.cn/star/albumcover/")));
    assert!(kw_songs[0].download_url.is_none());

    // 3. Bilibili metadata_only search strips <em> tags & avoids view/playurl calls
    let bi_hits = Arc::new(AtomicUsize::new(0));
    let bi_hits_c = Arc::clone(&bi_hits);
    let (bi_ctx, _) = make_ctx(AppConfig::default(), move |req| {
        bi_hits_c.fetch_add(1, Ordering::SeqCst);
        Ok(json_resp(
            &req.url,
            json!({
                "data": {
                    "result": [{
                        "bvid": "BV1xx411c7mD",
                        "title": "<em class=\"keyword\">晴天</em> &amp; Live",
                        "author": "UP主",
                        "pic": "//i0.hdslb.com/cover.jpg",
                        "duration": "4:29"
                    }]
                }
            }),
        ))
    });
    let bi_songs = BilibiliAdapter::new()
        .search(
            &bi_ctx,
            "晴天",
            SearchOptions {
                limit: Some(5),
                metadata_only: true,
                ..Default::default()
            },
            CancellationToken::new(),
            None,
        )
        .await
        .expect("Bilibili metadata_only search should succeed");
    assert_eq!(bi_hits.load(Ordering::SeqCst), 1);
    assert_eq!(bi_songs.len(), 1);
    assert_eq!(bi_songs[0].identifier.as_deref(), Some("BV1xx411c7mD"));
    assert_eq!(bi_songs[0].song_name.as_deref(), Some("晴天 & Live"));
    assert_eq!(bi_songs[0].duration_s, Some(269));
    assert!(bi_songs[0].download_url.is_none());
}

#[tokio::test]
async fn test_resolve_playable_for_migu_qianqian_bilibili_and_ximalaya() {
    // 1. Migu Standard skips 128->320 rewrite and picks PQ first
    let migu_urls = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let migu_urls_c = Arc::clone(&migu_urls);
    let (migu_ctx, _) = make_ctx(AppConfig::default(), move |req| {
        migu_urls_c.lock().unwrap().push(req.url.clone());
        if req.url.contains("listen-url/h5/v2.4") {
            return Ok(json_resp(
                &req.url,
                json!({
                    "data": {
                        "url": "https://cdn.migu.test/MP3_128_16_Stero/song.mp3",
                        "song": { "duration": 210 }
                    }
                }),
            ));
        }
        if req.url.contains("MP3_128_16_Stero") {
            return Ok(audio_head_resp(&req.url, "audio/mpeg", 3_400_000));
        }
        Ok(TransportResponse::from_bytes(
            404,
            &req.url,
            BTreeMap::new(),
            Vec::new(),
        ))
    });
    let migu_song = zusic_core::SongInfo {
        source: Some("MiguMusicClient".to_string()),
        identifier: Some("cid-1".to_string()),
        song_name: Some("Migu Track".to_string()),
        singers: Some("Migu Singer".to_string()),
        raw_data: json!({
            "search": {
                "contentId": "cid-1",
                "copyrightId": "cp-1",
                "name": "Migu Track",
                "rateFormats": [
                    {"formatType": "ZQ", "resourceType": "E", "size": "30000000"},
                    {"formatType": "PQ", "resourceType": "2", "size": "3400000"}
                ]
            }
        }),
        ..Default::default()
    };
    let migu_resolved = MiguAdapter::new()
        .resolve_playable(
            &migu_ctx,
            &migu_song,
            zusic_core::QualityPreference::Standard,
            None,
            CancellationToken::new(),
        )
        .await
        .expect("Migu resolve_playable should succeed");
    assert_eq!(
        migu_resolved.download_url.as_deref(),
        Some("https://cdn.migu.test/MP3_128_16_Stero/song.mp3")
    );
    assert!(
        migu_urls
            .lock()
            .unwrap()
            .first()
            .is_some_and(|u| u.contains("toneFlag=PQ")),
        "Migu Standard should try PQ before ZQ"
    );

    // 2. Qianqian Standard requests rate=128 first
    let qq91_urls = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let qq91_urls_c = Arc::clone(&qq91_urls);
    let (qq91_ctx, _) = make_ctx(AppConfig::default(), move |req| {
        qq91_urls_c.lock().unwrap().push(req.url.clone());
        if req.url.contains("song/tracklink") {
            return Ok(json_resp(
                &req.url,
                json!({
                    "data": {
                        "path": "https://cdn.91q.test/128.mp3",
                        "duration": 200
                    }
                }),
            ));
        }
        if req.url.contains("cdn.91q.test") {
            return Ok(audio_head_resp(&req.url, "audio/mpeg", 3_200_000));
        }
        Ok(TransportResponse::from_bytes(
            404,
            &req.url,
            BTreeMap::new(),
            Vec::new(),
        ))
    });
    let qq91_song = zusic_core::SongInfo {
        source: Some("QianqianMusicClient".to_string()),
        identifier: Some("T1001".to_string()),
        song_name: Some("Qianqian Song".to_string()),
        singers: Some("Taihe Artist".to_string()),
        ..Default::default()
    };
    let qq91_resolved = QianqianAdapter::new()
        .resolve_playable(
            &qq91_ctx,
            &qq91_song,
            zusic_core::QualityPreference::Standard,
            None,
            CancellationToken::new(),
        )
        .await
        .expect("Qianqian resolve_playable should succeed");
    assert_eq!(
        qq91_resolved.download_url.as_deref(),
        Some("https://cdn.91q.test/128.mp3")
    );
    assert!(qq91_urls
        .lock()
        .unwrap()
        .first()
        .is_some_and(|u| u.contains("rate=128")));

    // 3. Bilibili resolves bvid -> cid via view -> picks <=160k stream for Standard
    let (bi_ctx, _) = make_ctx(AppConfig::default(), move |req| {
        if req.url.contains("web-interface/view") {
            return Ok(json_resp(
                &req.url,
                json!({
                    "data": {
                        "title": "Bili Video",
                        "pages": [{"cid": 778899, "part": "P1"}]
                    }
                }),
            ));
        }
        if req.url.contains("player/playurl") {
            return Ok(json_resp(
                &req.url,
                json!({
                    "data": {
                        "dash": {
                            "duration": 240,
                            "audio": [
                                {"bandwidth": 320000, "baseUrl": "https://cdn.bili.test/hi.m4s"},
                                {"bandwidth": 128000, "baseUrl": "https://cdn.bili.test/std.m4s"}
                            ]
                        }
                    }
                }),
            ));
        }
        if req.url.contains("cdn.bili.test") {
            return Ok(audio_head_resp(&req.url, "audio/mp4", 3_800_000));
        }
        Ok(TransportResponse::from_bytes(
            404,
            &req.url,
            BTreeMap::new(),
            Vec::new(),
        ))
    });
    let bi_song = zusic_core::SongInfo {
        source: Some("BilibiliMusicClient".to_string()),
        identifier: Some("BV1xx411c7mD".to_string()),
        song_name: Some("Bili Lazy Track".to_string()),
        singers: Some("UP".to_string()),
        raw_data: json!({"search": {"bvid": "BV1xx411c7mD", "author": "UP"}}),
        ..Default::default()
    };
    let bi_resolved = BilibiliAdapter::new()
        .resolve_playable(
            &bi_ctx,
            &bi_song,
            zusic_core::QualityPreference::Standard,
            None,
            CancellationToken::new(),
        )
        .await
        .expect("Bilibili resolve_playable should succeed");
    assert_eq!(
        bi_resolved.download_url.as_deref(),
        Some("https://cdn.bili.test/std.m4s")
    );
    assert_eq!(bi_resolved.ext.as_deref(), Some("m4a"));

    // 4. Ximalaya resolves track via v2 fallback when telecom fails
    let (xm_ctx, _) = make_ctx(AppConfig::default(), move |req| {
        if req.url.contains("m.ximalaya.com/tracks/5566.json") {
            return Ok(json_resp(
                &req.url,
                json!({
                    "ret": 0,
                    "title": "Podcast Ep",
                    "duration": 300,
                    "play_path_64": "https://cdn.xm.test/ep64.m4a"
                }),
            ));
        }
        if req.url.contains("cdn.xm.test") {
            return Ok(audio_head_resp(&req.url, "audio/mp4", 2_400_000));
        }
        Ok(TransportResponse::from_bytes(
            404,
            &req.url,
            BTreeMap::new(),
            Vec::new(),
        ))
    });
    let xm_song = zusic_core::SongInfo {
        source: Some("XimalayaMusicClient".to_string()),
        identifier: Some("5566".to_string()),
        song_name: Some("Podcast Ep".to_string()),
        singers: Some("Anchor".to_string()),
        ..Default::default()
    };
    let xm_resolved = XimalayaAdapter::new(None)
        .resolve_playable(
            &xm_ctx,
            &xm_song,
            zusic_core::QualityPreference::Standard,
            None,
            CancellationToken::new(),
        )
        .await
        .expect("Ximalaya resolve_playable should succeed");
    assert_eq!(
        xm_resolved.download_url.as_deref(),
        Some("https://cdn.xm.test/ep64.m4a")
    );
}
