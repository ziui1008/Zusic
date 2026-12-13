//! Cross-language black-box golden vector parity tests against `tests/fixtures/golden/*.json`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;
use tempfile::TempDir;

use zusic_core::{CookieInput, SongInfo};
use zusic_net::{
    clean_lrc, cookies2dict, cookies2string, cookies_pairs_to_string, host_matches_suffix,
    legalize_string, obtain_hostname, MIGU_MUSIC_HOSTS, NETEASE_MUSIC_HOSTS, QQ_MUSIC_HOSTS,
};
use zusic_sources::crypto_kugou::{
    APPID as KUGOU_APPID, CLIENTVER as KUGOU_CLIENTVER,
    SIGNATURE_ANDROID_SECRET as KUGOU_SIG_ANDROID_SECRET,
    SIGNATURE_WEB_SECRET as KUGOU_SIG_WEB_SECRET, SIGN_KEY_SECRET as KUGOU_SIGN_KEY_SECRET,
};
use zusic_sources::crypto_kuwo::{SECRET_KEY_LYRIC, SECRET_KEY_SONG};
use zusic_sources::third_party::sign_qqovo_request;
use zusic_sources::{
    python_json_dumps_ascii, znnu_aes_gcm_decrypt, znnu_sign_params, Credential, EapiCryptoUtils,
    KugouCryptoUtils, KuwoCryptoUtils, MiguAdapter, QQCryptoUtils, QianqianAdapter,
    WeapiCryptoUtils, XimalayaAdapter,
};

fn golden_path(filename: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/golden")
        .join(filename)
}

