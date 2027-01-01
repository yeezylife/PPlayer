//! Async HTTP client wrapping `reqwest`.
//!
//! Per-request conventions: User-Agent, `Referer` header, JSON headers, a
//! proxy that skips localhost/`plex.direct`, and a bounded retry loop. TLS
//! uses rustls so the binary needs no system OpenSSL.

use std::time::Duration;

use crate::UA_KISEKI;
use crate::url_tools::safe_url;
use reqwest::header::{ACCEPT, CONTENT_TYPE, LOCATION, USER_AGENT};
use reqwest::redirect::Policy;
use reqwest::{Client, Method, Proxy};
use serde::Serialize;
use serde::de::DeserializeOwned;
use thiserror::Error;

/// Emit a DEBUG-level curl equivalent for the outgoing request.
fn log_curl(
    ua: &str,
    method: &str,
    url: &str,
    params: &[(&str, &str)],
    extra_headers: &[(&str, &str)],
    body: Option<&str>,
) {
    if !tracing::enabled!(tracing::Level::DEBUG) {
        return;
    }
    let full_url = if params.is_empty() {
        url.to_owned()
    } else {
        let qs: String = params
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");
        format!("{url}?{qs}")
    };
    let mut parts = vec![format!("curl -X {method} '{full_url}'")];
    parts.push(format!("-H 'User-Agent: {ua}'"));
    for (k, v) in extra_headers {
        parts.push(format!("-H '{k}: {v}'"));
    }
    if let Some(b) = body {
        parts.push(format!("-d '{b}'"));
    }
    tracing::debug!("{}", parts.join(" "));
}

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_RETRY: u32 = 2;

/// Errors raised by the HTTP client.
#[derive(Debug, Error)]
pub enum NetError {
    /// The underlying client could not be constructed.
    #[error("failed to build http client: {0}")]
    Build(String),

    /// All retry attempts failed at the transport layer.
    #[error("request to {url} failed after {tries} tries: {source}")]
    Request {
        url: String,
        tries: u32,
        #[source]
        source: reqwest::Error,
    },

    /// The server returned a non-success status.
    #[error("http status {status} for {url}")]
    Status { status: u16, url: String },

    /// The response body could not be decoded as the requested type.
    #[error("failed to decode response from {url}: {source}")]
    Decode {
        url: String,
        #[source]
        source: reqwest::Error,
    },
}

/// Convenience alias for client results.
pub type Result<T> = std::result::Result<T, NetError>;

/// Builder for [`HttpClient`].
#[derive(Debug, Clone, Default)]
pub struct HttpClientBuilder {
    /// Proxy for HTTP traffic.  Full URL: `http://host:port`.
    proxy_http: Option<String>,
    /// Proxy for HTTPS traffic (CONNECT tunnel).  Usually `http://host:port`.
    proxy_https: Option<String>,
    /// When `false`, all proxy config is ignored and connections are direct.
    proxy_enabled: bool,
    cert_verify: bool,
    timeout: Option<Duration>,
    retry: u32,
    /// User-Agent for normal requests. `None` → [`UA_KISEKI`].
    user_agent: Option<String>,
}

impl HttpClientBuilder {
    /// Start from defaults.
    #[must_use]
    pub fn new() -> Self {
        Self {
            proxy_enabled: false,
            cert_verify: true,
            timeout: None,
            retry: DEFAULT_RETRY,
            ..Default::default()
        }
    }

    /// Proxy for HTTP traffic (full URL: `http://host:port`).
    #[must_use]
    pub fn proxy_http(mut self, proxy: Option<String>) -> Self {
        self.proxy_http = proxy;
        self
    }

    /// Proxy for HTTPS traffic (full URL: `http://host:port` or `https://...`).
    #[must_use]
    pub fn proxy_https(mut self, proxy: Option<String>) -> Self {
        self.proxy_https = proxy;
        self
    }

    /// Whether any configured proxy is active.
    #[must_use]
    pub fn proxy_enabled(mut self, enabled: bool) -> Self {
        self.proxy_enabled = enabled;
        self
    }

    /// Whether to verify TLS certificates.
    #[must_use]
    pub fn cert_verify(mut self, verify: bool) -> Self {
        self.cert_verify = verify;
        self
    }

