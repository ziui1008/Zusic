//! Async HTTP client with 4-layer config merging, per-source cookie isolation, retries, TLS fallback, and cancellation.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;

use zusic_core::{
    merge_request_overrides, AppConfig, AppError, CookieInput, ErrorCode, RequestOverrides,
    RequestPhase, ResolvedRequestOptions,
};

use crate::health::EndpointHealthTracker;
use crate::transport::{HttpTransport, ReqwestTransport, TransportRequest, TransportResponse};

pub const DEFAULT_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";

const DESKTOP_USER_AGENTS: &[&str] = &[
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36",
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/133.0.0.0 Safari/537.36 Edg/133.0.0.0",
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:136.0) Gecko/20100101 Firefox/136.0",
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36",
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36",
];

#[derive(Debug, Clone)]
pub struct HttpRequestOptions {
    pub source_id: Option<String>,
    pub phase: RequestPhase,
    pub base_headers: BTreeMap<String, String>,
    pub base_cookies: Option<CookieInput>,
    pub base_proxies: BTreeMap<String, String>,
    pub request_overrides: Option<RequestOverrides>,
    pub body: Option<Vec<u8>>,
    pub allow_redirects: bool,
    pub stream: bool,
    pub raise_for_status: bool,
    pub tls_fallback: bool,
    pub max_retries: Option<usize>,
    pub use_impersonate: Option<bool>,
    pub timeout_connect_s: Option<f64>,
    pub timeout_read_s: Option<f64>,
    /// When `true`, suppresses global/source config cookies and session cookie jars so
    /// platform credentials are never leaked to third-party APIs or foreign CDNs.
    pub isolate_cookies: bool,
}

impl Default for HttpRequestOptions {
    fn default() -> Self {
        Self {
            source_id: None,
            phase: RequestPhase::Search,
            base_headers: BTreeMap::new(),
            base_cookies: None,
            base_proxies: BTreeMap::new(),
            request_overrides: None,
            body: None,
            allow_redirects: true,
            stream: false,
            raise_for_status: true,
            tls_fallback: false,
            max_retries: None,
            use_impersonate: None,
            timeout_connect_s: None,
            timeout_read_s: None,
            isolate_cookies: false,
        }
    }
}

type CookieJarKey = (String, bool, String);
type CookieJarMap = HashMap<CookieJarKey, BTreeMap<String, String>>;
type BootstrapCacheMap = HashMap<String, (Instant, serde_json::Value)>;

const MAX_BOOTSTRAP_CACHE_ENTRIES: usize = 128;

pub struct HttpClient {
    config: RwLock<AppConfig>,
    transport: Arc<dyn HttpTransport>,
    #[cfg(feature = "tls-impersonate")]
    impersonate_transport: Option<Arc<dyn HttpTransport>>,
    cookie_jars: Mutex<CookieJarMap>,
    bootstrap_cache: Mutex<BootstrapCacheMap>,
    warned_missing_impersonate: AtomicBool,
    health_tracker: EndpointHealthTracker,
}

impl HttpClient {
    pub fn new(config: AppConfig) -> Self {
        Self {
            config: RwLock::new(config),
            transport: Arc::new(ReqwestTransport::new()),
            #[cfg(feature = "tls-impersonate")]
            impersonate_transport: Some(Arc::new(crate::transport::WreqImpersonateTransport)),
            cookie_jars: Mutex::new(HashMap::new()),
            bootstrap_cache: Mutex::new(HashMap::new()),
            warned_missing_impersonate: AtomicBool::new(false),
            health_tracker: EndpointHealthTracker::new(),
        }
    }

    pub fn with_transport(config: AppConfig, transport: Arc<dyn HttpTransport>) -> Self {
        Self {
            config: RwLock::new(config),
            transport,
            #[cfg(feature = "tls-impersonate")]
            impersonate_transport: None,
            cookie_jars: Mutex::new(HashMap::new()),
            bootstrap_cache: Mutex::new(HashMap::new()),
            warned_missing_impersonate: AtomicBool::new(false),
            health_tracker: EndpointHealthTracker::new(),
        }
    }

    pub fn health_tracker(&self) -> &EndpointHealthTracker {
        &self.health_tracker
    }

