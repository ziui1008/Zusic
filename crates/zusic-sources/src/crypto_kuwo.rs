//! Kuwo Music bespoke DES64 query encryption and XOR/zlib/GB18030 LRC decoding utilities.

use std::io::Read;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use encoding_rs::GB18030;
use flate2::read::ZlibDecoder;
use once_cell::sync::Lazy;
use regex::Regex;

pub const SECRET_KEY_SONG: &[u8; 8] = b"ylzsxkwm";
pub const SECRET_KEY_LYRIC: &[u8; 7] = b"yeelion";

const ARRAY_LS: [u32; 16] = [1, 1, 2, 2, 2, 2, 2, 2, 1, 2, 2, 2, 2, 2, 2, 1];
const ARRAY_LS_MASK: [u64; 3] = [0, 0x100001, 0x300003];

const ARRAY_E: [i8; 64] = [
    31, 0, 1, 2, 3, 4, -1, -1, 3, 4, 5, 6, 7, 8, -1, -1, 7, 8, 9, 10, 11, 12, -1, -1, 11, 12, 13,
    14, 15, 16, -1, -1, 15, 16, 17, 18, 19, 20, -1, -1, 19, 20, 21, 22, 23, 24, -1, -1, 23, 24, 25,
    26, 27, 28, -1, -1, 27, 28, 29, 30, 31, 30, -1, -1,
];

const ARRAY_IP1: [i8; 64] = [
    39, 7, 47, 15, 55, 23, 63, 31, 38, 6, 46, 14, 54, 22, 62, 30, 37, 5, 45, 13, 53, 21, 61, 29,
    36, 4, 44, 12, 52, 20, 60, 28, 35, 3, 43, 11, 51, 19, 59, 27, 34, 2, 42, 10, 50, 18, 58, 26,
    33, 1, 41, 9, 49, 17, 57, 25, 32, 0, 40, 8, 48, 16, 56, 24,
];

const ARRAY_IP2: [i8; 64] = [
    57, 49, 41, 33, 25, 17, 9, 1, 59, 51, 43, 35, 27, 19, 11, 3, 61, 53, 45, 37, 29, 21, 13, 5, 63,
    55, 47, 39, 31, 23, 15, 7, 56, 48, 40, 32, 24, 16, 8, 0, 58, 50, 42, 34, 26, 18, 10, 2, 60, 52,
    44, 36, 28, 20, 12, 4, 62, 54, 46, 38, 30, 22, 14, 6,
];

const ARRAY_P: [i8; 32] = [
    15, 6, 19, 20, 28, 11, 27, 16, 0, 14, 22, 25, 4, 17, 30, 9, 1, 7, 23, 13, 31, 26, 2, 8, 18, 12,
    29, 5, 21, 10, 3, 24,
];

const ARRAY_PC1: [i8; 56] = [
    56, 48, 40, 32, 24, 16, 8, 0, 57, 49, 41, 33, 25, 17, 9, 1, 58, 50, 42, 34, 26, 18, 10, 2, 59,
    51, 43, 35, 62, 54, 46, 38, 30, 22, 14, 6, 61, 53, 45, 37, 29, 21, 13, 5, 60, 52, 44, 36, 28,
    20, 12, 4, 27, 19, 11, 3,
];

const ARRAY_PC2: [i8; 64] = [
    13, 16, 10, 23, 0, 4, -1, -1, 2, 27, 14, 5, 20, 9, -1, -1, 22, 18, 11, 3, 25, 7, -1, -1, 15, 6,
    26, 19, 12, 1, -1, -1, 40, 51, 30, 36, 46, 54, -1, -1, 29, 39, 50, 44, 32, 47, -1, -1, 43, 48,
    38, 55, 33, 52, -1, -1, 45, 41, 49, 35, 28, 31, -1, -1,
];