    /// Default per-request timeout.
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Number of transport-level attempts before giving up.
    #[must_use]
    pub fn retry(mut self, retry: u32) -> Self {
        self.retry = retry.max(1);
        self
    }

    /// Override the User-Agent for normal requests.
    ///
    /// Empty strings fall back to [`UA_KISEKI`].
    #[must_use]
    pub fn user_agent(mut self, ua: Option<String>) -> Self {
        self.user_agent = ua.filter(|s| !s.is_empty());
        self
    }

    /// Build the client.
    pub fn build(self) -> Result<HttpClient> {
        let timeout = self.timeout.unwrap_or(DEFAULT_TIMEOUT);
        let proxies = if self.proxy_enabled {
            Some((self.proxy_http, self.proxy_https))
        } else {
            tracing::debug!("http_client: proxy disabled");
            None
        };
        let follow = build_inner(&proxies, self.cert_verify, timeout, true)?;
        let no_follow =
            build_inner(&proxies, self.cert_verify, timeout, false)?;
        let ua = self.user_agent.unwrap_or_else(|| UA_KISEKI.to_owned());
        Ok(HttpClient {
            follow,
            no_follow,
            retry: self.retry,
            user_agent: ua,
        })
    }
}

/// Return `true` for addresses that should always bypass the proxy:
/// loopback, RFC 1918 private ranges, and Plex-direct hostnames.
fn is_bypass_host(host: &str, full_url: &str) -> bool {
    if host == "localhost" || host == "::1" {
        return true;
    }
    if full_url.contains("plex.direct") {
        return true;
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => {
                // Covers loopback (127.x), private (10.x/172.16-31.x/192.168.x),
                // and link-local (169.254.x).
                v4.is_loopback() || v4.is_private() || v4.is_link_local()
            }
            std::net::IpAddr::V6(v6) => {
                v6.is_loopback() || v6.is_unicast_link_local()
            }
        };
    }
    false
}

type ProxyPair = (Option<String>, Option<String>);

fn normalize_proxy_url(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.contains("://") {
        return Some(raw.to_owned());
    }
    Some(format!("http://{raw}"))
}

fn build_inner(
    proxies: &Option<ProxyPair>,
    cert_verify: bool,
    timeout: Duration,
    follow_redirects: bool,
) -> Result<Client> {
    let policy = if follow_redirects {
        Policy::default()
    } else {
        Policy::none()
    };
    let mut builder = Client::builder().timeout(timeout).redirect(policy);
    if !cert_verify {
        builder = builder.danger_accept_invalid_certs(true);
    }
    if let Some((ph, ps)) = proxies {
        if ph.as_deref().or(ps.as_deref()).is_some() {
            tracing::debug!(
                http = ?ph.as_deref(),
                https = ?ps.as_deref(),
                "http_client: proxy configured"
            );
        } else {
            tracing::debug!("http_client: no proxy configured");
        }
        if let Some(custom) = custom_proxy(ph, ps) {
            builder = builder.proxy(custom);
        }
    } else {
        tracing::debug!("http_client: no proxy configured");
    }
    builder.build().map_err(|e| NetError::Build(e.to_string()))
}

fn select_proxy_for_scheme<'a>(
    scheme: &str,
    proxy_http: Option<&'a str>,
    proxy_https: Option<&'a str>,
) -> Option<&'a str> {
    let non_empty = |s: &'a str| {
        let trimmed = s.trim();
        (!trimmed.is_empty()).then_some(trimmed)
    };
    let ph = proxy_http.and_then(non_empty);
    let ps = proxy_https.and_then(non_empty);
    match scheme {
        "http" => ph,
        "https" => ps.or(ph),
        _ => None,
    }
}

/// Build the bypass-aware custom proxy, or `None` when no proxy URL is set.
///
/// The returned [`Proxy`] routes by request scheme (falling back to
/// `proxy_http` for HTTPS requests when `proxy_https` is unset/empty) and
/// skips local/private/`plex.direct` hosts via [`is_bypass_host`].
fn custom_proxy(
    proxy_http: &Option<String>,
    proxy_https: &Option<String>,
) -> Option<Proxy> {
    if proxy_http.is_none() && proxy_https.is_none() {
        return None;
    }
    let ph = proxy_http.clone();
    let ps = proxy_https.clone();
    Some(Proxy::custom(move |url| {
        let host = url.host_str().unwrap_or("");
        if is_bypass_host(host, url.as_str()) {
            tracing::debug!(
                target_host = %host,
                "http_client: proxy bypassed (local/private/plex)"
            );
            return None;
        }
        // Route by request scheme, falling back to proxy_http for HTTPS.
        let candidate =
            select_proxy_for_scheme(url.scheme(), ph.as_deref(), ps.as_deref());
        candidate.and_then(|proxy_url| {
            tracing::debug!(
                target_url = %url,
                proxy = %proxy_url,
                "http_client: routing via proxy"
            );
            normalize_proxy_url(proxy_url)
                .and_then(|url| url.parse::<url::Url>().ok())
        })
    }))
}