    /// Retrieve an instance-scoped cached bootstrap/handshake value if it has not expired.
    pub fn get_cached_value(&self, key: &str) -> Option<serde_json::Value> {
        let now = Instant::now();
        let mut cache = self
            .bootstrap_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((expires_at, val)) = cache.get(key) {
            if now < *expires_at {
                return Some(val.clone());
            }
            cache.remove(key);
        }
        None
    }

    /// Store an instance-scoped bootstrap/handshake value with a bounded TTL.
    pub fn set_cached_value(
        &self,
        key: impl Into<String>,
        value: serde_json::Value,
        ttl: Duration,
    ) {
        if ttl.is_zero() {
            return;
        }
        let now = Instant::now();
        let mut cache = self
            .bootstrap_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if cache.len() >= MAX_BOOTSTRAP_CACHE_ENTRIES {
            cache.retain(|_, (expires_at, _)| now < *expires_at);
            if cache.len() >= MAX_BOOTSTRAP_CACHE_ENTRIES {
                cache.clear();
            }
        }
        cache.insert(key.into(), (now + ttl, value));
    }

    /// Invalidate a single cached bootstrap entry (e.g. when a cached token is rejected).
    pub fn invalidate_cached_value(&self, key: &str) {
        let mut cache = self
            .bootstrap_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        cache.remove(key);
    }

