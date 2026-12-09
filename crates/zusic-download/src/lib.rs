//! DownloadManager, HlsDownloader, TagWriter, and pure-Rust ASF/WMA metadata fallback.

pub mod asf_fallback;
pub mod hls;
pub mod manager;
pub mod tagger;

pub use asf_fallback::{
    edit_asf_tags, is_asf_path, pack_wm_picture, read_asf_info, validate_asf_file, AsfAudioInfo,
    AsfTagUpdate, ASF_HEADER_GUID,
};
pub use hls::{
    find_ffmpeg_in_path, parse_m3u8_text, run_cancellable_command, DownloadReport, HlsDownloader,
    HlsProgressCallback, KeySpec, MapSpec, SegmentSpec, VariantInfo, CREATE_NO_WINDOW,
};
pub use manager::DownloadManager;
pub use tagger::{audio_readable, safe_edit_audio, TagWriteResult, TagWriter};

pub fn crate_name() -> &'static str {
    "zusic-download"
}
