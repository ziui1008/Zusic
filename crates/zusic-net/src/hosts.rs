//! URL domain and platform host matching utilities matching `musicdl 2.14.2`.

use url::Url;

pub const APPLE_MUSIC_HOSTS: &[&str] = &[
    "music.apple.com",
    "geo.music.apple.com",
    "embed.music.apple.com",
    "itunes.apple.com",
    "geo.itunes.apple.com",
    "apple.com",
];
pub const AUDIUS_MUSIC_HOSTS: &[&str] = &["audius.co", "www.audius.co"];
pub const BODIAN_MUSIC_HOSTS: &[&str] = &[
    "bodian.kuwo.cn",
    "h5app.kuwo.cn",
    "bd-api.kuwo.cn",
    "ab-bodian.kuwo.cn",
    "bodiancdn.kuwo.cn",
    "bodianimgcdn.kuwo.cn",
];
pub const BODIAN_MUSIC_HOST: &[&str] = BODIAN_MUSIC_HOSTS;
pub const CCMIXTER_MUSIC_HOSTS: &[&str] = &["ccmixter.org", "www.ccmixter.org"];
pub const DEEZER_MUSIC_HOSTS: &[&str] = &["deezer.com", "www.deezer.com", "deezer.page.link"];
pub const FIVESING_MUSIC_HOSTS: &[&str] = &["5sing.kugou.com"];
pub const JOOX_MUSIC_HOSTS: &[&str] = &["joox.com"];
pub const JAMENDO_MUSIC_HOSTS: &[&str] = &["jamendo.com"];
pub const KUWO_MUSIC_HOSTS: &[&str] = &["kuwo.cn", "www.kuwo.cn", "m.kuwo.cn", "mobile.kuwo.cn"];
pub const KUGOU_MUSIC_HOSTS: &[&str] =
    &["www.kugou.com", "m.kugou.com", "kugou.com", "h5.kugou.com"];
pub const MIGU_MUSIC_HOSTS: &[&str] = &[
    "music.migu.cn",
    "m.music.migu.cn",
    "h5.nf.migu.cn",
    "c.migu.cn",
    "migu.cn",
];
pub const NETEASE_MUSIC_HOSTS: &[&str] = &[
    "music.163.com",
    "y.music.163.com",
    "m.music.163.com",
    "3g.music.163.com",
    "163cn.tv",
];
pub const QQ_MUSIC_HOSTS: &[&str] = &[
    "y.qq.com",
    "i.y.qq.com",
    "m.y.qq.com",
    "c.y.qq.com",
    "c6.y.qq.com",
    "music.qq.com",
];
pub const QIANQIAN_MUSIC_HOSTS: &[&str] = &["music.91q.com", "music.taihe.com", "music.baidu.com"];
pub const QOBUZ_MUSIC_HOSTS: &[&str] = &[
    "open.qobuz.com",
    "play.qobuz.com",
    "www.qobuz.com",
    "qobuz.com",
];
pub const STREETVOICE_MUSIC_HOSTS: &[&str] = &["streetvoice.cn"];
pub const SOUNDCLOUD_MUSIC_HOSTS: &[&str] = &["soundcloud.com"];
pub const SODA_MUSIC_HOSTS: &[&str] = &[
    "qishui.douyin.com",
    "music.douyin.com",
    "www.qishui.com",
    "www.douyin.com",
    "z-qishui.douyin.com",
    "lf-luna-release.qishui.com",
    "luna-web.douyin.com",
    "bubble.qishui.com",
    "qishui.com",
    "douyin.com",
];
pub const SPOTIFY_MUSIC_HOSTS: &[&str] = &[
    "open.spotify.com",
    "spotify.link",
    "play.spotify.com",
    "spotify.com",
];
pub const SUNO_MUSIC_HOSTS: &[&str] = &["suno.com", "app.suno.ai", "alpha.suno.ai"];
pub const TIDAL_MUSIC_HOSTS: &[&str] = &["tidal.com", "listen.tidal.com", "embed.tidal.com"];
pub const YANDEX_MUSIC_HOSTS: &[&str] = &[
    "music.yandex.com",
    "music.yandex.ru",
    "music.yandex.kz",
    "music.yandex.by",
    "music.yandex.uz",
];
pub const FMA_MUSIC_HOSTS: &[&str] = &["freemusicarchive.org"];
pub const JIOSAAVN_MUSIC_HOSTS: &[&str] = &[
    "jiosaavn.com",
    "www.jiosaavn.com",
    "saavn.com",
    "www.saavn.com",
    "jiosaa.vn",
];
pub const MOOV_MUSIC_HOSTS: &[&str] = &[
    "moov.hk",
    "www.moov.hk",
    "app.moov.hk",
    "s.moov.hk",
    "moov-music.com",
];
pub const BILIBILI_HOSTS: &[&str] = &[
    "www.bilibili.com",
    "m.bilibili.com",
    "bilibili.com",
    "b23.tv",
];
pub const XIMALAYA_HOSTS: &[&str] = &["www.ximalaya.com", "m.ximalaya.com", "ximalaya.com"];

/// Extract normalized lowercase hostname from a URL (prepending `https://` if scheme is missing).
pub fn obtain_hostname(url: &str) -> Option<String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = Url::parse(&candidate).ok()?;
    let host = parsed.host_str()?;
    let cleaned = host.to_ascii_lowercase().trim_matches('.').to_string();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

/// Check whether `host` matches any domain or subdomain suffix in `suffixes`.
pub fn host_matches_suffix(host: Option<&str>, suffixes: &[&str]) -> bool {
    let Some(h) = host else {
        return false;
    };
    let h_norm = h.trim().to_ascii_lowercase();
    let h_norm = h_norm.trim_matches('.');
    if h_norm.is_empty() {
        return false;
    }
    suffixes.iter().any(|s| {
        let s_norm = s.trim().to_ascii_lowercase();
        let s_norm = s_norm.trim_matches('.');
        h_norm == s_norm || h_norm.ends_with(&format!(".{s_norm}"))
    })
}

pub use host_matches_suffix as hostmatchessuffix;
pub use obtain_hostname as obtainhostname;