    pub fn config(&self) -> AppConfig {
        self.config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn update_config(&self, config: AppConfig) {
        let mut guard = self.config.write().unwrap_or_else(|e| e.into_inner());
        *guard = config;
    }

    pub fn renew_session(&self, source_id: Option<&str>) {
        let mut jars = self.cookie_jars.lock().unwrap_or_else(|e| e.into_inner());
        match source_id {
            Some(sid) => {
                let scope = if sid.is_empty() { "_global" } else { sid };
                jars.retain(|(s, _, _), _| s != scope);
            }
            None => {
                jars.clear();
            }
        }
    }

    pub fn close(&self) {
        self.renew_session(None);
        self.bootstrap_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    pub fn jar_count(&self) -> usize {
        self.cookie_jars
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    fn random_user_agent() -> &'static str {
        let idx = fastrand::usize(..DESKTOP_USER_AGENTS.len());
        DESKTOP_USER_AGENTS[idx]
    }

    fn should_use_impersonate(
        &self,
        cfg: &AppConfig,
        phase: RequestPhase,
        explicit: Option<bool>,
    ) -> bool {
        let requested = explicit.unwrap_or_else(|| cfg.enable_tls_impersonate(phase));
        if !requested {
            return false;
        }
        #[cfg(feature = "tls-impersonate")]
        {
            self.impersonate_transport.is_some()
        }
        #[cfg(not(feature = "tls-impersonate"))]
        {
            if !self
                .warned_missing_impersonate
                .swap(true, Ordering::Relaxed)
            {
                tracing::warn!(
                    "TLS impersonation (curl_cffi/wreq) requested in config, but zusic-net was compiled without `tls-impersonate`; falling back gracefully to ReqwestTransport."
                );
            }
            false
        }
    }

    pub fn build_request_options(&self, opts: &HttpRequestOptions) -> ResolvedRequestOptions {
        let cfg = self.config();
        let mut default_headers = BTreeMap::new();
        default_headers.insert("User-Agent".to_string(), DEFAULT_USER_AGENT.to_string());
        for (k, v) in &opts.base_headers {
            default_headers.retain(|existing, _| !existing.eq_ignore_ascii_case(k));
            default_headers.insert(k.clone(), v.clone());
        }

        let mut merged = merge_request_overrides(
            Some(&cfg),
            opts.source_id.as_deref(),
            opts.phase,
            Some(&default_headers),
            opts.base_cookies.as_ref(),
            Some(&opts.base_proxies),
            opts.request_overrides.as_ref(),
        );

        // Deduplicate headers case-insensitively so lowercase keys (e.g. `user-agent`)
        // never emit duplicate headers alongside canonical keys.
        let mut deduped_headers = BTreeMap::new();
        for (k, v) in merged.headers {
            if let Some(existing_key) = deduped_headers
                .keys()
                .find(|existing: &&String| existing.eq_ignore_ascii_case(&k))
                .cloned()
            {
                deduped_headers.remove(&existing_key);
            }
            deduped_headers.insert(k, v);
        }
        merged.headers = deduped_headers;

        if opts.isolate_cookies {
            merged.headers.retain(|k, _| {
                !k.eq_ignore_ascii_case("cookie") && !k.eq_ignore_ascii_case("authorization")
            });
            // Never forward global, per-source, or caller request_overrides cookies/auth
            // when cookie isolation is requested (third-party APIs & cross-origin CDNs).
            merged.cookies = merge_request_overrides(
                None,
                None,
                opts.phase,
                None,
                opts.base_cookies.as_ref(),
                None,
                None,
            )
            .cookies;
        }

        let has_explicit_ua = opts.request_overrides.as_ref().is_some_and(|ro| {
            ro.headers
                .keys()
                .any(|k| k.eq_ignore_ascii_case("user-agent"))
        });
        if cfg.random_update_ua && !has_explicit_ua {
            merged
                .headers
                .retain(|k, _| !k.eq_ignore_ascii_case("user-agent"));
            merged.headers.insert(
                "User-Agent".to_string(),
                Self::random_user_agent().to_string(),
            );
        }

        merged
    }

    fn is_tls_error(err: &AppError) -> bool {
        if err.message.starts_with("TLS/SSL ") {
            return true;
        }
        // Strip URL tokens before keyword matching so URLs containing "ssl" or "tls"
        // (e.g. https://ssl-cdn.example.com/...) do not falsely trigger TLS fallback.
        let sanitized: String = err
            .message
            .split_whitespace()
            .filter(|tok| {
                let low = tok.to_ascii_lowercase();
                !low.starts_with("http://") && !low.starts_with("https://")
            })
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase();
        sanitized.contains("tls")
            || sanitized.contains("ssl")
            || sanitized.contains("certificate")
            || sanitized.contains("handshake")
    }

    fn scope_key(
        source_id: Option<&str>,
        use_impersonate: bool,
        url: &str,
    ) -> (String, bool, String) {
        let scope = source_id
            .filter(|s| !s.is_empty())
            .unwrap_or("_global")
            .to_string();
        let host = url::Url::parse(url)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
            .unwrap_or_default();
        (scope, use_impersonate, host)
    }

    fn is_non_retryable_status(status: u16) -> bool {
        matches!(status, 400 | 401 | 403 | 404 | 405 | 410 | 451)
    }

    fn retry_delay_ms(attempt: usize, retry_after_header: Option<&str>) -> u64 {
        if let Some(ra) = retry_after_header.and_then(|s| s.trim().parse::<u64>().ok()) {
            return (ra.saturating_mul(1000)).clamp(100, 3000);
        }
        let base = 120u64.saturating_mul(1u64 << attempt.min(3));
        let jitter = fastrand::u64(0..=50);
        (base + jitter).min(1500)
    }

    fn select_transport(&self, use_impersonate: bool) -> Arc<dyn HttpTransport> {
        #[cfg(feature = "tls-impersonate")]
        if use_impersonate {
            if let Some(ref t) = self.impersonate_transport {
                return Arc::clone(t);
            }
        }
        let _ = use_impersonate;
        Arc::clone(&self.transport)
    }

    pub async fn request(
        &self,
        method: reqwest::Method,
        url: &str,
        opts: HttpRequestOptions,
        cancel: CancellationToken,
    ) -> Result<TransportResponse, AppError> {
        let source_ref = opts.source_id.as_deref();
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("HTTP request cancelled.", source_ref));
        }

        let cfg = self.config();
        let attempts = opts.max_retries.unwrap_or(cfg.max_retries).max(1);
        let use_imp = self.should_use_impersonate(&cfg, opts.phase, opts.use_impersonate);
        let transport = self.select_transport(use_imp);
        let jar_key = Self::scope_key(source_ref, use_imp, url);

        let mut last_err: Option<AppError> = None;

        for attempt in 0..attempts {
            if cancel.is_cancelled() {
                return Err(AppError::cancelled("HTTP request cancelled.", source_ref));
            }
            let current_cfg = self.config();
            let merged = self.build_request_options(&opts);

            let has_user_connect = opts
                .request_overrides
                .as_ref()
                .and_then(|r| r.timeout_connect_s)
                .is_some();
            let has_user_read = opts
                .request_overrides
                .as_ref()
                .and_then(|r| r.timeout_read_s)
                .is_some();
            let timeout_connect_s = if !has_user_connect {
                opts.timeout_connect_s
                    .filter(|cap| cap.is_finite())
                    .map(|cap| merged.timeout_connect_s.min(cap.max(0.1)))
                    .unwrap_or(merged.timeout_connect_s)
            } else {
                merged.timeout_connect_s
            };
            let timeout_read_s = if !has_user_read {
                opts.timeout_read_s
                    .filter(|cap| cap.is_finite())
                    .map(|cap| merged.timeout_read_s.min(cap.max(0.1)))
                    .unwrap_or(merged.timeout_read_s)
            } else {
                merged.timeout_read_s
            };

            let mut effective_cookies = if current_cfg.maintain_session && !opts.isolate_cookies {
                let jars = self.cookie_jars.lock().unwrap_or_else(|e| e.into_inner());
                jars.get(&jar_key).cloned().unwrap_or_default()
            } else {
                BTreeMap::new()
            };
            for (k, v) in merged.cookies {
                effective_cookies.insert(k, v);
            }

            let req = TransportRequest {
                method: method.clone(),
                url: url.to_string(),
                headers: merged.headers,
                cookies: effective_cookies,
                proxies: merged.proxies,
                body: opts.body.clone(),
                timeout_connect_s,
                timeout_read_s,
                verify_tls: merged.verify,
                allow_redirects: opts.allow_redirects,
                stream: opts.stream,
            };

            #[allow(unused_mut)]
            let mut res = transport.send(req.clone(), cancel.clone()).await;
            #[cfg(feature = "tls-impersonate")]
            if use_imp {
                if let Err(ref err) = res {
                    if err.message.contains("requires wreq runtime configuration") {
                        res = self.transport.send(req.clone(), cancel.clone()).await;
                    }
                }
            }

            let mut retry_after: Option<String> = None;
            let mut non_retryable = false;
            match res {
                Ok(resp) => {
                    if current_cfg.maintain_session
                        && !opts.isolate_cookies
                        && !resp.set_cookies.is_empty()
                    {
                        let mut jars = self.cookie_jars.lock().unwrap_or_else(|e| e.into_inner());
                        let entry = jars.entry(jar_key.clone()).or_default();
                        for (k, v) in &resp.set_cookies {
                            entry.insert(k.clone(), v.clone());
                        }
                    }
                    if opts.raise_for_status && resp.status_code >= 400 {
                        retry_after = resp.header("retry-after").map(str::to_string);
                        non_retryable = Self::is_non_retryable_status(resp.status_code);
                        let err = AppError::with_source(
                            ErrorCode::NetworkError,
                            format!("HTTP {} for {}", resp.status_code, resp.url),
                            source_ref,
                        );
                        last_err = Some(err);
                    } else {
                        return Ok(resp);
                    }
                }
                Err(err) => {
                    if err.code == ErrorCode::Cancelled {
                        return Err(AppError::cancelled(err.message, source_ref));
                    }
                    if opts.tls_fallback && req.verify_tls && Self::is_tls_error(&err) {
                        if cancel.is_cancelled() {
                            return Err(AppError::cancelled("HTTP request cancelled.", source_ref));
                        }
                        tracing::warn!(
                            "TLS verification failed for {}; retrying without TLS verification (cookies & Authorization stripped)",
                            req.url
                        );
                        let mut insecure_req = req;
                        insecure_req.verify_tls = false;
                        // Never transmit credentials or persist Set-Cookie over an unverified TLS connection.
                        insecure_req.cookies.clear();
                        insecure_req.headers.retain(|k, _| {
                            !k.eq_ignore_ascii_case("cookie")
                                && !k.eq_ignore_ascii_case("authorization")
                        });
                        match transport.send(insecure_req, cancel.clone()).await {
                            Ok(resp) => {
                                if opts.raise_for_status && resp.status_code >= 400 {
                                    retry_after = resp.header("retry-after").map(str::to_string);
                                    non_retryable = Self::is_non_retryable_status(resp.status_code);
                                    last_err = Some(AppError::with_source(
                                        ErrorCode::NetworkError,
                                        format!("HTTP {} for {}", resp.status_code, resp.url),
                                        source_ref,
                                    ));
                                } else {
                                    return Ok(resp);
                                }
                            }
                            Err(fallback_err) => {
                                if fallback_err.code == ErrorCode::Cancelled {
                                    return Err(AppError::cancelled(
                                        fallback_err.message,
                                        source_ref,
                                    ));
                                }
                                last_err = Some(fallback_err);
                            }
                        }
                    } else {
                        last_err = Some(err);
                    }
                }
            }

            tracing::debug!(
                "HttpClient.{} failed (attempt {}/{}) for {}",
                method,
                attempt + 1,
                attempts,
                url
            );
            if non_retryable {
                break;
            }
            if attempt + 1 < attempts {
                let delay = std::time::Duration::from_millis(Self::retry_delay_ms(
                    attempt,
                    retry_after.as_deref(),
                ));
                tokio::select! {
                    _ = cancel.cancelled() => {
                        return Err(AppError::cancelled("HTTP request cancelled.", source_ref));
                    }
                    _ = tokio::time::sleep(delay) => {}
                }
            }
        }

        let msg = last_err
            .as_ref()
            .map(|e| e.message.as_str())
            .unwrap_or("unknown error");
        Err(AppError::with_source(
            ErrorCode::NetworkError,
            format!("HTTP {} failed for {}: {}", method, url, msg),
            source_ref,
        ))
    }