fn load_golden(filename: &str) -> Value {
    let path = golden_path(filename);
    let raw = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read golden fixture {}: {e}", path.display()));
    serde_json::from_str(&raw)
        .unwrap_or_else(|e| panic!("failed to parse golden fixture {}: {e}", path.display()))
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn decode_base64(input: &str) -> Vec<u8> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        }
    }

    let bytes: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace() && *b != b'=')
        .collect();
    let mut out = Vec::with_capacity((bytes.len() * 3) / 4);
    let mut i = 0;
    while i + 1 < bytes.len() {
        let a = val(bytes[i]).expect("valid base64 char");
        let b = val(bytes[i + 1]).expect("valid base64 char");
        out.push((a << 2) | (b >> 4));
        if i + 2 < bytes.len() {
            let c = val(bytes[i + 2]).expect("valid base64 char");
            out.push((b << 4) | (c >> 2));
            if i + 3 < bytes.len() {
                let d = val(bytes[i + 3]).expect("valid base64 char");
                out.push((c << 6) | d);
            }
        }
        i += 4;
    }
    out
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[test]
fn test_golden_crypto_netease() {
    let fixture = load_golden("crypto_netease.json");

    // 1. EAPI encrypt_params (x2) + python_json_dumps_ascii
    let eapi_cases = fixture["eapi_encrypt_params"].as_array().unwrap();
    assert_eq!(eapi_cases.len(), 2);
    for case in eapi_cases {
        let name = case["name"].as_str().unwrap();
        let url = case["url"].as_str().unwrap();
        let payload = &case["payload"];
        let expected_json = case["expected_payload_json"].as_str().unwrap();
        let expected_hex = case["expected_hex"].as_str().unwrap();

        assert_eq!(
            python_json_dumps_ascii(payload),
            expected_json,
            "EAPI JSON mismatch for {name}"
        );
        assert_eq!(
            EapiCryptoUtils::encrypt_params(url, payload),
            expected_hex,
            "EAPI ciphertext mismatch for {name}"
        );
    }

    // 2. WEAPI aes_encrypt
    for case in fixture["weapi_aes_encrypt"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let plaintext = case["plaintext"].as_str().unwrap();
        let key = case["key"].as_str().unwrap();
        let expected_b64 = case["expected_base64"].as_str().unwrap();
        assert_eq!(
            WeapiCryptoUtils::aes_encrypt(plaintext.as_bytes(), key.as_bytes()),
            expected_b64,
            "WEAPI AES mismatch for {name}"
        );
    }

    // 3. WEAPI rsa_encrypt
    for case in fixture["weapi_rsa_encrypt"].as_array().unwrap() {
        let input = case["input"].as_str().unwrap();
        let pub_key = case["pub_key"].as_str().unwrap();
        let modulus = case["modulus"].as_str().unwrap();
        let expected_hex = case["expected_hex"].as_str().unwrap();
        assert_eq!(
            WeapiCryptoUtils::rsa_encrypt(input, pub_key, modulus),
            expected_hex,
            "WEAPI RSA mismatch"
        );
    }

    // 4. WEAPI encrypt_params (deterministic sec_key cases + random urandom shape check)
    let weapi_cases = fixture["weapi_encrypt_params"].as_array().unwrap();
    assert_eq!(weapi_cases.len(), 3);
    for case in weapi_cases {
        let name = case["name"].as_str().unwrap();
        let payload = &case["payload"];
        let sec_key = case["sec_key"].as_str().unwrap();
        let expected_json = case["expected_payload_json"].as_str().unwrap();
        let expected_params = case["expected_params_base64"].as_str().unwrap();
        let expected_enc_sec_key = case["expected_enc_sec_key"].as_str().unwrap();

        assert_eq!(
            python_json_dumps_ascii(payload),
            expected_json,
            "WEAPI JSON mismatch for {name}"
        );
        let encrypted = WeapiCryptoUtils::encrypt_params_with_key(payload, sec_key);
        assert_eq!(
            encrypted.get("params").map(String::as_str),
            Some(expected_params),
            "WEAPI params mismatch for {name}"
        );
        assert_eq!(
            encrypted.get("encSecKey").map(String::as_str),
            Some(expected_enc_sec_key),
            "WEAPI encSecKey mismatch for {name}"
        );

        let random_enc = WeapiCryptoUtils::encrypt_params(payload);
        assert!(
            random_enc.get("params").is_some_and(|s| !s.is_empty()),
            "WEAPI random encrypt_params missing params for {name}"
        );
        assert!(
            random_enc
                .get("encSecKey")
                .is_some_and(|s| s.len() == 256 && s.chars().all(|c| c.is_ascii_hexdigit())),
            "WEAPI random encrypt_params invalid encSecKey for {name}"
        );
    }
}

