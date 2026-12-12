//! Pluggable async HTTP transport abstraction (`ReqwestTransport`, optional `WreqImpersonateTransport`, `MockTransport`).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use reqwest::redirect::Policy;
use tokio_util::sync::CancellationToken;

use zusic_core::{AppError, ErrorCode};

use crate::cookies::cookies_map_to_string;

#[derive(Debug, Clone)]
pub struct TransportRequest {
    pub method: reqwest::Method,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub cookies: BTreeMap<String, String>,
    pub proxies: BTreeMap<String, String>,
    pub body: Option<Vec<u8>>,
    pub timeout_connect_s: f64,
    pub timeout_read_s: f64,
    pub verify_tls: bool,
    pub allow_redirects: bool,
    pub stream: bool,
}

impl Default for TransportRequest {
    fn default() -> Self {
        Self {
            method: reqwest::Method::GET,
            url: String::new(),
            headers: BTreeMap::new(),
            cookies: BTreeMap::new(),
            proxies: BTreeMap::new(),
            body: None,
            timeout_connect_s: 10.0,
            timeout_read_s: 20.0,
            verify_tls: true,
            allow_redirects: true,
            stream: false,
        }
    }
}

enum ResponseBody {
    Buffered(Option<Vec<u8>>),
    Chunks(VecDeque<Vec<u8>>),
    Reqwest(reqwest::Response),
}

pub struct TransportResponse {
    pub status_code: u16,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub set_cookies: Vec<(String, String)>,
    body: ResponseBody,
}

impl TransportResponse {
    pub fn from_bytes(
        status_code: u16,
        url: impl Into<String>,
        headers: BTreeMap<String, String>,
        body: Vec<u8>,
    ) -> Self {
        Self {
            status_code,
            url: url.into(),
            headers,
            set_cookies: Vec::new(),
            body: ResponseBody::Buffered(Some(body)),
        }
    }

    pub fn from_chunks(
        status_code: u16,
        url: impl Into<String>,
        headers: BTreeMap<String, String>,
        chunks: Vec<Vec<u8>>,
    ) -> Self {
        Self {
            status_code,
            url: url.into(),
            headers,
            set_cookies: Vec::new(),
            body: ResponseBody::Chunks(VecDeque::from(chunks)),
        }
    }

    pub fn with_set_cookies(mut self, cookies: Vec<(String, String)>) -> Self {
        self.set_cookies = cookies;
        self
    }

    /// Case-insensitive header lookup.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status_code)
    }

    pub fn raise_for_status(&self) -> Result<(), AppError> {
        if self.status_code >= 400 {
            return Err(AppError::new(
                ErrorCode::NetworkError,
                format!("HTTP {} for {}", self.status_code, self.url),
            ));
        }
        Ok(())
    }

    /// Read the next streaming chunk, returning `Ok(None)` at EOF.
    pub async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>, AppError> {
        match &mut self.body {
            ResponseBody::Buffered(opt) => match opt.take() {
                Some(b) if !b.is_empty() => Ok(Some(b)),
                _ => Ok(None),
            },
            ResponseBody::Chunks(queue) => {
                while let Some(c) = queue.pop_front() {
                    if !c.is_empty() {
                        return Ok(Some(c));
                    }
                }
                Ok(None)
            }
            ResponseBody::Reqwest(resp) => match resp.chunk().await {
                Ok(Some(b)) => Ok(Some(b.to_vec())),
                Ok(None) => Ok(None),
                Err(e) => Err(AppError::with_cause(
                    ErrorCode::NetworkError,
                    format!("Stream read error: {e}"),
                    None,
                    e,
                )),
            },
        }
    }

    /// Read up to `max_bytes` from the response stream, aborting cleanly if cancelled.
    pub async fn sample_bytes(
        &mut self,
        max_bytes: usize,
        cancel: &CancellationToken,
    ) -> Result<Vec<u8>, AppError> {
        let mut out = Vec::with_capacity(max_bytes.min(8192));
        while out.len() < max_bytes {
            if cancel.is_cancelled() {
                return Err(AppError::cancelled("Stream read cancelled", None));
            }
            let chunk = tokio::select! {
                _ = cancel.cancelled() => {
                    return Err(AppError::cancelled("Stream read cancelled", None));
                }
                res = self.next_chunk() => res?,
            };
            let Some(piece) = chunk else {
                break;
            };
            let remain = max_bytes - out.len();
            let take = remain.min(piece.len());
            out.extend_from_slice(&piece[..take]);
        }
        Ok(out)
    }

    /// Consume the entire body as bytes.
    pub async fn bytes(self) -> Result<Vec<u8>, AppError> {
        match self.body {
            ResponseBody::Buffered(opt) => Ok(opt.unwrap_or_default()),
            ResponseBody::Chunks(mut queue) => {
                let total: usize = queue.iter().map(Vec::len).sum();
                let mut out = Vec::with_capacity(total);
                while let Some(c) = queue.pop_front() {
                    out.extend_from_slice(&c);
                }
                Ok(out)
            }
            ResponseBody::Reqwest(resp) => resp.bytes().await.map(|b| b.to_vec()).map_err(|e| {
                AppError::with_cause(
                    ErrorCode::NetworkError,
                    format!("Response read error: {e}"),
                    None,
                    e,
                )
            }),
        }
    }

    pub async fn text(self) -> Result<String, AppError> {
        let b = self.bytes().await?;
        Ok(String::from_utf8_lossy(&b).into_owned())
    }

    pub async fn json(self) -> Result<serde_json::Value, AppError> {
        let b = self.bytes().await?;
        Ok(crate::text::resp2json(&b))
    }
}