    pub async fn get(
        &self,
        url: &str,
        opts: HttpRequestOptions,
        cancel: CancellationToken,
    ) -> Result<TransportResponse, AppError> {
        self.request(reqwest::Method::GET, url, opts, cancel).await
    }

    pub async fn post(
        &self,
        url: &str,
        opts: HttpRequestOptions,
        cancel: CancellationToken,
    ) -> Result<TransportResponse, AppError> {
        self.request(reqwest::Method::POST, url, opts, cancel).await
    }

    pub async fn head(
        &self,
        url: &str,
        opts: HttpRequestOptions,
        cancel: CancellationToken,
    ) -> Result<TransportResponse, AppError> {
        self.request(reqwest::Method::HEAD, url, opts, cancel).await
    }

    pub async fn get_stream(
        &self,
        url: &str,
        mut opts: HttpRequestOptions,
        cancel: CancellationToken,
    ) -> Result<TransportResponse, AppError> {
        opts.stream = true;
        self.request(reqwest::Method::GET, url, opts, cancel).await
    }

    pub async fn resolve_redirect_url(
        &self,
        url: &str,
        source_id: Option<&str>,
        phase: RequestPhase,
        request_overrides: Option<RequestOverrides>,
        cancel: CancellationToken,
    ) -> Result<String, AppError> {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return Ok(String::new());
        }
        let normalized = if trimmed.contains("://") {
            trimmed.to_string()
        } else {
            format!("https://{trimmed}")
        };

