//! Headless `ZusicAppService` facade, Tokio runtime lifecycle, and domain re-exports for GUI/tests.

pub mod fallback_match;
pub mod player;
pub mod preview_cache;
pub mod service;
pub mod updater;

pub use fallback_match::rank_cross_source_candidates;
pub use player::{list_audio_output_devices, probe_audio_bytes, AudioPlayer};
pub use preview_cache::{CachedPreviewHit, PreviewAudioCache, PreviewCacheStats};
pub use updater::{
    check_latest_release, download_and_verify_update, is_newer_version,
    launch_verified_self_replace, parse_semver_tuple, parse_sha256sums, ReleaseUpdateInfo,
    VerifiedUpdateArtifact,
};
pub use zusic_core::{
    active_lrc_index, format_duration_ms, parse_lrc, DependencyItem, DependencyStatus,
    EnvironmentReport, LrcLine, PlaybackSnapshot, PlaybackStatus,
};
pub use zusic_download::DownloadManager;
pub use zusic_net::{
    clean_lrc, cookies2dict, cookies2string, legalize_string, AudioProbe, EndpointHealthSnapshot,
    HttpClient, HttpTransport, MockTransport, RecordedRequest, TransportRequest, TransportResponse,
};
pub use zusic_sources::{
    make_factory, AdapterContext, BuiltinAdapterSpec, ProgressCallback, SearchOptions,
    SourceAdapter, SourceAdapterFactory, SourceMetadata, SourceRegistry, BUILTIN_ADAPTER_SPECS,
    MAINSTREAM_FIVE_IDS,
};

pub use service::{ZusicAppService, ZusicAppServiceBuilder};

pub fn crate_name() -> &'static str {
    "zusic-app"
}