#[async_trait]
pub trait HttpTransport: Send + Sync {
    async fn send(
        &self,
        req: TransportRequest,
        cancel: CancellationToken,
    ) -> Result<TransportResponse, AppError>;
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ClientPoolKey {
    verify_tls: bool,
    allow_redirects: bool,
    http_proxy: String,
    https_proxy: String,
    connect_ms: u64,
    read_ms: u64,
}

/// Pure-Rust `reqwest` transport (`rustls-tls` + `ring`, `cookie_store(false)`).
pub struct ReqwestTransport {
    pool: Mutex<HashMap<ClientPoolKey, reqwest::Client>>,
}

impl Default for ReqwestTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl ReqwestTransport {
    pub fn new() -> Self {
        let mut initial = HashMap::new();
        for verify in [true, false] {
            let key = ClientPoolKey {
                verify_tls: verify,
                allow_redirects: true,
                http_proxy: String::new(),
                https_proxy: String::new(),
                connect_ms: 10_000,
                read_ms: 20_000,
            };
            if let Ok(client) = Self::build_client(&key) {
                initial.insert(key, client);
            }
        }
        Self {
            pool: Mutex::new(initial),
        }
    }

    fn build_client(key: &ClientPoolKey) -> Result<reqwest::Client, AppError> {
        let mut builder = reqwest::Client::builder()
            .cookie_store(false)
            .danger_accept_invalid_certs(!key.verify_tls)
            .connect_timeout(Duration::from_millis(key.connect_ms.clamp(100, 300_000)))
            .read_timeout(Duration::from_millis(key.read_ms.clamp(100, 300_000)))
            .pool_max_idle_per_host(16)
            .pool_idle_timeout(Duration::from_secs(45))
            .tcp_nodelay(true)
            .redirect(if key.allow_redirects {
                Policy::limited(10)
            } else {
                Policy::none()
            });

        if !key.http_proxy.is_empty() {
            let proxy = reqwest::Proxy::http(&key.http_proxy).map_err(|e| {
                AppError::with_cause(
                    ErrorCode::NetworkError,
                    format!("Invalid HTTP proxy '{}': {e}", key.http_proxy),
                    None,
                    e,
                )
            })?;
            builder = builder.proxy(proxy);
        }
        if !key.https_proxy.is_empty() {
            let proxy = reqwest::Proxy::https(&key.https_proxy).map_err(|e| {
                AppError::with_cause(
                    ErrorCode::NetworkError,
                    format!("Invalid HTTPS proxy '{}': {e}", key.https_proxy),
                    None,
                    e,
                )
            })?;
            builder = builder.proxy(proxy);
        }

        builder.build().map_err(|e| {
            AppError::with_cause(
                ErrorCode::NetworkError,
                format!("Failed to build reqwest client: {e}"),
                None,
                e,
            )
        })
    }

