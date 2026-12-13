//! DownloadManager, HlsDownloader, TagWriter, and pure-Rust ASF/WMA metadata fallback.

pub mod asf_fallback;
pub mod env_manager;
pub mod hls;
pub mod manager;
pub mod tagger;

pub use asf_fallback::{
    edit_asf_tags, is_asf_path, pack_wm_picture, read_asf_info, validate_asf_file, AsfAudioInfo,
    AsfTagUpdate, ASF_HEADER_GUID,
};
pub use env_manager::{
    check_environment, check_environment_with_options, check_environment_with_verify,
    install_ffmpeg, install_ffmpeg_with_options, pinned_sha256_for_url, probe_ffmpeg_version,
    resolve_ffmpeg_path, resolve_ffmpeg_path_with_search, EnvProgressCallback,
    DEFAULT_FFMPEG_MIRRORS,
};
pub use hls::{
    find_ffmpeg_in_path, parse_m3u8_text, run_cancellable_command, DownloadReport, HlsDownloader,
    HlsProgressCallback, KeySpec, MapSpec, SegmentSpec, VariantInfo, CREATE_NO_WINDOW,
};
pub use manager::{DownloadCompletedCallback, DownloadManager};
pub use tagger::{audio_readable, safe_edit_audio, TagWriteResult, TagWriter};

pub fn crate_name() -> &'static str {
    "zusic-download"
}
