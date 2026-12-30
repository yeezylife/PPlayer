//! Assemble the axum `Router` with all registered routes.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Request, State};
use axum::http::StatusCode;
use axum::http::header::{AUTHORIZATION, HOST};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use tower_http::trace::{
    DefaultMakeSpan, DefaultOnFailure, DefaultOnResponse, TraceLayer,
};
use tracing::{Level, warn};

use crate::routes::download::{action_route, dl_route, gui_route, pl_route};
use crate::routes::media::send_media_file;
use crate::routes::play::{emby_to_local_player, plex_to_local_player};
use crate::routes::util::{
    miss_runtime_start_sec, open_folder_route, play_media_file, trakt_auth,
};
use crate::state::SharedState;

// ── Route path constants ──────────────────────────────────────────────────────

pub const ROUTE_HEALTH: &str = "/";
pub const ROUTE_FAVICON: &str = "/favicon.ico";

/// Primary entry point (Kiseki route, same handler as `ROUTE_ETLP` and `ROUTE_EMBY`).
pub const ROUTE_KISEKI: &str = "/kiseki";
/// Legacy alias kept for backward compatibility with older userscripts.
pub const ROUTE_ETLP: &str = "/etlp";
pub const ROUTE_EMBY: &str = "/embyToLocalPlayer";
pub const ROUTE_PLEX: &str = "/plexToLocalPlayer";

pub const ROUTE_GUI: &str = "/gui";
pub const ROUTE_DL: &str = "/dl";
pub const ROUTE_PL: &str = "/pl";
pub const ROUTE_ACTION: &str = "/action";

pub const ROUTE_SEND_MEDIA_FILE: &str = "/send_media_file";
pub const ROUTE_MISS_RUNTIME_START_SEC: &str = "/miss_runtime_start_sec";
pub const ROUTE_TRAKT_AUTH: &str = "/trakt_auth";
pub const ROUTE_OPEN_FOLDER: &str = "/openFolder";
pub const ROUTE_PLAY_MEDIA_FILE: &str = "/playMediaFile";

// ── Remote-access guard policy ────────────────────────────────────────────────

/// Minimum length (in characters) for `dev.http_server_token` to guard a
/// non-loopback bind. A shorter configured token never authenticates a
/// remote peer (fail closed); the CLI also refuses to start a non-loopback
/// bind with one, so the misconfiguration is loud instead of silent.
/// 16 is a floor, not a recommendation — use a long random token.
pub const MIN_HTTP_SERVER_TOKEN_LEN: usize = 16;

/// Failed guard checks (bad `Host`, missing/wrong token) allowed per peer
/// IP per [`GUARD_FAILURE_WINDOW`] before remote auth attempts from that
/// IP are rate-limited with `429`. Bounds online token guessing and the
/// warning-log volume a single peer can generate.
const MAX_GUARD_FAILURES: u32 = 10;
const GUARD_FAILURE_WINDOW: Duration = Duration::from_secs(60);
/// Cap on tracked peer IPs, so the limiter's memory stays bounded no
/// matter how many distinct peers fail the guard.
const MAX_TRACKED_PEERS: usize = 1024;

/// Whether `ip` is loopback, including the IPv4-mapped form
/// `::ffff:127.0.0.1` (which `IpAddr::is_loopback` reports as remote).
/// Dual-stack sockets can surface local peers in mapped form; treating
/// them as remote would demand a token from local clients — and, for a
/// mapped bind address, misclassify the bind itself.
pub fn is_loopback_ip(ip: IpAddr) -> bool {
    canonical_ip(ip).is_loopback()
}

/// IPv4-mapped IPv6 addresses folded to their IPv4 form, so one host
/// has one identity for loopback checks and rate limiting alike.
fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => {
            v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4)
        }
        v4 => v4,
    }
}

/// Whether a configured token is strong enough to guard remote access:
/// present, non-blank, and at least [`MIN_HTTP_SERVER_TOKEN_LEN`] chars.
pub fn http_server_token_acceptable(configured: Option<&str>) -> bool {
    configured
        .is_some_and(|t| t.trim().chars().count() >= MIN_HTTP_SERVER_TOKEN_LEN)
}