    fn get_or_build_client(&self, req: &TransportRequest) -> Result<reqwest::Client, AppError> {
        let connect_s = if req.timeout_connect_s.is_finite() {
            req.timeout_connect_s.clamp(0.1, 300.0)
        } else {
            10.0
        };
        let read_s = if req.timeout_read_s.is_finite() {
            req.timeout_read_s.clamp(0.1, 300.0)
        } else {
            20.0
        };
        let key = ClientPoolKey {
            verify_tls: req.verify_tls,
            allow_redirects: req.allow_redirects,
            http_proxy: req.proxies.get("http").cloned().unwrap_or_default(),
            https_proxy: req.proxies.get("https").cloned().unwrap_or_default(),
            connect_ms: (connect_s * 1000.0).round() as u64,
            read_ms: (read_s * 1000.0).round() as u64,
        };
        {
            let guard = self.pool.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(c) = guard.get(&key) {
                return Ok(c.clone());
            }
        }
        let built = Self::build_client(&key)?;
        {
            let mut guard = self.pool.lock().unwrap_or_else(|e| e.into_inner());
            if guard.len() >= 32 {
                guard.retain(|k, _| {
                    k.http_proxy.is_empty()
                        && k.https_proxy.is_empty()
                        && k.allow_redirects
                        && k.connect_ms == 10_000
                        && k.read_ms == 20_000
                });
                if guard.len() >= 32 {
                    guard.clear();
                }
            }
            guard.insert(key, built.clone());
        }
        Ok(built)
    }
}

fn parse_set_cookie_pair(header_val: &str) -> Option<(String, String)> {
    let first_seg = header_val.split(';').next()?.trim();
    let (name, value) = first_seg.split_once('=')?;
    let key = name.trim();
    if key.is_empty() {
        return None;
    }
    let mut val = value.trim();
    if val.len() >= 2 && val.starts_with('"') && val.ends_with('"') {
        val = &val[1..val.len() - 1];
    }
    Some((key.to_string(), val.to_string()))
}

fn error_looks_like_tls(err: &dyn std::error::Error) -> bool {
    let mut cur: Option<&dyn std::error::Error> = Some(err);
    while let Some(e) = cur {
        let msg = e.to_string().to_ascii_lowercase();
        if msg.contains("tls")
            || msg.contains("ssl")
            || msg.contains("certificate")
            || msg.contains("handshake")
            || msg.contains("rustls")
            || msg.contains("webpki")
            || msg.contains("unknown issuer")
        {
            return true;
        }
        cur = e.source();
    }
    false
}

#[async_trait]
impl HttpTransport for ReqwestTransport {
    async fn send(
        &self,
        req: TransportRequest,
        cancel: CancellationToken,
    ) -> Result<TransportResponse, AppError> {
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("HTTP request cancelled", None));
        }
        let client = self.get_or_build_client(&req)?;
        let mut rb = client.request(req.method.clone(), &req.url);

        let mut explicit_cookie_header: Option<String> = None;
        for (k, v) in &req.headers {
            if k.eq_ignore_ascii_case("cookie") {
                explicit_cookie_header = Some(v.clone());
            } else {
                rb = rb.header(k.as_str(), v.as_str());
            }
        }
        match (explicit_cookie_header, req.cookies.is_empty()) {
            (Some(header_cookie), true) => {
                if !header_cookie.trim().is_empty() {
                    rb = rb.header(reqwest::header::COOKIE, header_cookie);
                }
            }
            (Some(header_cookie), false) => {
                let mut merged_map = crate::cookies::cookies_str_to_dict(&header_cookie);
                for (k, v) in &req.cookies {
                    merged_map.insert(k.clone(), v.clone());
                }
                let cookie_str = cookies_map_to_string(&merged_map);
                if !cookie_str.is_empty() {
                    rb = rb.header(reqwest::header::COOKIE, cookie_str);
                }
            }
            (None, false) => {
                let cookie_str = cookies_map_to_string(&req.cookies);
                if !cookie_str.is_empty() {
                    rb = rb.header(reqwest::header::COOKIE, cookie_str);
                }
            }
            (None, true) => {}
        }
        if let Some(body) = req.body {
            rb = rb.body(body);
        }

