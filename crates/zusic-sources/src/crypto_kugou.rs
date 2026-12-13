//! Kugou Music cryptographic and device-signing helpers.

use std::collections::BTreeMap;

use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use md5::{Digest, Md5};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use zusic_core::{AppError, CookieInput, ErrorCode, RequestOverrides, RequestPhase};
use zusic_net::{resp2json, HttpClient, HttpRequestOptions};

use crate::base::build_url_with_query;
use crate::crypto_qq::rsa_encrypt_pkcs1_pem;

type Aes128CbcEnc = cbc::Encryptor<aes::Aes128>;
type Aes128CbcDec = cbc::Decryptor<aes::Aes128>;

pub const IS_LITE: bool = true;
pub const APPID: u64 = 3116;
pub const CLIENTVER: u64 = 11440;
pub const MUSIC_QUALITIES: &[&str] = &[
    "viper_tape",
    "viper_clear",
    "viper_atmos",
    "flac",
    "high",
    "320",
    "128",
];
pub const HIGH320K_QUALITIES: &[&str] = &["320", "128"];
pub const STANDARD_QUALITIES: &[&str] = &["128"];
pub const SIGNATURE_WEB_SECRET: &str = "NVPh5oo715z5DIWAeQlhMDsWXXQV4hwt";
pub const SIGN_KEY_SECRET: &str = "185672dd44712f60bb1736df5a377e82";
pub const SIGNATURE_ANDROID_SECRET: &str = "LnT6xpN3khm36zse0QzvmgTZ3waWdRSA";
pub const PUBLIC_RSA_KEY: &str = "-----BEGIN PUBLIC KEY-----
MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQDECi0Np2UR87scwrvTr72L6oO0
1rBbbBPriSDFPxr3Z5syug0O24QyQO8bg27+0+4kBzTBTBOZ/WWU0WryL1JSXRTX
LgFVxtzIY41Pe7lPOgsfTCn5kZcvKhYKJesKnnJDNr5/abvTGf+rHG3YRwsCHcQ0
8/q6ifSioBszvb3QiwIDAQAB
-----END PUBLIC KEY-----";

pub struct KugouCryptoUtils;

impl KugouCryptoUtils {
    pub fn md5_hex_bytes(data: &[u8]) -> String {
        let mut hasher = Md5::new();
        hasher.update(data);
        hex::encode(hasher.finalize())
    }

    pub fn md5_hex(data: &str) -> String {
        Self::md5_hex_bytes(data.as_bytes())
    }

    pub fn md5_hex_value(val: &Value) -> String {
        match val {
            Value::Object(_) | Value::Array(_) => {
                let s = serde_json::to_string(val).unwrap_or_default();
                Self::md5_hex(&s)
            }
            Value::String(s) => Self::md5_hex(s),
            other => Self::md5_hex(&other.to_string()),
        }
    }

    pub fn random_string(length: usize) -> String {
        const CHARS: &[u8] = b"1234567890ABCDEFGHIJKLMNOPQRSTUVWXYZ";
        (0..length)
            .map(|_| CHARS[fastrand::usize(..CHARS.len())] as char)
            .collect()
    }

    pub fn calculate_mid(seed: &str) -> String {
        let mut hasher = Md5::new();
        hasher.update(seed.as_bytes());
        let digest: [u8; 16] = hasher.finalize().into();
        u128::from_be_bytes(digest).to_string()
    }

    pub fn rsa_encrypt_pkcs1(data: &Value, public_key_pem: &str) -> Result<String, AppError> {
        let raw = match data {
            Value::Object(_) | Value::Array(_) => {
                serde_json::to_string(data).unwrap_or_default().into_bytes()
            }
            Value::String(s) => s.as_bytes().to_vec(),
            other => other.to_string().into_bytes(),
        };
        let enc = rsa_encrypt_pkcs1_pem(&raw, public_key_pem)?;
        Ok(hex::encode(enc))
    }

    fn format_param_value(val: &Value) -> String {
        match val {
            Value::Object(_) | Value::Array(_) => serde_json::to_string(val).unwrap_or_default(),
            Value::String(s) => s.clone(),
            Value::Null => "None".to_string(),
            Value::Bool(true) => "True".to_string(),
            Value::Bool(false) => "False".to_string(),
            Value::Number(n) => n.to_string(),
        }
    }

    pub fn signature_android(params: &BTreeMap<String, Value>, data: &str) -> String {
        Self::signature_android_with_secret(params, data, SIGNATURE_ANDROID_SECRET)
    }

