//! Post-download audio inspection, `.lrc` sidecar saving, and `lofty` + ASF/WMA tag/cover writing.

use std::borrow::Cow;
use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lofty::config::{ParseOptions, WriteOptions};
use lofty::file::{AudioFile, FileType, TaggedFileExt};
use lofty::flac::FlacFile;
use lofty::id3::v2::{
    AttachedPictureFrame, Frame, FrameId, Id3v2Tag, TextInformationFrame, UnsynchronizedTextFrame,
};
use lofty::mp4::{Atom, AtomData, AtomIdent, Ilst, Mp4File};
use lofty::mpeg::MpegFile;
use lofty::ogg::{OggPictureStorage, OpusFile, SpeexFile, VorbisComments, VorbisFile};
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::probe::Probe;
use lofty::tag::TagExt;
use lofty::TextEncoding;
use tokio_util::sync::CancellationToken;

use zusic_core::{AppError, ErrorCode, RequestPhase, SongInfo};
use zusic_net::{atomic_write_text, byte2mb, seconds_to_hms, HttpClient, HttpRequestOptions};

use crate::asf_fallback::{self, AsfTagUpdate};

#[derive(Debug, Clone, Default)]
pub struct TagWriteResult {
    pub song_info: SongInfo,
    pub lrc_saved: bool,
    pub lyrics_embedded: bool,
    pub basic_tags_embedded: bool,
    pub cover_embedded: bool,
    pub warnings: Vec<String>,
}

impl TagWriteResult {
    pub fn warning_message(&self) -> Option<String> {
        if self.warnings.is_empty() {
            None
        } else {
            Some(self.warnings.join("; "))
        }
    }
}

struct TempPathGuard {
    path: PathBuf,
}

impl TempPathGuard {
    fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

impl Drop for TempPathGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Validates that an audio file exists, is non-empty, and parses cleanly.
/// Uses `asf_fallback::validate_asf_file` for `.wma`/`.asf` containers because `lofty` lacks ASF support.
pub fn audio_readable(audio_path: &Path) -> bool {
    let Ok(meta) = fs::metadata(audio_path) else {
        return false;
    };
    if !meta.is_file() || meta.len() == 0 {
        return false;
    }
    if asf_fallback::is_asf_path(audio_path) {
        return asf_fallback::validate_asf_file(audio_path);
    }
    lofty::read_from_path(audio_path).is_ok()
}

/// Safely edits an audio file via temp copy -> edit -> `audio_readable` -> `.bak` swap -> post-swap verify -> `.bak` cleanup/rollback.
pub fn safe_edit_audio<F>(audio_path: &Path, editor: F) -> Result<bool, AppError>
where
    F: FnOnce(&Path) -> Result<bool, AppError>,
{
    if !audio_path.exists() || !audio_readable(audio_path) {
        return Ok(false);
    }

    let parent = audio_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let ext = audio_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("bin");
    // Short temp filename prevents exceeding Windows MAX_PATH (260) when `audio_path` is long.
    let temp_name = format!(".z{:08x}.tmp.{ext}", fastrand::u32(..));
    let temp_path = parent.join(temp_name);
    let _temp_guard = TempPathGuard::new(temp_path.clone());

    let bak_name = format!(
        "{}.bak",
        audio_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("audio")
    );
    let backup_path = parent.join(bak_name);

    fs::copy(audio_path, &temp_path).map_err(|e| {
        AppError::with_cause(
            ErrorCode::TaggingFailed,
            format!("Failed copying audio to temp path: {e}"),
            None,
            e,
        )
    })?;

    if !editor(&temp_path)? {
        return Ok(false);
    }

    if !audio_readable(&temp_path) {
        return Err(AppError::new(
            ErrorCode::TaggingFailed,
            format!("Edited temp file {} is not readable", temp_path.display()),
        ));
    }

    let _ = fs::remove_file(&backup_path);
    fs::rename(audio_path, &backup_path).map_err(|e| {
        AppError::with_cause(
            ErrorCode::TaggingFailed,
            format!("Failed backing up {}: {e}", audio_path.display()),
            None,
            e,
        )
    })?;

    if let Err(e) = fs::rename(&temp_path, audio_path) {
        let _ = fs::rename(&backup_path, audio_path);
        return Err(AppError::with_cause(
            ErrorCode::TaggingFailed,
            format!(
                "Failed swapping edited file into {}: {e}",
                audio_path.display()
            ),
            None,
            e,
        ));
    }

    if !audio_readable(audio_path) {
        let _ = fs::remove_file(audio_path);
        let _ = fs::rename(&backup_path, audio_path);
        return Err(AppError::new(
            ErrorCode::TaggingFailed,
            format!(
                "Post-swap verification failed for {}; rolled back",
                audio_path.display()
            ),
        ));
    }

    let _ = fs::remove_file(&backup_path);
    Ok(true)
}

pub struct TagWriter {
    pub http_client: Arc<HttpClient>,
}

impl TagWriter {
    pub fn new(http_client: Arc<HttpClient>) -> Self {
        Self { http_client }
    }