/// Build a single proxied [`reqwest::Client`] for streaming media downloads.
///
/// Applies the same local/private-host bypass as [`HttpClient`] and the
/// `UA_DOWNLOAD` user agent. No total request timeout is set so large transfers
/// are not cut off. When `proxy_enabled` is `false` the client connects
/// directly regardless of the configured proxy URLs.
///
/// Gzip is disabled here (unlike the API clients): media/updater
/// transfers rely on `Content-Length` and Range semantics, which a
/// compressing reverse proxy would break, and the payloads are
/// already compressed.
pub fn build_media_download_client(
    proxy_http: Option<String>,
    proxy_https: Option<String>,
    proxy_enabled: bool,
    cert_verify: bool,
) -> Result<Client> {
    let mut builder =
        Client::builder().user_agent(crate::UA_DOWNLOAD).no_gzip();
    if !cert_verify {
        builder = builder.danger_accept_invalid_certs(true);
    }
    if proxy_enabled
        && let Some(proxy) = custom_proxy(&proxy_http, &proxy_https)
    {
        builder = builder.proxy(proxy);
    }
    builder.build().map_err(|e| NetError::Build(e.to_string()))
}

/// An async HTTP client with etlp's request conventions baked in.
#[derive(Debug, Clone)]
pub struct HttpClient {
    follow: Client,
    no_follow: Client,
    retry: u32,
    /// Effective User-Agent for normal requests (resolved from config / default).
    user_agent: String,
}

/// Parameters for [`HttpClient::request_raw`].
pub struct RawRequest<'a> {
    pub method: &'a str,
    pub url: &'a str,
    pub params: &'a [(&'a str, &'a str)],
    pub headers: &'a [(String, String)],
    pub body: Option<&'a serde_json::Value>,
    pub timeout: Duration,
    pub retry: u32,
}

impl HttpClient {
    /// A default client with no proxy, TLS verification enabled, and the
    /// built-in User-Agent.
    pub fn new() -> Result<Self> {
        HttpClientBuilder::new().build()
    }

    fn prepare(
        &self,
        client: &Client,
        method: Method,
        url: &str,
        params: &[(&str, &str)],
    ) -> reqwest::RequestBuilder {
        let safe = safe_url(url);
        let mut rb = client.request(method, safe);
        if !params.is_empty() {
            rb = rb.query(params);
        }
        // No web Referer: identity is a native client (Tsukimi).
        rb.header(USER_AGENT, &self.user_agent)
    }

    async fn send_with_retry(
        &self,
        url: &str,
        rb: reqwest::RequestBuilder,
    ) -> Result<reqwest::Response> {
        let mut last: Option<reqwest::Error> = None;
        for _ in 0..self.retry {
            let Some(attempt) = rb.try_clone() else {
                // Non-cloneable (streaming) body: send once.
                return rb.send().await.map_err(|source| NetError::Request {
                    url: url.to_owned(),
                    tries: 1,
                    source,
                });
            };
            match attempt.send().await {
                Ok(resp) => return Ok(resp),
                Err(e) => last = Some(e),
            }
        }
        match last {
            Some(source) => Err(NetError::Request {
                url: url.to_owned(),
                tries: self.retry,
                source,
            }),
            None => Err(NetError::Build("retry count was zero".to_owned())),
        }
    }

