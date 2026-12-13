//! Pure-Rust ASF / WMA container validator, property reader, and metadata writer.
//!
//! `lofty` 0.22 does not parse or write ASF/WMA containers, and `ffmpeg -metadata`
//! cannot embed `WM/Picture` or reliably handle `WM/Lyrics`. This module provides
//! direct binary ASF Header Object parsing and rewriting for:
//! - Header GUID validation (`30 26 B2 75 8E 66 CF 11 A6 D9 00 AA 00 62 CE 6C`)
//! - File Properties & Audio Stream Properties extraction (duration, bitrate, sample rate, channels)
//! - Content Description (`Title`, `Author`, `Copyright`, `Description`, `Rating`)
//! - Extended Content Description (`WM/AlbumTitle`, `WM/Lyrics`, `WM/Picture`, plus preserving unknown descriptors)

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;

use zusic_core::{AppError, ErrorCode};

/// ASF Header Object GUID: `75B22630-668E-11CF-A6D9-00AA0062CE6C`
pub const ASF_HEADER_GUID: [u8; 16] = [
    0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE, 0x6C,
];

/// ASF Data Object GUID: `75B22636-668E-11CF-A6D9-00AA0062CE6C`
pub const ASF_DATA_GUID: [u8; 16] = [
    0x36, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE, 0x6C,
];

/// ASF File Properties Object GUID: `8CABDCA1-A947-11CF-8EE4-00C00C205365`
pub const ASF_FILE_PROPERTIES_GUID: [u8; 16] = [
    0xA1, 0xDC, 0xAB, 0x8C, 0x47, 0xA9, 0xCF, 0x11, 0x8E, 0xE4, 0x00, 0xC0, 0x0C, 0x20, 0x53, 0x65,
];

/// ASF Stream Properties Object GUID: `B7DC0791-A9B7-11CF-8EE6-00C00C205365`
pub const ASF_STREAM_PROPERTIES_GUID: [u8; 16] = [
    0x91, 0x07, 0xDC, 0xB7, 0xB7, 0xA9, 0xCF, 0x11, 0x8E, 0xE6, 0x00, 0xC0, 0x0C, 0x20, 0x53, 0x65,
];

/// ASF Audio Media Type GUID: `F8699E40-5B4D-11CF-A8FD-00805F5C442B`
pub const ASF_AUDIO_MEDIA_GUID: [u8; 16] = [
    0x40, 0x9E, 0x69, 0xF8, 0x4D, 0x5B, 0xCF, 0x11, 0xA8, 0xFD, 0x00, 0x80, 0x5F, 0x5C, 0x44, 0x2B,
];

/// ASF Content Description Object GUID: `75B22633-668E-11CF-A6D9-00AA0062CE6C`
pub const ASF_CONTENT_DESCRIPTION_GUID: [u8; 16] = [
    0x33, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE, 0x6C,
];

/// ASF Extended Content Description Object GUID: `D2D0A440-E307-11D2-97F0-00A0C95EA850`
pub const ASF_EXTENDED_CONTENT_DESCRIPTION_GUID: [u8; 16] = [
    0x40, 0xA4, 0xD0, 0xD2, 0x07, 0xE3, 0xD2, 0x11, 0x97, 0xF0, 0x00, 0xA0, 0xC9, 0x5E, 0xA8, 0x50,
];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AsfAudioInfo {
    pub duration_s: Option<u64>,
    pub bitrate_kbps: Option<u32>,
    pub samplerate: Option<u32>,
    pub channels: Option<u8>,
    pub codec: Option<String>,
    pub title: Option<String>,
    pub author: Option<String>,
    pub album: Option<String>,
    pub lyrics: Option<String>,
    pub has_picture: bool,
}

#[derive(Debug, Clone, Default)]
pub struct AsfTagUpdate {
    pub overwrite: bool,
    pub title: Option<String>,
    pub artists: Option<Vec<String>>,
    pub album: Option<String>,
    pub lyrics: Option<String>,
    pub cover_bytes: Option<Vec<u8>>,
    pub cover_mime: Option<String>,
}