const MATRIX_NSBOX: [[u8; 64]; 8] = [
    [
        14, 4, 3, 15, 2, 13, 5, 3, 13, 14, 6, 9, 11, 2, 0, 5, 4, 1, 10, 12, 15, 6, 9, 10, 1, 8, 12,
        7, 8, 11, 7, 0, 0, 15, 10, 5, 14, 4, 9, 10, 7, 8, 12, 3, 13, 1, 3, 6, 15, 12, 6, 11, 2, 9,
        5, 0, 4, 2, 11, 14, 1, 7, 8, 13,
    ],
    [
        15, 0, 9, 5, 6, 10, 12, 9, 8, 7, 2, 12, 3, 13, 5, 2, 1, 14, 7, 8, 11, 4, 0, 3, 14, 11, 13,
        6, 4, 1, 10, 15, 3, 13, 12, 11, 15, 3, 6, 0, 4, 10, 1, 7, 8, 4, 11, 14, 13, 8, 0, 6, 2, 15,
        9, 5, 7, 1, 10, 12, 14, 2, 5, 9,
    ],
    [
        10, 13, 1, 11, 6, 8, 11, 5, 9, 4, 12, 2, 15, 3, 2, 14, 0, 6, 13, 1, 3, 15, 4, 10, 14, 9, 7,
        12, 5, 0, 8, 7, 13, 1, 2, 4, 3, 6, 12, 11, 0, 13, 5, 14, 6, 8, 15, 2, 7, 10, 8, 15, 4, 9,
        11, 5, 9, 0, 14, 3, 10, 7, 1, 12,
    ],
    [
        7, 10, 1, 15, 0, 12, 11, 5, 14, 9, 8, 3, 9, 7, 4, 8, 13, 6, 2, 1, 6, 11, 12, 2, 3, 0, 5,
        14, 10, 13, 15, 4, 13, 3, 4, 9, 6, 10, 1, 12, 11, 0, 2, 5, 0, 13, 14, 2, 8, 15, 7, 4, 15,
        1, 10, 7, 5, 6, 12, 11, 3, 8, 9, 14,
    ],
    [
        2, 4, 8, 15, 7, 10, 13, 6, 4, 1, 3, 12, 11, 7, 14, 0, 12, 2, 5, 9, 10, 13, 0, 3, 1, 11, 15,
        5, 6, 8, 9, 14, 14, 11, 5, 6, 4, 1, 3, 10, 2, 12, 15, 0, 13, 2, 8, 5, 11, 8, 0, 15, 7, 14,
        9, 4, 12, 7, 10, 9, 1, 13, 6, 3,
    ],
    [
        12, 9, 0, 7, 9, 2, 14, 1, 10, 15, 3, 4, 6, 12, 5, 11, 1, 14, 13, 0, 2, 8, 7, 13, 15, 5, 4,
        10, 8, 3, 11, 6, 10, 4, 6, 11, 7, 9, 0, 6, 4, 2, 13, 1, 9, 15, 3, 8, 15, 3, 1, 14, 12, 5,
        11, 0, 2, 12, 14, 7, 5, 10, 8, 13,
    ],
    [
        4, 1, 3, 10, 15, 12, 5, 0, 2, 11, 9, 6, 8, 7, 6, 9, 11, 4, 12, 15, 0, 3, 10, 5, 14, 13, 7,
        8, 13, 14, 1, 2, 13, 6, 14, 9, 4, 1, 2, 14, 11, 13, 5, 0, 1, 10, 8, 3, 0, 11, 3, 5, 9, 4,
        15, 2, 7, 8, 12, 15, 10, 7, 6, 12,
    ],
    [
        13, 7, 10, 0, 6, 9, 5, 15, 8, 4, 3, 10, 11, 14, 12, 5, 2, 11, 9, 6, 15, 12, 0, 3, 4, 1, 14,
        13, 1, 2, 7, 8, 1, 2, 12, 15, 10, 4, 0, 3, 13, 14, 6, 9, 7, 8, 9, 6, 15, 1, 5, 12, 3, 10,
        14, 5, 8, 7, 11, 0, 4, 13, 2, 11,
    ],
];

static RX_LINE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\[(\d{2}:\d{2}\.\d{3})\](.*)$").unwrap());
static RX_WORD: Lazy<Regex> = Lazy::new(|| Regex::new(r"<(-?\d+),(-?\d+)>([^<]*)").unwrap());
static RX_ZH: Lazy<Regex> = Lazy::new(|| Regex::new(r"[\u4e00-\u9fa5]").unwrap());