    /// GET a URL and decode the JSON body into `T`.
    pub async fn get_json<T: DeserializeOwned>(
        &self,
        url: &str,
        params: &[(&str, &str)],
    ) -> Result<T> {
        log_curl(
            &self.user_agent,
            "GET",
            url,
            params,
            &[("Accept", "application/json")],
            None,
        );
        let net_start = std::time::Instant::now();
        let rb = self
            .prepare(&self.follow, Method::GET, url, params)
            .header(ACCEPT, "application/json");
        let resp = self.send_with_retry(url, rb).await;
        let elapsed = net_start.elapsed().as_millis();
        tracing::debug!(
            method = "GET_JSON",
            url,
            elapsed_ms = elapsed,
            ok = resp.is_ok(),
            "http_elapsed"
        );
        let resp = error_for_status(resp?, url)?;
        resp.json::<T>().await.map_err(|source| NetError::Decode {
            url: url.to_owned(),
            source,
        })
    }

    /// GET a URL and return the body as text.
    pub async fn get_text(
        &self,
        url: &str,
        params: &[(&str, &str)],
    ) -> Result<String> {
        log_curl(&self.user_agent, "GET", url, params, &[], None);
        let net_start = std::time::Instant::now();
        let rb = self.prepare(&self.follow, Method::GET, url, params);
        let resp = self.send_with_retry(url, rb).await;
        let elapsed = net_start.elapsed().as_millis();
        tracing::debug!(
            method = "GET_TEXT",
            url,
            elapsed_ms = elapsed,
            ok = resp.is_ok(),
            "http_elapsed"
        );
        let resp = error_for_status(resp?, url)?;
        resp.text().await.map_err(|source| NetError::Decode {
            url: url.to_owned(),
            source,
        })
    }

    /// POST a JSON body. The response body is ignored (only success is
    /// checked), matching the common Python progress-write-back usage.
    pub async fn post_json<B: Serialize + ?Sized>(
        &self,
        url: &str,
        params: &[(&str, &str)],
        body: &B,
    ) -> Result<()> {
        let body_str = serde_json::to_string(body).unwrap_or_default();
        log_curl(
            &self.user_agent,
            "POST",
            url,
            params,
            &[
                ("Content-Type", "application/json; charset=utf-8"),
                ("Accept", "application/json"),
            ],
            Some(&body_str),
        );
        let net_start = std::time::Instant::now();
        let rb = self
            .prepare(&self.follow, Method::POST, url, params)
            .header(CONTENT_TYPE, "application/json; charset=utf-8")
            .header(ACCEPT, "application/json")
            .json(body);
        let resp = self.send_with_retry(url, rb).await;
        let elapsed = net_start.elapsed().as_millis();
        tracing::debug!(
            method = "POST_JSON",
            url,
            elapsed_ms = elapsed,
            ok = resp.is_ok(),
            "http_elapsed"
        );
        error_for_status(resp?, url)?;
        Ok(())
    }

    /// POST JSON with custom headers (Emby auth identity).
    pub async fn post_json_with_headers<B: Serialize + ?Sized>(
        &self,
        url: &str,
        params: &[(&str, &str)],
        headers: &[(String, String)],
        body: &B,
    ) -> Result<()> {
        let mut rb = self
            .prepare(&self.follow, Method::POST, url, params)
            .header(CONTENT_TYPE, "application/json; charset=utf-8")
            .header(ACCEPT, "application/json")
            .json(body);
        for (k, v) in headers {
            rb = rb.header(k.as_str(), v.as_str());
        }
        let resp = self.send_with_retry(url, rb).await;
        error_for_status(resp?, url)?;
        Ok(())
    }

    /// Raw request with custom headers; returns (status, content-type, body).
    /// Does not error on HTTP error status. `retry` bounds network retries.
    pub async fn request_raw(
        &self,
        request: RawRequest<'_>,
    ) -> Result<(u16, Option<String>, Vec<u8>)> {
        let RawRequest {
            method,
            url,
            params,
            headers,
            body,
            timeout,
            retry,
        } = request;
        let method = Method::from_bytes(method.as_bytes())
            .map_err(|e| NetError::Build(e.to_string()))?;
        let mut last: Option<reqwest::Error> = None;
        for _ in 0..retry.max(1) {
            let mut rb = self
                .prepare(&self.follow, method.clone(), url, params)
                .timeout(timeout);
            for (k, v) in headers {
                rb = rb.header(k.as_str(), v.as_str());
            }
            if let Some(b) = body {
                rb = rb
                    .header(CONTENT_TYPE, "application/json; charset=utf-8")
                    .json(b);
            }
            match rb.send().await {
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    let ctype = resp
                        .headers()
                        .get(CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    let bytes = resp.bytes().await.map_err(|source| {
                        NetError::Decode {
                            url: url.to_owned(),
                            source,
                        }
                    })?;
                    return Ok((status, ctype, bytes.to_vec()));
                }
                Err(e) => last = Some(e),
            }
        }
        match last {
            Some(source) => Err(NetError::Request {
                url: url.to_owned(),
                tries: retry.max(1),
                source,
            }),
            None => Err(NetError::Build("retry count was zero".to_owned())),
        }
    }