#[test]
fn test_golden_crypto_qq() {
    let fixture = load_golden("crypto_qq.json");

    // 1. sign (including unicode "稻香")
    let sign_cases = fixture["sign"].as_array().unwrap();
    assert_eq!(sign_cases.len(), 2);
    for case in sign_cases {
        let name = case["name"].as_str().unwrap();
        let expected = case["expected_sign"].as_str().unwrap();
        let got = QQCryptoUtils::sign(&case["request"]);
        assert!(
            got.starts_with("zzc"),
            "QQ sign missing zzc prefix for {name}"
        );
        assert_eq!(got, expected, "QQ sign mismatch for {name}");
    }

    // 2. hash33
    for case in fixture["hash33"].as_array().unwrap() {
        let s = case["s"].as_str().unwrap();
        let h = case["h"].as_u64().unwrap() as u32;
        let expected = case["expected"].as_u64().unwrap() as u32;
        assert_eq!(
            QQCryptoUtils::hash33(s, h),
            expected,
            "hash33 mismatch for {s}"
        );
    }

    // 3. calc_md5
    for case in fixture["calc_md5"].as_array().unwrap() {
        let parts: Vec<&[u8]> = case["parts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().as_bytes())
            .collect();
        let expected = case["expected"].as_str().unwrap();
        assert_eq!(QQCryptoUtils::calc_md5(&parts), expected);
    }

    // 4. aes_encrypt
    for case in fixture["aes_encrypt"].as_array().unwrap() {
        let key = case["key_utf8"].as_str().unwrap().as_bytes();
        let plaintext = case["plaintext_utf8"].as_str().unwrap().as_bytes();
        let expected_hex = case["expected_hex"].as_str().unwrap();
        let expected_b64 = case["expected_base64"].as_str().unwrap();
        let enc = QQCryptoUtils::aes_encrypt(key, plaintext);
        assert_eq!(encode_hex(&enc), expected_hex);
        assert_eq!(encode_base64(&enc), expected_b64);
    }

    // 5. Credential::from_cookies_dict
    let cred_case = &fixture["credential_from_cookies"];
    let cookies: BTreeMap<String, String> = cred_case["cookies"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
        .collect();
    let cred = Credential::from_cookies_dict(&cookies);
    let exp = &cred_case["expected"];
    assert_eq!(cred.musicid, exp["musicid"].as_i64().unwrap());
    assert_eq!(cred.musickey, exp["musickey"].as_str().unwrap());
    assert_eq!(cred.openid, exp["openid"].as_str().unwrap());
    assert_eq!(cred.str_musicid, exp["str_musicid"].as_str().unwrap());
    assert_eq!(cred.login_type, exp["login_type"].as_i64().unwrap());
}

#[test]
fn test_golden_crypto_kugou() {
    let fixture = load_golden("crypto_kugou.json");

    // Constants
    let c = &fixture["constants"];
    assert_eq!(KUGOU_APPID, c["appid"].as_u64().unwrap());
    assert_eq!(KUGOU_CLIENTVER, c["clientver"].as_u64().unwrap());
    assert_eq!(
        KUGOU_SIG_WEB_SECRET,
        c["signature_web_secret"].as_str().unwrap()
    );
    assert_eq!(
        KUGOU_SIGN_KEY_SECRET,
        c["sign_key_secret"].as_str().unwrap()
    );
    assert_eq!(
        KUGOU_SIG_ANDROID_SECRET,
        c["signature_android_secret"].as_str().unwrap()
    );

    // signature_android
    let sa = &fixture["signature_android"];
    let sa_params: BTreeMap<String, Value> = sa["params"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    assert_eq!(
        KugouCryptoUtils::signature_android(&sa_params, sa["data"].as_str().unwrap()),
        sa["expected"].as_str().unwrap()
    );

    // signature_android_with_secret
    let sas = &fixture["signature_android_with_secret"];
    let sas_params: BTreeMap<String, Value> = sas["params"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    assert_eq!(
        KugouCryptoUtils::signature_android_with_secret(
            &sas_params,
            sas["data"].as_str().unwrap(),
            sas["secret"].as_str().unwrap(),
        ),
        sas["expected"].as_str().unwrap()
    );

    // signature_web
    let sw = &fixture["signature_web"];
    let sw_params: BTreeMap<String, Value> = sw["params"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    assert_eq!(
        KugouCryptoUtils::signature_web(&sw_params),
        sw["expected"].as_str().unwrap()
    );

    // sign_key
    let sk = &fixture["sign_key"];
    let uid = sk["userid"].as_u64().unwrap().to_string();
    assert_eq!(
        KugouCryptoUtils::sign_key(
            sk["hash_value"].as_str().unwrap(),
            sk["mid"].as_str().unwrap(),
            &uid,
            sk["appid"].as_u64().unwrap(),
        ),
        sk["expected"].as_str().unwrap()
    );

    // calculate_mid
    for case in fixture["calculate_mid"].as_array().unwrap() {
        let seed = case["seed"].as_str().unwrap();
        let expected = case["expected"].as_str().unwrap();
        assert_eq!(KugouCryptoUtils::calculate_mid(seed), expected);
    }
}

#[test]
fn test_golden_crypto_kuwo() {
    let fixture = load_golden("crypto_kuwo.json");

    assert_eq!(
        SECRET_KEY_SONG,
        fixture["secret_key_song"].as_str().unwrap().as_bytes()
    );
    assert_eq!(
        SECRET_KEY_LYRIC,
        fixture["secret_key_lyric"].as_str().unwrap().as_bytes()
    );

    // DES64 encrypt_query
    for case in fixture["encrypt_query"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let query = case["query"].as_str().unwrap();
        let expected = case["expected_base64"].as_str().unwrap();
        assert_eq!(
            KuwoCryptoUtils::encrypt_query(query),
            expected,
            "Kuwo encrypt_query mismatch for {name}"
        );
    }

    // build_lyrics_params
    for case in fixture["build_lyrics_params"].as_array().unwrap() {
        let music_id = case["music_id"].as_str().unwrap();
        let is_lyricx = case["is_get_lyricx"].as_bool().unwrap();
        let expected = case["expected_base64"].as_str().unwrap();
        assert_eq!(
            KuwoCryptoUtils::build_lyrics_params(music_id, is_lyricx),
            expected
        );
    }

    // decode_lyrics (zlib + XOR + GB18030)
    for case in fixture["decode_lyrics"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let is_lyricx = case["is_get_lyricx"].as_bool().unwrap();
        let payload = decode_base64(case["payload_base64"].as_str().unwrap());
        let expected_text = case["expected_text"].as_str().unwrap();
        assert_eq!(
            KuwoCryptoUtils::decode_lyrics(&payload, is_lyricx),
            expected_text,
            "Kuwo decode_lyrics mismatch for {name}"
        );
    }

    // convert_raw_lrc
    let crl = &fixture["convert_raw_lrc"];
    assert_eq!(
        KuwoCryptoUtils::convert_raw_lrc(crl["raw_lrc"].as_str().unwrap()),
        crl["expected"].as_str().unwrap()
    );
}

#[test]
fn test_golden_crypto_adapters_inline() {
    let fixture = load_golden("crypto_adapters_inline.json");

    // 1. Migu _decrypt_resp
    let migu = &fixture["migu_decrypt_resp"];
    let raw = decode_base64(migu["raw_base64"].as_str().unwrap());
    let decrypted = MiguAdapter::decrypt_resp_bytes(&raw, &BTreeMap::new()).unwrap();
    assert_eq!(decrypted, migu["expected_json"]);

    let mut sig_headers = BTreeMap::new();
    sig_headers.insert("Signature".to_string(), "1".to_string());
    let decrypted_with_hdr = MiguAdapter::decrypt_resp_bytes(&raw, &sig_headers).unwrap();
    assert_eq!(decrypted_with_hdr, migu["expected_json"]);

    // 2. Qianqian _add_sign_and_ts_to_params
    let qq_qian = &fixture["qianqian_sign"];
    let in_params: BTreeMap<String, String> = qq_qian["params"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
        .collect();
    let expected_params: BTreeMap<String, String> = qq_qian["expected_params"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
        .collect();
    let signed = QianqianAdapter::add_sign_and_ts_to_params_with_ts(
        &in_params,
        qq_qian["timestamp"].as_str().unwrap(),
        qq_qian["secret"].as_str().unwrap(),
    );
    assert_eq!(signed, expected_params);

    // 3. Ximalaya base62, get_xm_sign, decrypt_play_url
    let xm = &fixture["ximalaya"];
    for case in xm["base62"].as_array().unwrap() {
        assert_eq!(
            XimalayaAdapter::base62(case["num"].as_u64().unwrap()),
            case["expected"].as_str().unwrap()
        );
    }
    let xm_sig = &xm["get_xm_sign"];
    assert_eq!(
        XimalayaAdapter::get_xm_sign_with_random(
            xm_sig["now_ms"].as_u64().unwrap(),
            xm_sig["random_hex"].as_str().unwrap(),
        ),
        xm_sig["expected_sign"].as_str().unwrap()
    );
    let xm_url = &xm["decrypt_play_url"];
    assert_eq!(
        XimalayaAdapter::decrypt_play_url(xm_url["encrypted_url"].as_str().unwrap()),
        xm_url["expected_url"].as_str().unwrap()
    );

    // 4. NetEase znnu HMAC + AES-GCM
    let znnu = &fixture["netease_znnu"];
    let znnu_params: BTreeMap<String, String> = znnu["params"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
        .collect();
    let sig = znnu_sign_params(
        znnu["hmac_secret"].as_str().unwrap().as_bytes(),
        &znnu_params,
        znnu["timestamp"].as_i64().unwrap(),
        znnu["domain"].as_str().unwrap(),
    );
    assert_eq!(sig, znnu["expected_signature"].as_str().unwrap());

    let gcm = &znnu["aes_gcm"];
    let key = decode_base64(gcm["key_base64"].as_str().unwrap());
    let iv = decode_base64(gcm["iv_base64"].as_str().unwrap());
    let ct = decode_base64(gcm["ciphertext_base64"].as_str().unwrap());
    let tag = decode_base64(gcm["tag_base64"].as_str().unwrap());
    let pt = znnu_aes_gcm_decrypt(&key, &iv, &ct, &tag).unwrap();
    assert_eq!(
        String::from_utf8(pt).unwrap(),
        gcm["expected_plaintext"].as_str().unwrap()
    );

    // 5. QQ/Kugou qqovo HMAC-SHA256
    let qqovo = &fixture["qqovo"];
    let (payload, qqovo_sig) = sign_qqovo_request(
        qqovo["api_sign_key"].as_str().unwrap(),
        qqovo["url"].as_str().unwrap(),
        qqovo["timestamp"].as_str().unwrap(),
        qqovo["nonce"].as_str().unwrap(),
    );
    assert_eq!(payload, qqovo["expected_payload"].as_str().unwrap());
    assert_eq!(qqovo_sig, qqovo["expected_signature"].as_str().unwrap());
}

#[test]
fn test_golden_text_and_paths() {
    let fixture = load_golden("text_and_paths.json");

    // 1. clean_lrc
    for case in fixture["clean_lrc"].as_array().unwrap() {
        let input = case["input"].as_str().unwrap();
        let expected = case["expected"].as_str().unwrap();
        assert_eq!(clean_lrc(Some(input)), expected);
    }

    // 2. legalize_string
    for case in fixture["legalize_string"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let input = case["input"].as_str().unwrap();
        let fit_gbk = case["fit_gbk"].as_bool().unwrap();
        let max_len = case["max_len"].as_u64().unwrap() as usize;
        let expected = case["expected"].as_str().unwrap();
        assert_eq!(
            legalize_string(input, fit_gbk, max_len, true, "NULL"),
            expected,
            "legalize_string mismatch for {name}"
        );
    }

    // 3. cookies2dict / cookies2string
    for case in fixture["cookies"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let input = case["input"].as_str().unwrap();
        let expected_dict: BTreeMap<String, String> = case["expected_dict"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
            .collect();
        let got_dict = cookies2dict(Some(&CookieInput::Raw(input.to_string())));
        assert_eq!(got_dict, expected_dict, "cookies2dict mismatch for {name}");

        let ordered_pairs: Vec<(String, String)> = case["expected_dict"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string()))
            .collect();
        assert_eq!(
            cookies_pairs_to_string(&ordered_pairs),
            case["expected_string_from_dict"].as_str().unwrap(),
            "cookies_pairs_to_string mismatch for {name}"
        );
        if name == "json_str" || name == "blank" {
            assert_eq!(
                cookies2string(Some(&CookieInput::Raw(input.to_string()))).unwrap(),
                case["expected_string_from_dict"].as_str().unwrap(),
                "cookies2string mismatch for {name}"
            );
        }
    }

    // 4. obtain_hostname / host_matches_suffix
    for case in fixture["hosts"].as_array().unwrap() {
        let url = case["url"].as_str().unwrap();
        let host = obtain_hostname(url);
        assert_eq!(
            host.as_deref(),
            Some(case["expected_host"].as_str().unwrap())
        );
        if let Some(m) = case["matches_netease"].as_bool() {
            assert_eq!(host_matches_suffix(host.as_deref(), NETEASE_MUSIC_HOSTS), m);
        }
        if let Some(m) = case["matches_qq"].as_bool() {
            assert_eq!(host_matches_suffix(host.as_deref(), QQ_MUSIC_HOSTS), m);
        }
        if let Some(m) = case["matches_migu"].as_bool() {
            assert_eq!(host_matches_suffix(host.as_deref(), MIGU_MUSIC_HOSTS), m);
        }
    }

    // 5. SongInfo::save_path golden cases + zero mkdir side effects
    let golden_out_dir = Path::new("C:\\musicdl_golden_out");
    let pre_exists = golden_out_dir.exists();
    for case in fixture["song_info_save_path"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let song = SongInfo {
            song_name: case["song_name"].as_str().map(str::to_string),
            identifier: case["identifier"].as_str().map(str::to_string),
            ext: case["ext"].as_str().map(str::to_string),
            work_dir: case["work_dir"].as_str().unwrap().to_string(),
            parent_folder: case["parent_folder"].as_str().map(str::to_string),
            ..Default::default()
        };
        let got = song.save_path();
        let expected = case["expected_save_path"].as_str().map(str::to_string);
        assert_eq!(got, expected, "save_path mismatch for {name}");
        if let Some(exp_len) = case["expected_len"].as_u64() {
            assert_eq!(
                got.as_ref().unwrap().chars().count(),
                exp_len as usize,
                "save_path length mismatch for {name}"
            );
        }
    }
    if !pre_exists {
        assert!(
            !golden_out_dir.exists(),
            "SongInfo::save_path must never create directories on disk"
        );
    }

    // 6. legalize_path_length golden cases
    for case in fixture["legalize_path_length"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let got = SongInfo::legalize_path_length(
            case["raw_path"].as_str().unwrap(),
            case["max_path"].as_u64().unwrap() as usize,
            case["keep_ext"].as_bool().unwrap(),
            case["with_hash_suffix"].as_bool().unwrap(),
        );
        assert_eq!(
            got.as_deref(),
            Some(case["expected"].as_str().unwrap()),
            "legalize_path_length mismatch for {name}"
        );
    }

    // 7. Extra TempDir no-mkdir & collision (1)/(2) verification
    let tmp = TempDir::new().unwrap();
    let uncreated = tmp.path().join("never_created_by_save_path");
    let uncreated_song = SongInfo {
        song_name: Some("Sunny Day".to_string()),
        identifier: Some("id001".to_string()),
        ext: Some("mp3".to_string()),
        work_dir: uncreated.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let computed = uncreated_song.save_path().unwrap();
    assert!(!uncreated.exists(), "save_path must not create work_dir");
    assert_eq!(
        Path::new(&computed).file_name().and_then(|s| s.to_str()),
        Some("Sunny Day - id001.mp3")
    );

    let out_dir = tmp.path().join("collisions");
    fs::create_dir_all(&out_dir).unwrap();
    let base_song = SongInfo {
        song_name: Some("Track".to_string()),
        identifier: Some("101".to_string()),
        ext: Some("flac".to_string()),
        work_dir: out_dir.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let p0 = base_song.save_path().unwrap();
    assert_eq!(
        Path::new(&p0).file_name().and_then(|s| s.to_str()),
        Some("Track - 101.flac")
    );
    fs::write(&p0, b"a").unwrap();

    let p1 = base_song.save_path().unwrap();
    assert_eq!(
        Path::new(&p1).file_name().and_then(|s| s.to_str()),
        Some("Track - 101 (1).flac")
    );
    fs::write(&p1, b"b").unwrap();

    let p2 = base_song.save_path().unwrap();
    assert_eq!(
        Path::new(&p2).file_name().and_then(|s| s.to_str()),
        Some("Track - 101 (2).flac")
    );
}
