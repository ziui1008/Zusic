//! SourceAdapter trait, BaseAdapterHelper, SourceRegistry, 4 crypto modules, and 8 source adapters.

pub mod base;
pub mod bilibili;
pub mod crypto_kugou;
pub mod crypto_kuwo;
pub mod crypto_netease;
pub mod crypto_qq;
pub mod custom_resolver;
pub mod discover;
pub mod kugou;
pub mod kuwo;
pub mod migu;
pub mod netease;
pub mod qianqian;
pub mod qq;
pub mod registry;
pub mod third_party;
pub mod ximalaya;

pub use base::{
    build_song_info, build_url_with_query, encode_form_pairs, is_meta_checked, json_as_f64,
    json_as_string, mark_meta_checked, merge_resolved_playable, AdapterContext, BaseAdapterHelper,
    ProgressCallback, SearchOptions, SourceAdapter, SourceMetadata, BOOTSTRAP_CACHE_TTL,
    META_CHECKED_SENTINEL,
};
pub use bilibili::BilibiliAdapter;
pub use crypto_kugou::KugouCryptoUtils;
pub use crypto_kuwo::KuwoCryptoUtils;
pub use crypto_netease::{python_json_dumps_ascii, EapiCryptoUtils, WeapiCryptoUtils};
pub use crypto_qq::{Credential, Device, QQCryptoUtils, QimeiResult, DEFAULT_Q36};
pub use custom_resolver::{
    execute_single_custom_resolver, extract_json_path, render_resolver_template,
    resolve_with_custom_resolvers,
};
pub use discover::{builtin_discover_charts, fetch_chart_tracks, fetch_search_suggestions};
pub use kugou::KugouAdapter;
pub use kuwo::KuwoAdapter;
pub use migu::MiguAdapter;
pub use netease::{znnu_aes_gcm_decrypt, znnu_sign_params, NeteaseAdapter};
pub use qianqian::QianqianAdapter;
pub use qq::QQAdapter;
pub use registry::{
    make_factory, BuiltinAdapterSpec, SourceAdapterFactory, SourceRegistry, BUILTIN_ADAPTER_SPECS,
    MAINSTREAM_FIVE_IDS,
};
pub use ximalaya::XimalayaAdapter;

pub fn crate_name() -> &'static str {
    "zusic-sources"
}

#[cfg(test)]
mod tests;
