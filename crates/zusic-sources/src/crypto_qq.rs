//! QQ Music cryptographic, QIMEI, credential, and request signing helpers.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use aes::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyIvInit};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use chrono::{Duration as ChronoDuration, Local};
use md5::{Digest as Md5Digest, Md5};
use num_bigint::BigUint;
use rsa::pkcs8::DecodePublicKey;
use rsa::traits::PublicKeyParts;
use rsa::RsaPublicKey;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha1::Sha1;
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use zusic_core::{AppError, ErrorCode, RequestOverrides, RequestPhase};
use zusic_net::{resp2json, HttpClient, HttpRequestOptions};

type Aes128CbcEnc = cbc::Encryptor<aes::Aes128>;

pub const SECRET: &str = "ZdJqM15EeO2zWc08";
pub const APP_KEY: &str = "0AND0HD6FE4HY80F";
pub const DEFAULT_Q36: &str = "6c9d3cd110abca9b16311cee10001e717614";

pub const PUBLIC_KEY: &str = "-----BEGIN PUBLIC KEY-----
MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQDEIxgwoutfwoJxcGQeedgP7FG9
qaIuS0qzfR8gWkrkTZKM2iWHn2ajQpBRZjMSoSf6+KJGvar2ORhBfpDXyVtZCKpq
LQ+FLkpncClKVIrBwv6PHyUvuCb0rIarmgDnzkfQAqVufEtR64iazGDKatvJ9y6B
9NMbHddGSAUmRTCrHQIDAQAB
-----END PUBLIC KEY-----";

pub const SORTED_QUALITIES: &[(&str, &str)] = &[
    ("AI00", ".flac"),
    ("Q000", ".flac"),
    ("Q001", ".flac"),
    ("F000", ".flac"),
    ("O801", ".ogg"),
    ("O800", ".ogg"),
    ("O600", ".ogg"),
    ("O400", ".ogg"),
    ("M800", ".mp3"),
    ("M500", ".mp3"),
    ("C600", ".m4a"),
    ("C400", ".m4a"),
    ("C200", ".m4a"),
];
pub const HIGH320K_SORTED_QUALITIES: &[(&str, &str)] = &[
    ("M800", ".mp3"),
    ("M500", ".mp3"),
    ("C600", ".m4a"),
    ("C400", ".m4a"),
    ("C200", ".m4a"),
];
pub const STANDARD_SORTED_QUALITIES: &[(&str, &str)] =
    &[("M500", ".mp3"), ("C400", ".m4a"), ("C200", ".m4a")];

pub const ENCRYPTED_SORTED_QUALITIES: &[(&str, &str)] = &[
    ("AIM0", ".mflac"),
    ("Q0M0", ".mflac"),
    ("Q0M1", ".mflac"),
    ("F0M0", ".mflac"),
    ("O801", ".mgg"),
    ("O800", ".mgg"),
    ("O6M0", ".mgg"),
    ("O4M0", ".mgg"),
];

pub const VKEYS_QUALITIES: &[u32] = &[11, 10, 9, 8, 7, 6, 4];
pub const HIGH320K_VKEYS_QUALITIES: &[u32] = &[8, 7, 6, 4];
pub const STANDARD_VKEYS_QUALITIES: &[u32] = &[4, 6];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QimeiResult {
    pub q16: String,
    pub q36: String,
}