/// Returns `true` if the path has `.wma`/`.asf` extension or starts with the ASF Header GUID.
pub fn is_asf_path(path: &Path) -> bool {
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        if ext.eq_ignore_ascii_case("wma") || ext.eq_ignore_ascii_case("asf") {
            return true;
        }
    }
    if let Ok(mut f) = File::open(path) {
        let mut magic = [0u8; 16];
        if f.read_exact(&mut magic).is_ok() && magic == ASF_HEADER_GUID {
            return true;
        }
    }
    false
}

fn read_u16_le(slice: &[u8], offset: usize) -> Option<u16> {
    let bytes: [u8; 2] = slice.get(offset..offset + 2)?.try_into().ok()?;
    Some(u16::from_le_bytes(bytes))
}

fn read_u32_le(slice: &[u8], offset: usize) -> Option<u32> {
    let bytes: [u8; 4] = slice.get(offset..offset + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn read_u64_le(slice: &[u8], offset: usize) -> Option<u64> {
    let bytes: [u8; 8] = slice.get(offset..offset + 8)?.try_into().ok()?;
    Some(u64::from_le_bytes(bytes))
}

fn encode_utf16le_null(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity((text.len() + 1) * 2);
    for unit in text.encode_utf16() {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out.extend_from_slice(&[0u8, 0u8]);
    out
}

fn decode_utf16le(bytes: &[u8]) -> String {
    let even_len = bytes.len() & !1;
    let mut units = Vec::with_capacity(even_len / 2);
    for chunk in bytes[..even_len].as_chunks::<2>().0 {
        let unit = u16::from_le_bytes([chunk[0], chunk[1]]);
        if unit == 0 {
            break;
        }
        units.push(unit);
    }
    String::from_utf16_lossy(&units)
}

#[derive(Debug, Clone)]
struct HeaderSubObject {
    guid: [u8; 16],
    payload: Vec<u8>, // everything after the 24-byte (GUID + u64 size) header
}

#[derive(Debug, Clone)]
struct ParsedHeader {
    objects: Vec<HeaderSubObject>,
    reserved1: u8,
    reserved2: u8,
    header_end: usize,
}

fn parse_asf_header(data: &[u8]) -> Result<ParsedHeader, AppError> {
    if data.len() < 30 {
        return Err(AppError::new(
            ErrorCode::TaggingFailed,
            "ASF file too small for Header Object",
        ));
    }
    if data[..16] != ASF_HEADER_GUID {
        return Err(AppError::new(
            ErrorCode::TaggingFailed,
            "Invalid ASF Header Object GUID",
        ));
    }
    let header_size = read_u64_le(data, 16).ok_or_else(|| {
        AppError::new(ErrorCode::TaggingFailed, "Truncated ASF Header Object size")
    })?;
    let header_end = usize::try_from(header_size).map_err(|_| {
        AppError::new(
            ErrorCode::TaggingFailed,
            format!("ASF Header Object size overflow: {header_size}"),
        )
    })?;
    if header_size < 30 || header_end > data.len() {
        return Err(AppError::new(
            ErrorCode::TaggingFailed,
            format!("Invalid ASF Header Object size: {header_size}"),
        ));
    }
    let num_objects = read_u32_le(data, 24).ok_or_else(|| {
        AppError::new(
            ErrorCode::TaggingFailed,
            "Truncated ASF Header object count",
        )
    })?;
    let reserved1 = data[28];
    let reserved2 = data[29];
    if reserved1 != 0x01 || reserved2 != 0x02 {
        return Err(AppError::new(
            ErrorCode::TaggingFailed,
            "Invalid ASF Header reserved bytes",
        ));
    }

    let mut cursor = 30usize;
    let mut objects = Vec::with_capacity((num_objects as usize).min(64));
    for _ in 0..num_objects {
        let sub_header_end = cursor.checked_add(24).ok_or_else(|| {
            AppError::new(
                ErrorCode::TaggingFailed,
                "ASF Header sub-object offset overflow",
            )
        })?;
        if sub_header_end > header_end {
            return Err(AppError::new(
                ErrorCode::TaggingFailed,
                "Truncated ASF Header sub-object",
            ));
        }
        let mut guid = [0u8; 16];
        guid.copy_from_slice(&data[cursor..cursor + 16]);
        let obj_size_u64 = read_u64_le(data, cursor + 16).ok_or_else(|| {
            AppError::new(
                ErrorCode::TaggingFailed,
                "Truncated ASF Header sub-object size",
            )
        })?;
        let obj_size = usize::try_from(obj_size_u64).map_err(|_| {
            AppError::new(
                ErrorCode::TaggingFailed,
                format!("ASF Header sub-object size overflow: {obj_size_u64}"),
            )
        })?;
        let obj_end = cursor.checked_add(obj_size).ok_or_else(|| {
            AppError::new(
                ErrorCode::TaggingFailed,
                format!("ASF Header sub-object bounds overflow: {obj_size_u64}"),
            )
        })?;
        if obj_size < 24 || obj_end > header_end {
            return Err(AppError::new(
                ErrorCode::TaggingFailed,
                "Invalid ASF Header sub-object size",
            ));
        }
        let payload = data[sub_header_end..obj_end].to_vec();
        objects.push(HeaderSubObject { guid, payload });
        cursor = obj_end;
    }

    Ok(ParsedHeader {
        objects,
        reserved1,
        reserved2,
        header_end,
    })
}

/// Validates ASF container framing (Header Object GUID, sizes, sub-object bounds, and optional Data Object GUID).
pub fn validate_asf_file(path: &Path) -> bool {
    let Ok(data) = fs::read(path) else {
        return false;
    };
    let Ok(parsed) = parse_asf_header(&data) else {
        return false;
    };
    if parsed.objects.is_empty() {
        return false;
    }
    // If there is data after the header, verify the Data Object GUID starts at header_end
    if let Some(min_data_end) = parsed.header_end.checked_add(24) {
        if data.len() >= min_data_end
            && data[parsed.header_end..parsed.header_end + 16] != ASF_DATA_GUID
        {
            return false;
        }
    }
    true
}

#[derive(Debug, Clone, Default)]
struct ContentDescription {
    title: String,
    author: String,
    copyright: String,
    description: String,
    rating: String,
}

impl ContentDescription {
    fn parse(payload: &[u8]) -> Option<Self> {
        if payload.len() < 10 {
            return None;
        }
        let title_len = read_u16_le(payload, 0)? as usize;
        let author_len = read_u16_le(payload, 2)? as usize;
        let copyright_len = read_u16_le(payload, 4)? as usize;
        let desc_len = read_u16_le(payload, 6)? as usize;
        let rating_len = read_u16_le(payload, 8)? as usize;

        let total = 10usize
            .checked_add(title_len)?
            .checked_add(author_len)?
            .checked_add(copyright_len)?
            .checked_add(desc_len)?
            .checked_add(rating_len)?;
        if total > payload.len() {
            return None;
        }

        let mut pos = 10;
        let title = decode_utf16le(&payload[pos..pos + title_len]);
        pos += title_len;
        let author = decode_utf16le(&payload[pos..pos + author_len]);
        pos += author_len;
        let copyright = decode_utf16le(&payload[pos..pos + copyright_len]);
        pos += copyright_len;
        let description = decode_utf16le(&payload[pos..pos + desc_len]);
        pos += desc_len;
        let rating = decode_utf16le(&payload[pos..pos + rating_len]);

        Some(Self {
            title,
            author,
            copyright,
            description,
            rating,
        })
    }

    fn encode(&self) -> Result<Vec<u8>, AppError> {
        let t = if self.title.is_empty() {
            Vec::new()
        } else {
            encode_utf16le_null(&self.title)
        };
        let a = if self.author.is_empty() {
            Vec::new()
        } else {
            encode_utf16le_null(&self.author)
        };
        let c = if self.copyright.is_empty() {
            Vec::new()
        } else {
            encode_utf16le_null(&self.copyright)
        };
        let d = if self.description.is_empty() {
            Vec::new()
        } else {
            encode_utf16le_null(&self.description)
        };
        let r = if self.rating.is_empty() {
            Vec::new()
        } else {
            encode_utf16le_null(&self.rating)
        };

        let to_u16 = |len: usize, field: &str| -> Result<u16, AppError> {
            u16::try_from(len).map_err(|_| {
                AppError::new(
                    ErrorCode::TaggingFailed,
                    format!("ASF Content Description field '{field}' exceeds 65535-byte u16 limit"),
                )
            })
        };

        let mut out = Vec::with_capacity(10 + t.len() + a.len() + c.len() + d.len() + r.len());
        out.extend_from_slice(&to_u16(t.len(), "Title")?.to_le_bytes());
        out.extend_from_slice(&to_u16(a.len(), "Author")?.to_le_bytes());
        out.extend_from_slice(&to_u16(c.len(), "Copyright")?.to_le_bytes());
        out.extend_from_slice(&to_u16(d.len(), "Description")?.to_le_bytes());
        out.extend_from_slice(&to_u16(r.len(), "Rating")?.to_le_bytes());
        out.extend_from_slice(&t);
        out.extend_from_slice(&a);
        out.extend_from_slice(&c);
        out.extend_from_slice(&d);
        out.extend_from_slice(&r);
        Ok(out)
    }
}

#[derive(Debug, Clone)]
struct ExtDescriptor {
    name: String,
    data_type: u16,
    value: Vec<u8>,
}

fn parse_extended_descriptors(payload: &[u8]) -> Option<Vec<ExtDescriptor>> {
    if payload.len() < 2 {
        return None;
    }
    let count = read_u16_le(payload, 0)? as usize;
    let mut pos = 2usize;
    let mut items = Vec::with_capacity(count.min(64));
    for _ in 0..count {
        let name_len = read_u16_le(payload, pos)? as usize;
        pos += 2;
        if pos + name_len + 4 > payload.len() {
            return None;
        }
        let name = decode_utf16le(&payload[pos..pos + name_len]);
        pos += name_len;
        let data_type = read_u16_le(payload, pos)?;
        pos += 2;
        let val_len = read_u16_le(payload, pos)? as usize;
        pos += 2;
        if pos + val_len > payload.len() {
            return None;
        }
        let value = payload[pos..pos + val_len].to_vec();
        pos += val_len;
        items.push(ExtDescriptor {
            name,
            data_type,
            value,
        });
    }
    Some(items)
}

fn encode_extended_descriptors(items: &[ExtDescriptor]) -> Result<Vec<u8>, AppError> {
    let count_u16 = u16::try_from(items.len()).map_err(|_| {
        AppError::new(
            ErrorCode::TaggingFailed,
            "ASF extended descriptor count exceeds u16 limit",
        )
    })?;
    let mut out = Vec::new();
    out.extend_from_slice(&count_u16.to_le_bytes());
    for item in items {
        let name_bytes = encode_utf16le_null(&item.name);
        let name_len_u16 = u16::try_from(name_bytes.len()).map_err(|_| {
            AppError::new(
                ErrorCode::TaggingFailed,
                format!("ASF descriptor name '{}' exceeds u16 limit", item.name),
            )
        })?;
        let val_len_u16 = u16::try_from(item.value.len()).map_err(|_| {
            AppError::new(
                ErrorCode::TaggingFailed,
                format!(
                    "ASF descriptor '{}' payload exceeds 65535-byte u16 limit ({} bytes)",
                    item.name,
                    item.value.len()
                ),
            )
        })?;
        out.extend_from_slice(&name_len_u16.to_le_bytes());
        out.extend_from_slice(&name_bytes);
        out.extend_from_slice(&item.data_type.to_le_bytes());
        out.extend_from_slice(&val_len_u16.to_le_bytes());
        out.extend_from_slice(&item.value);
    }
    Ok(out)
}

/// Packs `WM/Picture` payload matching Mutagen/ASF specification:
/// `u8` picture type (3 = Cover Front) + `u32 LE` data length + UTF-16LE null-terminated mime + UTF-16LE null-terminated "Cover" + image bytes.
pub fn pack_wm_picture(cover_bytes: &[u8], mime: &str) -> Vec<u8> {
    let mime_bytes = encode_utf16le_null(mime);
    let desc_bytes = encode_utf16le_null("Cover");
    let mut out =
        Vec::with_capacity(1 + 4 + mime_bytes.len() + desc_bytes.len() + cover_bytes.len());
    out.push(3u8); // PictureType::COVER_FRONT
    out.extend_from_slice(&(cover_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&mime_bytes);
    out.extend_from_slice(&desc_bytes);
    out.extend_from_slice(cover_bytes);
    out
}

/// Inspects an ASF/WMA file for audio properties and existing metadata.
pub fn read_asf_info(path: &Path) -> Result<AsfAudioInfo, AppError> {
    let data = fs::read(path).map_err(|e| {
        AppError::with_cause(
            ErrorCode::TaggingFailed,
            format!("Failed to read ASF file {}: {e}", path.display()),
            None,
            e,
        )
    })?;
    let parsed = parse_asf_header(&data)?;
    let mut info = AsfAudioInfo::default();

    for obj in &parsed.objects {
        if obj.guid == ASF_FILE_PROPERTIES_GUID && obj.payload.len() >= 80 {
            // File Properties Object payload (after 24-byte header):
            // File ID (16), File Size (8), Creation Date (8), Data Packets Count (8),
            // Play Duration (8 @ 40), Send Duration (8 @ 48), Preroll (8 @ 56),
            // Flags (4 @ 64), Min Data Packet Size (4 @ 68), Max Data Packet Size (4 @ 72),
            // Max Bitrate (4 @ 76)
            let play_dur_100ns = read_u64_le(&obj.payload, 40).unwrap_or(0);
            let preroll_ms = read_u64_le(&obj.payload, 56).unwrap_or(0);
            let preroll_100ns = preroll_ms.saturating_mul(10_000);
            let net_100ns = play_dur_100ns.saturating_sub(preroll_100ns);
            if net_100ns > 0 {
                info.duration_s = Some(((net_100ns as f64) / 10_000_000.0).round() as u64);
            }
            let max_bitrate_bps = read_u32_le(&obj.payload, 76).unwrap_or(0);
            if max_bitrate_bps > 0 {
                info.bitrate_kbps = Some(max_bitrate_bps / 1000);
            }
        } else if obj.guid == ASF_STREAM_PROPERTIES_GUID && obj.payload.len() >= 54 + 16 {
            // Stream Properties Object payload (after 24-byte header):
            // Stream Type GUID (16 @ 0), Error Correction Type GUID (16 @ 16),
            // Time Offset (8 @ 32), Type-Specific Data Length (4 @ 40),
            // Error Correction Data Length (4 @ 44), Flags (2 @ 48), Reserved (4 @ 50),
            // Type-Specific Data (@ 54): WAVEFORMATEX for audio
            if obj.payload[..16] == ASF_AUDIO_MEDIA_GUID {
                let type_len = read_u32_le(&obj.payload, 40).unwrap_or(0) as usize;
                let ts_start = 54usize;
                if ts_start + 16 <= obj.payload.len() && type_len >= 16 {
                    let format_tag = read_u16_le(&obj.payload, ts_start).unwrap_or(0);
                    let channels = read_u16_le(&obj.payload, ts_start + 2).unwrap_or(0);
                    let sample_rate = read_u32_le(&obj.payload, ts_start + 4).unwrap_or(0);
                    let avg_bytes_per_sec = read_u32_le(&obj.payload, ts_start + 8).unwrap_or(0);
                    if channels > 0 {
                        info.channels = Some(channels as u8);
                    }
                    if sample_rate > 0 {
                        info.samplerate = Some(sample_rate);
                    }
                    if info.bitrate_kbps.is_none() && avg_bytes_per_sec > 0 {
                        info.bitrate_kbps =
                            Some(((u64::from(avg_bytes_per_sec) * 8) / 1000) as u32);
                    }
                    info.codec = Some(match format_tag {
                        0x0160..=0x0163 => "wma".to_string(),
                        0x0055 => "mp3".to_string(),
                        0x0001 => "pcm".to_string(),
                        _ => format!("asf_0x{format_tag:04x}"),
                    });
                }
            }
        } else if obj.guid == ASF_CONTENT_DESCRIPTION_GUID {
            if let Some(cd) = ContentDescription::parse(&obj.payload) {
                if !cd.title.is_empty() {
                    info.title = Some(cd.title);
                }
                if !cd.author.is_empty() {
                    info.author = Some(cd.author);
                }
            }
        } else if obj.guid == ASF_EXTENDED_CONTENT_DESCRIPTION_GUID {
            if let Some(items) = parse_extended_descriptors(&obj.payload) {
                for item in items {
                    if item.name.eq_ignore_ascii_case("WM/AlbumTitle") && item.data_type == 0 {
                        let v = decode_utf16le(&item.value);
                        if !v.is_empty() {
                            info.album = Some(v);
                        }
                    } else if item.name.eq_ignore_ascii_case("WM/Lyrics") && item.data_type == 0 {
                        let v = decode_utf16le(&item.value);
                        if !v.is_empty() {
                            info.lyrics = Some(v);
                        }
                    } else if item.name.eq_ignore_ascii_case("WM/Picture") && !item.value.is_empty()
                    {
                        info.has_picture = true;
                    }
                }
            }
        }
    }

    Ok(info)
}

/// Edits ASF Content Description and Extended Content Description metadata in-place on `path`.
/// Returns `Ok(true)` if any metadata changed and was written, `Ok(false)` if nothing needed updating.
pub fn edit_asf_tags(path: &Path, update: &AsfTagUpdate) -> Result<bool, AppError> {
    let data = fs::read(path).map_err(|e| {
        AppError::with_cause(
            ErrorCode::TaggingFailed,
            format!("Failed to read ASF file {}: {e}", path.display()),
            None,
            e,
        )
    })?;
    let mut parsed = parse_asf_header(&data)?;
    let tail = &data[parsed.header_end..];

    let mut content_desc = parsed
        .objects
        .iter()
        .find(|o| o.guid == ASF_CONTENT_DESCRIPTION_GUID)
        .and_then(|o| ContentDescription::parse(&o.payload))
        .unwrap_or_default();

    let mut ext_items = parsed
        .objects
        .iter()
        .find(|o| o.guid == ASF_EXTENDED_CONTENT_DESCRIPTION_GUID)
        .and_then(|o| parse_extended_descriptors(&o.payload))
        .unwrap_or_default();

    let mut changed = false;

    if let Some(ref title) = update.title {
        if !title.is_empty() && (update.overwrite || content_desc.title.is_empty()) {
            content_desc.title = title.clone();
            changed = true;
        }
    }

    if let Some(ref artists) = update.artists {
        let joined = artists
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", ");
        if !joined.is_empty() && (update.overwrite || content_desc.author.is_empty()) {
            content_desc.author = joined;
            changed = true;
        }
    }

    if let Some(ref album) = update.album {
        if !album.is_empty() {
            let existing = ext_items
                .iter()
                .position(|it| it.name.eq_ignore_ascii_case("WM/AlbumTitle"));
            if existing.is_none() || update.overwrite {
                let encoded = encode_utf16le_null(album);
                if let Some(idx) = existing {
                    ext_items[idx].data_type = 0;
                    ext_items[idx].value = encoded;
                } else {
                    ext_items.push(ExtDescriptor {
                        name: "WM/AlbumTitle".to_string(),
                        data_type: 0,
                        value: encoded,
                    });
                }
                changed = true;
            }
        }
    }

    if let Some(ref lyrics) = update.lyrics {
        if !lyrics.is_empty() {
            let existing = ext_items
                .iter()
                .position(|it| it.name.eq_ignore_ascii_case("WM/Lyrics"));
            if existing.is_none() || update.overwrite {
                let encoded = encode_utf16le_null(lyrics);
                if let Some(idx) = existing {
                    ext_items[idx].data_type = 0;
                    ext_items[idx].value = encoded;
                } else {
                    ext_items.push(ExtDescriptor {
                        name: "WM/Lyrics".to_string(),
                        data_type: 0,
                        value: encoded,
                    });
                }
                changed = true;
            }
        }
    }

    if let Some(ref cover_bytes) = update.cover_bytes {
        if !cover_bytes.is_empty() {
            let mime = update.cover_mime.as_deref().unwrap_or("image/jpeg");
            let existing = ext_items
                .iter()
                .position(|it| it.name.eq_ignore_ascii_case("WM/Picture"));
            if existing.is_none() || update.overwrite {
                let packed = pack_wm_picture(cover_bytes, mime);
                if let Some(idx) = existing {
                    ext_items[idx].data_type = 1;
                    ext_items[idx].value = packed;
                } else {
                    ext_items.push(ExtDescriptor {
                        name: "WM/Picture".to_string(),
                        data_type: 1,
                        value: packed,
                    });
                }
                changed = true;
            }
        }
    }

    if !changed {
        return Ok(false);
    }

    let cd_payload = content_desc.encode()?;
    if let Some(obj) = parsed
        .objects
        .iter_mut()
        .find(|o| o.guid == ASF_CONTENT_DESCRIPTION_GUID)
    {
        obj.payload = cd_payload;
    } else if !content_desc.title.is_empty()
        || !content_desc.author.is_empty()
        || !content_desc.copyright.is_empty()
        || !content_desc.description.is_empty()
        || !content_desc.rating.is_empty()
    {
        parsed.objects.push(HeaderSubObject {
            guid: ASF_CONTENT_DESCRIPTION_GUID,
            payload: cd_payload,
        });
    }

    if !ext_items.is_empty() {
        let ext_payload = encode_extended_descriptors(&ext_items)?;
        if let Some(obj) = parsed
            .objects
            .iter_mut()
            .find(|o| o.guid == ASF_EXTENDED_CONTENT_DESCRIPTION_GUID)
        {
            obj.payload = ext_payload;
        } else {
            parsed.objects.push(HeaderSubObject {
                guid: ASF_EXTENDED_CONTENT_DESCRIPTION_GUID,
                payload: ext_payload,
            });
        }
    }

    let sub_len: usize = parsed.objects.iter().map(|o| 24 + o.payload.len()).sum();
    let total_header_size = (30 + sub_len) as u64;
    let total_file_size = total_header_size + tail.len() as u64;

    if let Some(fp_obj) = parsed
        .objects
        .iter_mut()
        .find(|o| o.guid == ASF_FILE_PROPERTIES_GUID && o.payload.len() >= 24)
    {
        fp_obj.payload[16..24].copy_from_slice(&total_file_size.to_le_bytes());
    }

    let mut sub_buf = Vec::with_capacity(sub_len);
    for obj in &parsed.objects {
        let obj_size = (24 + obj.payload.len()) as u64;
        sub_buf.extend_from_slice(&obj.guid);
        sub_buf.extend_from_slice(&obj_size.to_le_bytes());
        sub_buf.extend_from_slice(&obj.payload);
    }

    let num_objects = parsed.objects.len() as u32;

    let mut out = File::create(path).map_err(|e| {
        AppError::with_cause(
            ErrorCode::TaggingFailed,
            format!("Failed to write ASF file {}: {e}", path.display()),
            None,
            e,
        )
    })?;
    out.write_all(&ASF_HEADER_GUID)
        .and_then(|_| out.write_all(&total_header_size.to_le_bytes()))
        .and_then(|_| out.write_all(&num_objects.to_le_bytes()))
        .and_then(|_| out.write_all(&[parsed.reserved1, parsed.reserved2]))
        .and_then(|_| out.write_all(&sub_buf))
        .and_then(|_| out.write_all(tail))
        .and_then(|_| out.flush())
        .map_err(|e| {
            AppError::with_cause(
                ErrorCode::TaggingFailed,
                format!("Failed writing ASF bytes to {}: {e}", path.display()),
                None,
                e,
            )
        })?;

    Ok(true)
}