pub struct KuwoCryptoUtils;

impl KuwoCryptoUtils {
    #[inline]
    pub fn bit_transform(arr: &[i8], n: usize, val: u64) -> u64 {
        let mut out = 0u64;
        for (i, &idx) in arr.iter().take(n).enumerate() {
            if idx >= 0 && ((val & (1u64 << (idx as u32))) != 0) {
                out |= 1u64 << i;
            }
        }
        out
    }

    pub fn des64(longs: &[u64; 16], val: u64) -> u64 {
        let out = Self::bit_transform(&ARRAY_IP2, 64, val);
        let mut p_source = [(out & 0xFFFF_FFFF), (out >> 32) & 0xFFFF_FFFF];
        for &subkey in longs.iter() {
            let r_val = Self::bit_transform(&ARRAY_E, 64, p_source[1]) ^ subkey;
            let mut s_out = 0u64;
            for sbi in (0..8).rev() {
                let pr = ((r_val >> (sbi * 8)) & 0xFF) as usize;
                s_out = (s_out << 4) | ((MATRIX_NSBOX[sbi][pr] as u64) & 0xF);
            }
            let next_r = (p_source[0] ^ Self::bit_transform(&ARRAY_P, 32, s_out)) & 0xFFFF_FFFF;
            p_source[0] = p_source[1];
            p_source[1] = next_r;
        }
        p_source.swap(0, 1);
        let combined = ((p_source[1] << 32) & 0xFFFF_FFFF_0000_0000) | (p_source[0] & 0xFFFF_FFFF);
        Self::bit_transform(&ARRAY_IP1, 64, combined)
    }

    pub fn subkeys(val: u64, mode: u8) -> [u64; 16] {
        let mut x = Self::bit_transform(&ARRAY_PC1, 56, val);
        let mut longs = [0u64; 16];
        for i in 0..16 {
            let r = ARRAY_LS[i];
            let mask = ARRAY_LS_MASK[r as usize];
            x = ((x & mask).wrapping_shl(28 - r)) | ((x & !mask).wrapping_shr(r));
            longs[i] = Self::bit_transform(&ARRAY_PC2, 64, x);
        }
        if mode == 1 {
            longs.reverse();
        }
        longs
    }

    pub fn crypt(msg: &[u8], key: &[u8; 8], mode: u8) -> Vec<u8> {
        let mut key_val = 0u64;
        for (i, &b) in key.iter().enumerate() {
            key_val |= (b as u64) << (i * 8);
        }
        let blocks = msg.len() / 8;
        let arr_long1 = Self::subkeys(key_val, mode);
        let mut arr_long3 = Vec::with_capacity(blocks + 1);
        for m in 0..blocks {
            let mut block_bytes = [0u8; 8];
            block_bytes.copy_from_slice(&msg[m * 8..(m + 1) * 8]);
            let block_val = u64::from_le_bytes(block_bytes);
            arr_long3.push(Self::des64(&arr_long1, block_val));
        }

        let tail = &msg[blocks * 8..];
        let mut tail_bytes = [0u8; 8];
        tail_bytes[..tail.len()].copy_from_slice(tail);
        let tail_val = u64::from_le_bytes(tail_bytes);
        if !tail.is_empty() || mode == 0 {
            arr_long3.push(Self::des64(&arr_long1, tail_val));
        } else {
            arr_long3.push(0);
        }

        let mut out = Vec::with_capacity(arr_long3.len() * 8);
        for l3 in arr_long3 {
            out.extend_from_slice(&l3.to_le_bytes());
        }
        out
    }

    pub fn encrypt(msg: &[u8]) -> Vec<u8> {
        Self::crypt(msg, SECRET_KEY_SONG, 0)
    }

    pub fn decrypt(msg: &[u8]) -> Vec<u8> {
        Self::crypt(msg, SECRET_KEY_SONG, 1)
    }

    pub fn encrypt_query(query: &str) -> String {
        BASE64_STANDARD.encode(Self::encrypt(query.as_bytes()))
    }