// ── Router ────────────────────────────────────────────────────────────────────

/// Build the complete axum `Router` with strict loopback `Host` validation.
///
/// Equivalent to [`build_router_for_bind`] with `127.0.0.1`.
pub fn build_router(state: SharedState) -> Router {
    build_router_for_bind(state, IpAddr::from([127, 0, 0, 1]))
}

/// Build the complete axum `Router`, wiring up all routes and injecting
/// `state` as axum [`State`] into every handler.
///
/// The guard middleware is always installed. Its `Host` check allows
/// `localhost` (with optional trailing dot), IP literals, the local
/// hostname (and `.local`), and `dev.allowed_hosts`. On non-loopback binds
/// (e.g. `0.0.0.0` for LAN) it additionally allows single-label hostnames
/// and local/tailnet suffixes (`.local`, `.lan`, `.home`, `.internal`,
/// `.ts.net`), while still rejecting public domains like `evil.example`
/// against DNS rebinding.
///
/// On non-loopback binds the guard also authenticates remote peers:
/// every route except the health probe requires `dev.http_server_token`
/// (`Authorization: Bearer <token>` or `?token=<token>`, at least
/// [`MIN_HTTP_SERVER_TOKEN_LEN`] characters) when the peer address is
/// not loopback — or unknown, which fails closed. Loopback peers (GUI,
/// userscript, local selector) never need the token, so the local flow
/// is unchanged even on a `0.0.0.0` bind; with no acceptable token
/// configured, remote peers are simply rejected. Repeated guard
/// failures from one peer IP are rate-limited (`429`).
///
/// Threat-model boundary: peer identity is the TCP peer address only.
/// `X-Forwarded-For` and friends are deliberately not trusted (any
/// direct client could spoof them), so a reverse proxy or tunnel
/// (nginx, Cloudflare Tunnel, frp, `ssh -L`/`-R`, …) forwarding to a
/// loopback bind makes every forwarded client a loopback peer: the
/// token is never checked and the proxy's clients get full local
/// trust. Never expose this server through a proxy/tunnel unless the
/// proxy itself authenticates every client. The transport is plain
/// HTTP either way — on a non-loopback bind the token and payloads
/// cross the network unencrypted, so only use it on a trusted
/// LAN/VPN.
pub fn build_router_for_bind(state: SharedState, bind_ip: IpAddr) -> Router {
    let host_state = GuardState {
        state: state.clone(),
        bind_is_loopback: is_loopback_ip(bind_ip),
        failures: Arc::new(FailureLimiter::default()),
    };
    Router::new()
        // Health / favicon
        .route(ROUTE_HEALTH, get(health))
        .route(ROUTE_FAVICON, get(health))
        // Primary ToLocalPlayer endpoints.
        // /kiseki, /etlp, and /embyToLocalPlayer share the exact same handler
        // so clients and userscripts can upgrade independently without breaking.
        .route(ROUTE_KISEKI, post(emby_to_local_player))
        .route(ROUTE_ETLP, post(emby_to_local_player))
        .route(ROUTE_EMBY, post(emby_to_local_player))
        .route(ROUTE_PLEX, post(plex_to_local_player))
        // Download manager endpoints
        .route(ROUTE_GUI, post(gui_route))
        .route(ROUTE_DL, post(dl_route))
        .route(ROUTE_PL, post(pl_route))
        .route(ROUTE_ACTION, post(action_route))
        // Utility endpoints
        .route(ROUTE_SEND_MEDIA_FILE, get(send_media_file))
        .route(ROUTE_MISS_RUNTIME_START_SEC, get(miss_runtime_start_sec))
        .route(ROUTE_TRAKT_AUTH, get(trakt_auth))
        .route(ROUTE_OPEN_FOLDER, post(open_folder_route))
        .route(ROUTE_PLAY_MEDIA_FILE, post(play_media_file))
        // Local selection page (loopback-guarded in handlers).
        .route("/local", get(crate::routes::local::local_page))
        .route("/local/img", get(crate::routes::local::local_img))
        .route("/local/api/{action}", any(crate::routes::local::local_api))
        .with_state(state)
        // The play endpoints receive full season episode lists which can exceed
        // axum's 2 MB default on large series. 32 MB covers any realistic
        // payload while still bounding the server against runaway requests.
        .layer(DefaultBodyLimit::max(32 * 1024 * 1024))
        // Log every request/response at INFO so 422 rejections and routing
        // mismatches are visible even when the handler itself is never called.
        // Note: NormalizePathLayer is applied in main.rs, wrapping this Router
        // as the outermost service so it runs before routing decisions are made.
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(DefaultMakeSpan::new().level(Level::INFO))
                .on_response(DefaultOnResponse::new().level(Level::INFO))
                .on_failure(DefaultOnFailure::new().level(Level::ERROR)),
        )
        // Always guard against DNS rebinding. Missing Host is allowed so
        // non-browser/tower requests keep working; no Origin allowlist is
        // applied because the userscript legitimately calls the local server
        // from media-server pages on other origins.
        .layer(middleware::from_fn_with_state(host_state, guard_request))
}