        let resp = tokio::select! {
            _ = cancel.cancelled() => {
                return Err(AppError::cancelled("HTTP request cancelled", None));
            }
            res = rb.send() => res.map_err(|e| {
                let prefix = if error_looks_like_tls(&e) {
                    "TLS/SSL request error"
                } else {
                    "HTTP request error"
                };
                AppError::with_cause(
                    ErrorCode::NetworkError,
                    format!("{prefix} for {}: {e}", req.url),
                    None,
                    e,
                )
            })?,
        };

        let status_code = resp.status().as_u16();
        let final_url = resp.url().to_string();
        let mut headers = BTreeMap::new();
        let mut set_cookies = Vec::new();
        for (k, v) in resp.headers().iter() {
            if let Ok(val_str) = v.to_str() {
                if k == reqwest::header::SET_COOKIE {
                    if let Some(pair) = parse_set_cookie_pair(val_str) {
                        set_cookies.push(pair);
                    }
                } else {
                    headers.insert(k.as_str().to_string(), val_str.to_string());
                }
            }
        }

        Ok(TransportResponse {
            status_code,
            url: final_url,
            headers,
            set_cookies,
            body: ResponseBody::Reqwest(resp),
        })
    }
}

#[cfg(feature = "tls-impersonate")]
pub struct WreqImpersonateTransport;

#[cfg(feature = "tls-impersonate")]
#[async_trait]
impl HttpTransport for WreqImpersonateTransport {
    async fn send(
        &self,
        _req: TransportRequest,
        _cancel: CancellationToken,
    ) -> Result<TransportResponse, AppError> {
        Err(AppError::new(
            ErrorCode::NetworkError,
            "WreqImpersonateTransport requires wreq runtime configuration",
        ))
    }
}

#[derive(Debug, Clone)]
pub struct RecordedRequest {
    pub method: String,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub cookies: BTreeMap<String, String>,
    pub proxies: BTreeMap<String, String>,
    pub body: Option<Vec<u8>>,
    pub verify_tls: bool,
    pub allow_redirects: bool,
    pub stream: bool,
    pub timeout_connect_s: f64,
    pub timeout_read_s: f64,
}

pub type MockHandler =
    Arc<dyn Fn(&TransportRequest) -> Result<TransportResponse, AppError> + Send + Sync>;

/// Deterministic mock transport for unit & integration tests across workspace crates.
#[derive(Clone)]
pub struct MockTransport {
    recorded: Arc<Mutex<Vec<RecordedRequest>>>,
    handler: MockHandler,
}

impl MockTransport {
    pub fn new<F>(handler: F) -> Self
    where
        F: Fn(&TransportRequest) -> Result<TransportResponse, AppError> + Send + Sync + 'static,
    {
        Self {
            recorded: Arc::new(Mutex::new(Vec::new())),
            handler: Arc::new(handler),
        }
    }

    pub fn from_responses(responses: Vec<Result<TransportResponse, AppError>>) -> Self {
        let queue = Arc::new(Mutex::new(VecDeque::from(responses)));
        Self::new(move |req| {
            let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
            q.pop_front().unwrap_or_else(|| {
                Err(AppError::new(
                    ErrorCode::NetworkError,
                    format!("MockTransport exhausted for {} {}", req.method, req.url),
                ))
            })
        })
    }

    pub fn recorded_requests(&self) -> Vec<RecordedRequest> {
        self.recorded
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn clear_recorded(&self) {
        self.recorded
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

#[async_trait]
impl HttpTransport for MockTransport {
    async fn send(
        &self,
        req: TransportRequest,
        cancel: CancellationToken,
    ) -> Result<TransportResponse, AppError> {
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("Mock HTTP request cancelled", None));
        }
        let rec = RecordedRequest {
            method: req.method.as_str().to_string(),
            url: req.url.clone(),
            headers: req.headers.clone(),
            cookies: req.cookies.clone(),
            proxies: req.proxies.clone(),
            body: req.body.clone(),
            verify_tls: req.verify_tls,
            allow_redirects: req.allow_redirects,
            stream: req.stream,
            timeout_connect_s: req.timeout_connect_s,
            timeout_read_s: req.timeout_read_s,
        };
        self.recorded
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(rec);
        (self.handler)(&req)
    }
}