    pub fn signature_android_with_secret(
        params: &BTreeMap<String, Value>,
        data: &str,
        secret: &str,
    ) -> String {
        let mut params_string = String::new();
        for (k, v) in params {
            params_string.push_str(k);
            params_string.push('=');
            params_string.push_str(&Self::format_param_value(v));
        }
        Self::md5_hex(&format!("{secret}{params_string}{data}{secret}"))
    }

    pub fn signature_web(params: &BTreeMap<String, Value>) -> String {
        let mut params_string = String::new();
        for (k, v) in params {
            params_string.push_str(k);
            params_string.push('=');
            params_string.push_str(&Self::format_param_value(v));
        }
        Self::md5_hex(&format!(
            "{SIGNATURE_WEB_SECRET}{params_string}{SIGNATURE_WEB_SECRET}"
        ))
    }

    pub fn sign_key(hash_value: &str, mid: &str, userid: &str, appid: u64) -> String {
        let uid = if userid.is_empty() { "0" } else { userid };
        Self::md5_hex(&format!("{hash_value}{SIGN_KEY_SECRET}{appid}{mid}{uid}"))
    }

    pub fn init_device(cookies: Option<&BTreeMap<String, String>>) -> BTreeMap<String, String> {
        let mut ck = cookies.cloned().unwrap_or_default();
        let guid = Uuid::new_v4().to_string();
        let mid = Self::calculate_mid(&guid);
        ck.insert("KUGOU_API_GUID".to_string(), guid);
        ck.insert("KUGOU_API_MID".to_string(), mid);
        ck.insert("KUGOU_API_MAC".to_string(), Self::random_string(12));
        ck.insert("KUGOU_API_DEV".to_string(), Self::random_string(16));
        ck
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn send_request_bytes(
        http_client: &HttpClient,
        is_post: bool,
        path: &str,
        params: Option<BTreeMap<String, Value>>,
        data: Option<Value>,
        extra_headers: Option<&BTreeMap<String, String>>,
        encrypt_type: &str,
        base_url: &str,
        encrypt_key: bool,
        not_sign: bool,
        cookies: Option<&BTreeMap<String, String>>,
        cookies_override: Option<&BTreeMap<String, String>>,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
        source_id: &str,
    ) -> Result<Vec<u8>, AppError> {
        if cancel.is_cancelled() {
            return Err(AppError::cancelled(
                "Kugou request cancelled",
                Some(source_id),
            ));
        }

        let clienttime = chrono::Utc::now().timestamp();
        let mut used_cookies = cookies.cloned().unwrap_or_default();
        if let Some(ov) = cookies_override {
            for (k, v) in ov {
                used_cookies.insert(k.clone(), v.clone());
            }
        }

        let token = used_cookies.get("token").cloned().unwrap_or_default();
        let dfid = used_cookies
            .get("dfid")
            .cloned()
            .unwrap_or_else(|| "-".to_string());
        let userid = used_cookies
            .get("userid")
            .cloned()
            .unwrap_or_else(|| "0".to_string());
        let mid = used_cookies
            .get("KUGOU_API_MID")
            .cloned()
            .unwrap_or_else(|| "-".to_string());

        let mut merged_params = BTreeMap::new();
        merged_params.insert("dfid".to_string(), json!(dfid));
        merged_params.insert("mid".to_string(), json!(mid));
        merged_params.insert("uuid".to_string(), json!("-"));
        merged_params.insert("appid".to_string(), json!(APPID));
        merged_params.insert("clientver".to_string(), json!(CLIENTVER));
        merged_params.insert("clienttime".to_string(), json!(clienttime));
        if !token.is_empty() {
            merged_params.insert("token".to_string(), json!(token));
        }
        if !userid.is_empty() && userid != "0" {
            merged_params.insert("userid".to_string(), json!(userid));
        }
        if let Some(p) = params {
            for (k, v) in p {
                merged_params.insert(k, v);
            }
        }

        if encrypt_key {
            let hash_val = merged_params
                .get("hash")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let mid_val = Self::format_param_value(
                merged_params
                    .get("mid")
                    .unwrap_or(&Value::String("-".into())),
            );
            let uid_val = merged_params
                .get("userid")
                .map(Self::format_param_value)
                .unwrap_or_else(|| "0".to_string());
            let appid_val = merged_params
                .get("appid")
                .and_then(|v| v.as_u64())
                .unwrap_or(APPID);
            let key_sig = Self::sign_key(&hash_val, &mid_val, &uid_val, appid_val);
            merged_params.insert("key".to_string(), Value::String(key_sig));
        }

        let (data_str, body) = match data {
            Some(Value::Object(_)) | Some(Value::Array(_)) => {
                let s = serde_json::to_string(data.as_ref().unwrap()).unwrap_or_default();
                (s.clone(), Some(s.into_bytes()))
            }
            Some(Value::String(s)) => (s.clone(), Some(s.into_bytes())),
            Some(other) => {
                let s = other.to_string();
                (s.clone(), Some(s.into_bytes()))
            }
            None => (String::new(), None),
        };

        if not_sign {
            merged_params.remove("signature");
        } else if !merged_params.contains_key("signature") {
            let sig = if encrypt_type == "web" {
                Self::signature_web(&merged_params)
            } else {
                Self::signature_android(&merged_params, &data_str)
            };
            merged_params.insert("signature".to_string(), Value::String(sig));
        }

        let clienttime_str = merged_params
            .get("clienttime")
            .map(Self::format_param_value)
            .unwrap_or_else(|| clienttime.to_string());

        let mut headers = BTreeMap::new();
        headers.insert(
            "User-Agent".to_string(),
            "Android15-1070-11083-46-0-DiscoveryDRADProtocol-wifi".to_string(),
        );
        headers.insert("dfid".to_string(), dfid);
        headers.insert("clienttime".to_string(), clienttime_str);
        headers.insert("mid".to_string(), mid);
        headers.insert("kg-rc".to_string(), "1".to_string());
        headers.insert("kg-thash".to_string(), "5d816a0".to_string());
        headers.insert("kg-rec".to_string(), "1".to_string());
        headers.insert(
            "kg-rf".to_string(),
            "B9EDA08A64250DEFFBCADDEE00F8F25F".to_string(),
        );
        if body.is_some() {
            headers.insert("Content-Type".to_string(), "application/json".to_string());
        }
        if let Some(eh) = extra_headers {
            for (k, v) in eh {
                headers.insert(k.clone(), v.clone());
            }
        }

        let pairs: Vec<(String, String)> = merged_params
            .iter()
            .map(|(k, v)| (k.clone(), Self::format_param_value(v)))
            .collect();
        let pair_refs: Vec<(&str, &str)> = pairs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let full_url = build_url_with_query(&format!("{base_url}{path}"), pair_refs);

        let opts = HttpRequestOptions {
            source_id: Some(source_id.to_string()),
            phase: RequestPhase::Parse,
            base_headers: headers,
            base_cookies: Some(CookieInput::Map(used_cookies)),
            request_overrides: request_overrides.cloned(),
            body,
            ..Default::default()
        };
        let resp = if is_post {
            http_client.post(&full_url, opts, cancel.clone()).await?
        } else {
            http_client.get(&full_url, opts, cancel.clone()).await?
        };

        resp.bytes().await
    }

    pub async fn register_device(
        http_client: &HttpClient,
        cookies: Option<&BTreeMap<String, String>>,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
        source_id: &str,
    ) -> Result<Value, AppError> {
        let ck = cookies.cloned().unwrap_or_default();
        let guid = ck
            .get("KUGOU_API_GUID")
            .cloned()
            .unwrap_or_else(|| Uuid::new_v4().to_string());

        let data_map = json!({
            "availableRamSize": 4983533568_u64,
            "availableRomSize": 48114719_u64,
            "availableSDSize": 48114717_u64,
            "basebandVer": "",
            "batteryLevel": 100,
            "batteryStatus": 3,
            "brand": "Redmi",
            "buildSerial": "unknown",
            "device": "marble",
            "imei": guid,
            "imsi": "",
            "manufacturer": "Xiaomi",
            "uuid": guid,
            "accelerometerValue": "",
            "gravity": false,
            "gravityValue": "",
            "gyroscope": false,
            "gyroscopeValue": "",
            "light": false,
            "lightValue": "",
            "magnetic": false,
            "magneticValue": "",
            "orientation": false,
            "orientationValue": "",
            "pressure": false,
            "pressureValue": "",
            "step_counter": false,
            "step_counterValue": "",
            "temperature": false,
            "temperatureValue": "",
            "accelerometer": false,
        });

        let aes_key = Self::random_string(6).to_ascii_lowercase();
        let key_hash = Self::md5_hex(&aes_key);
        let encrypt_key = &key_hash.as_bytes()[..16];
        let encrypt_iv = &key_hash.as_bytes()[16..32];

        let raw = serde_json::to_string(&data_map)
            .unwrap_or_default()
            .into_bytes();
        let mut buf = vec![0u8; raw.len() + 16];
        buf[..raw.len()].copy_from_slice(&raw);
        let cipher =
            Aes128CbcEnc::new_from_slices(encrypt_key, encrypt_iv).expect("16-byte key and IV");
        let enc = cipher
            .encrypt_padded_mut::<Pkcs7>(&mut buf, raw.len())
            .expect("PKCS7 buffer large enough");

        let p_payload = json!({
            "aes": aes_key,
            "uid": ck.get("userid").map(|s| s.as_str()).unwrap_or("0"),
            "token": ck.get("token").map(|s| s.as_str()).unwrap_or(""),
        });
        let p = Self::rsa_encrypt_pkcs1(&p_payload, PUBLIC_RSA_KEY)?;

        let mut params = BTreeMap::new();
        params.insert("part".to_string(), json!(1));
        params.insert("platid".to_string(), json!(1));
        params.insert("p".to_string(), json!(p));

        let resp_raw = Self::send_request_bytes(
            http_client,
            true,
            "/risk/v2/r_register_dev",
            Some(params),
            Some(Value::String(BASE64_STANDARD.encode(enc))),
            None,
            "android",
            "https://userservice.kugou.com",
            false,
            false,
            Some(&ck),
            None,
            request_overrides,
            cancel,
            source_id,
        )
        .await?;

        if let Ok(text) = std::str::from_utf8(&resp_raw) {
            if text.starts_with('{') {
                if let Ok(val) = serde_json::from_str::<Value>(text) {
                    return Ok(val);
                }
            }
        }

        let mut dec_buf = resp_raw;
        let dec_cipher =
            Aes128CbcDec::new_from_slices(encrypt_key, encrypt_iv).expect("16-byte key and IV");
        let dec = dec_cipher
            .decrypt_padded_mut::<Pkcs7>(&mut dec_buf)
            .map_err(|e| {
                AppError::new(
                    ErrorCode::ParseFailed,
                    format!("Failed to decrypt Kugou device registration: {e}"),
                )
            })?;
        Ok(resp2json(dec))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn get_song_url(
        http_client: &HttpClient,
        hash_value: &str,
        album_id: u64,
        album_audio_id: u64,
        quality: &str,
        free_part: bool,
        cookies: Option<&BTreeMap<String, String>>,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
        source_id: &str,
    ) -> Result<Value, AppError> {
        let mut params = BTreeMap::new();
        params.insert("album_id".to_string(), json!(album_id));
        params.insert("area_code".to_string(), json!(1));
        params.insert("hash".to_string(), json!(hash_value.to_ascii_lowercase()));
        params.insert("ssa_flag".to_string(), json!("is_fromtrack"));
        params.insert("version".to_string(), json!(11436));
        params.insert("page_id".to_string(), json!(967177915));
        params.insert("quality".to_string(), json!(quality));
        params.insert("album_audio_id".to_string(), json!(album_audio_id));
        params.insert("behavior".to_string(), json!("play"));
        params.insert("pid".to_string(), json!(411));
        params.insert("cmd".to_string(), json!(26));
        params.insert("pidversion".to_string(), json!(3001));
        params.insert(
            "IsFreePart".to_string(),
            json!(if free_part { 1 } else { 0 }),
        );
        params.insert(
            "ppage_id".to_string(),
            json!("356753938,823673182,967485191"),
        );
        params.insert("cdnBackup".to_string(), json!(1));
        params.insert("kcard".to_string(), json!(0));
        params.insert("module".to_string(), json!(""));

        let mut extra_headers = BTreeMap::new();
        extra_headers.insert("x-router".to_string(), "trackercdn.kugou.com".to_string());

        let mut cookies_ov = BTreeMap::new();
        let has_user_dfid = cookies
            .and_then(|m| m.get("dfid"))
            .is_some_and(|v| !v.trim().is_empty());
        if !has_user_dfid {
            cookies_ov.insert("dfid".to_string(), Self::random_string(24));
        }

        let bytes = Self::send_request_bytes(
            http_client,
            false,
            "/v5/url",
            Some(params),
            None,
            Some(&extra_headers),
            "android",
            "https://gateway.kugou.com",
            true,
            false,
            cookies,
            Some(&cookies_ov),
            request_overrides,
            cancel,
            source_id,
        )
        .await?;

        Ok(resp2json(&bytes))
    }
}