/// Cached lowercased local machine hostname (if available).
fn local_hostname() -> Option<&'static str> {
    static HOST: OnceLock<Option<String>> = OnceLock::new();
    HOST.get_or_init(|| {
        sysinfo::System::host_name()
            .map(|h| h.trim().trim_end_matches('.').to_ascii_lowercase())
            .filter(|h| !h.is_empty())
    })
    .as_deref()
}

/// State shared by every guard invocation of one router.
#[derive(Clone)]
struct GuardState {
    state: SharedState,
    bind_is_loopback: bool,
    failures: Arc<FailureLimiter>,
}

/// Guard every request: `Host` validation (DNS rebinding) plus, on
/// non-loopback binds, token authentication for non-loopback peers.
///
/// Rejections are logged at WARN with the peer address and path (never
/// the presented/configured token, the query string, or the `Host`
/// value — all attacker-controlled). Warning volume per peer is
/// bounded by the failure limiter: once a peer exceeds
/// [`MAX_GUARD_FAILURES`] in the window, further rejections from it
/// are silent, and its remote auth attempts get `429` until the
/// window expires. Loopback peers are never rate-limited out of the
/// local flow — only their warning logs are throttled.
async fn guard_request(
    State(guard): State<GuardState>,
    req: Request,
    next: Next,
) -> Response {
    let (configured_hosts, server_token) = guard
        .state
        .config
        .read()
        .ok()
        .map(|cfg| {
            let hosts: Vec<String> = cfg
                .dev
                .allowed_hosts
                .iter()
                .map(|h| h.trim().trim_matches(['[', ']']).to_ascii_lowercase())
                .filter(|h| !h.is_empty())
                .collect();
            (hosts, cfg.dev.http_server_token.clone())
        })
        .unwrap_or_default();
    let peer_ip = peer_ip(&req);
    let mut hosts = req.headers().get_all(HOST).iter();
    if let Some(first) = hosts.next() {
        let valid = first.to_str().ok().is_some_and(|h| {
            is_allowed_host(h, &configured_hosts, guard.bind_is_loopback)
        }) && hosts.next().is_none();
        if !valid {
            if record_failure(&guard.failures, peer_ip)
                .is_none_or(|count| count <= MAX_GUARD_FAILURES)
            {
                warn!(
                    peer = %peer_label(peer_ip),
                    path = req.uri().path(),
                    "rejected request with disallowed Host header (403)"
                );
            }
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    let needs_token = !guard.bind_is_loopback
        && !matches!(req.uri().path(), ROUTE_HEALTH | ROUTE_FAVICON)
        && !peer_ip.is_some_and(is_loopback_ip);
    if needs_token {
        if peer_ip.is_some_and(|ip| guard.failures.is_limited(ip)) {
            // Already warned when the limit engaged; stay silent so a
            // guessing peer cannot flood the log either.
            return StatusCode::TOO_MANY_REQUESTS.into_response();
        }
        if has_valid_token(&req, server_token.as_deref()) {
            if let Some(ip) = peer_ip {
                guard.failures.clear(ip);
            }
        } else {
            let failures = record_failure(&guard.failures, peer_ip);
            // Same count gate as the Host branch: concurrent
            // failures that all passed the is_limited check
            // before any was recorded must not each WARN.
            if failures.is_none_or(|count| count <= MAX_GUARD_FAILURES) {
                warn!(
                    peer = %peer_label(peer_ip),
                    path = req.uri().path(),
                    failures = ?failures,
                    rate_limited =
                        failures.is_some_and(|c| c >= MAX_GUARD_FAILURES),
                    "rejected unauthenticated remote request (401): missing, \
                     wrong, or too-short dev.http_server_token"
                );
            }
            return StatusCode::UNAUTHORIZED.into_response();
        }
    }
    next.run(req).await
}

/// The connection's peer IP (canonicalised), or `None` when
/// `ConnectInfo` is missing (miswired service) — unknown peers fail
/// closed on non-loopback binds instead of being trusted.
fn peer_ip(req: &Request) -> Option<IpAddr> {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| canonical_ip(info.0.ip()))
}

fn peer_label(peer_ip: Option<IpAddr>) -> String {
    peer_ip.map_or_else(|| "unknown".to_owned(), |ip| ip.to_string())
}

/// Record one guard failure for `peer_ip`; returns its failure count
/// in the current window (`None` for an unknown peer, which has no
/// stable identity to limit or throttle by).
fn record_failure(
    limiter: &FailureLimiter,
    peer_ip: Option<IpAddr>,
) -> Option<u32> {
    peer_ip.map(|ip| limiter.record(ip, Instant::now()))
}

/// Per-peer-IP fixed-window counter of guard failures.
///
/// Memory is bounded by [`MAX_TRACKED_PEERS`]: expired windows are
/// pruned on insert and, if the map is still full, the oldest window
/// is evicted (resetting that one peer's count — the accepted price
/// of a hard memory bound; reaching it takes [`MAX_TRACKED_PEERS`]
/// distinct failing peers inside one window).
///
/// Recorded residual (accepted): the per-IP bound does not bound
/// global log volume — rotating source addresses (e.g. an IPv6
/// /64) each earn their own window of WARNs, and one host can
/// occupy all peer slots, evicting others. A global limiter
/// would risk locking out legitimate peers; memory stays
/// bounded and token guessing stays infeasible.
#[derive(Default)]
struct FailureLimiter {
    windows: Mutex<HashMap<IpAddr, FailureWindow>>,
}

struct FailureWindow {
    start: Instant,
    count: u32,
}

impl FailureLimiter {
    fn lock(
        &self,
    ) -> std::sync::MutexGuard<'_, HashMap<IpAddr, FailureWindow>> {
        self.windows
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether `ip` has exhausted its failures for the current window.
    fn is_limited(&self, ip: IpAddr) -> bool {
        self.is_limited_at(ip, Instant::now())
    }

    fn is_limited_at(&self, ip: IpAddr, now: Instant) -> bool {
        self.lock().get(&ip).is_some_and(|w| {
            w.count >= MAX_GUARD_FAILURES
                && now.duration_since(w.start) < GUARD_FAILURE_WINDOW
        })
    }

    /// Count one failure for `ip`, returning its count in the window.
    fn record(&self, ip: IpAddr, now: Instant) -> u32 {
        let mut windows = self.lock();
        if let Some(w) = windows.get_mut(&ip)
            && now.duration_since(w.start) < GUARD_FAILURE_WINDOW
        {
            w.count = w.count.saturating_add(1);
            return w.count;
        }
        if !windows.contains_key(&ip) && windows.len() >= MAX_TRACKED_PEERS {
            windows.retain(|_, w| {
                now.duration_since(w.start) < GUARD_FAILURE_WINDOW
            });
            if windows.len() >= MAX_TRACKED_PEERS
                && let Some(oldest) = windows
                    .iter()
                    .min_by_key(|(_, w)| w.start)
                    .map(|(ip, _)| *ip)
            {
                windows.remove(&oldest);
            }
        }
        windows.insert(
            ip,
            FailureWindow {
                start: now,
                count: 1,
            },
        );
        1
    }

    /// Forget `ip`'s failures after a successful authentication, so
    /// an occasional typo does not accumulate toward a lockout.
    fn clear(&self, ip: IpAddr) {
        self.lock().remove(&ip);
    }
}

/// Whether the request presents `dev.http_server_token`, as an
/// `Authorization: Bearer` header or a `?token=` query parameter (the
/// form `GET /send_media_file` already uses). An unset, blank, or
/// shorter-than-[`MIN_HTTP_SERVER_TOKEN_LEN`] configured token never
/// matches: remote access stays closed until an acceptable one is set.
fn has_valid_token(req: &Request, configured: Option<&str>) -> bool {
    // Exact match, as in `send_media_file`; only blankness is trimmed.
    let Some(expected) =
        configured.filter(|t| http_server_token_acceptable(Some(t)))
    else {
        return false;
    };
    let bearer = req
        .headers()
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            let (scheme, token) = v.split_once(char::is_whitespace)?;
            scheme
                .eq_ignore_ascii_case("bearer")
                .then_some(token.trim())
        });
    if bearer.is_some_and(|t| token_eq(t, expected)) {
        return true;
    }
    req.uri().query().is_some_and(|query| {
        url::form_urlencoded::parse(query.as_bytes())
            .any(|(k, v)| k == "token" && token_eq(&v, expected))
    })
}