    /// GET JSON with custom headers (Emby auth identity).
    pub async fn get_json_with_headers<T: DeserializeOwned>(
        &self,
        url: &str,
        params: &[(&str, &str)],
        headers: &[(String, String)],
    ) -> Result<T> {
        let mut rb = self
            .prepare(&self.follow, Method::GET, url, params)
            .header(ACCEPT, "application/json");
        for (k, v) in headers {
            rb = rb.header(k.as_str(), v.as_str());
        }
        let resp = self.send_with_retry(url, rb).await;
        let resp = error_for_status(resp?, url)?;
        resp.json::<T>().await.map_err(|source| NetError::Decode {
            url: url.to_owned(),
            source,
        })
    }

    /// Resolve a single redirect hop without following it, returning the
    /// `Location` target, or the original URL when there is no redirect
    /// (mirrors `net_tools.get_redirect_url`).
    pub async fn resolve_redirect(&self, url: &str) -> Result<String> {
        log_curl(&self.user_agent, "GET", url, &[], &[], None);
        let net_start = std::time::Instant::now();
        let rb = self.prepare(&self.no_follow, Method::GET, url, &[]);
        let resp = self.send_with_retry(url, rb).await;
        let elapsed = net_start.elapsed().as_millis();
        tracing::debug!(
            method = "GET_REDIRECT",
            url,
            elapsed_ms = elapsed,
            ok = resp.is_ok(),
            "http_elapsed"
        );
        let resp = resp?;
        if resp.status().is_redirection()
            && let Some(loc) = resp.headers().get(LOCATION)
            && let Ok(target) = loc.to_str()
        {
            return Ok(target.to_owned());
        }
        Ok(url.to_owned())
    }

    /// Issue a `HEAD` request without following redirects and return the raw
    /// HTTP status code alongside the `Location` header (if present).
    ///
    /// Unlike [`Self::get_json`] / [`Self::get_text`], non-2xx statuses (such
    /// as `302`, `403`, `404`, `429`) are returned as `Ok((status, location))`
    /// so callers can distinguish redirects, missing assets, and rate limits.
    /// `send_with_retry` only retries transport errors; any HTTP response
    /// (including `403`/`429`) returns immediately, so a rate-limited probe
    /// is never retried here.
    pub async fn head_probe(&self, url: &str) -> Result<(u16, Option<String>)> {
        log_curl(&self.user_agent, "HEAD", url, &[], &[], None);
        let net_start = std::time::Instant::now();
        let rb = self.prepare(&self.no_follow, Method::HEAD, url, &[]);
        let resp = self.send_with_retry(url, rb).await;
        let elapsed = net_start.elapsed().as_millis();
        tracing::debug!(
            method = "HEAD_PROBE",
            url,
            elapsed_ms = elapsed,
            ok = resp.is_ok(),
            "http_elapsed"
        );
        let resp = resp?;
        let status = resp.status().as_u16();
        let location = resp
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned);
        Ok((status, location))
    }
}