    pub fn xor_encrypt(data: &[u8], key: &[u8]) -> Vec<u8> {
        if key.is_empty() {
            return data.to_vec();
        }
        data.iter()
            .enumerate()
            .map(|(i, &b)| b ^ key[i % key.len()])
            .collect()
    }

    pub fn build_lyrics_params(music_id: &str, is_get_lyricx: bool) -> String {
        let mut params_str =
            format!("user=12345,web,web,web&requester=localhost&req=1&rid=MUSIC_{music_id}");
        if is_get_lyricx {
            params_str.push_str("&lrcx=1");
        }
        let encrypted = Self::xor_encrypt(params_str.as_bytes(), SECRET_KEY_LYRIC);
        BASE64_STANDARD.encode(encrypted)
    }

    pub fn decode_lyrics(buf: &[u8], is_get_lyricx: bool) -> String {
        if buf.len() < 10 || &buf[..10] != b"tp=content" {
            return String::new();
        }
        let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
            return String::new();
        };
        let compressed = &buf[pos + 4..];
        const MAX_KUWO_LRC_DECOMPRESSED_BYTES: usize = 2 * 1024 * 1024;
        let mut decoder =
            ZlibDecoder::new(compressed).take((MAX_KUWO_LRC_DECOMPRESSED_BYTES + 1) as u64);
        let mut lrc_data = Vec::new();
        if decoder.read_to_end(&mut lrc_data).is_err() {
            return String::new();
        }
        if lrc_data.len() > MAX_KUWO_LRC_DECOMPRESSED_BYTES {
            tracing::warn!(
                "Kuwo lyric zlib payload exceeded {} bytes limit; rejecting",
                MAX_KUWO_LRC_DECOMPRESSED_BYTES
            );
            return String::new();
        }
        if !is_get_lyricx {
            let (decoded, _, _) = GB18030.decode(&lrc_data);
            return decoded.into_owned();
        }
        let lrc_str = String::from_utf8_lossy(&lrc_data);
        let Ok(buf_str) = BASE64_STANDARD.decode(lrc_str.trim()) else {
            return String::new();
        };
        let decrypted = Self::xor_encrypt(&buf_str, SECRET_KEY_LYRIC);
        let (decoded, _, _) = GB18030.decode(&decrypted);
        decoded.into_owned()
    }

    pub fn convert_raw_lrc(raw_lrc: &str) -> String {
        let mut out: Vec<String> = Vec::new();
        let lines: Vec<&str> = raw_lrc
            .split('\n')
            .map(|l| l.strip_suffix('\r').unwrap_or(l))
            .collect();
        let mut i = 0;
        while i < lines.len() {
            let Some(m) = RX_LINE.captures(lines[i]) else {
                out.push(lines[i].to_string());
                i += 1;
                continue;
            };
            let ts = m.get(1).map(|g| g.as_str()).unwrap_or("");
            let payload = m.get(2).map(|g| g.as_str()).unwrap_or("");
            if payload.replace("<0,0>", "").trim().is_empty() {
                i += 1;
                continue;
            }
            if payload.starts_with("<0,0>") && RX_ZH.is_match(payload) {
                i += 1;
                continue;
            }
            let words: Vec<_> = RX_WORD.captures_iter(payload).collect();
            let lyric = if !words.is_empty() {
                words
                    .iter()
                    .filter_map(|c| c.get(3).map(|g| g.as_str()))
                    .collect::<String>()
            } else {
                payload.replace("<0,0>", "").trim().to_string()
            };

            let mut trans = String::new();
            if i + 1 < lines.len() {
                if let Some(nm) = RX_LINE.captures(lines[i + 1]) {
                    let next_payload = nm.get(2).map(|g| g.as_str()).unwrap_or("");
                    if next_payload.starts_with("<0,0>") && RX_ZH.is_match(next_payload) {
                        trans = next_payload.replace("<0,0>", "").trim().to_string();
                        i += 1;
                    }
                }
            }

            out.push(format!("[{ts}]{lyric}"));
            if !trans.is_empty() {
                out.push(format!("[{ts}]{trans}"));
            }
            i += 1;
        }
        out.join("\n")
    }
}