    pub fn normalize_text(value: Option<&str>) -> Option<String> {
        let raw = value?.trim();
        if raw.is_empty()
            || raw == "NULL"
            || raw.eq_ignore_ascii_case("null")
            || raw.eq_ignore_ascii_case("none")
        {
            None
        } else {
            Some(raw.to_string())
        }
    }

    pub fn looks_like_cover_source(cover_source: &str) -> bool {
        cover_source.starts_with("http") || Path::new(cover_source).exists()
    }

    pub fn save_lrc_to_file(
        audio_path: &Path,
        lyrics_text: &str,
        overwrite: bool,
    ) -> Result<bool, AppError> {
        let lrc_path = audio_path.with_extension("lrc");
        if lrc_path.exists() && !overwrite {
            return Ok(false);
        }
        let cleaned = lyrics_text.replace("\r\n", "\n").trim().to_string();
        if cleaned.is_empty()
            || cleaned == "NULL"
            || cleaned.eq_ignore_ascii_case("null")
            || cleaned.eq_ignore_ascii_case("none")
        {
            return Ok(false);
        }
        let final_text = if cleaned.ends_with('\n') {
            cleaned
        } else {
            format!("{cleaned}\n")
        };
        if !atomic_write_text(&lrc_path, &final_text) {
            return Err(AppError::new(
                ErrorCode::TaggingFailed,
                format!("Failed writing .lrc file {}", lrc_path.display()),
            ));
        }
        Ok(true)
    }

    fn inspect_audio_properties(song_info: &mut SongInfo, path: &Path) -> Result<(), AppError> {
        if asf_fallback::is_asf_path(path) {
            let info = asf_fallback::read_asf_info(path)?;
            if let Some(br) = info.bitrate_kbps {
                if br > 0 {
                    song_info.bitrate = Some(br);
                }
            }
            if let Some(sr) = info.samplerate {
                if sr > 0 {
                    song_info.samplerate = Some(sr);
                }
            }
            if let Some(ch) = info.channels {
                if ch > 0 {
                    song_info.channels = Some(ch);
                }
            }
            if let Some(dur) = info.duration_s {
                if dur > 0 {
                    song_info.duration_s = Some(dur);
                    song_info.duration = Some(seconds_to_hms(dur as f64));
                }
            }
            if let Some(codec) = info.codec {
                song_info.codec = Some(codec);
            }
            return Ok(());
        }

        let tagged = lofty::read_from_path(path).map_err(|e| {
            AppError::with_cause(
                ErrorCode::TaggingFailed,
                format!("Audio inspection failed for {}: {e}", path.display()),
                song_info.source.as_deref(),
                e,
            )
        })?;
        let props = tagged.properties();
        if let Some(br) = props.audio_bitrate().or_else(|| props.overall_bitrate()) {
            if br > 0 {
                song_info.bitrate = Some(br);
            }
        }
        if let Some(sr) = props.sample_rate() {
            if sr > 0 {
                song_info.samplerate = Some(sr);
            }
        }
        if let Some(ch) = props.channels() {
            if ch > 0 {
                song_info.channels = Some(ch);
            }
        }
        let dur_secs = props.duration().as_secs_f64();
        if dur_secs > 0.0 {
            song_info.duration_s = Some(dur_secs.round() as u64);
            song_info.duration = Some(seconds_to_hms(dur_secs));
        }
        let codec_name = match tagged.file_type() {
            FileType::Mpeg => "mp3",
            FileType::Flac => "flac",
            FileType::Mp4 => "aac",
            FileType::Vorbis => "vorbis",
            FileType::Opus => "opus",
            FileType::Speex => "speex",
            FileType::Aac => "aac",
            FileType::Wav => "pcm",
            FileType::Aiff => "aiff",
            FileType::Ape => "ape",
            FileType::Mpc => "musepack",
            FileType::WavPack => "wavpack",
            other => {
                let _ = other;
                ""
            }
        };
        if !codec_name.is_empty() {
            song_info.codec = Some(codec_name.to_string());
        }
        Ok(())
    }

