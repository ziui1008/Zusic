//! HTTP transport abstraction, client, audio probe, text/LRC/cookie/host utilities.

pub mod audio_probe;
pub mod cookies;
pub mod health;
pub mod hosts;
pub mod http_client;
pub mod text;
pub mod transport;

pub use audio_probe::{mime_to_preferred_ext, AudioProbe};
pub use cookies::{
    cookies2dict, cookies2string, cookies_map_to_string, cookies_pairs_to_string,
    cookies_str_to_dict, format_cookie_pair, try_cookies_from_json_value,
};
pub use health::{AttemptPermit, EndpointHealthTracker};
pub use hosts::*;
pub use http_client::{HttpClient, HttpRequestOptions, DEFAULT_USER_AGENT};
pub use text::{
    atomic_write_text, byte2mb, choose_audio_ext_from_ffprobe_output, clean_lrc,
    dedup_json_keep_order, dedup_keep_order, extract_duration_seconds_from_lrc, format_size,
    is_valid_status, legalize_string, mb2byte, resp2json, safe_extract_from_dict,
    search_dict_by_key, seconds_to_hms,
};
pub use transport::{
    HttpTransport, MockTransport, RecordedRequest, ReqwestTransport, TransportRequest,
    TransportResponse,
};

#[cfg(feature = "tls-impersonate")]
pub use transport::WreqImpersonateTransport;

pub fn crate_name() -> &'static str {
    "zusic-net"
}

#[cfg(test)]
mod tests;