impl Default for QimeiResult {
    fn default() -> Self {
        Self {
            q16: String::new(),
            q36: DEFAULT_Q36.to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct OSVersion {
    pub incremental: String,
    pub release: String,
    pub codename: String,
    pub sdk: u32,
}

impl Default for OSVersion {
    fn default() -> Self {
        Self {
            incremental: "5891938".to_string(),
            release: "10".to_string(),
            codename: "REL".to_string(),
            sdk: 29,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Device {
    pub display: String,
    pub product: String,
    pub device: String,
    pub board: String,
    pub model: String,
    pub fingerprint: String,
    pub boot_id: String,
    pub proc_version: String,
    pub imei: String,
    pub brand: String,
    pub bootloader: String,
    pub base_band: String,
    pub version: OSVersion,
    pub sim_info: String,
    pub os_type: String,
    pub mac_address: String,
    pub wifi_bssid: String,
    pub wifi_ssid: String,
    pub android_id: String,
    pub apn: String,
    pub vendor_name: String,
    pub vendor_os_name: String,
    pub qimei: Option<String>,
}

impl Default for Device {
    fn default() -> Self {
        let rand6 = fastrand::u32(100_000..=999_999);
        let rand7 = fastrand::u32(1_000_000..=9_999_999);
        let suffix: String = (0..8)
            .map(|_| {
                let chars = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
                chars[fastrand::usize(..chars.len())] as char
            })
            .collect();
        let mut digits = [0u8; 14];
        for d in &mut digits {
            *d = fastrand::u8(0..=9);
        }
        let sum: u32 = digits
            .iter()
            .enumerate()
            .map(|(i, &x)| {
                let x = x as u32;
                if i % 2 == 0 {
                    (x * 2) / 10 + (x * 2) % 10
                } else {
                    x
                }
            })
            .sum();
        let check = (sum * 9) % 10;
        let mut imei = String::with_capacity(15);
        for d in digits {
            imei.push((b'0' + d) as char);
        }
        imei.push((b'0' + check as u8) as char);

        let mut aid_bytes = [0u8; 8];
        for b in &mut aid_bytes {
            *b = fastrand::u8(..);
        }

        Self {
            display: format!("QMAPI.{rand6}.001"),
            product: "iarim".to_string(),
            device: "sagit".to_string(),
            board: "eomam".to_string(),
            model: "MI 6".to_string(),
            fingerprint: format!(
                "xiaomi/iarim/sagit:10/eomam.200122.001/{rand7}:user/release-keys"
            ),
            boot_id: Uuid::new_v4().to_string(),
            proc_version: format!("Linux 5.4.0-54-generic-{suffix} (android-build@google.com)"),
            imei,
            brand: "Xiaomi".to_string(),
            bootloader: "U-boot".to_string(),
            base_band: String::new(),
            version: OSVersion::default(),
            sim_info: "T-Mobile".to_string(),
            os_type: "android".to_string(),
            mac_address: "00:50:56:C0:00:08".to_string(),
            wifi_bssid: "00:50:56:C0:00:08".to_string(),
            wifi_ssid: "<unknown ssid>".to_string(),
            android_id: hex::encode(aid_bytes),
            apn: "wifi".to_string(),
            vendor_name: "MIUI".to_string(),
            vendor_os_name: "qmapi".to_string(),
            qimei: None,
        }
    }
}

fn safe_int(val: Option<&str>, default: i64, strip_non_digits: bool) -> i64 {
    let Some(raw) = val else {
        return default;
    };
    let mut text = raw.trim().to_string();
    if text.is_empty() {
        return default;
    }
    if strip_non_digits {
        text = text.chars().filter(char::is_ascii_digit).collect();
        if text.is_empty() {
            return default;
        }
    }
    text.parse::<i64>().unwrap_or(default)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Credential {
    pub openid: String,
    pub refresh_token: String,
    pub access_token: String,
    pub expired_at: i64,
    pub musicid: i64,
    pub musickey: String,
    pub unionid: String,
    pub str_musicid: String,
    pub refresh_key: String,
    pub encrypt_uin: String,
    pub login_type: i64,
    pub extra_fields: BTreeMap<String, String>,
}

impl Credential {
    pub fn from_cookies_dict(cookies: &BTreeMap<String, String>) -> Self {
        let get = |keys: &[&str]| -> String {
            for &k in keys {
                if let Some(v) = cookies.get(k) {
                    if !v.is_empty() {
                        return v.clone();
                    }
                }
            }
            String::new()
        };

        let raw_musicid = get(&["musicid", "uin"]);
        let parsed_musicid = safe_int(Some(&raw_musicid), 0, true);
        let musickey = get(&["musickey", "qqmusic_key"]);
        let raw_login_type = get(&["loginType", "tmeLoginType"]);
        let mut login_type = safe_int(Some(&raw_login_type), 0, false);
        if login_type == 0 {
            login_type = if musickey.starts_with("W_X") { 1 } else { 2 };
        }
        let exp_str = get(&["expired_at", "psrf_access_token_expiresAt"]);

        Self {
            openid: get(&["openid", "psrf_qqopenid", "wxopenid"]),
            refresh_token: get(&["refresh_token", "psrf_qqrefresh_token", "wxrefresh_token"]),
            access_token: get(&["access_token", "psrf_qqaccess_token", "wxaccess_token"]),
            expired_at: safe_int(Some(&exp_str), 0, false),
            musicid: parsed_musicid,
            musickey,
            unionid: get(&["unionid", "psrf_qqunionid", "wxunionid"]),
            str_musicid: {
                let s = get(&["str_musicid"]);
                if s.is_empty() {
                    raw_musicid
                } else {
                    s
                }
            },
            refresh_key: get(&["refresh_key"]),
            encrypt_uin: get(&["encryptUin"]),
            login_type,
            extra_fields: cookies.clone(),
        }
    }
}

type CachedQimei = Option<(QimeiResult, Option<std::time::Instant>)>;

struct QimeiCacheEntry {
    client: Weak<HttpClient>,
    lock: Arc<AsyncMutex<CachedQimei>>,
}

static QIMEI_CACHE: OnceLock<Mutex<Vec<(usize, QimeiCacheEntry)>>> = OnceLock::new();
static QIMEI_DISK_PATH_OVERRIDE: OnceLock<Mutex<Option<std::path::PathBuf>>> = OnceLock::new();

const QIMEI_DISK_TTL_SECS: f64 = 7.0 * 24.0 * 3600.0;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedQimei {
    q16: String,
    q36: String,
    saved_at: f64,
}

fn qimei_cache() -> &'static Mutex<Vec<(usize, QimeiCacheEntry)>> {
    QIMEI_CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

fn qimei_disk_path() -> Option<std::path::PathBuf> {
    let guard = QIMEI_DISK_PATH_OVERRIDE
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(ref p) = *guard {
        return Some(p.clone());
    }
    #[cfg(test)]
    {
        None
    }
    #[cfg(not(test))]
    {
        Some(zusic_core::default_qimei_cache_path())
    }
}

fn load_persisted_qimei() -> Option<QimeiResult> {
    let path = qimei_disk_path()?;
    let raw = std::fs::read_to_string(&path).ok()?;
    let entry: PersistedQimei = serde_json::from_str(&raw).ok()?;
    let now = zusic_core::now_epoch_seconds();
    if entry.q36.trim().is_empty()
        || entry.q36 == DEFAULT_Q36
        || now - entry.saved_at > QIMEI_DISK_TTL_SECS
        || entry.saved_at > now + 3600.0
    {
        return None;
    }
    Some(QimeiResult {
        q16: entry.q16,
        q36: entry.q36,
    })
}

fn save_persisted_qimei(res: &QimeiResult) {
    if res.q36.trim().is_empty() || res.q36 == DEFAULT_Q36 {
        return;
    }
    let Some(path) = qimei_disk_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    let payload = PersistedQimei {
        q16: res.q16.clone(),
        q36: res.q36.clone(),
        saved_at: zusic_core::now_epoch_seconds(),
    };
    if let Ok(text) = serde_json::to_string_pretty(&payload) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

pub struct QQCryptoUtils;

impl QQCryptoUtils {
    pub const VERSION: &'static str = "13.2.5.8";
    pub const VERSION_CODE: u64 = 13020508;
    pub const ENDPOINT: &'static str = "https://u.y.qq.com/cgi-bin/musicu.fcg";
    pub const ENC_ENDPOINT: &'static str = "https://u.y.qq.com/cgi-bin/musics.fcg";
    pub const MUSIC_DOMAIN: &'static str = "https://isure.stream.qqmusic.qq.com/";

    pub fn set_qimei_cache_path(path: Option<std::path::PathBuf>) {
        let mut guard = QIMEI_DISK_PATH_OVERRIDE
            .get_or_init(|| Mutex::new(None))
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *guard = path;
    }

    pub fn clear_qimei_cache() {
        let mut guard = qimei_cache().lock().unwrap_or_else(|e| e.into_inner());
        guard.clear();
    }

    pub fn rsa_encrypt(content: &[u8]) -> Result<Vec<u8>, AppError> {
        rsa_encrypt_pkcs1_pem(content, PUBLIC_KEY)
    }

    pub fn aes_encrypt(key: &[u8], content: &[u8]) -> Vec<u8> {
        let mut buf = vec![0u8; content.len() + 16];
        buf[..content.len()].copy_from_slice(content);
        let cipher = Aes128CbcEnc::new_from_slices(key, key).expect("16-byte key and IV");
        cipher
            .encrypt_padded_mut::<Pkcs7>(&mut buf, content.len())
            .expect("PKCS7 buffer large enough")
            .to_vec()
    }

    pub fn calc_md5(parts: &[&[u8]]) -> String {
        let mut hasher = Md5::new();
        for item in parts {
            hasher.update(item);
        }
        hex::encode(hasher.finalize())
    }

    pub fn hash33(s: &str, mut h: u32) -> u32 {
        for ch in s.chars() {
            h = h.wrapping_shl(5).wrapping_add(h).wrapping_add(ch as u32);
        }
        h & 0x7FFF_FFFF
    }

    pub fn sign(request: &Value) -> String {
        const PART_1_INDEXES: &[usize] = &[23, 14, 6, 36, 16, 40, 7, 19];
        const PART_2_INDEXES: &[usize] = &[16, 1, 32, 12, 19, 27, 8, 5];
        const SCRAMBLE_VALUES: &[u8; 20] = &[
            89, 39, 179, 150, 218, 82, 58, 252, 177, 52, 186, 123, 120, 64, 242, 133, 143, 161,
            121, 179,
        ];

        let serialized = serde_json::to_string(request).unwrap_or_default();
        let mut hasher = Sha1::new();
        hasher.update(serialized.as_bytes());
        let digest = hex::encode_upper(hasher.finalize());
        let digest_bytes = digest.as_bytes();

        let mut part1 = String::new();
        for &idx in PART_1_INDEXES {
            if idx < 40 {
                part1.push(digest_bytes[idx] as char);
            }
        }
        let mut part2 = String::new();
        for &idx in PART_2_INDEXES {
            part2.push(digest_bytes[idx] as char);
        }

        let mut part3 = [0u8; 20];
        for (i, &v) in SCRAMBLE_VALUES.iter().enumerate() {
            let byte_hex = &digest[i * 2..i * 2 + 2];
            let b = u8::from_str_radix(byte_hex, 16).unwrap_or(0);
            part3[i] = v ^ b;
        }
        let b64 = BASE64_STANDARD.encode(part3);
        let b64_clean: String = b64
            .chars()
            .filter(|&c| !matches!(c, '\\' | '/' | '+' | '='))
            .collect();

        format!("zzc{part1}{b64_clean}{part2}").to_ascii_lowercase()
    }

    pub fn random_beacon_id() -> String {
        let time_month = format!("{}01", Local::now().format("%Y-%m-"));
        let rand1 = fastrand::u32(100_000..=999_999);
        let rand2 = fastrand::u32(100_000_000..=999_999_999);
        let mut out = String::new();
        for i in 1..=40 {
            match i {
                1 | 2 | 13 | 14 | 17 | 18 | 21 | 22 | 25 | 26 | 29 | 30 | 33 | 34 | 37 | 38 => {
                    out.push_str(&format!("k{i}:{time_month}{rand1}.{rand2};"));
                }
                3 => out.push_str("k3:0000000000000000;"),
                4 => {
                    let hex_chars = b"123456789abcdef";
                    let s: String = (0..16)
                        .map(|_| hex_chars[fastrand::usize(..hex_chars.len())] as char)
                        .collect();
                    out.push_str(&format!("k4:{s};"));
                }
                _ => {
                    out.push_str(&format!("k{i}:{};", fastrand::u32(0..=9999)));
                }
            }
        }
        out
    }

    pub fn random_payload_by_device(device: &Device, version: &str) -> Value {
        let fixed_rand = fastrand::i64(0..=14400);
        let uptimes = (Local::now() - ChronoDuration::seconds(fixed_rand))
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();
        let reserved = json!({
            "harmony": "0",
            "oz": "UhYmelwouA+V2nPWbOvLTgN2/m8jwGB+yUB5v9tysQg=",
            "oo": "Xecjt+9S1+f8Pz2VLSxgpw==",
            "kelong": "0",
            "uptimes": uptimes,
            "clone": "0",
            "containe": "",
            "multiUser": "0",
            "bod": device.brand,
            "dv": device.device,
            "firstLevel": "",
            "manufact": device.brand,
            "name": device.model,
            "host": "se.infra",
            "kernel": device.proc_version,
        });
        json!({
            "androidId": device.android_id,
            "platformId": 1,
            "appKey": APP_KEY,
            "appVersion": version,
            "beaconIdSrc": Self::random_beacon_id(),
            "brand": device.brand,
            "channelId": "10003505",
            "cid": "",
            "imei": device.imei,
            "imsi": "",
            "mac": "",
            "model": device.model,
            "networkType": "unknown",
            "oaid": "",
            "osVersion": format!("Android {},level {}", device.version.release, device.version.sdk),
            "qimei": "",
            "qimei36": "",
            "sdkVersion": "1.2.13.6",
            "targetSdkVersion": "33",
            "audit": "",
            "userId": "{}",
            "packageId": "com.tencent.qqmusic",
            "deviceType": "Phone",
            "sdkName": "",
            "reserved": serde_json::to_string(&reserved).unwrap_or_default(),
        })
    }

    pub async fn obtain_qimei(
        http_client: Option<&Arc<HttpClient>>,
        version: Option<&str>,
        device: Option<&Device>,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
        timeout_s: f64,
        force_refresh: bool,
    ) -> Result<QimeiResult, AppError> {
        if cancel.is_cancelled() {
            return Err(AppError::cancelled(
                "QIMEI request cancelled.",
                Some("QQMusicClient"),
            ));
        }

        let Some(client) = http_client else {
            return Ok(QimeiResult::default());
        };

        let client_ptr = Arc::as_ptr(client) as usize;
        let entry_lock = {
            let mut guard = qimei_cache().lock().unwrap_or_else(|e| e.into_inner());
            guard.retain(|(_, e)| e.client.strong_count() > 0);
            if let Some((_, existing)) = guard.iter().find(|(ptr, _)| *ptr == client_ptr) {
                Arc::clone(&existing.lock)
            } else {
                let lock = Arc::new(AsyncMutex::new(None));
                guard.push((
                    client_ptr,
                    QimeiCacheEntry {
                        client: Arc::downgrade(client),
                        lock: Arc::clone(&lock),
                    },
                ));
                lock
            }
        };

        let mut cached_guard = entry_lock.lock().await;
        if cancel.is_cancelled() {
            return Err(AppError::cancelled(
                "QIMEI request cancelled.",
                Some("QQMusicClient"),
            ));
        }
        if !force_refresh {
            if let Some((ref cached, expires_at)) = *cached_guard {
                let expired = expires_at.is_some_and(|exp| std::time::Instant::now() >= exp);
                if !expired {
                    return Ok(cached.clone());
                }
            }
            if let Some(disk_res) = load_persisted_qimei() {
                *cached_guard = Some((disk_res.clone(), None));
                return Ok(disk_res);
            }
        }

        let ver = version.unwrap_or(Self::VERSION);
        let default_dev = Device::default();
        let dev = device.unwrap_or(&default_dev);
        let eff_timeout = if timeout_s > 0.0 {
            timeout_s.min(5.0)
        } else {
            5.0
        };

        let (result, expires_at) =
            match Self::fetch_qimei_inner(client, ver, dev, request_overrides, cancel, eff_timeout)
                .await
            {
                Ok(res) => {
                    save_persisted_qimei(&res);
                    (res, None)
                }
                Err(err) if err.code == ErrorCode::Cancelled => return Err(err),
                Err(_) => (
                    QimeiResult::default(),
                    Some(std::time::Instant::now() + std::time::Duration::from_secs(30)),
                ),
            };

        *cached_guard = Some((result.clone(), expires_at));
        Ok(result)
    }

    async fn fetch_qimei_inner(
        client: &Arc<HttpClient>,
        version: &str,
        device: &Device,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
        eff_timeout: f64,
    ) -> Result<QimeiResult, AppError> {
        let payload = Self::random_payload_by_device(device, version);
        let ts = chrono::Utc::now().timestamp();
        let hex_chars = b"adbcdef1234567890";
        let crypt_key: String = (0..16)
            .map(|_| hex_chars[fastrand::usize(..hex_chars.len())] as char)
            .collect();
        let nonce: String = (0..16)
            .map(|_| hex_chars[fastrand::usize(..hex_chars.len())] as char)
            .collect();

        let rsa_enc = Self::rsa_encrypt(crypt_key.as_bytes())?;
        let key = BASE64_STANDARD.encode(rsa_enc);
        let payload_bytes = serde_json::to_string(&payload)
            .unwrap_or_default()
            .into_bytes();
        let params =
            BASE64_STANDARD.encode(Self::aes_encrypt(crypt_key.as_bytes(), &payload_bytes));
        let extra = format!("{{\"appKey\":\"{APP_KEY}\"}}");
        let ts_ms_str = (ts * 1000).to_string();
        let sign = Self::calc_md5(&[
            key.as_bytes(),
            params.as_bytes(),
            ts_ms_str.as_bytes(),
            nonce.as_bytes(),
            SECRET.as_bytes(),
            extra.as_bytes(),
        ]);

        let ts_str = ts.to_string();
        let header_sign = Self::calc_md5(&[
            b"qimei_qq_androidpzAuCmaFAaFaHrdakPjLIEqKrGnSOOvH",
            ts_str.as_bytes(),
        ]);

        let mut headers = BTreeMap::new();
        headers.insert("Host".to_string(), "api.tencentmusic.com".to_string());
        headers.insert("method".to_string(), "GetQimei".to_string());
        headers.insert(
            "service".to_string(),
            "trpc.tme_datasvr.qimeiproxy.QimeiProxy".to_string(),
        );
        headers.insert("appid".to_string(), "qimei_qq_android".to_string());
        headers.insert("sign".to_string(), header_sign);
        headers.insert("User-Agent".to_string(), "QQMusic".to_string());
        headers.insert("timestamp".to_string(), ts_str.clone());
        headers.insert("Content-Type".to_string(), "application/json".to_string());

        let body = serde_json::to_vec(&json!({
            "app": 0,
            "os": 1,
            "qimeiParams": {
                "key": key,
                "params": params,
                "time": ts_str,
                "nonce": nonce,
                "sign": sign,
                "extra": extra,
            }
        }))
        .unwrap_or_default();

        let resp = client
            .post(
                "https://api.tencentmusic.com/tme/trpc/proxy",
                HttpRequestOptions {
                    source_id: Some("QQMusicClient".to_string()),
                    phase: RequestPhase::Parse,
                    base_headers: headers,
                    request_overrides: request_overrides.cloned(),
                    body: Some(body),
                    max_retries: Some(1),
                    timeout_connect_s: Some(eff_timeout.min(3.0)),
                    timeout_read_s: Some(eff_timeout.min(5.0)),
                    ..Default::default()
                },
                cancel.clone(),
            )
            .await?;

        let outer = resp2json(&resp.bytes().await?);
        let inner_str = outer.get("data").and_then(|v| v.as_str()).unwrap_or("");
        let inner_val: Value = serde_json::from_str(inner_str).unwrap_or(Value::Null);
        let data = inner_val.get("data").unwrap_or(&Value::Null);
        let q16 = data
            .get("q16")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let q36 = data
            .get("q36")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_Q36)
            .to_string();
        Ok(QimeiResult { q16, q36 })
    }

    pub fn random_guid() -> String {
        let chars = b"abcdef1234567890";
        (0..32)
            .map(|_| chars[fastrand::usize(..chars.len())] as char)
            .collect()
    }

    pub fn random_search_id() -> String {
        let t = fastrand::u64(1..=20) * 18_014_398_509_481_984;
        let n = fastrand::u64(0..=4_194_304) * 4_294_967_296;
        let r = (chrono::Utc::now().timestamp_millis() as u64) % (24 * 60 * 60 * 1000);
        (t + n + r).to_string()
    }

    pub async fn build_common_params(
        credential: Option<&Credential>,
        common_override: Option<&serde_json::Map<String, Value>>,
        http_client: Option<&Arc<HttpClient>>,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<serde_json::Map<String, Value>, AppError> {
        let qimei = Self::obtain_qimei(
            http_client,
            None,
            None,
            request_overrides,
            cancel,
            5.0,
            false,
        )
        .await?;

        let mut common = serde_json::Map::new();
        common.insert("cv".to_string(), json!(Self::VERSION_CODE));
        common.insert("v".to_string(), json!(Self::VERSION_CODE));
        common.insert("QIMEI36".to_string(), json!(qimei.q36));
        common.insert("ct".to_string(), json!("11"));
        common.insert("tmeAppID".to_string(), json!("qqmusic"));
        common.insert("format".to_string(), json!("json"));
        common.insert("inCharset".to_string(), json!("utf-8"));
        common.insert("outCharset".to_string(), json!("utf-8"));
        common.insert("uid".to_string(), json!("3931641530"));

        if let Some(cred) = credential {
            if cred.musicid != 0 && !cred.musickey.is_empty() {
                common.insert("qq".to_string(), json!(cred.musicid.to_string()));
                common.insert("authst".to_string(), json!(cred.musickey));
                common.insert(
                    "tmeLoginType".to_string(),
                    json!(cred.login_type.to_string()),
                );
            }
        }
        if let Some(ov) = common_override {
            for (k, v) in ov {
                common.insert(k.clone(), v.clone());
            }
        }
        Ok(common)
    }

    pub fn build_data(
        params: &serde_json::Map<String, Value>,
        module: &str,
        method: &str,
        process_bool: bool,
    ) -> Value {
        let clean = if process_bool {
            let mut m = serde_json::Map::new();
            for (k, v) in params {
                if let Some(b) = v.as_bool() {
                    m.insert(k.clone(), json!(if b { 1 } else { 0 }));
                } else {
                    m.insert(k.clone(), v.clone());
                }
            }
            Value::Object(m)
        } else {
            Value::Object(params.clone())
        };
        json!({
            "module": module,
            "method": method,
            "param": clean,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn build_request_data(
        params: &serde_json::Map<String, Value>,
        module: &str,
        method: &str,
        credential: Option<&Credential>,
        common_override: Option<&serde_json::Map<String, Value>>,
        process_bool: bool,
        http_client: Option<&Arc<HttpClient>>,
        request_overrides: Option<&RequestOverrides>,
        cancel: &CancellationToken,
    ) -> Result<Value, AppError> {
        let comm = Self::build_common_params(
            credential,
            common_override,
            http_client,
            request_overrides,
            cancel,
        )
        .await?;
        let mut root = serde_json::Map::new();
        root.insert("comm".to_string(), Value::Object(comm));
        root.insert(
            format!("{module}.{method}"),
            Self::build_data(params, module, method, process_bool),
        );
        Ok(Value::Object(root))
    }
}

/// Pure-Rust RSAES-PKCS1-v1_5 encryption using PEM public key (`rsa` + `num_bigint::BigUint`).
pub fn rsa_encrypt_pkcs1_pem(content: &[u8], pem: &str) -> Result<Vec<u8>, AppError> {
    let pub_key = RsaPublicKey::from_public_key_pem(pem).map_err(|e| {
        AppError::with_source(
            ErrorCode::ParseFailed,
            format!("Invalid RSA public key PEM: {e}"),
            None,
        )
    })?;
    let k = pub_key.size();
    if content.len() + 11 > k {
        return Err(AppError::new(
            ErrorCode::InvalidInput,
            "Message too long for RSA PKCS#1 v1.5 encryption",
        ));
    }
    let ps_len = k - content.len() - 3;
    let mut em = Vec::with_capacity(k);
    em.push(0x00);
    em.push(0x02);
    for _ in 0..ps_len {
        em.push(fastrand::u8(1..=255));
    }
    em.push(0x00);
    em.extend_from_slice(content);

    let m = BigUint::from_bytes_be(&em);
    let e = BigUint::from_bytes_be(&pub_key.e().to_bytes_be());
    let n = BigUint::from_bytes_be(&pub_key.n().to_bytes_be());
    let c = m.modpow(&e, &n);
    let mut out = c.to_bytes_be();
    if out.len() < k {
        let mut padded = vec![0u8; k - out.len()];
        padded.extend_from_slice(&out);
        out = padded;
    }
    Ok(out)
}