    pub async fn process(
        &self,
        song_info: &mut SongInfo,
        file_path: &Path,
        auto_supplement_tags: bool,
        overwrite_tags: bool,
        cancel: &CancellationToken,
    ) -> TagWriteResult {
        let mut warnings = Vec::new();

        if let Ok(meta) = fs::metadata(file_path) {
            song_info.file_size_bytes = Some(meta.len());
            song_info.file_size = Some(byte2mb(meta.len()));
        }

        let inspect_path = file_path.to_path_buf();
        let mut inspect_song = song_info.clone();
        let inspect_res =
            tokio::task::spawn_blocking(move || -> (SongInfo, Result<(), AppError>) {
                let r = Self::inspect_audio_properties(&mut inspect_song, &inspect_path);
                (inspect_song, r)
            })
            .await;

        match inspect_res {
            Ok((updated_song, Ok(()))) => {
                *song_info = updated_song;
            }
            Ok((_, Err(err))) => {
                let msg = format!("[{}] {}", ErrorCode::TaggingFailed.as_str(), err.message);
                tracing::warn!("{msg}");
                warnings.push(msg);
            }
            Err(join_err) => {
                let msg = format!(
                    "[{}] Audio inspection task panicked: {join_err}",
                    ErrorCode::TaggingFailed.as_str()
                );
                tracing::warn!("{msg}");
                warnings.push(msg);
            }
        }

        let mut result = TagWriteResult {
            song_info: song_info.clone(),
            warnings,
            ..Default::default()
        };

        if !auto_supplement_tags {
            return result;
        }

        self.write_tags_and_assets(song_info, file_path, overwrite_tags, cancel, &mut result)
            .await;

        if let Ok(meta) = fs::metadata(file_path) {
            song_info.file_size_bytes = Some(meta.len());
            song_info.file_size = Some(byte2mb(meta.len()));
        }
        result.song_info = song_info.clone();
        result
    }

    pub async fn write_tags_and_assets(
        &self,
        song_info: &SongInfo,
        audio_path: &Path,
        overwrite: bool,
        cancel: &CancellationToken,
        result: &mut TagWriteResult,
    ) {
        if cancel.is_cancelled() {
            return;
        }
        let lyrics_text = Self::normalize_text(song_info.lyric.as_deref());
        let title = Self::normalize_text(song_info.song_name.as_deref());
        let album = Self::normalize_text(song_info.album.as_deref());
        let artists = Self::normalize_text(song_info.singers.as_deref());
        let cover_source = Self::normalize_text(song_info.cover_url.as_deref());

        if let Some(ref lrc) = lyrics_text {
            let p = audio_path.to_path_buf();
            let lrc_clone = lrc.clone();
            match tokio::task::spawn_blocking(move || {
                Self::save_lrc_to_file(&p, &lrc_clone, overwrite)
            })
            .await
            {
                Ok(Ok(saved)) => result.lrc_saved = saved,
                Ok(Err(e)) => {
                    let msg = format!(
                        "[{}] Saving .lrc failed for {}: {}",
                        ErrorCode::TaggingFailed.as_str(),
                        audio_path.display(),
                        e.message
                    );
                    tracing::warn!("{msg}");
                    result.warnings.push(msg);
                }
                Err(e) => {
                    let msg = format!(
                        "[{}] Saving .lrc task failed: {e}",
                        ErrorCode::TaggingFailed.as_str()
                    );
                    tracing::warn!("{msg}");
                    result.warnings.push(msg);
                }
            }
        }

        if cancel.is_cancelled() {
            return;
        }

        // Fetch cover art asynchronously before performing a single atomic safe_edit_audio pass.
        let mut cover_payload: Option<(Vec<u8>, String)> = None;
        if let Some(ref src) = cover_source {
            if Self::looks_like_cover_source(src) {
                match self
                    .load_image_bytes_and_mime(src, Some(song_info), cancel)
                    .await
                {
                    Ok((cover_bytes, mime)) => {
                        cover_payload = Some((cover_bytes, mime));
                    }
                    Err(e) if e.code == ErrorCode::Cancelled || cancel.is_cancelled() => {
                        return;
                    }
                    Err(e) => {
                        let msg = format!(
                            "[{}] Cover fetch/embed failed for {}: {}",
                            ErrorCode::TaggingFailed.as_str(),
                            audio_path.display(),
                            e.message
                        );
                        tracing::warn!("{msg}");
                        result.warnings.push(msg);
                    }
                }
            }
        }

        if cancel.is_cancelled() {
            return;
        }

        let has_lyrics = lyrics_text.is_some();
        let has_basic = title.is_some() || album.is_some() || artists.is_some();
        let has_cover = cover_payload.is_some();
        if !has_lyrics && !has_basic && !has_cover {
            return;
        }

        let p = audio_path.to_path_buf();
        let lrc_opt = lyrics_text.clone();
        let t = title.clone();
        let al = album.clone();
        let ar = artists.clone().map(|a| vec![a]);
        let cov = cover_payload;

        match tokio::task::spawn_blocking(move || {
            let mut lrc_ok = false;
            let mut basic_ok = false;
            let mut cover_ok = false;
            let mut step_warnings: Vec<String> = Vec::new();
            let edit_res = safe_edit_audio(&p, |tmp| {
                if let Some(ref lrc) = lrc_opt {
                    match Self::embed_lyrics(tmp, overwrite, lrc) {
                        Ok(ok) => lrc_ok = ok,
                        Err(e) => step_warnings.push(format!(
                            "[{}] Embedding lyrics failed: {}",
                            ErrorCode::TaggingFailed.as_str(),
                            e.message
                        )),
                    }
                }
                if t.is_some() || al.is_some() || ar.is_some() {
                    match Self::embed_basic_tags(
                        tmp,
                        overwrite,
                        t.as_deref(),
                        al.as_deref(),
                        ar.as_deref(),
                    ) {
                        Ok(ok) => basic_ok = ok,
                        Err(e) => step_warnings.push(format!(
                            "[{}] Embedding basic tags failed: {}",
                            ErrorCode::TaggingFailed.as_str(),
                            e.message
                        )),
                    }
                }
                if let Some((ref bytes, ref mime)) = cov {
                    match Self::embed_cover(tmp, overwrite, bytes, mime) {
                        Ok(ok) => cover_ok = ok,
                        Err(e) => step_warnings.push(format!(
                            "[{}] Embedding cover failed: {}",
                            ErrorCode::TaggingFailed.as_str(),
                            e.message
                        )),
                    }
                }
                Ok(lrc_ok || basic_ok || cover_ok)
            });
            (edit_res, lrc_ok, basic_ok, cover_ok, step_warnings)
        })
        .await
        {
            Ok((Ok(_), lrc_ok, basic_ok, cover_ok, step_warnings)) => {
                result.lyrics_embedded = lrc_ok;
                result.basic_tags_embedded = basic_ok;
                result.cover_embedded = cover_ok;
                for w in step_warnings {
                    tracing::warn!("{w}");
                    result.warnings.push(w);
                }
            }
            Ok((Err(e), _, _, _, step_warnings)) => {
                for w in step_warnings {
                    tracing::warn!("{w}");
                    result.warnings.push(w);
                }
                let msg = format!(
                    "[{}] Atomic tag write failed for {}: {}",
                    ErrorCode::TaggingFailed.as_str(),
                    audio_path.display(),
                    e.message
                );
                tracing::warn!("{msg}");
                result.warnings.push(msg);
            }
            Err(e) => {
                let msg = format!(
                    "[{}] Atomic tag write task failed: {e}",
                    ErrorCode::TaggingFailed.as_str()
                );
                tracing::warn!("{msg}");
                result.warnings.push(msg);
            }
        }
    }

