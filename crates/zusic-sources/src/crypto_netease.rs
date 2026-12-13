//! NetEase Cloud Music cryptographic helpers matching `musicdl 2.14.2`.

use std::collections::BTreeMap;

use aes::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyInit, KeyIvInit};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use md5::{Digest, Md5};
use num_bigint::BigUint;
use once_cell::sync::Lazy;
use serde_json::Value;

type Aes128EcbEnc = ecb::Encryptor<aes::Aes128>;
type Aes128CbcEnc = cbc::Encryptor<aes::Aes128>;

pub const MUSIC_QUALITIES: &[&str] = &[
    "jymaster", "jyeffect", "sky", "hires", "lossless", "dolby", "exhigh", "standard",
];
pub const HIGH320K_QUALITIES: &[&str] = &["exhigh", "standard"];
pub const STANDARD_QUALITIES: &[&str] = &["standard"];

/// Default adapter cookies for NetEase Cloud Music.
///
/// Intentionally empty so anonymous visitor mode never embeds or leaks a hardcoded
/// `MUSIC_U` account session cookie; users who want account/VIP access supply their
/// own cookies via configuration or per-request overrides.
pub static DEFAULT_COOKIES: Lazy<BTreeMap<String, String>> = Lazy::new(BTreeMap::new);

/// Serialize `serde_json::Value` matching Python's `json.dumps(val)` exactly:
/// `": "` and `", "` separators, preserving object key order, and `\uXXXX` ASCII escaping
/// (including UTF-16 surrogate pairs for codepoints >= `0x10000`).
pub fn python_json_dumps_ascii(val: &Value) -> String {
    let mut out = String::new();
    write_python_json(val, &mut out);
    out
}

fn write_python_json_str(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c if c.is_ascii() => out.push(c),
            c => {
                let code = c as u32;
                if code <= 0xFFFF {
                    out.push_str(&format!("\\u{code:04x}"));
                } else {
                    let mut buf = [0u16; 2];
                    for unit in c.encode_utf16(&mut buf) {
                        out.push_str(&format!("\\u{unit:04x}"));
                    }
                }
            }
        }
    }
    out.push('"');
}

fn write_python_json(val: &Value, out: &mut String) {
    match val {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => write_python_json_str(s, out),
        Value::Array(arr) => {
            out.push('[');
            for (idx, item) in arr.iter().enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                write_python_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (idx, (k, v)) in map.iter().enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                write_python_json_str(k, out);
                out.push_str(": ");
                write_python_json(v, out);
            }
            out.push('}');
        }
    }
}

pub struct EapiCryptoUtils;

impl EapiCryptoUtils {
    pub fn hexdigest(data: &[u8]) -> String {
        hex::encode(data)
    }

    pub fn hashdigest(text: &str) -> [u8; 16] {
        let mut hasher = Md5::new();
        hasher.update(text.as_bytes());
        hasher.finalize().into()
    }

    pub fn hashhexdigest(text: &str) -> String {
        Self::hexdigest(&Self::hashdigest(text))
    }

    pub fn encrypt_params(url: &str, payload: &Value) -> String {
        Self::encrypt_params_with_key(url, payload, b"e82ckenh8dichen8")
    }

    pub fn encrypt_params_with_key(url: &str, payload: &Value, aes_key: &[u8; 16]) -> String {
        let parsed_path = url::Url::parse(url)
            .map(|u| u.path().to_string())
            .unwrap_or_else(|_| url.to_string());
        let url_path = parsed_path.replacen("/eapi/", "/api/", 1);
        let payload_json = python_json_dumps_ascii(payload);
        let digest =
            Self::hashhexdigest(&format!("nobody{url_path}use{payload_json}md5forencrypt"));
        let params = format!("{url_path}-36cd479b6b5-{payload_json}-36cd479b6b5-{digest}");
        let raw = params.as_bytes();
        let mut buf = vec![0u8; raw.len() + 16];
        buf[..raw.len()].copy_from_slice(raw);
        let cipher = Aes128EcbEnc::new(aes_key.into());
        let encrypted = cipher
            .encrypt_padded_mut::<Pkcs7>(&mut buf, raw.len())
            .expect("PKCS7 encryption buffer is large enough");
        Self::hexdigest(encrypted)
    }
}

pub struct WeapiCryptoUtils;

impl WeapiCryptoUtils {
    pub const DEFAULT_PUB_KEY: &'static str = "010001";
    pub const DEFAULT_MODULUS: &'static str = concat!(
        "00e0b509f6259df8642dbc35662901477df22677ec152b5ff68ace615bb7b725",
        "152b3ab17a876aea8a5aa76d2e417629ec4ee341f56135fccf695280104e0312",
        "ecbda92557c93870114af6c9d05c4f7f0c3685b7a46bee255932575cce10b424",
        "d813cfe4875d3e82047b97ddef52741d546b8e289dc6935b3ece0462db0a22b8e7"
    );

    pub fn create_secret_key(size: usize) -> String {
        let mut out = String::new();
        for _ in 0..size {
            let b = fastrand::u8(..);
            out.push_str(&format!("{b:x}"));
        }
        out.chars().take(16).collect()
    }

    pub fn aes_encrypt(plaintext: &[u8], sec_key: &[u8]) -> String {
        let iv = b"0102030405060708";
        let mut buf = vec![0u8; plaintext.len() + 16];
        buf[..plaintext.len()].copy_from_slice(plaintext);
        let cipher = Aes128CbcEnc::new_from_slices(sec_key, iv).expect("16-byte key and IV");
        let ciphertext = cipher
            .encrypt_padded_mut::<Pkcs7>(&mut buf, plaintext.len())
            .expect("PKCS7 buffer large enough");
        BASE64_STANDARD.encode(ciphertext)
    }

    pub fn rsa_encrypt(text: &str, pub_key_hex: &str, modulus_hex: &str) -> String {
        let reversed: Vec<u8> = text.as_bytes().iter().copied().rev().collect();
        let base = BigUint::from_bytes_be(&reversed);
        let exp = BigUint::parse_bytes(pub_key_hex.as_bytes(), 16).expect("valid hex exponent");
        let modulus = BigUint::parse_bytes(modulus_hex.as_bytes(), 16).expect("valid hex modulus");
        let res = base.modpow(&exp, &modulus);
        let hex_str = res.to_str_radix(16);
        format!("{hex_str:0>256}")
    }

    pub fn encrypt_params(params: &Value) -> BTreeMap<String, String> {
        let sec_key = Self::create_secret_key(16);
        Self::encrypt_params_with_key(params, &sec_key)
    }

    pub fn encrypt_params_with_key(params: &Value, sec_key: &str) -> BTreeMap<String, String> {
        let json_str = python_json_dumps_ascii(params);
        let first_enc = Self::aes_encrypt(json_str.as_bytes(), b"0CoJUm6Qyw8W8jud");
        let enc_string = Self::aes_encrypt(first_enc.as_bytes(), sec_key.as_bytes());
        let mut out = BTreeMap::new();
        out.insert("params".to_string(), enc_string);
        out.insert(
            "encSecKey".to_string(),
            Self::rsa_encrypt(sec_key, Self::DEFAULT_PUB_KEY, Self::DEFAULT_MODULUS),
        );
        out
    }
}