/// Token comparison without early exit on the first differing byte.
fn token_eq(presented: &str, expected: &str) -> bool {
    let (a, b) = (presented.as_bytes(), expected.as_bytes());
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        diff |= usize::from(
            a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0),
        );
    }
    diff == 0
}

fn is_allowed_host(
    host: &str,
    configured_hosts: &[String],
    strict_loopback: bool,
) -> bool {
    if host.is_empty() {
        return false;
    }
    let lower = host.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix('[') {
        let Some(end) = rest.find(']') else {
            return false;
        };
        if rest[..end].parse::<Ipv6Addr>().is_err() {
            return false;
        }
        let after = &rest[end + 1..];
        return after.is_empty()
            || after.strip_prefix(':').is_some_and(valid_port);
    }
    let (name, port_valid) = match lower.split_once(':') {
        Some((name, port)) => (name, valid_port(port)),
        None => (lower.as_str(), true),
    };
    if !port_valid {
        return false;
    }
    let name = name.strip_suffix('.').unwrap_or(name);
    if name == "localhost" || name.parse::<IpAddr>().is_ok() {
        return true;
    }
    if let Some(host_name) = local_hostname()
        && (name == host_name
            || name
                .strip_suffix(".local")
                .is_some_and(|prefix| prefix == host_name))
    {
        return true;
    }
    if !strict_loopback && is_lan_or_tailnet_hostname(name) {
        return true;
    }
    configured_hosts.iter().any(|configured| {
        configured.strip_suffix('.').unwrap_or(configured) == name
    })
}