    pub async fn load_image_bytes_and_mime(
        &self,
        cover: &str,
        song_info: Option<&SongInfo>,
        cancel: &CancellationToken,
    ) -> Result<(Vec<u8>, String), AppError> {
        let trimmed = cover.trim();
        if trimmed.is_empty() {
            return Err(AppError::new(
                ErrorCode::TaggingFailed,
                "Empty cover source",
            ));
        }

        if !trimmed.starts_with("http") {
            let path = PathBuf::from(trimmed);
            let data = tokio::fs::read(&path).await.map_err(|e| {
                AppError::with_cause(
                    ErrorCode::TaggingFailed,
                    format!("Failed reading local cover {}: {e}", path.display()),
                    None,
                    e,
                )
            })?;
            let guessed = mime_guess::from_path(&path)
                .first_raw()
                .unwrap_or("image/jpeg")
                .split(';')
                .next()
                .unwrap_or("image/jpeg")
                .to_ascii_lowercase();
            let mime = sniff_image_mime(&data, &guessed);
            if !mime.starts_with("image/") {
                return Err(AppError::new(
                    ErrorCode::TaggingFailed,
                    format!("Local cover is not an image ({mime})"),
                ));
            }
            return Ok((data, mime));
        }

        let mut opts = HttpRequestOptions {
            source_id: song_info.and_then(|s| s.source.clone()),
            phase: RequestPhase::Download,
            allow_redirects: true,
            stream: true,
            tls_fallback: true,
            isolate_cookies: true,
            ..Default::default()
        };
        if let Some(song) = song_info {
            if !song.default_download_headers.is_empty() {
                opts.base_headers = song.default_download_headers.clone();
            }
        }

        let mut resp = self
            .http_client
            .get_stream(trimmed, opts, cancel.clone())
            .await?;
        let content_type = resp
            .header("content-type")
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let guessed = if !content_type.is_empty() {
            content_type.clone()
        } else {
            mime_guess::from_path(trimmed.split('?').next().unwrap_or(trimmed))
                .first_raw()
                .unwrap_or("image/jpeg")
                .split(';')
                .next()
                .unwrap_or("image/jpeg")
                .to_ascii_lowercase()
        };

        const MAX_TAG_COVER_BYTES: usize = 8 * 1024 * 1024;
        if let Some(cl) = resp
            .header("content-length")
            .and_then(|v| v.trim().parse::<usize>().ok())
        {
            if cl > MAX_TAG_COVER_BYTES {
                return Err(AppError::new(
                    ErrorCode::TaggingFailed,
                    format!("Cover payload too large ({cl} bytes > {MAX_TAG_COVER_BYTES})"),
                ));
            }
        }

        let mut data = Vec::new();
        loop {
            let chunk = tokio::select! {
                _ = cancel.cancelled() => {
                    return Err(AppError::cancelled("Cover download cancelled", None));
                }
                next = resp.next_chunk() => next?,
            };
            let Some(bytes) = chunk else {
                break;
            };
            if data.len().saturating_add(bytes.len()) > MAX_TAG_COVER_BYTES {
                return Err(AppError::new(
                    ErrorCode::TaggingFailed,
                    format!("Cover payload exceeded {MAX_TAG_COVER_BYTES} bytes limit"),
                ));
            }
            data.extend_from_slice(&bytes);
        }
        if data.is_empty() {
            return Err(AppError::new(
                ErrorCode::TaggingFailed,
                "Empty cover response",
            ));
        }
        let mime = sniff_image_mime(&data, &guessed);
        if !mime.starts_with("image/") {
            return Err(AppError::new(
                ErrorCode::TaggingFailed,
                format!("Not an image (Content-Type={content_type:?})"),
            ));
        }
        Ok((data, mime))
    }