fn error_for_status(
    resp: reqwest::Response,
    url: &str,
) -> Result<reqwest::Response> {
    let status = resp.status();
    if status.is_success() {
        Ok(resp)
    } else {
        Err(NetError::Status {
            status: status.as_u16(),
            url: url.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;
    use wiremock::matchers::{header_exists, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    #[test]
    fn media_download_client_builds_with_and_without_proxy() {
        // Proxy disabled: direct client builds even with URLs present.
        assert!(
            build_media_download_client(
                Some("127.0.0.1:7890".to_owned()),
                None,
                false,
                true,
            )
            .is_ok()
        );
        // Proxy enabled with valid URLs builds successfully.
        assert!(
            build_media_download_client(
                Some("127.0.0.1:7890".to_owned()),
                Some("http://127.0.0.1:7890".to_owned()),
                true,
                true,
            )
            .is_ok()
        );
        // Enabled but no URLs is a direct client (no proxy attached).
        assert!(build_media_download_client(None, None, true, true).is_ok());
    }

    #[test]
    fn proxy_url_accepts_host_port_and_full_url() {
        assert_eq!(
            normalize_proxy_url("127.0.0.1:7890").as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(
            normalize_proxy_url("http://127.0.0.1:7890").as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(normalize_proxy_url("   "), None);
    }

    #[test]
    fn https_scheme_falls_back_to_http_proxy_when_unset_or_blank() {
        let http = Some("http://127.0.0.1:1080");
        let https = Some("http://127.0.0.1:1081");

        // Explicit HTTPS proxy wins for https requests.
        assert_eq!(
            select_proxy_for_scheme("https", http, https),
            Some("http://127.0.0.1:1081")
        );
        // Unset or whitespace-only HTTPS proxy falls back to HTTP proxy.
        assert_eq!(
            select_proxy_for_scheme("https", http, None),
            Some("http://127.0.0.1:1080")
        );
        assert_eq!(
            select_proxy_for_scheme("https", http, Some("   ")),
            Some("http://127.0.0.1:1080")
        );
        // HTTP requests use HTTP proxy only.
        assert_eq!(
            select_proxy_for_scheme("http", http, https),
            Some("http://127.0.0.1:1080")
        );
        assert_eq!(select_proxy_for_scheme("http", None, https), None);
        assert_eq!(select_proxy_for_scheme("https", None, None), None);
    }

    #[derive(Debug, Deserialize, PartialEq, Eq)]
    struct Payload {
        a: i32,
        name: String,
    }

    #[tokio::test]
    async fn get_json_decodes_and_sends_browser_ua() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/item"))
            .and(header_exists("user-agent"))
            // The update probe's web-JSON fallback relies on this
            // header to get JSON (not HTML) from github.com page URLs.
            .and(wiremock::matchers::header("accept", "application/json"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"a": 7, "name": "x"})),
            )
            .mount(&server)
            .await;

        let client = HttpClient::new().expect("client");
        let url = format!("{}/item", server.uri());
        let got: Payload = client.get_json(&url, &[]).await.expect("get_json");
        assert_eq!(
            got,
            Payload {
                a: 7,
                name: "x".to_owned()
            }
        );
    }

    #[tokio::test]
    async fn api_client_sends_gzip_and_decodes_gzip_response() {
        // Like Tsukimi: the workspace reqwest `gzip` feature makes
        // every API request carry `Accept-Encoding: gzip` and
        // transparently decompresses the response.
        let server = MockServer::start().await;
        // gzip of `{"a": 7, "name": "x"}`.
        let gzipped: &[u8] = &[
            31, 139, 8, 0, 0, 0, 0, 0, 2, 3, 171, 86, 74, 84, 178, 82, 48, 215,
            81, 80, 202, 75, 204, 77, 5, 50, 149, 42, 148, 106, 1, 94, 177, 52,
            4, 21, 0, 0, 0,
        ];
        Mock::given(method("GET"))
            .and(path("/item"))
            .and(wiremock::matchers::header("accept-encoding", "gzip"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("content-encoding", "gzip")
                    .insert_header("content-type", "application/json")
                    .set_body_raw(gzipped.to_vec(), "application/json"),
            )
            .mount(&server)
            .await;

        let client = HttpClient::new().expect("client");
        let url = format!("{}/item", server.uri());
        let got: Payload = client.get_json(&url, &[]).await.expect("get_json");
        assert_eq!(
            got,
            Payload {
                a: 7,
                name: "x".to_owned()
            }
        );
    }

    #[tokio::test]
    async fn media_download_client_sends_no_accept_encoding() {
        // Downloads/updater rely on Content-Length/Range; gzip stays
        // off there even though the feature is enabled workspace-wide.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/file"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(b"ok"))
            .mount(&server)
            .await;

        let client = build_media_download_client(None, None, false, true)
            .expect("client");
        let url = format!("{}/file", server.uri());
        let resp = client.get(&url).send().await.expect("send");
        assert!(resp.status().is_success());

        let requests = server.received_requests().await.expect("requests");
        assert_eq!(requests.len(), 1);
        let request = requests.first().expect("exactly one request");
        assert!(
            !request.headers.contains_key("accept-encoding"),
            "download client must not advertise gzip: {:?}",
            request.headers
        );
    }

    #[tokio::test]
    async fn custom_user_agent_is_sent() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/item"))
            .and(wiremock::matchers::header("user-agent", "MyCustomUA/1.0"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"a": 1, "name": "y"})),
            )
            .mount(&server)
            .await;

        let client = HttpClientBuilder::new()
            .user_agent(Some("MyCustomUA/1.0".to_owned()))
            .build()
            .expect("client");
        let url = format!("{}/item", server.uri());
        let got: Payload = client.get_json(&url, &[]).await.expect("get_json");
        assert_eq!(got.name, "y");
    }

    #[tokio::test]
    async fn empty_user_agent_falls_back_to_default() {
        let client = HttpClientBuilder::new()
            .user_agent(Some(String::new()))
            .build()
            .expect("client");
        // Verify the effective UA is the built-in default, not empty.
        assert_eq!(client.user_agent, UA_KISEKI);
    }

    #[tokio::test]
    async fn post_json_checks_success() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/Sessions/Playing/Stopped"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        let client = HttpClient::new().expect("client");
        let url = format!("{}/Sessions/Playing/Stopped", server.uri());
        client
            .post_json(&url, &[], &serde_json::json!({"PositionTicks": 1}))
            .await
            .expect("post_json");
    }

    #[tokio::test]
    async fn non_success_status_is_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/missing"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        let client = HttpClient::new().expect("client");
        let url = format!("{}/missing", server.uri());
        let err = client.get_text(&url, &[]).await.unwrap_err();
        assert!(matches!(err, NetError::Status { status: 404, .. }));
    }

    #[tokio::test]
    async fn resolve_redirect_returns_location() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/stream"))
            .respond_with(
                ResponseTemplate::new(302)
                    .insert_header("Location", "https://cdn.example.com/real"),
            )
            .mount(&server)
            .await;

        let client = HttpClient::new().expect("client");
        let url = format!("{}/stream", server.uri());
        let target = client.resolve_redirect(&url).await.expect("redirect");
        assert_eq!(target, "https://cdn.example.com/real");
    }

    #[tokio::test]
    async fn resolve_redirect_without_redirect_returns_original() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/direct"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;

        let client = HttpClient::new().expect("client");
        let url = format!("{}/direct", server.uri());
        let target = client.resolve_redirect(&url).await.expect("redirect");
        assert_eq!(target, url);
    }

    #[tokio::test]
    async fn head_probe_returns_redirect_location_and_404_status() {
        let server = MockServer::start().await;
        Mock::given(method("HEAD"))
            .and(path("/latest"))
            .respond_with(ResponseTemplate::new(302).insert_header(
                "location",
                "https://github.com/PiliPili-Team/etlp/releases/tag/v0.4.0",
            ))
            .mount(&server)
            .await;

        let client = HttpClient::new().expect("client");
        let (status, loc) = client
            .head_probe(&format!("{}/latest", server.uri()))
            .await
            .expect("head_probe");
        assert_eq!(status, 302);
        assert_eq!(
            loc.as_deref(),
            Some("https://github.com/PiliPili-Team/etlp/releases/tag/v0.4.0")
        );

        let (missing_status, missing_loc) = client
            .head_probe(&format!("{}/missing", server.uri()))
            .await
            .expect("head_probe missing");
        assert_eq!(missing_status, 404);
        assert!(missing_loc.is_none());
    }

    #[tokio::test]
    async fn head_probe_does_not_retry_rate_limited_status() {
        // 403/429 are HTTP responses, not transport errors:
        // send_with_retry must return them immediately (exactly one
        // request) so the caller's stop-on-rate-limit policy holds.
        for status in [403u16, 429] {
            let server = MockServer::start().await;
            Mock::given(method("HEAD"))
                .and(path("/latest"))
                .respond_with(ResponseTemplate::new(status))
                .expect(1)
                .mount(&server)
                .await;
            let client = HttpClient::new().expect("client");
            let (got, loc) = client
                .head_probe(&format!("{}/latest", server.uri()))
                .await
                .expect("head_probe rate-limited");
            assert_eq!(got, status);
            assert!(loc.is_none());
        }
    }
}