fn is_lan_or_tailnet_hostname(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    // Single-label hosts (e.g. `nas`, `my-pc`) or private/tailnet suffixes.
    !name.contains('.')
        || [".local", ".lan", ".home", ".internal", ".ts.net"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
}

fn valid_port(port: &str) -> bool {
    !port.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok()
}

/// `GET /` – simple liveness probe.
async fn health() -> StatusCode {
    StatusCode::OK
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode};
    use tower::ServiceExt as _;

    use super::{ROUTE_HEALTH, build_router};
    use crate::state::test_helpers::test_state;

    fn health_request(host: Option<&str>) -> Request<Body> {
        let mut builder =
            Request::builder().method(Method::GET).uri(ROUTE_HEALTH);
        if let Some(host) = host {
            builder = builder.header("host", host);
        }
        builder.body(Body::empty()).expect("request")
    }

    #[tokio::test]
    async fn host_check_allows_local_hosts_and_missing_host() {
        let (state, _dir) = test_state();
        let app = build_router(state);
        for host in [
            None,
            Some("localhost"),
            Some("localhost."),
            Some("LOCALHOST:58000"),
            Some("127.0.0.1"),
            Some("127.0.0.1:58000"),
            Some("[::1]"),
            Some("[::1]:58000"),
            Some("192.168.1.10:58000"),
            Some("10.0.0.5"),
            Some("[fe80::1]:58000"),
            Some("[::2]"),
        ] {
            let res = app
                .clone()
                .oneshot(health_request(host))
                .await
                .expect("oneshot");
            assert_eq!(res.status(), StatusCode::OK, "host={host:?}");
        }
    }

    #[tokio::test]
    async fn host_check_allows_configured_hostnames() {
        let (state, _dir) = test_state();
        if let Ok(mut cfg) = state.config.write() {
            cfg.dev.allowed_hosts =
                vec!["nas.local".into(), "media.example".into()];
        }
        let app = build_router(state);
        for host in ["nas.local:58000", "media.example:58000"] {
            let res = app
                .clone()
                .oneshot(health_request(Some(host)))
                .await
                .expect("oneshot");
            assert_eq!(res.status(), StatusCode::OK, "host={host}");
        }
    }

    #[tokio::test]
    async fn host_check_rejects_non_local_and_malformed_hosts() {
        let (state, _dir) = test_state();
        let app = build_router(state);
        for host in [
            "evil.example",
            "localhost.evil.example",
            "127.0.0.1.evil",
            "localhost:",
            "localhost:not-a-port",
            "[::1",
            "::1",
        ] {
            let res = app
                .clone()
                .oneshot(health_request(Some(host)))
                .await
                .expect("oneshot");
            assert_eq!(res.status(), StatusCode::FORBIDDEN, "host={host:?}");
        }
    }

    #[tokio::test]
    async fn host_check_non_loopback_allows_lan_but_rejects_public_domains() {
        use std::net::IpAddr;

        let (state, _dir) = test_state();
        let app =
            super::build_router_for_bind(state, IpAddr::from([0, 0, 0, 0]));
        for host in [
            "nas:58000",
            "nas.local:58000",
            "nas.local.",
            "my-pc.lan:58000",
            "my-pc.tail1234.ts.net:58000",
            "192.168.1.20:58000",
        ] {
            let res = app
                .clone()
                .oneshot(health_request(Some(host)))
                .await
                .expect("oneshot");
            assert_eq!(res.status(), StatusCode::OK, "host={host}");
        }
        for host in ["evil.example", "evil.example:58000", "nas.local.evil.com"]
        {
            let res = app
                .clone()
                .oneshot(health_request(Some(host)))
                .await
                .expect("oneshot");
            assert_eq!(res.status(), StatusCode::FORBIDDEN, "host={host}");
        }
    }

    fn authed_request(
        uri: &str,
        peer: Option<&str>,
        auth: Option<&str>,
    ) -> Request<Body> {
        let mut builder = Request::builder()
            .method(Method::GET)
            .uri(uri)
            .header("host", "192.168.1.20:58000");
        if let Some(peer) = peer {
            builder = builder.extension(axum::extract::ConnectInfo(
                peer.parse::<std::net::SocketAddr>().expect("peer addr"),
            ));
        }
        if let Some(auth) = auth {
            builder = builder.header("authorization", auth);
        }
        builder.body(Body::empty()).expect("request")
    }

    #[tokio::test]
    async fn non_loopback_bind_requires_token_for_remote_peers() {
        use std::net::IpAddr;

        let (state, _dir) = test_state();
        if let Ok(mut cfg) = state.config.write() {
            cfg.dev.http_server_token = Some("s3cret-s3cret-s3cret".into());
        }
        let app =
            super::build_router_for_bind(state, IpAddr::from([0, 0, 0, 0]));
        // A harmless read-only route: 200 once past the guard.
        let uri = "/miss_runtime_start_sec";
        let remote = Some("192.168.1.9:1234");
        for (peer, auth, want) in [
            // Remote peer, no/wrong token: rejected.
            (remote, None, StatusCode::UNAUTHORIZED),
            (remote, Some("Bearer wrong"), StatusCode::UNAUTHORIZED),
            (
                remote,
                Some("Basic s3cret-s3cret-s3cret"),
                StatusCode::UNAUTHORIZED,
            ),
            // Unknown peer (no ConnectInfo) fails closed.
            (None, None, StatusCode::UNAUTHORIZED),
            // Correct bearer token passes.
            (remote, Some("Bearer s3cret-s3cret-s3cret"), StatusCode::OK),
            // Loopback peer needs no token (local flow preserved).
            (Some("127.0.0.1:1234"), None, StatusCode::OK),
            (Some("[::1]:1234"), None, StatusCode::OK),
            // IPv4-mapped loopback is loopback, not remote.
            (Some("[::ffff:127.0.0.1]:1234"), None, StatusCode::OK),
            // …but a mapped remote peer still needs the token.
            (
                Some("[::ffff:192.168.1.9]:1234"),
                None,
                StatusCode::UNAUTHORIZED,
            ),
        ] {
            let res = app
                .clone()
                .oneshot(authed_request(uri, peer, auth))
                .await
                .expect("oneshot");
            assert_eq!(res.status(), want, "peer={peer:?} auth={auth:?}");
        }
        // `?token=` form (as /send_media_file uses) also passes.
        let res = app
            .clone()
            .oneshot(authed_request(
                "/miss_runtime_start_sec?token=s3cret-s3cret-s3cret",
                remote,
                None,
            ))
            .await
            .expect("oneshot");
        assert_eq!(res.status(), StatusCode::OK);
        // Health stays open for remote peers (liveness probe only).
        let res = app
            .oneshot(authed_request(ROUTE_HEALTH, remote, None))
            .await
            .expect("oneshot");
        assert_eq!(res.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn non_loopback_bind_without_token_rejects_remote_peers() {
        use std::net::IpAddr;

        // No token configured (the default): fail closed for remote
        // peers even if they present some token, local peers unaffected.
        let (state, _dir) = test_state();
        let app =
            super::build_router_for_bind(state, IpAddr::from([0, 0, 0, 0]));
        for auth in [None, Some("Bearer anything"), Some("Bearer ")] {
            let res = app
                .clone()
                .oneshot(authed_request(
                    "/miss_runtime_start_sec",
                    Some("192.168.1.9:1234"),
                    auth,
                ))
                .await
                .expect("oneshot");
            assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "auth={auth:?}");
        }
        let res = app
            .oneshot(authed_request(
                "/miss_runtime_start_sec",
                Some("127.0.0.1:1234"),
                None,
            ))
            .await
            .expect("oneshot");
        assert_eq!(res.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn non_loopback_bind_short_token_never_authenticates() {
        use std::net::IpAddr;

        // A configured-but-short token fails closed even when the
        // peer presents it exactly; loopback is unaffected.
        let (state, _dir) = test_state();
        if let Ok(mut cfg) = state.config.write() {
            cfg.dev.http_server_token = Some("s3cret".into());
        }
        let app =
            super::build_router_for_bind(state, IpAddr::from([0, 0, 0, 0]));
        let res = app
            .clone()
            .oneshot(authed_request(
                "/miss_runtime_start_sec",
                Some("192.168.1.9:1234"),
                Some("Bearer s3cret"),
            ))
            .await
            .expect("oneshot");
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        let res = app
            .oneshot(authed_request(
                "/miss_runtime_start_sec",
                Some("127.0.0.1:1234"),
                None,
            ))
            .await
            .expect("oneshot");
        assert_eq!(res.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn repeated_auth_failures_rate_limit_that_peer_only() {
        use std::net::IpAddr;

        let (state, _dir) = test_state();
        if let Ok(mut cfg) = state.config.write() {
            cfg.dev.http_server_token = Some("s3cret-s3cret-s3cret".into());
        }
        let app =
            super::build_router_for_bind(state, IpAddr::from([0, 0, 0, 0]));
        let uri = "/miss_runtime_start_sec";
        let attacker = Some("192.168.1.9:1234");
        for attempt in 0..super::MAX_GUARD_FAILURES {
            let res = app
                .clone()
                .oneshot(authed_request(
                    uri,
                    attacker,
                    Some("Bearer wrong-wrong-wrong"),
                ))
                .await
                .expect("oneshot");
            assert_eq!(
                res.status(),
                StatusCode::UNAUTHORIZED,
                "attempt={attempt}"
            );
        }
        // Even the correct token is refused until the window expires:
        // guessing throughput, not just the status code, is limited.
        let res = app
            .clone()
            .oneshot(authed_request(
                uri,
                attacker,
                Some("Bearer s3cret-s3cret-s3cret"),
            ))
            .await
            .expect("oneshot");
        assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);
        // The mapped form of the same peer shares the limit.
        let res = app
            .clone()
            .oneshot(authed_request(
                uri,
                Some("[::ffff:192.168.1.9]:1234"),
                Some("Bearer s3cret-s3cret-s3cret"),
            ))
            .await
            .expect("oneshot");
        assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);
        // Other remote peers and loopback peers are unaffected, and
        // the health probe stays open.
        for (target, peer, auth) in [
            (
                uri,
                Some("192.168.1.10:1234"),
                Some("Bearer s3cret-s3cret-s3cret"),
            ),
            (uri, Some("127.0.0.1:1234"), None),
            (ROUTE_HEALTH, attacker, None),
        ] {
            let res = app
                .clone()
                .oneshot(authed_request(target, peer, auth))
                .await
                .expect("oneshot");
            assert_eq!(res.status(), StatusCode::OK, "peer={peer:?}");
        }
    }

    #[test]
    fn failure_limiter_window_expiry_clear_and_bound() {
        use std::net::IpAddr;
        use std::time::Instant;

        let limiter = super::FailureLimiter::default();
        let ip = IpAddr::from([192, 168, 1, 9]);
        let t0 = Instant::now();
        for _ in 0..super::MAX_GUARD_FAILURES {
            limiter.record(ip, t0);
        }
        assert!(limiter.is_limited_at(ip, t0));
        // Window expiry frees the peer; a success clears it sooner.
        let later = t0 + super::GUARD_FAILURE_WINDOW;
        assert!(!limiter.is_limited_at(ip, later));
        assert_eq!(limiter.record(ip, later), 1);
        limiter.clear(ip);
        assert!(!limiter.is_limited_at(ip, later));

        // Memory stays bounded under many distinct failing peers.
        for i in 0..(super::MAX_TRACKED_PEERS + 100) {
            let peer = IpAddr::from([
                10,
                u8::try_from(i >> 16).unwrap_or(0),
                u8::try_from((i >> 8) & 0xff).unwrap_or(0),
                u8::try_from(i & 0xff).unwrap_or(0),
            ]);
            limiter.record(peer, t0);
        }
        assert!(limiter.lock().len() <= super::MAX_TRACKED_PEERS);
    }

    #[test]
    fn loopback_ip_covers_mapped_and_rejects_remote() {
        use std::net::IpAddr;

        for (ip, want) in [
            ("127.0.0.1", true),
            ("127.0.0.53", true),
            ("::1", true),
            ("::ffff:127.0.0.1", true),
            ("::ffff:127.0.0.53", true),
            ("192.168.1.9", false),
            ("::ffff:192.168.1.9", false),
            ("0.0.0.0", false),
            ("::", false),
        ] {
            assert_eq!(
                super::is_loopback_ip(ip.parse::<IpAddr>().expect("ip")),
                want,
                "ip={ip}"
            );
        }
        assert!(!super::http_server_token_acceptable(None));
        assert!(!super::http_server_token_acceptable(Some("  ")));
        assert!(!super::http_server_token_acceptable(Some("short")));
        assert!(super::http_server_token_acceptable(Some(
            "0123456789abcdef"
        )));
        // Space padding does not count toward the length floor:
        // "x" + 15 spaces is ~1 char of entropy and, since Bearer
        // presentation is trimmed, could never match via header.
        assert!(!super::http_server_token_acceptable(Some(
            "x               "
        )));
        assert!(super::http_server_token_acceptable(Some(
            " 0123456789abcdef "
        )));
    }

    #[tokio::test]
    async fn loopback_bind_needs_no_token() {
        // GUI bind: no token, no ConnectInfo in oneshot — still served.
        let (state, _dir) = test_state();
        let app = build_router(state);
        let res = app
            .oneshot(authed_request("/miss_runtime_start_sec", None, None))
            .await
            .expect("oneshot");
        assert_eq!(res.status(), StatusCode::OK);
    }
}