    pub fn embed_lyrics(
        audio_path: &Path,
        overwrite: bool,
        lyrics_text: &str,
    ) -> Result<bool, AppError> {
        let text = lyrics_text.replace("\r\n", "\n").trim().to_string();
        if text.is_empty() {
            return Ok(false);
        }

        if asf_fallback::is_asf_path(audio_path) {
            return asf_fallback::edit_asf_tags(
                audio_path,
                &AsfTagUpdate {
                    overwrite,
                    lyrics: Some(text),
                    ..Default::default()
                },
            );
        }

        let file_type = detect_lofty_file_type(audio_path)?;
        match file_type {
            FileType::Mpeg => {
                let mut tag = load_or_create_id3v2(audio_path)?;
                let has_uslt = (&tag).into_iter().any(|f| f.id_str() == "USLT");
                if has_uslt && !overwrite {
                    return Ok(false);
                }
                if overwrite {
                    let uslt_id = FrameId::Valid(Cow::Borrowed("USLT"));
                    let _ = tag.remove(&uslt_id).count();
                }
                tag.insert(Frame::UnsynchronizedText(UnsynchronizedTextFrame::new(
                    TextEncoding::UTF16,
                    *b"eng",
                    String::from("Lyrics"),
                    text,
                )));
                tag.save_to_path(audio_path, WriteOptions::new().use_id3v23(true))
                    .map_err(lofty_err)?;
                Ok(true)
            }
            FileType::Mp4 => {
                let mut ilst = load_or_create_ilst(audio_path)?;
                let lyr_ident = AtomIdent::Fourcc(*b"\xa9lyr");
                if ilst.get(&lyr_ident).is_some() && !overwrite {
                    return Ok(false);
                }
                ilst.replace_atom(Atom::new(lyr_ident, AtomData::UTF8(text)));
                ilst.save_to_path(audio_path, WriteOptions::default())
                    .map_err(lofty_err)?;
                Ok(true)
            }
            FileType::Flac | FileType::Vorbis | FileType::Opus | FileType::Speex => {
                let (mut vc, flac_pictures) = load_vorbis_comments(audio_path, file_type)?;
                if vc.get("LYRICS").is_some() && !overwrite {
                    return Ok(false);
                }
                vc.insert(String::from("LYRICS"), text);
                save_vorbis_comments(audio_path, file_type, &mut vc, flac_pictures)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    pub fn embed_basic_tags(
        audio_path: &Path,
        overwrite: bool,
        title: Option<&str>,
        album: Option<&str>,
        artists: Option<&[String]>,
    ) -> Result<bool, AppError> {
        let artist_list: Vec<String> = artists
            .unwrap_or(&[])
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let artist_str = if artist_list.is_empty() {
            None
        } else {
            Some(artist_list.join(", "))
        };

        if asf_fallback::is_asf_path(audio_path) {
            return asf_fallback::edit_asf_tags(
                audio_path,
                &AsfTagUpdate {
                    overwrite,
                    title: title.map(str::to_string),
                    artists: if artist_list.is_empty() {
                        None
                    } else {
                        Some(artist_list)
                    },
                    album: album.map(str::to_string),
                    ..Default::default()
                },
            );
        }

        let file_type = detect_lofty_file_type(audio_path)?;
        let mut changed = false;

        match file_type {
            FileType::Mpeg => {
                let mut tag = load_or_create_id3v2(audio_path)?;
                let tit2 = FrameId::Valid(Cow::Borrowed("TIT2"));
                let talb = FrameId::Valid(Cow::Borrowed("TALB"));
                let tpe1 = FrameId::Valid(Cow::Borrowed("TPE1"));

                if let Some(t) = title {
                    if !t.is_empty() && (overwrite || tag.get(&tit2).is_none()) {
                        tag.insert(Frame::Text(TextInformationFrame::new(
                            tit2,
                            TextEncoding::UTF16,
                            t.to_string(),
                        )));
                        changed = true;
                    }
                }
                if let Some(al) = album {
                    if !al.is_empty() && (overwrite || tag.get(&talb).is_none()) {
                        tag.insert(Frame::Text(TextInformationFrame::new(
                            talb,
                            TextEncoding::UTF16,
                            al.to_string(),
                        )));
                        changed = true;
                    }
                }
                if let Some(ar) = artist_str {
                    if overwrite || tag.get(&tpe1).is_none() {
                        tag.insert(Frame::Text(TextInformationFrame::new(
                            tpe1,
                            TextEncoding::UTF16,
                            ar,
                        )));
                        changed = true;
                    }
                }
                if changed {
                    tag.save_to_path(audio_path, WriteOptions::new().use_id3v23(true))
                        .map_err(lofty_err)?;
                }
                Ok(changed)
            }
            FileType::Mp4 => {
                let mut ilst = load_or_create_ilst(audio_path)?;
                let nam_id = AtomIdent::Fourcc(*b"\xa9nam");
                let alb_id = AtomIdent::Fourcc(*b"\xa9alb");
                let art_id = AtomIdent::Fourcc(*b"\xa9ART");

                if let Some(t) = title {
                    if !t.is_empty() && (overwrite || ilst.get(&nam_id).is_none()) {
                        ilst.replace_atom(Atom::new(nam_id, AtomData::UTF8(t.to_string())));
                        changed = true;
                    }
                }
                if let Some(al) = album {
                    if !al.is_empty() && (overwrite || ilst.get(&alb_id).is_none()) {
                        ilst.replace_atom(Atom::new(alb_id, AtomData::UTF8(al.to_string())));
                        changed = true;
                    }
                }
                if !artist_list.is_empty() && (overwrite || ilst.get(&art_id).is_none()) {
                    let data_items: Vec<AtomData> =
                        artist_list.into_iter().map(AtomData::UTF8).collect();
                    if let Some(atom) = Atom::from_collection(art_id, data_items) {
                        ilst.replace_atom(atom);
                        changed = true;
                    }
                }
                if changed {
                    ilst.save_to_path(audio_path, WriteOptions::default())
                        .map_err(lofty_err)?;
                }
                Ok(changed)
            }
            FileType::Flac | FileType::Vorbis | FileType::Opus | FileType::Speex => {
                let (mut vc, flac_pictures) = load_vorbis_comments(audio_path, file_type)?;
                if let Some(t) = title {
                    if !t.is_empty() && (overwrite || vc.get("TITLE").is_none()) {
                        vc.insert(String::from("TITLE"), t.to_string());
                        changed = true;
                    }
                }
                if let Some(al) = album {
                    if !al.is_empty() && (overwrite || vc.get("ALBUM").is_none()) {
                        vc.insert(String::from("ALBUM"), al.to_string());
                        changed = true;
                    }
                }
                if !artist_list.is_empty() && (overwrite || vc.get("ARTIST").is_none()) {
                    let _ = vc.remove("ARTIST").count();
                    for a in artist_list {
                        vc.push(String::from("ARTIST"), a);
                    }
                    changed = true;
                }
                if changed {
                    save_vorbis_comments(audio_path, file_type, &mut vc, flac_pictures)?;
                }
                Ok(changed)
            }
            _ => Ok(false),
        }
    }

    pub fn embed_cover(
        audio_path: &Path,
        overwrite: bool,
        cover_bytes: &[u8],
        mime: &str,
    ) -> Result<bool, AppError> {
        if cover_bytes.is_empty() {
            return Ok(false);
        }

        if asf_fallback::is_asf_path(audio_path) {
            return asf_fallback::edit_asf_tags(
                audio_path,
                &AsfTagUpdate {
                    overwrite,
                    cover_bytes: Some(cover_bytes.to_vec()),
                    cover_mime: Some(mime.to_string()),
                    ..Default::default()
                },
            );
        }

        let file_type = detect_lofty_file_type(audio_path)?;
        let mime_type = MimeType::from_str(mime);

        match file_type {
            FileType::Mpeg => {
                let mut tag = load_or_create_id3v2(audio_path)?;
                let has_apic = (&tag).into_iter().any(|f| f.id_str() == "APIC");
                if has_apic && !overwrite {
                    return Ok(false);
                }
                if overwrite {
                    let apic_id = FrameId::Valid(Cow::Borrowed("APIC"));
                    let _ = tag.remove(&apic_id).count();
                }
                let pic = Picture::new_unchecked(
                    PictureType::CoverFront,
                    Some(mime_type),
                    Some(String::from("Cover")),
                    cover_bytes.to_vec(),
                );
                tag.insert(Frame::Picture(AttachedPictureFrame::new(
                    TextEncoding::UTF16,
                    pic,
                )));
                tag.save_to_path(audio_path, WriteOptions::new().use_id3v23(true))
                    .map_err(lofty_err)?;
                Ok(true)
            }
            FileType::Mp4 => {
                let (mp4_bytes, mp4_mime) = if mime == "image/jpeg" || mime == "image/png" {
                    (Cow::Borrowed(cover_bytes), mime_type)
                } else {
                    // MP4 `covr` atom strictly accepts JPEG or PNG; transcode WebP/GIF/other to PNG.
                    match image::load_from_memory(cover_bytes) {
                        Ok(img) => {
                            let mut png_buf = std::io::Cursor::new(Vec::new());
                            if let Err(err) = img.write_to(&mut png_buf, image::ImageFormat::Png) {
                                tracing::warn!(
                                    "Failed transcoding `{mime}` cover to PNG for MP4 {}: {err}",
                                    audio_path.display()
                                );
                                return Ok(false);
                            }
                            (Cow::Owned(png_buf.into_inner()), MimeType::Png)
                        }
                        Err(err) => {
                            tracing::warn!(
                                "Skipping unsupported MP4 cover MIME `{mime}` for {} (decode failed: {err})",
                                audio_path.display()
                            );
                            return Ok(false);
                        }
                    }
                };
                let mut ilst = load_or_create_ilst(audio_path)?;
                if ilst.pictures().is_some_and(|mut it| it.next().is_some()) && !overwrite {
                    return Ok(false);
                }
                if overwrite {
                    ilst.remove_pictures();
                }
                let pic = Picture::new_unchecked(
                    PictureType::Other,
                    Some(mp4_mime),
                    None,
                    mp4_bytes.into_owned(),
                );
                ilst.insert_picture(pic);
                ilst.save_to_path(audio_path, WriteOptions::default())
                    .map_err(lofty_err)?;
                Ok(true)
            }
            FileType::Flac => {
                let (mut vc, _) = load_vorbis_comments(audio_path, file_type)?;
                if !vc.pictures().is_empty() && !overwrite {
                    return Ok(false);
                }
                if overwrite {
                    vc.remove_pictures();
                }
                let pic = Picture::new_unchecked(
                    PictureType::CoverFront,
                    Some(mime_type),
                    Some(String::from("Cover")),
                    cover_bytes.to_vec(),
                );
                vc.insert_picture(pic, None).map_err(lofty_err)?;
                save_vorbis_comments(audio_path, file_type, &mut vc, Vec::new())?;
                Ok(true)
            }
            FileType::Vorbis | FileType::Opus | FileType::Speex => {
                let (mut vc, flac_pictures) = load_vorbis_comments(audio_path, file_type)?;
                if (!vc.pictures().is_empty() || vc.get("METADATA_BLOCK_PICTURE").is_some())
                    && !overwrite
                {
                    return Ok(false);
                }
                if overwrite {
                    vc.remove_pictures();
                    let _ = vc.remove("METADATA_BLOCK_PICTURE").count();
                }
                let pic = Picture::new_unchecked(
                    PictureType::CoverFront,
                    Some(mime_type),
                    Some(String::from("Cover")),
                    cover_bytes.to_vec(),
                );
                vc.insert_picture(pic, None).map_err(lofty_err)?;
                save_vorbis_comments(audio_path, file_type, &mut vc, flac_pictures)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

fn sniff_image_mime(data: &[u8], fallback: &str) -> String {
    if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg".to_string()
    } else if data.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        "image/png".to_string()
    } else if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        "image/webp".to_string()
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        "image/gif".to_string()
    } else if data.starts_with(b"BM") {
        "image/bmp".to_string()
    } else {
        fallback.to_string()
    }
}

fn lofty_err(e: lofty::error::LoftyError) -> AppError {
    AppError::with_cause(
        ErrorCode::TaggingFailed,
        format!("Lofty error: {e}"),
        None,
        e,
    )
}

fn detect_lofty_file_type(path: &Path) -> Result<FileType, AppError> {
    let probe = Probe::open(path)
        .map_err(lofty_err)?
        .guess_file_type()
        .map_err(|e| {
            AppError::with_cause(
                ErrorCode::TaggingFailed,
                format!("Probe error: {e}"),
                None,
                e,
            )
        })?;
    probe.file_type().ok_or_else(|| {
        AppError::new(
            ErrorCode::TaggingFailed,
            format!("Unsupported audio format for {}", path.display()),
        )
    })
}

fn load_or_create_id3v2(path: &Path) -> Result<Id3v2Tag, AppError> {
    let file = File::open(path).map_err(|e| {
        AppError::with_cause(
            ErrorCode::TaggingFailed,
            format!("Failed opening MP3 {}: {e}", path.display()),
            None,
            e,
        )
    })?;
    let mut reader = BufReader::new(file);
    let mpeg = MpegFile::read_from(&mut reader, ParseOptions::new().read_properties(false))
        .map_err(lofty_err)?;
    let mut tagged: lofty::file::TaggedFile = mpeg.into();
    if let Some(tag) = tagged.remove(lofty::tag::TagType::Id3v2) {
        return Ok(tag.into());
    }
    Ok(Id3v2Tag::new())
}

fn load_or_create_ilst(path: &Path) -> Result<Ilst, AppError> {
    let file = File::open(path).map_err(|e| {
        AppError::with_cause(
            ErrorCode::TaggingFailed,
            format!("Failed opening MP4 {}: {e}", path.display()),
            None,
            e,
        )
    })?;
    let mut reader = BufReader::new(file);
    let mp4 = Mp4File::read_from(&mut reader, ParseOptions::new().read_properties(false))
        .map_err(lofty_err)?;
    let mut tagged: lofty::file::TaggedFile = mp4.into();
    if let Some(tag) = tagged.remove(lofty::tag::TagType::Mp4Ilst) {
        return Ok(tag.into());
    }
    Ok(Ilst::new())
}

type StoredPicture = (Picture, lofty::picture::PictureInformation);

fn load_vorbis_comments(
    path: &Path,
    file_type: FileType,
) -> Result<(VorbisComments, Vec<StoredPicture>), AppError> {
    let file = File::open(path).map_err(|e| {
        AppError::with_cause(
            ErrorCode::TaggingFailed,
            format!("Failed opening audio {}: {e}", path.display()),
            None,
            e,
        )
    })?;
    let mut reader = BufReader::new(file);
    let opts = ParseOptions::new().read_properties(false);
    match file_type {
        FileType::Flac => {
            let flac = FlacFile::read_from(&mut reader, opts).map_err(lofty_err)?;
            let mut vc = flac.vorbis_comments().cloned().unwrap_or_default();
            for (pic, info) in flac.pictures() {
                let _ = vc.insert_picture(pic.clone(), Some(*info));
            }
            Ok((vc, Vec::new()))
        }
        FileType::Vorbis => {
            let vf = VorbisFile::read_from(&mut reader, opts).map_err(lofty_err)?;
            Ok((vf.vorbis_comments().clone(), Vec::new()))
        }
        FileType::Opus => {
            let of = OpusFile::read_from(&mut reader, opts).map_err(lofty_err)?;
            Ok((of.vorbis_comments().clone(), Vec::new()))
        }
        FileType::Speex => {
            let sf = SpeexFile::read_from(&mut reader, opts).map_err(lofty_err)?;
            Ok((sf.vorbis_comments().clone(), Vec::new()))
        }
        _ => Ok((VorbisComments::new(), Vec::new())),
    }
}

fn save_vorbis_comments(
    path: &Path,
    _file_type: FileType,
    vc: &mut VorbisComments,
    extra_pictures: Vec<StoredPicture>,
) -> Result<(), AppError> {
    for (pic, info) in extra_pictures {
        vc.insert_picture(pic, Some(info)).map_err(lofty_err)?;
    }
    vc.save_to_path(path, WriteOptions::default())
        .map_err(lofty_err)?;
    Ok(())
}