        if cancel.is_cancelled() {
            return Err(AppError::cancelled(
                "Redirect resolution cancelled",
                source_id,
            ));
        }

        let head_opts = HttpRequestOptions {
            source_id: source_id.map(str::to_string),
            phase,
            request_overrides: request_overrides.clone(),
            allow_redirects: true,
            raise_for_status: false,
            max_retries: Some(1),
            ..Default::default()
        };

        match self
            .request(
                reqwest::Method::HEAD,
                &normalized,
                head_opts,
                cancel.clone(),
            )
            .await
        {
            Ok(resp) => {
                if (200..400).contains(&resp.status_code) && !resp.url.is_empty() {
                    return Ok(resp.url);
                }
            }
            Err(err) if err.code == ErrorCode::Cancelled => return Err(err),
            Err(_) => {}
        }

        if cancel.is_cancelled() {
            return Err(AppError::cancelled(
                "Redirect resolution cancelled",
                source_id,
            ));
        }

        let get_opts = HttpRequestOptions {
            source_id: source_id.map(str::to_string),
            phase,
            request_overrides,
            allow_redirects: true,
            stream: true,
            raise_for_status: false,
            max_retries: Some(1),
            ..Default::default()
        };

        match self
            .request(reqwest::Method::GET, &normalized, get_opts, cancel)
            .await
        {
            Ok(resp) => Ok(if resp.url.is_empty() {
                normalized
            } else {
                resp.url
            }),
            Err(err) if err.code == ErrorCode::Cancelled => Err(err),
            Err(_) => Ok(normalized),
        }
    }
}
