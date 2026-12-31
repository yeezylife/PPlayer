//! Trakt.tv API client and watch-history sync.
//!
//! Authentication uses the **OAuth 2.0 Device Flow**:
//! 1. Call [`TraktApi::request_device_code`] to get a `user_code` and
//!    `verification_url` to display to the user.
//! 2. Call [`TraktApi::poll_device_token`] to poll until the user approves.
//! 3. The resulting [`TraktToken`] is saved to disk and reloaded on future
//!    runs; [`TraktApi::ensure_auth`] handles load + refresh automatically.

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::error::{Result, SyncError};

/// Log label for this provider's HTTP send/retry/response lines.
const DOMAIN: &str = "trakt";

/// Retry budget for non-idempotent Trakt POSTs (history, scrobble, OAuth
/// refresh).
///
/// Local deviation (P1-3): `0`, not upstream's blind 5 retries. After a
/// timeout/504 the first attempt may already have been applied, so a
/// retry can duplicate a history entry or replay a rotated refresh token
/// (which Trakt then rejects as `invalid_grant`, forcing Device Flow).
/// The next settlement is the retry; a failed write is reported, not
/// silently multiplied. New blackhole bound per POST: 1 request, at most
/// the 30s client timeout (was 6 requests / ~185s).
const NON_IDEMPOTENT_MAX_RETRIES: usize = 0;

/// Retry budget for idempotent Trakt GET reads.
///
/// Local deviation (P1-5): `0`, aligned with the Bangumi v0/legacy read
/// budgets and TMDB's `READ_MAX_RETRIES`, not upstream's default 5.
/// Replaying a GET is safe, but a blackholed Trakt multiplied every read
/// in a settlement (id-lookup chain, show history, watched progress) by
/// 6 requests / ~185s each; the next settlement is the retry. Passed
/// explicitly at every call site so the curl helper's idempotent-only
/// contract is visible where it is relied on. New blackhole bound per
/// GET: 1 request, at most the 30s client timeout.
const IDEMPOTENT_READ_MAX_RETRIES: usize = 0;

/// Process-global auth critical section (local deviation P2-5).
///
/// Every in-process Trakt auth mutation that can rotate or replace
/// the persisted token serializes on this lock: a refresh holds it
/// across the token POST + save, and the device-flow / code-exchange
/// final saves take it for the save. Without it, a settlement and a
/// GUI test/refresh-auth call that both loaded the same expired
/// token POST the same refresh token concurrently; the winner
/// rotates it and the loser replays a consumed grant, earning a
/// definitive `invalid_grant` (and, on the GUI path, a spurious
/// Device Flow) even though a valid token is now on disk. The loser
/// instead re-reads the token file after acquiring the lock (see
/// `TraktApi::reconcile_file_token`) and adopts the winner's
/// token without a second POST. All callers share this lock because
/// they all funnel through [`TraktApi`] (settlement `ensure_auth`,
/// GUI `test_trakt_auth`/`refresh_trakt_auth` via `ensure_auth`,
/// GUI device flow via `poll_device_token`, `/trakt_auth` via
/// `exchange_code`).
///
/// This is a tokio mutex, so holding it across network awaits parks
/// only the waiting task, never a runtime worker. The cross-process
/// `.lock` file below is deliberately *not* held across network:
/// its synchronous flock used to be acquired on a tokio worker and
/// held for the whole refresh POST, so a second process refreshing
/// (or a wedged lock holder) parked a worker thread for up to the
/// 30s client timeout. It now covers only the short token-file
/// read/check/write sections, acquired with async try-lock polling;
/// the refresh path re-reads and rechecks the file before the POST,
/// before persisting the rotation, and after a failed POST (where a
/// cross-process winner's token is adopted instead of surfacing
/// `invalid_grant`).
static TRAKT_AUTH_LOCK: LazyLock<Arc<tokio::sync::Mutex<()>>> =
    LazyLock::new(|| Arc::new(tokio::sync::Mutex::new(())));

/// Short synchronous lock around the token-file guard check +
/// rename in `save_token` (local deviation P2-7). `save_token` is
/// sync and is also called with [`TRAKT_AUTH_LOCK`] already held
/// (refresh), so it cannot take the async lock itself; this std
/// lock makes the snapshot guard's check-then-rename atomic with
/// respect to every in-process writer, including direct
/// `save_token` callers that hold no async lock.
static TRAKT_TOKEN_FILE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

// ── OAuth token ───────────────────────────────────────────────────────────────

/// A persisted Trakt OAuth token (both access and refresh).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraktToken {
    pub access_token: String,
    pub token_type: String,
    pub expires_in: u64,
    pub refresh_token: String,
    /// Unix timestamp (seconds) when the token was issued.
    pub created_at: u64,
    /// Exact `redirect_uri` used at authorization time (PKCE /
    /// authorization-code flows). Trakt's `/oauth/token` requires
    /// `redirect_uri` on the refresh grant too and it must match
    /// the URI registered/used at authorization, so it is
    /// persisted with the token rather than reconstructed.
    /// Empty for device-flow tokens and token files written
    /// before this field existed (`serde(default)`); refresh
    /// then falls back to the configured redirect URI.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub redirect_uri: String,
    /// Effective Trakt `Client ID` that minted this token. Empty
    /// for legacy token files written before client-id binding
    /// was introduced; those are usable only with a custom
    /// configured Client ID, never the built-in one (see
    /// `client_id_binding_matches`), and gain the binding on
    /// their first successful refresh rotation under that custom ID, so a later
    /// custom-to-custom Client ID switch is detected instead of
    /// earning a doomed refresh POST every settlement.
    #[serde(default)]
    pub client_id: String,
}

impl TraktToken {
    /// Refresh this many seconds before the real expiry, so a sync started just
    /// before the deadline still completes on the current token.
    ///
    /// Must stay well below a token's lifetime. Trakt cut access tokens from 90
    /// days to 24 hours in 2025; the old 7-day margin then exceeded the whole
    /// 24h lifetime, so `is_valid` was always false and every playback forced a
    /// refresh ("token expired, attempting refresh" on a token that had just
    /// been refreshed and saved).
    const EXPIRY_MARGIN_SECS: u64 = 300;

    /// Both halves present (local deviation v13/v14): an adopted
    /// candidate with an empty or whitespace-only access or
    /// refresh token only earns a 401 / Device Flow, so adoption
    /// paths require this in addition to expiry validity. The
    /// `ensure_auth` fast path deliberately does NOT: a held
    /// valid access token stays usable until expiry even when
    /// the refresh half is blank (follow-up on 0550075).
    #[must_use]
    pub fn is_usable(&self) -> bool {
        !self.access_token.trim().is_empty()
            && !self.refresh_token.trim().is_empty()
    }

    /// Trim whitespace padding from both token halves (local
    /// deviation, follow-up on 0550075): a hand-edited token
    /// file with `" abc "` passed `is_usable` but sent the
    /// padding verbatim in the Authorization header, earning a
    /// 401. Applied at every token-file parse site.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.access_token = self.access_token.trim().to_owned();
        self.refresh_token = self.refresh_token.trim().to_owned();
        self.redirect_uri = self.redirect_uri.trim().to_owned();
        self.client_id = self.client_id.trim().to_owned();
        self
    }

    /// Returns `true` while the access token is still usable (i.e. not yet
    /// within the small pre-expiry refresh buffer).
    #[must_use]
    pub fn is_valid(&self) -> bool {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.created_at + self.expires_in > now + Self::EXPIRY_MARGIN_SECS
    }
}

// ── Device-flow response shapes ───────────────────────────────────────────────

/// Response from `POST /oauth/device/code`.
#[derive(Debug, Deserialize)]
pub struct DeviceCodeResponse {
    pub device_code: String,
    pub user_code: String,
    pub verification_url: String,
    pub expires_in: u64,
    /// Minimum polling interval in seconds.
    pub interval: u64,
}

/// The authenticated Trakt account, resolved from `GET /users/settings`.
///
/// Used to display the connected username without asking the user to type
/// their own Trakt login name into the configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraktUserProfile {
    /// Trakt login name (`user.username`).
    pub username: String,
    /// URL slug (`user.ids.slug`) when Trakt returns one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
}

// ── Sync history payloads ─────────────────────────────────────────────────────

/// The kind of item to add to Trakt history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TraktItemKind {
    Movie,
    Episode,
}

/// Provider IDs for a single Trakt item.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TraktIds {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trakt: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imdb: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tmdb: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tvdb: Option<u64>,
}

/// Canonical Trakt identifiers returned by ID lookup (`trakt` numeric ID and
/// optional URL `slug`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraktResolvedIds {
    pub trakt: u64,
    pub slug: Option<String>,
}

/// Locates an episode within a show by season and episode number.
///
/// Paired with the show's [`TraktIds`] this is the match Trakt resolves most
/// reliably — far more so than an episode's own external ids, which media
/// servers often omit or populate with the series-level id (yielding a 404).
#[derive(Debug, Clone, Copy, Serialize)]
pub struct TraktEpisode {
    pub season: u32,
    pub number: u32,
}

/// One item to add to watch history or scrobble.
#[derive(Debug, Clone)]
pub struct TraktHistoryItem {
    pub kind: TraktItemKind,
    /// Provider ids. When `episode` is `Some`, these address the **show**;
    /// otherwise they address the item itself (movie or episode).
    pub ids: TraktIds,
    /// When `Some` (episodes only), `ids` are the show's and the episode is
    /// addressed by season/number. When `None`, `ids` address the item directly.
    pub episode: Option<TraktEpisode>,
    /// Optional RFC-3339 timestamp; if `None` the current time is used.
    pub watched_at: Option<String>,
}

/// Playback action reported to Trakt's scrobble endpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrobbleAction {
    /// `POST /scrobble/pause` — save the playback position without ever marking
    /// the item watched, regardless of progress.
    Pause,
    /// `POST /scrobble/stop` — report the final progress to Trakt's scrobble
    /// endpoint. etlp sends completed items to history instead, and uses this
    /// action for in-progress items so Trakt can save the resume position.
    Stop,
}

/// Authenticated user's watch history for a show, indexed by episode-level
/// provider IDs and (season, episode_number) pairs.
#[derive(Debug, Clone, Default)]
pub struct TraktShowHistory {
    /// Episode TVDB IDs present in the user's history for this show.
    pub tvdb_ids: std::collections::HashSet<u64>,
    /// Episode TMDB IDs present in the user's history for this show.
    pub tmdb_ids: std::collections::HashSet<u64>,
    /// Episode IMDb IDs (lowercased) present in the user's history
    /// for this show.
    pub imdb_ids: std::collections::HashSet<String>,
    /// (season, episode_number) tuples present in the user's history for this
    /// show.
    pub season_episodes: std::collections::HashSet<(u32, u32)>,
    /// Local deviation (P2-3): per-(season, episode) bitmask of the
    /// usable provider-id kinds the history entry carries
    /// (`ID_KIND_TVDB`/`ID_KIND_TMDB`/`ID_KIND_IMDB`). Lets
    /// `is_watched` tell an authoritative id mismatch (both sides
    /// carry the same kind, values differ) from an asymmetric one
    /// (query has tvdb, history only tmdb/imdb — no overlapping kind
    /// to compare), where the season/number fallback is the only
    /// signal and refusing it re-POSTs history every settlement.
    pub season_episode_id_kinds: std::collections::HashMap<(u32, u32), u8>,
}

/// Provider-id kind bits for
/// [`TraktShowHistory::season_episode_id_kinds`] (local deviation P2-3).
pub const ID_KIND_TVDB: u8 = 1;
/// See [`ID_KIND_TVDB`].
pub const ID_KIND_TMDB: u8 = 2;
/// See [`ID_KIND_TVDB`].
pub const ID_KIND_IMDB: u8 = 4;

/// Whether an IMDb id is usable for matching: non-empty and not the
/// `tt0000000` placeholder media servers/Trakt emit for "unknown"
/// (local deviation P2-3).
fn usable_imdb(id: &str) -> bool {
    let t = id.trim();
    // All-zero variants (tt0, tt000, TT00000000) are the same
    // "unknown" placeholder at different widths.
    let lower = t.to_ascii_lowercase();
    let digits = lower.strip_prefix("tt");
    !t.is_empty()
        && !matches!(digits, Some(d) if !d.is_empty() && d.bytes().all(|b| b == b'0'))
}

impl TraktShowHistory {
    /// Returns `true` when the given episode is recorded as watched on Trakt.
    ///
    /// Matches by episode-level provider IDs (TVDB, TMDB, IMDb) to prevent
    /// season/number mismatches (e.g. anime split into seasons on the media
    /// server but continuous on Trakt). Falls back to (season, number) when
    /// no usable provider ID is present, or when the history entry carries
    /// no usable ID of any kind the query carries (asymmetric ids — nothing
    /// to compare); an overlapping-kind mismatch returns `false` rather
    /// than risking a season/number false positive (local deviations
    /// P1-6/P2-3).
    #[must_use]
    pub fn is_watched(
        &self,
        provider_ids: &std::collections::BTreeMap<String, String>,
        season: Option<u32>,
        number: Option<u32>,
    ) -> bool {
        let get_id = |name: &str| -> Option<&str> {
            provider_ids
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name))
                .map(|(_, v)| v.trim())
                .filter(|v| !v.is_empty())
        };
        // A numeric id of 0 is a sentinel for "unknown" on media servers,
        // not a usable provider id.
        let tvdb = get_id("tvdb")
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v != 0);
        let tmdb = get_id("tmdb")
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v != 0);
        // Local deviation (P2-3): the tt0000000 placeholder is not a
        // usable id on either side.
        let imdb = get_id("imdb").filter(|id| usable_imdb(id));

        if tvdb.is_some_and(|id| self.tvdb_ids.contains(&id))
            || tmdb.is_some_and(|id| self.tmdb_ids.contains(&id))
            || imdb.is_some_and(|id| {
                self.imdb_ids.contains(&id.to_ascii_lowercase())
            })
        {
            return true;
        }

        let query_kinds = (if tvdb.is_some() { ID_KIND_TVDB } else { 0 })
            | (if tmdb.is_some() { ID_KIND_TMDB } else { 0 })
            | (if imdb.is_some() { ID_KIND_IMDB } else { 0 });

        if let (Some(s), Some(n)) = (season, number)
            && self.season_episodes.contains(&(s, n))
        {
            // Local deviation (P1-6/P2-3): the season/number hit is
            // refused only on an authoritative mismatch — the
            // history entry carries a usable id of a kind the query
            // also carries, and none matched above (different
            // episode under a season split). When the kinds are
            // disjoint (query tvdb-only, history tmdb/imdb-only or
            // placeholder-only), there is nothing to compare and
            // refusing the fallback re-POSTs history every
            // settlement without ever matching. A missing mask
            // entry (history built without kind indexing) keeps the
            // P1-6 authoritative reading.
            let authoritative = query_kinds != 0
                && match self.season_episode_id_kinds.get(&(s, n)) {
                    Some(history_kinds) => query_kinds & history_kinds != 0,
                    None => true,
                };
            if !authoritative {
                return true;
            }
        }

        false
    }
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// Build the Trakt OAuth authorization URL the user opens to grant access.
///
/// Free function (no client instance needed) so the GUI can construct the URL
/// straight from the configured `client_id` and `redirect_uri`. After approval
/// Trakt redirects to `redirect_uri` with a `?code` that `/trakt_auth` exchanges
/// for a token.
#[must_use]
pub fn trakt_authorize_url(client_id: &str, redirect_uri: &str) -> String {
    format!(
        "{}?response_type=code&client_id={}&redirect_uri={}",
        TraktApi::AUTHORIZE_URL,
        percent_encode(client_id),
        percent_encode(redirect_uri),
    )
}

/// Whether a refresh-token response definitively rejects the grant:
/// HTTP 400 with a JSON `error` field of exactly `invalid_grant`
/// (RFC 6749 §5.2). Anything else — transport failure (no status at
/// all), 5xx/429, a non-JSON body, or another OAuth error — is not
/// proof the refresh token is dead and must not trigger re-auth
/// (local deviation P1-3).
fn is_invalid_grant(status: u16, body: &str) -> bool {
    status == 400
        && serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .and_then(|v| {
                v.get("error")
                    .and_then(serde_json::Value::as_str)
                    .map(|e| e == "invalid_grant")
            })
            .unwrap_or(false)
}

/// Generated RFC 7636 PKCE (`S256`) material paired with a single-use CSRF `state`.
#[derive(Clone, PartialEq, Eq)]
pub struct PkcePair {
    /// High-entropy secret verifier kept only in local memory (43 URL-safe chars).
    pub code_verifier: String,
    /// `BASE64URL_NOPAD(SHA256(code_verifier))` sent to `/oauth/authorize`.
    pub code_challenge: String,
    /// Single-use random CSRF `state` token (32 URL-safe chars).
    pub state: String,
}

impl std::fmt::Debug for PkcePair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PkcePair")
            .field("code_verifier", &"[REDACTED]")
            .field("code_challenge", &"[REDACTED]")
            .field("state", &"[REDACTED]")
            .finish()
    }
}

/// Compute the RFC 7636 `S256` PKCE code challenge:
/// `BASE64URL_NOPAD(SHA256(code_verifier))`.
#[must_use]
pub fn pkce_s256_challenge(code_verifier: &str) -> String {
    use base64::Engine as _;
    use sha2::Digest as _;

    let digest = sha2::Sha256::digest(code_verifier.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
}

/// Generate a cryptographically random RFC 7636 PKCE (`S256`) pair and CSRF `state`.
pub fn generate_pkce_pair() -> Result<PkcePair> {
    use base64::Engine as _;

    let mut verifier_bytes = [0u8; 32];
    getrandom::fill(&mut verifier_bytes)
        .map_err(|e| SyncError::Io(std::io::Error::other(e.to_string())))?;
    let code_verifier =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(verifier_bytes);

    let mut state_bytes = [0u8; 24];
    getrandom::fill(&mut state_bytes)
        .map_err(|e| SyncError::Io(std::io::Error::other(e.to_string())))?;
    let state =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(state_bytes);

    let code_challenge = pkce_s256_challenge(&code_verifier);
    Ok(PkcePair {
        code_verifier,
        code_challenge,
        state,
    })
}

/// Build the Trakt OAuth 2.0 Authorization Code + PKCE (`S256`) URL.
#[must_use]
pub fn trakt_pkce_authorize_url(
    client_id: &str,
    redirect_uri: &str,
    state: &str,
    code_challenge: &str,
) -> String {
    format!(
        "{}?response_type=code&client_id={}&redirect_uri={}&state={}&code_challenge={}&code_challenge_method=S256",
        TraktApi::AUTHORIZE_URL,
        percent_encode(client_id),
        percent_encode(redirect_uri),
        percent_encode(state),
        percent_encode(code_challenge),
    )
}

/// Percent-encode `s` for use in a URL query value (RFC 3986 unreserved set).
///
/// Dependency-free and panic-free; used to assemble the OAuth authorize URL.
fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

// ── API client ────────────────────────────────────────────────────────────────

/// The shared token lock is the process-global auth critical
/// section above ([`TRAKT_AUTH_LOCK`]): upstream's separate
/// refresh lock and PPlayer's auth lock must be one lock, or a
/// `remove_token_*` / `save_token` could interleave with a
/// refresh rotation it was meant to serialize against.
fn process_token_lock() -> Arc<tokio::sync::Mutex<()>> {
    Arc::clone(&TRAKT_AUTH_LOCK)
}

/// How long [`TokenFileLock::acquire`] polls before giving up and
/// proceeding without the cross-process lock (best-effort, as
/// before). New holders keep it only for short file sections, but a
/// still-running older build may hold it across a refresh POST
/// (30s client timeout) plus a `users/settings` GET (another 30s);
/// waiting that out preserves the one-POST behavior across an
/// upgrade instead of racing the old process. The wait is async
/// try-lock polling, so no tokio worker is parked meanwhile.
const TOKEN_FILE_LOCK_TIMEOUT: Duration = Duration::from_secs(65);
/// Poll interval for [`TokenFileLock::acquire`]'s try-lock loop.
const TOKEN_FILE_LOCK_POLL: Duration = Duration::from_millis(25);

/// Best-effort cross-process lock backed by a `.lock` file beside
/// the token. Held for the lifetime of the guard so the OS
/// releases it on drop. Only ever held around short synchronous
/// token-file sections (read/recheck/write/remove), never across
/// a network await.
struct TokenFileLock {
    _file: std::fs::File,
}

impl TokenFileLock {
    /// Acquire the lock without blocking a tokio worker: poll
    /// `try_lock` with async sleeps until [`TOKEN_FILE_LOCK_TIMEOUT`],
    /// then proceed unlocked (`None`) rather than stall auth on a
    /// wedged holder — callers re-read/recheck the token file
    /// inside the section, and the refresh path rechecks again
    /// after its POST, so a missed lock degrades to the
    /// adopt-the-winner path instead of corrupting state.
    async fn acquire(token_path: &Path) -> Option<Self> {
        Self::acquire_with_timeout(
            token_path,
            TOKEN_FILE_LOCK_TIMEOUT,
            TOKEN_FILE_LOCK_POLL,
        )
        .await
        .0
    }

    /// Like [`Self::acquire`], but reports whether it gave up on
    /// timeout so a multi-section caller (refresh) can skip the
    /// lock for its remaining sections instead of paying the
    /// timeout at every section while a holder is wedged.
    async fn acquire_reporting_timeout(
        token_path: &Path,
        timed_out: &mut bool,
    ) -> Option<Self> {
        if *timed_out {
            return None;
        }
        let (lock, timeout) = Self::acquire_with_timeout(
            token_path,
            TOKEN_FILE_LOCK_TIMEOUT,
            TOKEN_FILE_LOCK_POLL,
        )
        .await;
        *timed_out = timeout;
        lock
    }

    /// Returns the lock (when acquired) and whether acquisition
    /// gave up on timeout (as opposed to the lock being
    /// unavailable for another reason).
    async fn acquire_with_timeout(
        token_path: &Path,
        timeout: Duration,
        poll: Duration,
    ) -> (Option<Self>, bool) {
        let mut lock_os = token_path.as_os_str().to_os_string();
        lock_os.push(".lock");
        let lock_path = PathBuf::from(lock_os);
        let file = match etlp_core::open_regular_file_with_options(
            &lock_path,
            std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true),
        ) {
            Ok(file) => file,
            Err(e) => {
                debug!(
                    path = %lock_path.display(),
                    error = %e,
                    "trakt: token lock file unavailable"
                );
                return (None, false);
            }
        };
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            match file.try_lock() {
                Ok(()) => return (Some(Self { _file: file }), false),
                Err(std::fs::TryLockError::WouldBlock) => {
                    let now = tokio::time::Instant::now();
                    if now >= deadline {
                        warn!(
                            path = %lock_path.display(),
                            "trakt: token file lock still held after \
                             {timeout:?}; proceeding without it"
                        );
                        return (None, true);
                    }
                    tokio::time::sleep(poll.min(deadline - now)).await;
                }
                Err(std::fs::TryLockError::Error(e)) => {
                    debug!(
                        path = %lock_path.display(),
                        error = %e,
                        "trakt: token lock unavailable"
                    );
                    return (None, false);
                }
            }
        }
    }
}

/// Acquire the in-process auth critical section ([`TRAKT_AUTH_LOCK`]).
/// Async-safe to hold across network awaits.
async fn acquire_process_token_lock() -> tokio::sync::OwnedMutexGuard<()> {
    process_token_lock().lock_owned().await
}

/// Whether a token bound to `bound_client_id` may be used with the
/// effective `client_id`.
///
/// A bound token (non-empty binding) matches only its own Client
/// ID. A legacy token with no binding predates client-id binding
/// and was minted under whatever app the user had configured then
/// — in practice their custom app, since the built-in ID did not
/// exist yet — so it stays usable only while a custom Client ID is
/// configured (`client_id_is_custom`). Under the built-in ID it
/// must be treated as not authorized (needs re-auth): replaying it
/// would send a grant minted for the user's app under Kiseki's ID,
/// and binding it on the next save would silently misattribute it.
/// The file is left untouched, so restoring the custom ID makes
/// the legacy token usable again.
fn client_id_binding_matches(
    bound_client_id: &str,
    client_id: &str,
    client_id_is_custom: bool,
) -> bool {
    let bound = bound_client_id.trim();
    let effective = client_id.trim();
    if bound.is_empty() {
        client_id_is_custom && !effective.is_empty()
    } else {
        bound == effective
    }
}

/// Parse token-file content, normalizing padded fields. `None`
/// for missing/corrupt content.
fn parse_token_content(content: Option<&str>) -> Option<TraktToken> {
    content
        .and_then(|text| serde_json::from_str::<TraktToken>(text).ok())
        .map(TraktToken::normalized)
}

/// Enforcement gate for a legacy unbound token whose Client ID
/// change is *known* (explicit edit, switch to built-in, or an
/// in-process reconcile observing the effective ID change) but
/// whose token file could not be deleted.
///
/// Local deviation (legacy-gate closure): the unknown-baseline
/// marker only accounted for provenance; nothing stopped the
/// next settlement from replaying the unbound grant under the
/// new custom Client ID when deletion failed. The gate lives
/// beside the token file — the one location every load path
/// (settlement snapshot, GUI probe, refresh) already knows —
/// and records the Client ID the token was known under plus a
/// fingerprint of the grant, so a stale gate never blocks a
/// different token. While it exists, that exact unbound token
/// is usable only under the recorded ID (restoring it revives
/// the token; re-auth/refresh-rotation binds a token and clears
/// the gate). It is never written on an unknown baseline and
/// never binds the token: refresh rotation remains the only
/// binding proof, and a user's existing custom ID + legacy
/// token with no known change keeps working untouched. Gate
/// and token reads are regular-file-only
/// ([`etlp_core::read_regular_file_to_string`]): several run
/// under the GUI config lock / token-file lock, where a FIFO
/// at either path would otherwise wedge every operation
/// behind the lock; a non-regular gate fails closed exactly
/// like an unreadable one.
#[derive(Debug, Serialize, Deserialize)]
struct LegacyTokenGate {
    known_client_id: String,
    token_sha256: String,
}

/// Gate file beside the token file (see [`LegacyTokenGate`]).
fn legacy_token_gate_path(token_path: &Path) -> PathBuf {
    token_path.with_file_name(".trakt-legacy-token-gate.json")
}

/// Fingerprint of a grant's identity (both halves), so a gate
/// applies to exactly the token it was recorded for.
fn token_fingerprint(token: &TraktToken) -> String {
    use sha2::Digest as _;
    let mut hasher = sha2::Sha256::new();
    hasher.update(token.access_token.trim().as_bytes());
    hasher.update([0]);
    hasher.update(token.refresh_token.trim().as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Whether the legacy-token gate beside `token_path` allows
/// `token` under the effective `client_id`. No gate, a gate for
/// a different grant, or a bound token (binding already
/// governs) allows; a gate for this grant allows only its
/// recorded ID; an unreadable/malformed gate fails closed for
/// an unbound token.
fn legacy_token_gate_allows(
    token_path: &Path,
    token: &TraktToken,
    client_id: &str,
) -> bool {
    if !token.client_id.trim().is_empty() {
        return true;
    }
    let gate_path = legacy_token_gate_path(token_path);
    let content = match etlp_core::read_regular_file_to_string(&gate_path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
        Err(e) => {
            warn!(
                path = %gate_path.display(),
                "trakt: cannot read legacy token gate; treating \
                 unbound token as not authorized: {e}"
            );
            return false;
        }
    };
    let Ok(gate) = serde_json::from_str::<LegacyTokenGate>(&content) else {
        warn!(
            path = %gate_path.display(),
            "trakt: malformed legacy token gate; treating \
             unbound token as not authorized"
        );
        return false;
    };
    gate.token_sha256 != token_fingerprint(token)
        || gate.known_client_id.trim() == client_id.trim()
}

/// Record the legacy-token gate for the token at `token_path`,
/// known under `known_client_id`, before a known Client ID
/// change tries to delete it. Returns `Ok(true)` when a gate
/// for this grant is in force afterwards (a gate already
/// recorded for the same grant keeps its first known ID — later
/// changes do not rewrite provenance), `Ok(false)` when there
/// is nothing to gate (no token or a malformed token). A bound
/// token is gated too: its binding already enforces usability,
/// but if the binding field is later stripped by hand the gate
/// still keeps the grant from replaying under another ID.
///
/// # Errors
/// Returns an IO error when the token file exists but cannot be
/// read, or the gate cannot be written; the caller must surface
/// it, because without the gate a failed token deletion leaves
/// the grant usable under the new ID.
pub fn record_legacy_token_gate(
    token_path: &Path,
    known_client_id: &str,
) -> Result<bool> {
    let data = match etlp_core::read_regular_file_to_string(token_path) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(false);
        }
        Err(e) => return Err(e.into()),
    };
    let Some(token) = parse_token_content(Some(&data)) else {
        return Ok(false);
    };
    let fingerprint = token_fingerprint(&token);
    let gate_path = legacy_token_gate_path(token_path);
    if let Ok(content) = etlp_core::read_regular_file_to_string(&gate_path)
        && let Ok(gate) = serde_json::from_str::<LegacyTokenGate>(&content)
        && gate.token_sha256 == fingerprint
    {
        return Ok(true);
    }
    let gate = LegacyTokenGate {
        known_client_id: known_client_id.trim().to_owned(),
        token_sha256: fingerprint,
    };
    let json = serde_json::to_string_pretty(&gate)?;
    let tmp = write_token_temp(token_path, &json)?;
    if let Err(e) = rename_token_file(&tmp, &gate_path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    sync_parent_dir(&gate_path);
    Ok(true)
}

/// Clear the legacy-token gate beside `token_path` (token
/// deleted, or a bound token saved by re-auth/rotation).
///
/// # Errors
/// Returns an IO error when a gate file exists but cannot be
/// removed.
pub fn clear_legacy_token_gate(token_path: &Path) -> Result<()> {
    match std::fs::remove_file(legacy_token_gate_path(token_path)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Best-effort gate clear for paths where the token state has
/// already settled (bound save, token removal): a leftover gate
/// is fingerprint-scoped, so it cannot block a different token,
/// and failing the settled operation over it would be wrong.
fn clear_legacy_token_gate_best_effort(token_path: &Path) {
    if let Err(e) = clear_legacy_token_gate(token_path) {
        warn!(
            path = %legacy_token_gate_path(token_path).display(),
            "trakt: cannot clear legacy token gate: {e}"
        );
    }
}

/// Whether the persisted token at `path` may be used with the
/// effective `client_id` (see [`client_id_binding_matches`] and
/// the legacy-token gate).
///
/// `false` when the file is missing, malformed, bound to a
/// different Client ID, a legacy unbound token while the
/// built-in ID is in use, or a gated legacy token under an ID
/// other than the one it was known under. Lets the GUI report
/// "not authorized" without a network round-trip.
#[must_use]
pub fn token_file_usable_with(
    path: &Path,
    client_id: &str,
    client_id_is_custom: bool,
) -> bool {
    let data = etlp_core::read_regular_file_to_string(path).ok();
    let Some(token) = parse_token_content(data.as_deref()) else {
        return false;
    };
    client_id_binding_matches(&token.client_id, client_id, client_id_is_custom)
        && legacy_token_gate_allows(path, &token, client_id)
}

/// Read the `client_id` bound to a persisted token file.
///
/// Returns `None` when the file is missing, unreadable, malformed, or was
/// written by an older build without the binding field.
#[must_use]
pub fn token_client_id_at(path: &Path) -> Option<String> {
    let data = etlp_core::read_regular_file_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&data).ok()?;
    value
        .get("client_id")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

/// Run `op`, retrying exactly once after a short pause on error.
///
/// For local file cleanup where a transient holder (antivirus scan,
/// indexer, a just-released handle on Windows) can make the first
/// attempt fail spuriously. The caller must make `op` idempotent and
/// re-validate its guard on every attempt.
async fn retry_once<T, E, F, Fut>(mut op: F) -> std::result::Result<T, E>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = std::result::Result<T, E>>,
{
    match op().await {
        Ok(value) => Ok(value),
        Err(_) => {
            tokio::time::sleep(Duration::from_millis(100)).await;
            op().await
        }
    }
}

/// Remove the persisted Trakt token file only if its `access_token` still
/// matches `access_token`, while holding the shared token lock.
///
/// Returns `Ok(true)` when a matching token was removed. Used by the GUI
/// device-auth cancellation guard so a superseded session cannot delete a
/// newer session's token. A failed attempt is retried exactly once (see
/// [`retry_once`]); the retry re-reads and re-checks the match under the
/// locks, so a token written by a newer session in between is never
/// deleted.
///
/// # Errors
/// Returns an IO error when the file exists but cannot be removed on
/// either attempt.
pub async fn remove_token_if_matches(
    path: &Path,
    access_token: &str,
) -> Result<bool> {
    retry_once(|| remove_token_if_matches_once(path, access_token)).await
}

async fn remove_token_if_matches_once(
    path: &Path,
    access_token: &str,
) -> Result<bool> {
    let _process_guard = acquire_process_token_lock().await;
    let _flock_guard = TokenFileLock::acquire(path).await;
    let _file_guard = TRAKT_TOKEN_FILE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let data = match etlp_core::read_regular_file_to_string(path) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(false);
        }
        Err(e) => return Err(e.into()),
    };
    let value: serde_json::Value = match serde_json::from_str(&data) {
        Ok(value) => value,
        Err(_) => return Ok(false),
    };
    if value
        .get("access_token")
        .and_then(serde_json::Value::as_str)
        != Some(access_token)
    {
        return Ok(false);
    }
    match std::fs::remove_file(path) {
        Ok(()) => {
            // The gated grant is gone; its gate must not
            // outlive it. A failed removal keeps the gate, which
            // is what enforces the Client ID change.
            clear_legacy_token_gate_best_effort(path);
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Remove the persisted Trakt token file under the same locks used
/// by refresh/ensure_auth, so an in-flight refresh cannot write a
/// stale token back after credentials were invalidated: in-process
/// it waits on the auth critical section, and a cross-process
/// refresh whose POST is already in flight rechecks the file
/// before persisting and does not resurrect a deleted token.
/// Treats an absent file as success.
///
/// # Errors
/// Returns an IO error when the file exists but cannot be removed.
pub async fn remove_token_file(path: &Path) -> Result<bool> {
    let _process_guard = acquire_process_token_lock().await;
    let _flock_guard = TokenFileLock::acquire(path).await;
    let _file_guard = TRAKT_TOKEN_FILE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match std::fs::remove_file(path) {
        Ok(()) => {
            // The gated grant is gone; its gate must not
            // outlive it. A failed removal keeps the gate, which
            // is what enforces the Client ID change.
            clear_legacy_token_gate_best_effort(path);
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Trakt.tv REST API client.
///
/// Constructed with a `base_url` so unit tests can point it at a mock server
/// without real network access.
pub struct TraktApi {
    client_id: String,
    /// Whether `client_id` is the user's own configured app rather
    /// than the built-in public ID. Only a custom ID may use a
    /// legacy token with no client-id binding (see
    /// [`client_id_binding_matches`]). Defaults to `false`
    /// (fail-closed: an unmarked client never replays a legacy
    /// grant); production callers set it from the config via
    /// [`TraktApi::with_custom_client_id`].
    client_id_is_custom: bool,
    client_secret: String,
    user_id: String,
    base_url: String,
    auth_base_url: String,
    token_path: PathBuf,
    http: reqwest::Client,
    token: Option<TraktToken>,
    /// Local deviation (settlement snapshot): when set, this client
    /// was built from an immutable settlement snapshot — the token
    /// above is authoritative and `load_token` must not re-read a
    /// possibly account-switched file mid-settlement.
    token_snapshot: bool,
    /// Token-file content observed at snapshot capture. A refresh
    /// only persists when the file still holds exactly this
    /// content, so a mid-settlement account switch is never
    /// overwritten by the old account's rotated token.
    token_file_snapshot: Option<String>,
    /// Refresh grant this client last observed in, or wrote to,
    /// the token file (`load_token`, adoption, save, snapshot
    /// capture). `None` for a purely in-memory token (device-flow
    /// poll not yet saved). A non-snapshot refresh whose file no
    /// longer holds this grant — deleted, replaced, or re-bound
    /// to another Client ID after the token was loaded — aborts
    /// before the POST instead of overwriting the new token or
    /// resurrecting the deleted one; merely observing the new
    /// file content before the POST must not legitimize the
    /// overwrite (local deviation, Trakt P2-5).
    persisted_refresh_token: Option<String>,
    /// Configured OAuth `redirect_uri`, used only as the refresh
    /// fallback for tokens that carry no stored authorization
    /// `redirect_uri` (device flow / pre-field token files).
    redirect_uri: String,
}

/// Write `json` to a uniquely named temp sibling of `token_path`
/// and flush it, ready for an atomic rename over `token_path`
/// (local deviation P2-7). The temp lives in the same directory so
/// the rename stays on one filesystem. `create_new` plus a
/// pid+counter name means concurrent writers (and a stale temp
/// from a crashed save) never share a path; on Unix the temp is
/// created `0600` since it carries the refresh token. A crash
/// between temp write and rename can leave the temp behind — it is
/// never read, and the next save uses a fresh name.
fn write_token_temp(token_path: &Path, json: &str) -> Result<PathBuf> {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
    let file_name = token_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| TraktApi::TOKEN_FILE_NAME.to_owned());
    for _ in 0..16 {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = token_path.with_file_name(format!(
            ".{file_name}.tmp-{}-{seq}",
            std::process::id()
        ));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        match etlp_core::open_regular_file_with_options(&tmp, &mut options) {
            Ok(mut file) => {
                let written = file
                    .write_all(json.as_bytes())
                    .and_then(|()| file.sync_all());
                drop(file);
                match written {
                    Ok(()) => return Ok(tmp),
                    Err(e) => {
                        let _ = std::fs::remove_file(&tmp);
                        return Err(e.into());
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate a unique trakt token temp file",
    )
    .into())
}

/// Rename the token temp over the token file with a bounded
/// retry on sharing/access errors (local deviation v13).
///
/// On Windows, rename-over-existing fails while the target is
/// held open by antivirus/indexer or is read-only; the refresh
/// has already rotated server-side by then, so a failed save
/// strands the consumed grant and the next refresh earns
/// `invalid_grant` (Device Flow). Five attempts 100ms apart
/// ride out the usual transient hold. Non-Windows keeps the
/// single attempt (rename-over-open is atomic there).
fn rename_token_file(tmp: &Path, token_path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    const MAX_ATTEMPTS: u32 = 5;
    #[cfg(not(windows))]
    const MAX_ATTEMPTS: u32 = 1;
    rename_with_retry(MAX_ATTEMPTS, || std::fs::rename(tmp, token_path))
}

fn rename_with_retry<F>(max_attempts: u32, mut op: F) -> std::io::Result<()>
where
    F: FnMut() -> std::io::Result<()>,
{
    let mut attempt = 1;
    loop {
        match op() {
            Ok(()) => return Ok(()),
            Err(e) => {
                // ERROR_ACCESS_DENIED (5), ERROR_SHARING_VIOLATION
                // (32), ERROR_LOCK_VIOLATION (33) on Windows;
                // PermissionDenied covers the read-only target.
                let retryable = e.kind()
                    == std::io::ErrorKind::PermissionDenied
                    || matches!(e.raw_os_error(), Some(5 | 32 | 33));
                if !retryable || attempt >= max_attempts {
                    return Err(e);
                }
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    }
}

/// Best-effort fsync of `path`'s parent directory after a rename,
/// so a crash cannot lose the rename and resurrect the consumed
/// refresh token (local deviation P2-7). Unix only; errors are
/// ignored because the rename has already landed — reporting a
/// failed save then would be wrong.
fn sync_parent_dir(path: &Path) {
    #[cfg(unix)]
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && let Ok(dir) = std::fs::File::open(parent)
    {
        let _ = dir.sync_all();
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Device-flow polling interval state (RFC 8628 §3.5): starts at
/// the server-supplied minimum (floored at 1s, never shortened),
/// each `slow_down` permanently adds 5s for subsequent polls, and
/// the upstream progressive backoff ([`device_poll_sleep_secs`]:
/// floor 10s after 60s elapsed, 15s after 180s) raises the
/// effective interval for long-pending authorizations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DevicePollInterval {
    base_secs: u64,
    current_secs: u64,
}

impl DevicePollInterval {
    fn new(server_interval_secs: u64) -> Self {
        Self {
            base_secs: server_interval_secs,
            current_secs: server_interval_secs.max(1),
        }
    }

    /// Effective interval: the `slow_down`-adjusted current value,
    /// raised to the progressive-backoff floor for `elapsed_secs`.
    fn effective_secs(&self, elapsed_secs: u64) -> u64 {
        self.current_secs
            .max(device_poll_sleep_secs(self.base_secs, elapsed_secs))
    }

    /// Sleep before the next poll after `authorization_pending`,
    /// capped at the time left until the device-code deadline:
    /// a malformed huge interval must expire at the deadline
    /// instead of sleeping past it (RFC 8628 sets a minimum
    /// interval, it does not require sleeping past expiry, and
    /// the loop re-checks the deadline before polling again,
    /// so the cap never causes an early poll).
    fn pending_sleep(
        &self,
        remaining: Duration,
        elapsed_secs: u64,
    ) -> Duration {
        Duration::from_secs(self.effective_secs(elapsed_secs)).min(remaining)
    }

    /// Register a `slow_down` and return the sleep before the
    /// next poll; the +5s increase (over the effective interval,
    /// so it is never absorbed by the progressive floor) persists
    /// for later polls. Capped at the deadline like
    /// [`Self::pending_sleep`].
    fn slow_down_sleep(
        &mut self,
        remaining: Duration,
        elapsed_secs: u64,
    ) -> Duration {
        self.current_secs = self.effective_secs(elapsed_secs).saturating_add(5);
        Duration::from_secs(self.current_secs).min(remaining)
    }
}

/// Compute the progressive polling sleep duration (in seconds) for the Trakt
/// device-code flow.
///
/// Returns `0` when `base_interval_secs == 0` so unit tests stay instantaneous.
/// Otherwise the delay never drops below the server-supplied interval and backs
/// off after 60s and 180s.
fn device_poll_sleep_secs(base_interval_secs: u64, elapsed_secs: u64) -> u64 {
    if base_interval_secs == 0 {
        0
    } else if elapsed_secs < 60 {
        base_interval_secs
    } else if elapsed_secs < 180 {
        base_interval_secs.max(10)
    } else {
        base_interval_secs.max(15)
    }
}

impl TraktApi {
    /// The official Trakt.tv REST API base URL (data & sync endpoints).
    pub const DEFAULT_BASE_URL: &'static str = "https://api.trakt.tv";

    /// The official Trakt.tv OAuth host base URL (auth & token endpoints).
    pub const DEFAULT_AUTH_BASE_URL: &'static str = "https://auth.trakt.tv";

    /// Base URL of the OAuth authorization page the user opens in a browser.
    pub const AUTHORIZE_URL: &'static str =
        "https://auth.trakt.tv/oauth/authorize";

    /// Fallback base URL for the device activation page when the API response
    /// omits `verification_url`.
    pub const DEFAULT_ACTIVATE_URL: &'static str =
        "https://auth.trakt.tv/activate";

    /// Validate a device-flow `verification_url` from the API
    /// response before it is shown to or opened for the user.
    ///
    /// The response is server-supplied data, not a trusted
    /// constant: a compromised or spoofed endpoint must not be
    /// able to send the user (and their freshly typed code) to
    /// an arbitrary site, or to a non-HTTPS / non-browser scheme
    /// the OS opener would hand to another application. Only
    /// `https` URLs on Trakt's own hosts pass, with no userinfo
    /// or non-default port; query and fragment are dropped so
    /// the activation path below cannot be smuggled into them.
    /// Anything else falls back to [`Self::DEFAULT_ACTIVATE_URL`].
    #[must_use]
    pub fn validated_verification_url(verification_url: &str) -> String {
        let Ok(mut url) = url::Url::parse(verification_url.trim()) else {
            return Self::DEFAULT_ACTIVATE_URL.to_owned();
        };
        let host_ok =
            matches!(url.host_str(), Some("auth.trakt.tv" | "trakt.tv"));
        if url.scheme() != "https"
            || !host_ok
            || !url.username().is_empty()
            || url.password().is_some()
            || url.port().is_some()
        {
            return Self::DEFAULT_ACTIVATE_URL.to_owned();
        }
        url.set_query(None);
        url.set_fragment(None);
        url.as_str().trim_end_matches('/').to_owned()
    }

    /// Activation URL for `user_code`: the validated
    /// verification page with the code appended as one
    /// percent-encoded path segment, so a code containing `/`,
    /// `?`, `#`, or whitespace cannot reshape the URL.
    #[must_use]
    pub fn device_activation_url(
        verification_url: &str,
        user_code: &str,
    ) -> String {
        let base = Self::validated_verification_url(verification_url);
        let mut encoded = String::with_capacity(user_code.len());
        for byte in user_code.bytes() {
            match byte {
                b'A'..=b'Z'
                | b'a'..=b'z'
                | b'0'..=b'9'
                | b'-'
                | b'.'
                | b'_'
                | b'~' => {
                    encoded.push(byte as char);
                }
                _ => {
                    use std::fmt::Write as _;
                    let _ = write!(encoded, "%{byte:02X}");
                }
            }
        }
        format!("{base}/{encoded}")
    }

    /// Canonical filename for the persisted OAuth token.
    pub const TOKEN_FILE_NAME: &'static str = "trakt_token.json";

    /// `redirect_uri` used for the legacy refresh-token grant (out-of-band).
    const REFRESH_REDIRECT_URI: &'static str = "urn:ietf:wg:oauth:2.0:oob";

    /// Default configured `redirect_uri` (local `/trakt_auth`
    /// callback on the default listen port), matching
    /// `etlp_config::trakt_redirect_uri(DEFAULT_LISTEN_PORT)`.
    /// NOTE (P1-1, unverified): this localhost callback is the
    /// upstream etlp/Kiseki design; Trakt's current PKCE docs
    /// require an HTTPS redirect URI and advise against
    /// localhost. Whether Trakt actually accepts this URI for
    /// secret-less PKCE apps has not been verified against a
    /// real Trakt application; if it does not, PKCE login needs
    /// an HTTPS callback scheme or Device Flow instead.
    pub const DEFAULT_REDIRECT_URI: &'static str =
        "http://localhost:58000/trakt_auth";

    /// Create a new client.
    ///
    /// `base_url` is normally [`Self::DEFAULT_BASE_URL`], in which case OAuth
    /// endpoints automatically target [`Self::DEFAULT_AUTH_BASE_URL`]. When a
    /// custom mock server URI is passed in tests, `auth_base_url` follows
    /// `base_url` unless overridden via [`Self::with_auth_base_url`].
    pub fn new(
        client_id: impl Into<String>,
        client_secret: impl Into<String>,
        user_id: impl Into<String>,
        token_path: impl AsRef<Path>,
        base_url: impl Into<String>,
        proxy: crate::SyncProxy,
    ) -> Result<Self> {
        let http = crate::build_http_client(Duration::from_secs(30), &proxy)
            .map_err(SyncError::Http)?;
        let base_url = base_url.into();
        let auth_base_url = if base_url == Self::DEFAULT_BASE_URL {
            Self::DEFAULT_AUTH_BASE_URL.to_owned()
        } else {
            base_url.clone()
        };
        Ok(Self {
            client_id: client_id.into().trim().to_owned(),
            client_id_is_custom: false,
            client_secret: client_secret.into(),
            user_id: user_id.into(),
            base_url,
            auth_base_url,
            token_path: token_path.as_ref().to_path_buf(),
            http,
            token: None,
            token_snapshot: false,
            token_file_snapshot: None,
            persisted_refresh_token: None,
            redirect_uri: Self::DEFAULT_REDIRECT_URI.to_owned(),
        })
    }

    /// Mark whether the effective `Client ID` is the user's own
    /// configured app (`true`) or the built-in public ID (`false`,
    /// the default). Only a custom ID may load/refresh a legacy
    /// token that carries no client-id binding; under the built-in
    /// ID such a token is treated as not authorized and is never
    /// sent to Trakt (see [`client_id_binding_matches`]). Callers
    /// building from config pass
    /// `config.trakt.using_custom_client_id()`.
    #[must_use]
    pub fn with_custom_client_id(mut self, is_custom: bool) -> Self {
        self.client_id_is_custom = is_custom;
        self
    }

    /// Override the OAuth host base URL independently from `base_url` (used in
    /// unit tests to verify strict host separation between auth and API calls).
    #[must_use]
    pub fn with_auth_base_url(
        mut self,
        auth_base_url: impl Into<String>,
    ) -> Self {
        self.auth_base_url = auth_base_url.into();
        self
    }

    /// Override the configured OAuth `redirect_uri` (refresh
    /// fallback for tokens without a stored authorization URI).
    /// Empty/whitespace keeps the default.
    #[must_use]
    pub fn with_redirect_uri(
        mut self,
        redirect_uri: impl Into<String>,
    ) -> Self {
        let redirect_uri = redirect_uri.into();
        let trimmed = redirect_uri.trim();
        if !trimmed.is_empty() {
            self.redirect_uri = trimmed.to_owned();
        }
        self
    }

    fn url(&self, path: &str) -> String {
        format!("{}/{}", self.base_url.trim_end_matches('/'), path)
    }

    fn auth_url(&self, path: &str) -> String {
        format!("{}/{}", self.auth_base_url.trim_end_matches('/'), path)
    }

    /// Legacy configured Trakt username (`[trakt].user_name`).
    ///
    /// Watch-history lookups always address the authenticated account through
    /// `users/me/...`, so this value is never interpolated into an API path any
    /// more. It is retained for diagnostics and backwards-compatible
    /// construction, and may legitimately be empty.
    #[must_use]
    pub fn legacy_user_id(&self) -> &str {
        &self.user_id
    }

    fn trimmed_client_secret(&self) -> Option<&str> {
        let trimmed = self.client_secret.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    }

    /// Build the Trakt OAuth authorization URL the user must open to grant
    /// access. After approval Trakt redirects to `redirect_uri` with a `?code`
    /// that the `/trakt_auth` callback exchanges for a token.
    ///
    /// Always points at the public `auth.trakt.tv` host (not `base_url`, which
    /// may be a test mock) because the user opens it in a real browser.
    #[must_use]
    pub fn authorize_url(&self, redirect_uri: &str) -> String {
        trakt_authorize_url(&self.client_id, redirect_uri)
    }

    /// Build the standard Trakt request headers (no auth).
    fn base_headers(&self) -> reqwest::header::HeaderMap {
        use reqwest::header::{ACCEPT, HeaderMap, HeaderValue};
        let mut map = HeaderMap::new();
        let _ =
            map.insert(ACCEPT, HeaderValue::from_static("application/json"));
        if let Ok(v) = HeaderValue::from_str(&self.client_id) {
            let _ = map.insert("trakt-api-key", v);
        }
        let _ = map.insert("trakt-api-version", HeaderValue::from_static("2"));
        map
    }

    /// Add `Authorization: Bearer …` on top of the base headers.
    fn auth_headers(&self) -> reqwest::header::HeaderMap {
        use reqwest::header::{AUTHORIZATION, HeaderValue};
        let mut map = self.base_headers();
        if let Some(tok) = &self.token {
            let val = format!("Bearer {}", tok.access_token);
            if let Ok(v) = HeaderValue::from_str(&val) {
                let _ = map.insert(AUTHORIZATION, v);
            }
        }
        map
    }

    // ── Token persistence ─────────────────────────────────────────────────────

    /// Pin this client to a settlement snapshot token (local
    /// deviation). `file_content` is the exact token-file content
    /// observed at capture (`None` when no file existed); refresh
    /// persistence is guarded against it (see `save_token`).
    pub fn set_snapshot_token(
        &mut self,
        token: Option<TraktToken>,
        file_content: Option<String>,
    ) {
        self.persisted_refresh_token =
            token.as_ref().map(|t| t.refresh_token.clone());
        self.token = token;
        self.token_snapshot = true;
        self.token_file_snapshot = file_content;
    }

    /// Persist `token` to the configured JSON file, binding it to
    /// this client's effective `Client ID`.
    ///
    /// Callers must hold the auth critical section plus the
    /// cross-process file lock (see [`acquire_process_token_lock`]
    /// and `TokenFileLock`), or call [`TraktApi::save_token`]
    /// which acquires both.
    ///
    /// This is the sole writer of `trakt_token.json` (refresh,
    /// device flow, code exchange, and the CLI's direct save all
    /// funnel here), and the write is atomic (local deviation
    /// P2-7): the JSON goes to a uniquely named sibling temp file,
    /// is flushed to disk, and is then renamed over the token file,
    /// so a concurrent reader (settlement snapshot capture, GUI
    /// `load_token`) only ever sees the complete old or complete
    /// new token, never a torn half-write. The snapshot guard
    /// check and the rename run inside [`TRAKT_TOKEN_FILE_LOCK`],
    /// so no in-process writer can slip between check and rename;
    /// against another process the window is narrowed to the
    /// recheck immediately before the rename.
    ///
    /// Snapshot clients only write when the file still holds the
    /// captured content; a mismatch means the account was switched
    /// mid-settlement and the new account's token must not be
    /// overwritten — the rotated token stays in memory for this
    /// settlement and the next one re-reads the file.
    pub fn write_token_locked(&mut self, token: &TraktToken) -> Result<()> {
        self.write_token_locked_inner(token).map(|_| ())
    }

    /// Like [`Self::write_token_locked`], but reports whether the
    /// rename actually landed (`false` when the snapshot guard
    /// refused the write), so callers that record the binding /
    /// persisted grant only do so for a write that happened.
    fn write_token_locked_inner(&mut self, token: &TraktToken) -> Result<bool> {
        // Bind the persisted token to this client's effective
        // Client ID (upstream token binding): a token minted for
        // the user's custom app must never be replayed under the
        // built-in ID, or vice versa.
        let mut bound = token.clone();
        bound.client_id = self.client_id.clone();
        let json = serde_json::to_string_pretty(&bound)?;
        // Temp write outside the file lock: it touches only the
        // unique temp path, so concurrent saves do not serialize
        // on the flush.
        let tmp = write_token_temp(&self.token_path, &json)?;
        let _guard = TRAKT_TOKEN_FILE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.token_snapshot {
            // Recheck inside the lock, immediately before the
            // rename (local deviation P2-7).
            let current =
                etlp_core::read_regular_file_to_string(&self.token_path).ok();
            if current != self.token_file_snapshot {
                let _ = std::fs::remove_file(&tmp);
                tracing::warn!(
                    "trakt: token file changed during settlement; \
                     not overwriting it with the snapshot account's \
                     refreshed token"
                );
                return Ok(false);
            }
        }
        if let Err(e) = rename_token_file(&tmp, &self.token_path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
        sync_parent_dir(&self.token_path);
        // The saved token is bound to the effective ID, so any
        // legacy-token gate is settled (re-auth or refresh
        // rotation proof) and must not outlive it.
        clear_legacy_token_gate_best_effort(&self.token_path);
        self.persisted_refresh_token = Some(bound.refresh_token.clone());
        if self.token_snapshot {
            // Own rotation: subsequent saves guard against the new
            // content, so a second refresh in one settlement works.
            self.token_file_snapshot = Some(json);
        }
        Ok(true)
    }

    /// Save under the shared auth critical section (local
    /// deviation P2-5), for the auth mutations that only need the
    /// lock around the final save (device-flow poll, code
    /// exchange): a refresh in flight finishes (and persists its
    /// rotation) before the new token lands, and a refresh that
    /// starts afterwards re-reads the file and adopts the new
    /// token instead of replaying the old grant. Refresh itself
    /// holds the process lock across POST + save and calls
    /// `write_token_locked` directly under its own file-lock
    /// section — taking this helper there would deadlock.
    async fn save_token_under_auth_lock(
        &mut self,
        token: &TraktToken,
    ) -> Result<()> {
        let _process_guard = acquire_process_token_lock().await;
        let _flock_guard = TokenFileLock::acquire(&self.token_path).await;
        self.write_token_locked(token)
    }

    /// Persist `token` atomically under the shared token lock and
    /// bind it to this client's effective `Client ID` (upstream
    /// signature: device-flow callers save only after their own
    /// cancellation/superseding checks).
    ///
    /// # Errors
    /// Returns an IO or serialization error when the token cannot
    /// be written.
    pub async fn save_token(&mut self, token: &TraktToken) -> Result<()> {
        self.save_token_under_auth_lock(token).await
    }

    /// Whether `token` may be used with this client's effective
    /// `Client ID`: bound tokens only under their own ID, legacy
    /// unbound tokens only under a custom configured ID, never
    /// under the built-in one (see [`client_id_binding_matches`]),
    /// and a gated legacy token only under the ID it was known
    /// under (see [`LegacyTokenGate`]). Every load/adopt/refresh
    /// path funnels through here, so the gate is enforcement,
    /// not accounting, with zero added requests.
    fn token_binding_matches(&self, token: &TraktToken) -> bool {
        client_id_binding_matches(
            &token.client_id,
            &self.client_id,
            self.client_id_is_custom,
        ) && legacy_token_gate_allows(&self.token_path, token, &self.client_id)
    }

    /// Fetch the authenticated account's username (`GET
    /// users/settings`), binding the token to its actual account
    /// rather than the configured name. Local deviation: used to
    /// verify a token that changed between enqueue and execution
    /// (refresh rotation vs account switch are indistinguishable
    /// from the file alone).
    pub async fn fetch_username(&self) -> Result<String> {
        // Delegate to get_user_settings: zero-retry budget and
        // status-only response logging, so the profile body
        // (e-mail etc.) never reaches debug logs.
        Ok(self.get_user_settings().await?.username)
    }

    /// Load a previously saved token from disk.
    ///
    /// Returns `Ok(true)` when a token was found and loaded,
    /// `Ok(false)` when no file exists yet or the persisted token
    /// is not usable with the effective `Client ID` (bound to a
    /// different ID, or legacy unbound under the built-in ID).
    pub fn load_token(&mut self) -> Result<bool> {
        // Read directly instead of exists-then-read: with atomic
        // rename saves (P2-7) the read sees a complete old or new
        // token, and a file deleted in between is simply "no
        // token", not an IO error.
        let data =
            match etlp_core::read_regular_file_to_string(&self.token_path) {
                Ok(data) => data,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(false);
                }
                Err(e) => return Err(e.into()),
            };
        let tok: TraktToken = serde_json::from_str(&data)?;
        let tok = tok.normalized();
        if !self.token_binding_matches(&tok) {
            // Minted for a different Client ID, or a legacy
            // unbound token while the built-in ID is in use:
            // never replay it under this one. The file stays
            // untouched so restoring the custom ID (or completing
            // re-auth under the built-in ID) resolves it.
            debug!(
                legacy_unbound = tok.client_id.trim().is_empty(),
                "trakt: persisted token not usable with the \
                 effective client_id; treating as not authorized"
            );
            self.token = None;
            self.persisted_refresh_token = None;
            return Ok(false);
        }
        self.persisted_refresh_token = Some(tok.refresh_token.clone());
        self.token = Some(tok);
        Ok(true)
    }

    // ── OAuth Device Flow ─────────────────────────────────────────────────────

    /// Step 1 of the Device Flow: request a device code.
    ///
    /// Display `response.user_code` and the
    /// [`Self::validated_verification_url`] of
    /// `response.verification_url` to the user so they can
    /// authorize the app in a browser; never open the raw
    /// server-supplied URL.
    pub async fn request_device_code(&self) -> Result<DeviceCodeResponse> {
        let body = serde_json::json!({ "client_id": self.client_id });
        let resp = self
            .http
            .post(self.auth_url("oauth/device/code"))
            .headers(self.base_headers())
            .json(&body)
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let body = resp.text().await.unwrap_or_default();
            return Err(SyncError::Api { status, body });
        }
        Ok(resp.json::<DeviceCodeResponse>().await?)
    }

    /// Step 2 of the Device Flow: poll until the user approves or the code
    /// expires.
    ///
    /// `interval_secs` is the minimum polling interval supplied by
    /// [`DeviceCodeResponse::interval`]. It is floored at 1s (an
    /// `interval=0` response must not busy-poll at RTT rate) but
    /// never shortened below the server-supplied value: RFC 8628
    /// §3.5 makes the interval a minimum the client must respect,
    /// and each `slow_down` (HTTP 400 `error=slow_down` or 429)
    /// permanently adds 5s to the interval for subsequent polls.
    /// `expires_in` is capped at one hour, and each sleep is
    /// capped at the time left until that deadline, so a
    /// malformed huge interval expires on time instead of
    /// hanging the authorization task (or overflowing the
    /// timer) — without ever polling early.
    ///
    /// [`DeviceCodeResponse::interval`].  Pass `0` in tests to avoid sleeping.
    ///
    /// The returned token is **not** written to disk: callers that need the
    /// token to survive a restart must call [`TraktApi::save_token`] after
    /// their own cancellation/superseding checks, so a cancelled login can
    /// never leave a persisted token behind.
    pub async fn poll_device_token(
        &mut self,
        device_code: &str,
        interval_secs: u64,
        expires_in: u64,
    ) -> Result<TraktToken> {
        let mut poll_interval = DevicePollInterval::new(interval_secs);
        let deadline = tokio::time::Instant::now()
            + Duration::from_secs(expires_in.min(3600));

        let mut payload = serde_json::Map::new();
        payload.insert("code".into(), serde_json::json!(device_code));
        payload.insert("client_id".into(), serde_json::json!(self.client_id));
        if let Some(secret) = self.trimmed_client_secret() {
            payload.insert("client_secret".into(), serde_json::json!(secret));
        }
        let body = serde_json::Value::Object(payload);

        let started_at = tokio::time::Instant::now();
        loop {
            if tokio::time::Instant::now() >= deadline {
                return Err(SyncError::DeviceFlowTimeout);
            }
            // Time left for capping the next sleep, sampled at
            // sleep time; saturates at zero once the deadline
            // passes mid-request.
            let remaining = || {
                deadline.saturating_duration_since(tokio::time::Instant::now())
            };

            let resp = self
                .http
                .post(self.auth_url("oauth/device/token"))
                .headers(self.base_headers())
                .json(&body)
                .send()
                .await?;

            match resp.status().as_u16() {
                200 => {
                    let mut tok: TraktToken = resp.json().await?;
                    tok.client_id = self.client_id.clone();
                    self.token = Some(tok.clone());
                    // Not persisted yet: the caller saves after its
                    // own cancellation checks.
                    self.persisted_refresh_token = None;
                    return Ok(tok);
                }
                400 => {
                    // Trakt returns HTTP 400 with an empty body or
                    // `authorization_pending` / `slow_down` while awaiting
                    // approval; any other explicit OAuth `error` code (such as
                    // `invalid_client`) is terminal and fails fast.
                    let text = resp.text().await.unwrap_or_default();
                    let error_code =
                        serde_json::from_str::<serde_json::Value>(&text)
                            .ok()
                            .and_then(|v| {
                                v.get("error")
                                    .and_then(serde_json::Value::as_str)
                                    .map(str::to_owned)
                            });
                    match error_code.as_deref() {
                        // Empty/unparseable body and
                        // `authorization_pending`: keep polling at
                        // the current interval.
                        None | Some("authorization_pending") => {}
                        // RFC 8628 §3.5: `slow_down` increases the
                        // polling interval by 5s, persistently.
                        Some("slow_down") => {
                            tokio::time::sleep(poll_interval.slow_down_sleep(
                                remaining(),
                                started_at.elapsed().as_secs(),
                            ))
                            .await;
                            continue;
                        }
                        Some(_) => {
                            return Err(SyncError::Api {
                                status: 400,
                                body: text,
                            });
                        }
                    }
                    debug!("trakt: device flow pending: {}", text);
                    tokio::time::sleep(poll_interval.pending_sleep(
                        remaining(),
                        started_at.elapsed().as_secs(),
                    ))
                    .await;
                }
                429 => {
                    // Rate limited == slow_down: RFC 8628 §3.5
                    // persistent +5s interval increase.
                    tokio::time::sleep(poll_interval.slow_down_sleep(
                        remaining(),
                        started_at.elapsed().as_secs(),
                    ))
                    .await;
                }
                status => {
                    let body = resp.text().await.unwrap_or_default();
                    return Err(SyncError::Api { status, body });
                }
            }
        }
    }

    // ── OAuth Authorization Code Flow ─────────────────────────────────────────

    async fn post_oauth_token_exchange(
        &mut self,
        body: &serde_json::Value,
        redirect_uri: &str,
    ) -> Result<TraktToken> {
        // Never routed through `send_logged`: this payload may carry a
        // `client_secret` or PKCE `code_verifier`.
        let resp = self
            .http
            .post(self.auth_url("oauth/token"))
            .headers(self.base_headers())
            .json(body)
            .send()
            .await?;
        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let body = resp.text().await.unwrap_or_default();
            return Err(SyncError::Api { status, body });
        }
        let mut token: TraktToken = resp.json().await?;
        // Persist the exact authorization redirect_uri with the
        // token: the refresh grant must send the same URI
        // (Trakt /oauth/token requires it), and reconstructing
        // it later from config/port could silently diverge.
        token.redirect_uri = redirect_uri.trim().to_owned();
        token.client_id = self.client_id.clone();
        self.save_token_under_auth_lock(&token).await?;
        self.token = Some(token.clone());
        info!("trakt: authorization code exchanged for token");
        Ok(token)
    }

    /// Reconcile the in-memory token with token-file content the
    /// caller read under the cross-process file lock (released
    /// before this runs, so the identity GET below never holds
    /// it), while holding [`TRAKT_AUTH_LOCK`] (local deviation
    /// P2-5).
    /// Returns `Ok(true)` when a valid file token was adopted and
    /// no refresh POST is needed; `Ok(false)` to proceed with the
    /// in-memory (or adopted expired file) refresh token.
    ///
    /// Non-snapshot clients (GUI test/refresh-auth) simply follow
    /// the file, exactly as a fresh `load_token` would: a valid
    /// different token is adopted, an expired different token's
    /// refresh grant replaces the possibly-consumed in-memory one.
    ///
    /// Snapshot clients (settlement) must not silently follow the
    /// file — a changed file is either the winner's rotation of
    /// the same account or a mid-settlement account switch, and
    /// the two are indistinguishable from the file alone. A valid
    /// changed token is therefore adopted only after
    /// `fetch_username` proves it belongs to the configured user
    /// (one extra GET, replacing the refresh POST that would have
    /// earned `invalid_grant`); a proven switch falls through to
    /// refreshing the snapshot grant, whose save the snapshot
    /// guard keeps from overwriting the new account. When identity
    /// cannot be proven (no configured username, changed token
    /// already expired, settings lookup failed) the refresh is
    /// deferred with a generic error rather than replaying a
    /// possibly-consumed grant or consuming the other account's:
    /// the next settlement re-snapshots the file and its gate
    /// verifies or drops there.
    async fn reconcile_file_token(
        &mut self,
        current: Option<String>,
    ) -> Result<bool> {
        let candidate = parse_token_content(current.as_deref());
        let Some(candidate) = candidate else {
            // Missing/corrupt file: proceed with the in-memory
            // grant; the save recreates or (snapshot guard)
            // refuses to overwrite the file.
            return Ok(false);
        };
        if !self.token_binding_matches(&candidate) {
            // Token file now holds a token not usable with the
            // effective Client ID (bound to a different ID, or a
            // legacy unbound token under the built-in ID): never
            // adopt it; post_refresh_grant rejects a mismatched
            // in-memory grant without network, and the persist
            // recheck keeps a snapshot rotation from overwriting
            // the file token.
            return Ok(false);
        }
        let mem_refresh = self
            .token
            .as_ref()
            .map(|t| t.refresh_token.clone())
            .unwrap_or_default();

        if !self.token_snapshot {
            if candidate.is_valid() && candidate.is_usable() {
                let differs = self.token.as_ref().is_none_or(|t| {
                    t.access_token != candidate.access_token
                        || t.refresh_token != candidate.refresh_token
                });
                if differs {
                    debug!(
                        "trakt: adopting valid token written by a \
                         concurrent auth flow; skipping refresh"
                    );
                    self.persisted_refresh_token =
                        Some(candidate.refresh_token.clone());
                    self.token = Some(candidate);
                    return Ok(true);
                }
                // Same valid token already in memory: an explicit
                // refresh still POSTs, as before.
                return Ok(false);
            }
            if candidate.is_usable() && candidate.refresh_token != mem_refresh {
                // Newer grant on disk; the in-memory one may
                // already be consumed by the winner's rotation.
                self.persisted_refresh_token =
                    Some(candidate.refresh_token.clone());
                self.token = Some(candidate);
            } else if self.token.is_none() && candidate.is_usable() {
                self.persisted_refresh_token =
                    Some(candidate.refresh_token.clone());
                self.token = Some(candidate);
            } else if candidate.refresh_token == mem_refresh {
                // The file still holds the in-memory grant (e.g.
                // loaded, then rewritten in place): record it so
                // a later deletion/replacement is detected.
                self.persisted_refresh_token =
                    Some(candidate.refresh_token.clone());
            }
            return Ok(false);
        }

        // Snapshot client.
        if current == self.token_file_snapshot || self.token.is_none() {
            return Ok(false);
        }
        if candidate.refresh_token == mem_refresh {
            // Same grant, fresher access token (e.g. rewritten by
            // a concurrent save of the same account): no identity
            // question to answer.
            if candidate.is_valid() && candidate.is_usable() {
                self.token = Some(candidate);
                self.token_file_snapshot = current;
                return Ok(true);
            }
            // Same grant but expired/unusable (local deviation
            // v13): still track the file content (and the token
            // when usable) so the refresh below persists its
            // rotation instead of being refused by the snapshot
            // guard as a phantom account switch.
            if candidate.is_usable() {
                self.token = Some(candidate);
            }
            self.token_file_snapshot = current;
            return Ok(false);
        }
        if !candidate.is_valid()
            || !candidate.is_usable()
            || self.user_id.is_empty()
        {
            warn!(
                "trakt: token file changed during settlement and \
                 the new token cannot be verified as the configured \
                 account; deferring refresh to the next settlement"
            );
            return Err(SyncError::Api {
                status: 409,
                body: "trakt token file changed during settlement; \
                       refresh deferred"
                    .to_owned(),
            });
        }
        // Prove the changed token is the configured account
        // (rotation) before adopting it; a switch must not
        // redirect this settlement.
        let snapshot_token = self.token.replace(candidate);
        match self.fetch_username().await {
            Ok(name) if name.eq_ignore_ascii_case(&self.user_id) => {
                debug!(
                    "trakt: adopting concurrently rotated token \
                     verified for the configured user; skipping \
                     refresh"
                );
                self.token_file_snapshot = current;
                Ok(true)
            }
            Ok(_) => {
                debug!(
                    "trakt: token file now holds a different \
                     account; refreshing the snapshot grant"
                );
                self.token = snapshot_token;
                Ok(false)
            }
            Err(e) => {
                self.token = snapshot_token;
                Err(e)
            }
        }
    }

    /// Exchange an Authorization Code for an access token and persist it.
    ///
    /// `redirect_uri` must match the URI registered with Trakt and used when
    /// initiating the Authorization Code flow (e.g. the `/trakt_auth` callback
    /// URL). Saves the resulting token to disk and stores it in `self.token`.
    pub async fn exchange_code(
        &mut self,
        code: &str,
        redirect_uri: &str,
    ) -> Result<TraktToken> {
        let mut payload = serde_json::Map::new();
        payload.insert("code".into(), serde_json::json!(code));
        payload.insert("client_id".into(), serde_json::json!(self.client_id));
        if let Some(secret) = self.trimmed_client_secret() {
            payload.insert("client_secret".into(), serde_json::json!(secret));
        }
        payload.insert("redirect_uri".into(), serde_json::json!(redirect_uri));
        payload.insert(
            "grant_type".into(),
            serde_json::json!("authorization_code"),
        );
        let body = serde_json::Value::Object(payload);
        self.post_oauth_token_exchange(&body, redirect_uri).await
    }

    /// Exchange an Authorization Code using RFC 7636 PKCE (`code_verifier`)
    /// and persist the returned token.
    ///
    /// Omits `client_secret` when empty so public/desktop PKCE-only Trakt apps
    /// can authorize without a client secret.
    pub async fn exchange_code_with_pkce(
        &mut self,
        code: &str,
        redirect_uri: &str,
        code_verifier: &str,
    ) -> Result<TraktToken> {
        let mut payload = serde_json::Map::new();
        payload.insert("code".into(), serde_json::json!(code));
        payload.insert("client_id".into(), serde_json::json!(self.client_id));
        if let Some(secret) = self.trimmed_client_secret() {
            payload.insert("client_secret".into(), serde_json::json!(secret));
        }
        payload.insert("redirect_uri".into(), serde_json::json!(redirect_uri));
        payload.insert(
            "grant_type".into(),
            serde_json::json!("authorization_code"),
        );
        payload
            .insert("code_verifier".into(), serde_json::json!(code_verifier));
        let body = serde_json::Value::Object(payload);
        self.post_oauth_token_exchange(&body, redirect_uri).await
    }

    /// Read the token file under the cross-process file lock
    /// (short section; the lock is released on return).
    async fn read_token_file_under_flock(
        &self,
        flock_timed_out: &mut bool,
    ) -> Option<String> {
        let _flock_guard = TokenFileLock::acquire_reporting_timeout(
            &self.token_path,
            flock_timed_out,
        )
        .await;
        etlp_core::read_regular_file_to_string(&self.token_path).ok()
    }

    /// Adopt a valid file `candidate` written by a concurrent
    /// auth flow. Non-snapshot clients follow the file directly;
    /// snapshot clients adopt only after `fetch_username` proves
    /// the candidate is the configured account (a switch must not
    /// redirect the settlement), restoring `fallback` (or the
    /// previous in-memory token) otherwise. Returns whether the
    /// candidate was adopted. No file lock is held here: the
    /// identity GET must not block other processes' file sections.
    async fn adopt_candidate(
        &mut self,
        candidate: TraktToken,
        current: Option<String>,
        fallback: Option<TraktToken>,
    ) -> bool {
        if !self.token_snapshot {
            self.persisted_refresh_token =
                Some(candidate.refresh_token.clone());
            self.token = Some(candidate);
            return true;
        }
        if self.user_id.is_empty() {
            return false;
        }
        let previous = self.token.replace(candidate);
        match self.fetch_username().await {
            Ok(name) if name.eq_ignore_ascii_case(&self.user_id) => {
                debug!(
                    "trakt: adopting concurrently rotated token \
                     verified for the configured user"
                );
                self.token_file_snapshot = current;
                if let Some(tok) = &self.token {
                    self.persisted_refresh_token =
                        Some(tok.refresh_token.clone());
                }
                true
            }
            _ => {
                self.token = fallback.or(previous);
                false
            }
        }
    }

    /// After a failed refresh POST, re-read the token file: a
    /// cross-process winner may have rotated the same grant while
    /// our POST was in flight (the file lock is not held across
    /// the POST), in which case our `invalid_grant` is not a
    /// re-auth signal — adopt the winner's valid token instead.
    /// Returns whether a winner was adopted.
    async fn adopt_concurrent_winner(
        &mut self,
        grant_refresh: &str,
        flock_timed_out: &mut bool,
    ) -> bool {
        let current = self.read_token_file_under_flock(flock_timed_out).await;
        let Some(candidate) =
            parse_token_content(current.as_deref()).filter(|c| {
                c.is_valid()
                    && c.is_usable()
                    && c.refresh_token != grant_refresh
                    && self.token_binding_matches(c)
            })
        else {
            return false;
        };
        debug!(
            "trakt: adopting token rotated by a concurrent process \
             after refresh failure"
        );
        self.adopt_candidate(candidate, current, None).await
    }

    /// Persist a freshly rotated token, rechecking the token file
    /// under the cross-process lock first: the lock was not held
    /// across the POST, so another process may have rotated,
    /// switched accounts, or deleted the file meanwhile. The
    /// rotation is written only when the file still holds the
    /// content observed before the POST (`observed`) or the same
    /// grant, and never over a token bound to a different Client
    /// ID or over a file that no longer holds the grant this
    /// client loaded (`persisted_refresh_token`): observing a
    /// new-ID token (or a deletion) before the POST must not
    /// legitimize overwriting/resurrecting it. A different valid
    /// token is adopted (winner/switch — never overwritten), and
    /// a deleted/unusable/mismatched file is left alone with the
    /// rotated token kept in memory only, so invalidation is
    /// never resurrected.
    async fn persist_refreshed_token(
        &mut self,
        tok: TraktToken,
        grant_refresh: &str,
        observed: Option<&str>,
        flock_timed_out: &mut bool,
    ) -> Result<()> {
        enum Persist {
            Written,
            Adopt(TraktToken, Option<String>),
            KeepInMemory,
        }
        let outcome = {
            let _flock_guard = TokenFileLock::acquire_reporting_timeout(
                &self.token_path,
                flock_timed_out,
            )
            .await;
            let current =
                etlp_core::read_regular_file_to_string(&self.token_path).ok();
            let candidate = parse_token_content(current.as_deref());
            let same_grant = candidate.as_ref().is_some_and(|c| {
                c.refresh_token == grant_refresh
                    || c.refresh_token == tok.refresh_token
            });
            // A file token bound to another Client ID is never
            // overwritten, even when it was already there (and
            // thus `observed`) before the POST.
            let foreign_binding = candidate
                .as_ref()
                .is_some_and(|c| !self.token_binding_matches(c));
            // The grant this client loaded is gone from the file
            // (deleted, corrupted, or replaced by a different
            // grant): the rotation stays in memory only.
            let loaded_grant_gone =
                self.persisted_refresh_token.as_ref().is_some_and(|loaded| {
                    candidate.as_ref().is_none_or(|c| {
                        c.refresh_token != *loaded
                            && c.refresh_token != tok.refresh_token
                    })
                });
            if !foreign_binding
                && !loaded_grant_gone
                && (current.as_deref() == observed || same_grant)
            {
                self.write_token_locked(&tok)?;
                self.token = Some(tok.clone());
                Persist::Written
            } else if let Some(candidate) = candidate.filter(|c| {
                // Only a token that landed during the POST is
                // adopted here. One already observed before the
                // POST was reconciled then (for a snapshot client,
                // identity-checked and proven a switch); adopting
                // it now would repeat that check for no gain.
                current.as_deref() != observed
                    && c.is_valid()
                    && c.is_usable()
                    && self.token_binding_matches(c)
            }) {
                Persist::Adopt(candidate, current)
            } else {
                warn!(
                    "trakt: token file changed or was removed \
                     during refresh; keeping the rotated token in \
                     memory only"
                );
                Persist::KeepInMemory
            }
        };
        match outcome {
            Persist::Written => Ok(()),
            Persist::KeepInMemory => {
                self.token = Some(tok);
                Ok(())
            }
            Persist::Adopt(candidate, current) => {
                if !self
                    .adopt_candidate(candidate, current, Some(tok.clone()))
                    .await
                {
                    // Proven account switch (or unverifiable):
                    // the file keeps the new account's token,
                    // this client keeps its own rotation.
                    self.token = Some(tok);
                }
                Ok(())
            }
        }
    }

    /// Whether a non-snapshot refresh must abort before the POST
    /// because the token file no longer holds the grant this
    /// client loaded (local deviation, Trakt P2-5).
    ///
    /// `observed` is the file content reconciled against just
    /// before the POST. Aborts when that content is missing /
    /// corrupt, bound to a different Client ID, or holds a
    /// different grant than the one loaded — the deletion or
    /// account/Client-ID switch already happened, so POSTing
    /// would either replay a grant the user invalidated or land
    /// its rotation on top of the new token. Snapshot clients
    /// are exempt: a mid-settlement switch must not redirect
    /// the settlement, and the snapshot guard already keeps the
    /// rotation in memory only. Purely in-memory tokens (no
    /// loaded grant) are exempt: there is no file state to
    /// protect, and the persist recheck still refuses to
    /// overwrite a foreign-binding token.
    fn refresh_file_state_aborts(&self, observed: Option<&str>) -> bool {
        if self.token_snapshot {
            return false;
        }
        let Some(loaded) = &self.persisted_refresh_token else {
            return false;
        };
        match parse_token_content(observed) {
            Some(candidate) => {
                !self.token_binding_matches(&candidate)
                    || candidate.refresh_token != *loaded
            }
            None => true,
        }
    }

    /// Refresh the access token using the saved refresh token.
    ///
    /// Serialized in-process on [`TRAKT_AUTH_LOCK`] across the
    /// POST + save (local deviation P2-5): a concurrent in-process
    /// refresh of the same grant (settlement vs GUI test/auth)
    /// waits, then re-reads the token file and adopts the
    /// winner's rotated token instead of replaying the consumed
    /// grant into an `invalid_grant` failure. Request delta for
    /// the in-process loser: refresh POST 1→0 (snapshot clients
    /// with a configured username pay one `users/settings` GET
    /// to prove the rotated token is the same account; see
    /// `reconcile_file_token`).
    ///
    /// The cross-process `.lock` file covers only the short
    /// token-file read/recheck/write sections (async try-lock
    /// polling, never held across network, so no tokio worker is
    /// parked on another process's refresh). A truly concurrent
    /// cross-process refresh of the same grant can therefore
    /// still POST once and earn `invalid_grant`; the loser then
    /// re-reads the file and adopts the winner's token instead
    /// of surfacing a re-auth error (see
    /// `adopt_concurrent_winner`), and the winner's token is
    /// never overwritten (see `persist_refreshed_token`).
    pub async fn refresh_token(&mut self) -> Result<()> {
        let _process_guard = acquire_process_token_lock().await;
        let mut flock_timed_out = false;
        // Reconcile against the file, then recheck that it did
        // not change while reconciling (identity GET, or a
        // cross-process rotation landing meanwhile); reconcile
        // the newest content instead of POSTing a stale grant.
        // Bounded: a file that keeps changing falls through to
        // the POST, whose persist/failure rechecks still protect
        // the outcome.
        let mut observed = None;
        for _ in 0..3 {
            let content =
                self.read_token_file_under_flock(&mut flock_timed_out).await;
            if self.reconcile_file_token(content.clone()).await? {
                return Ok(());
            }
            let recheck =
                self.read_token_file_under_flock(&mut flock_timed_out).await;
            let stable = recheck == content;
            observed = recheck;
            if stable {
                break;
            }
        }
        if self.refresh_file_state_aborts(observed.as_deref()) {
            // Deleted / replaced / re-bound after this client
            // loaded its token: do not POST the invalidated
            // grant and do not resurrect or overwrite the file.
            // Zero requests; the caller reads this as needing
            // re-auth under the current Client ID.
            warn!(
                "trakt: token file changed or was removed after                  load; aborting refresh without a request"
            );
            self.token = None;
            self.persisted_refresh_token = None;
            return Err(SyncError::InvalidRefreshToken);
        }
        let grant_refresh = self
            .token
            .as_ref()
            .map(|t| t.refresh_token.clone())
            .unwrap_or_default();
        match self.post_refresh_grant().await {
            Ok(tok) => {
                self.persist_refreshed_token(
                    tok,
                    &grant_refresh,
                    observed.as_deref(),
                    &mut flock_timed_out,
                )
                .await
            }
            Err(e) => {
                if self
                    .adopt_concurrent_winner(
                        &grant_refresh,
                        &mut flock_timed_out,
                    )
                    .await
                {
                    Ok(())
                } else {
                    Err(e)
                }
            }
        }
    }

    /// POST the refresh grant and return the rotated token
    /// (bound to the effective Client ID), without persisting
    /// it: the caller rechecks the token file under the
    /// cross-process lock before writing (see
    /// `persist_refreshed_token`). Rejects a grant not usable
    /// with the effective Client ID without any network.
    async fn post_refresh_grant(&mut self) -> Result<TraktToken> {
        // Never replay a grant minted for a different Client ID
        // (custom app vs built-in), or a legacy unbound grant
        // under the built-in ID.
        if let Some(tok) = &self.token
            && !self.token_binding_matches(tok)
        {
            return Err(SyncError::InvalidRefreshToken);
        }
        let (refresh, stored_redirect_uri) = self
            .token
            .as_ref()
            .and_then(|t| {
                if t.refresh_token.is_empty() {
                    None
                } else {
                    Some((
                        t.refresh_token.clone(),
                        t.redirect_uri.trim().to_owned(),
                    ))
                }
            })
            .ok_or(SyncError::InvalidRefreshToken)?;

        let mut payload = serde_json::Map::new();
        payload.insert("refresh_token".into(), serde_json::json!(refresh));
        payload.insert("client_id".into(), serde_json::json!(self.client_id));
        if let Some(secret) = self.trimmed_client_secret() {
            payload.insert("client_secret".into(), serde_json::json!(secret));
            payload.insert(
                "redirect_uri".into(),
                serde_json::json!(Self::REFRESH_REDIRECT_URI),
            );
        } else {
            // PKCE public client: Trakt /oauth/token requires
            // `redirect_uri` on the refresh grant and it must be
            // the exact URI used at authorization. Prefer the
            // URI stored with the token; device-flow tokens and
            // pre-field token files fall back to the configured
            // redirect URI.
            let redirect_uri = if stored_redirect_uri.is_empty() {
                self.redirect_uri.as_str()
            } else {
                stored_redirect_uri.as_str()
            };
            payload
                .insert("redirect_uri".into(), serde_json::json!(redirect_uri));
        }
        payload.insert("grant_type".into(), serde_json::json!("refresh_token"));
        let body = serde_json::Value::Object(payload);

        // Not `send_logged`: this body carries the client secret and must
        // never be logged. Local deviation (P1-3): explicit zero retry
        // budget — a blind retry after a timeout could replay an
        // already-rotated refresh token and turn a transient failure into
        // a definitive `invalid_grant` / Device Flow. The next settlement
        // retries the refresh instead.
        let resp = crate::curl::send_retrying_with_retries(
            DOMAIN,
            self.http
                .post(self.auth_url("oauth/token"))
                .headers(self.base_headers())
                .json(&body),
            NON_IDEMPOTENT_MAX_RETRIES,
        )
        .await?;

        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let body = resp.text().await.unwrap_or_default();
            return Err(SyncError::Api { status, body });
        }

        let mut tok: TraktToken = resp.json().await?;
        // The refresh response carries no redirect_uri; carry
        // the stored authorization URI across rotation so the
        // next refresh sends the same value.
        if tok.redirect_uri.trim().is_empty() {
            tok.redirect_uri = stored_redirect_uri;
        }
        tok.client_id = self.client_id.clone();
        Ok(tok)
    }

    /// Ensure a valid access token is loaded, refreshing if necessary.
    ///
    /// Returns `Ok(true)` if auth is ready.  Returns `Ok(false)` if the user
    /// must complete the Device Flow interactively.
    pub async fn ensure_auth(&mut self) -> Result<bool> {
        if self.token.is_none() && !self.token_snapshot {
            let loaded = self.load_token()?;
            debug!(
                loaded,
                path = %self.token_path.display(),
                "trakt: load token from disk"
            );
        }
        // A held token not usable with the effective Client ID
        // (bound to a different ID, or legacy unbound under the
        // built-in ID) must not take the fast path or refresh
        // under this one: it reads as not authorized, with no
        // network. Non-snapshot clients then try the file once,
        // in case a token bound to the effective ID has landed
        // there since the stale one was loaded. (Upstream's
        // adopt-disk-token step is otherwise superseded by
        // reconcile_file_token in refresh_token, which also
        // respects settlement snapshots.)
        if self
            .token
            .as_ref()
            .is_some_and(|tok| !self.token_binding_matches(tok))
        {
            debug!(
                "trakt: held token not usable with the effective \
                 client_id; treating as not authorized"
            );
            self.token = None;
            self.persisted_refresh_token = None;
            if !self.token_snapshot {
                let _ = self.load_token()?;
            }
        }
        // A legacy unbound token is deliberately NOT bound here:
        // ensure_auth's fast path proves nothing about which
        // custom app minted it, and binding to a just-switched
        // wrong ID would be irreversible. The binding is recorded
        // by the refresh rotation, which only succeeds under the
        // minting app (zero added requests).
        match &self.token {
            // Local deviation (v14): expiry validity alone let a
            // cold-loaded token with a blank access token (hand-
            // edited / half-corrupt file, future expiry) skip
            // refresh and eat a 401 every settlement. Blank access
            // with a usable refresh token falls into refresh and
            // self-heals.
            Some(tok)
                if tok.is_valid() && !tok.access_token.trim().is_empty() =>
            {
                debug!("trakt: token valid");
                Ok(true)
            }
            Some(_) => {
                // Expired or unusable; try to refresh.
                debug!("trakt: token expired or unusable, attempting refresh");
                match self.refresh_token().await {
                    Ok(()) => {
                        debug!("trakt: token refreshed");
                        Ok(true)
                    }
                    Err(e) => {
                        warn!("trakt: refresh failed: {e}");
                        // Surface the failure (timeout / 5xx / rejected refresh
                        // token) instead of masquerading as "no token", so the
                        // sync layer can report an actionable failure.
                        // Local deviation (P1-3): only a definitive
                        // HTTP 400 {"error":"invalid_grant"} classifies as
                        // InvalidRefreshToken (the Device Flow trigger).
                        // Transport errors and 5xx/429 — even ones whose
                        // body mentions invalid_grant — stay generic
                        // failures, so a Trakt outage never sends the user
                        // through re-auth.
                        let e = match e {
                            SyncError::Api { status, body }
                                if is_invalid_grant(status, &body) =>
                            {
                                SyncError::InvalidRefreshToken
                            }
                            other => other,
                        };
                        Err(e)
                    }
                }
            }
            None => {
                debug!("trakt: no token available, interactive auth required");
                Ok(false)
            }
        }
    }

    // ── History & lookup ──────────────────────────────────────────────────────

    /// Add one or more movies/episodes to the user's watch history.
    ///
    /// Returns the raw JSON response from `POST /sync/history`.
    pub async fn add_to_history(
        &self,
        items: &[TraktHistoryItem],
    ) -> Result<serde_json::Value> {
        let mut movies: Vec<serde_json::Value> = Vec::new();
        let mut episodes: Vec<serde_json::Value> = Vec::new();
        let mut shows: Vec<serde_json::Value> = Vec::new();

        for item in items {
            // Show + season/number locator: the reliable episode match. Sent
            // under "shows" with the season/episode hierarchy.
            if let (TraktItemKind::Episode, Some(ep)) =
                (item.kind, item.episode)
            {
                let mut ep_obj = serde_json::json!({ "number": ep.number });
                if let (Some(wa), Some(map)) =
                    (&item.watched_at, ep_obj.as_object_mut())
                {
                    let _ = map.insert(
                        "watched_at".to_owned(),
                        serde_json::Value::String(wa.clone()),
                    );
                }
                shows.push(serde_json::json!({
                    "ids": item.ids,
                    "seasons": [{
                        "number": ep.season,
                        "episodes": [ep_obj],
                    }],
                }));
                continue;
            }

            let mut obj = serde_json::json!({ "ids": item.ids });
            if let (Some(wa), Some(map)) =
                (&item.watched_at, obj.as_object_mut())
            {
                let _ = map.insert(
                    "watched_at".to_owned(),
                    serde_json::Value::String(wa.clone()),
                );
            }
            match item.kind {
                TraktItemKind::Movie => movies.push(obj),
                TraktItemKind::Episode => episodes.push(obj),
            }
        }

        debug!(
            movies = movies.len(),
            episodes = episodes.len(),
            shows = shows.len(),
            "trakt: POST /sync/history"
        );
        let payload = serde_json::json!({
            "movies":   movies,
            "episodes": episodes,
            "shows":    shows,
        });

        // Local deviation (P1-3): non-idempotent POST, explicit zero
        // retry budget — a blind retry could duplicate history entries.
        let resp = crate::curl::send_logged_with_retries(
            DOMAIN,
            self.http
                .post(self.url("sync/history"))
                .headers(self.auth_headers())
                .json(&payload),
            NON_IDEMPOTENT_MAX_RETRIES,
        )
        .await?;
        crate::curl::json_logged(DOMAIN, resp).await
    }

    /// Report playback for one movie/episode via the scrobble API.
    ///
    /// `progress` is the watched percentage (`0.0..=100.0`).
    /// [`ScrobbleAction::Stop`] reports final progress to Trakt;
    /// [`ScrobbleAction::Pause`] always leaves it in the in-progress /
    /// "currently watching" state so it surfaces under Up Next.
    ///
    /// A `409 Conflict` (an identical scrobble still in flight) is treated as a
    /// successful no-op rather than an error.
    pub async fn scrobble(
        &self,
        action: ScrobbleAction,
        item: &TraktHistoryItem,
        progress: f64,
    ) -> Result<serde_json::Value> {
        let path = match action {
            ScrobbleAction::Pause => "scrobble/pause",
            ScrobbleAction::Stop => "scrobble/stop",
        };
        let progress = progress.clamp(0.0, 100.0);
        // Show + season/number is Trakt's most reliable episode match; fall back
        // to the item's own ids for movies and id-only episodes.
        let payload = match (item.kind, item.episode) {
            (TraktItemKind::Episode, Some(ep)) => serde_json::json!({
                "show": { "ids": item.ids },
                "episode": { "season": ep.season, "number": ep.number },
                "progress": progress,
            }),

            (TraktItemKind::Movie, _) => serde_json::json!({
                "movie": { "ids": item.ids },
                "progress": progress,
            }),

            (TraktItemKind::Episode, None) => serde_json::json!({
                "episode": { "ids": item.ids },
                "progress": progress,
            }),
        };

        debug!(path, progress, "trakt: POST /{path}");
        // Local deviation (P1-3): non-idempotent POST, explicit zero
        // retry budget (see `NON_IDEMPOTENT_MAX_RETRIES`).
        let resp = crate::curl::send_logged_with_retries(
            DOMAIN,
            self.http
                .post(self.url(path))
                .headers(self.auth_headers())
                .json(&payload),
            NON_IDEMPOTENT_MAX_RETRIES,
        )
        .await?;
        let (status, body) = crate::curl::read_logged(DOMAIN, resp).await?;
        if status.as_u16() == 409 {
            debug!("trakt: scrobble conflict (already in flight), ignoring");
            return Ok(serde_json::json!({ "ignored": "conflict" }));
        }
        if !status.is_success() {
            return Err(SyncError::Api {
                status: status.as_u16(),
                body,
            });
        }
        serde_json::from_str(&body).map_err(SyncError::Json)
    }

    /// Fetch the authenticated account's profile via `GET /users/settings`.
    ///
    /// Returns the login name and URL slug of the account the current access
    /// token belongs to. Fails with
    /// [`SyncError::MissingField`] when the response carries no username so
    /// callers can fall back to a plain "connected" label.
    pub async fn get_user_settings(&self) -> Result<TraktUserProfile> {
        // Local deviation: zero-retry read budget, like every
        // other Trakt GET; the next settlement / GUI refresh is
        // the retry.
        let resp = crate::curl::send_logged_with_retries(
            DOMAIN,
            self.http
                .get(self.url("users/settings"))
                .headers(self.auth_headers()),
            IDEMPOTENT_READ_MAX_RETRIES,
        )
        .await?;

        // `users/settings` returns the account's profile (name, slug, e-mail):
        // keep the body out of debug logs and only log the status line.
        let (status, body) =
            crate::curl::read_status_only(DOMAIN, resp).await?;
        if !status.is_success() {
            return Err(SyncError::Api {
                status: status.as_u16(),
                body,
            });
        }
        let value: serde_json::Value =
            serde_json::from_str(&body).map_err(SyncError::Json)?;
        let user = value.get("user");
        let username = user
            .and_then(|u| u.get("username"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or(SyncError::MissingField {
                field: "user.username",
            })?
            .to_owned();
        let slug = user
            .and_then(|u| u.get("ids"))
            .and_then(|ids| ids.get("slug"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        Ok(TraktUserProfile { username, slug })
    }

    /// Query the authenticated user's watch history for a specific item.
    ///
    /// Always targets `users/me/history/{item_type}s/{trakt_id}` so the
    /// configured `[trakt].user_name` is neither required nor interpolated.
    ///
    /// `item_type` is `"movie"`, `"episode"`, `"show"`, or `"season"`.
    /// `trakt_id` is the numeric Trakt ID.
    pub async fn get_watch_history(
        &self,
        item_type: &str,
        trakt_id: u64,
    ) -> Result<Vec<serde_json::Value>> {
        let path = format!("users/me/history/{}s/{}", item_type, trakt_id);
        let resp = crate::curl::send_logged_with_retries(
            DOMAIN,
            self.http.get(self.url(&path)).headers(self.auth_headers()),
            IDEMPOTENT_READ_MAX_RETRIES,
        )
        .await?;

        let (status, body) = crate::curl::read_logged(DOMAIN, resp).await?;
        if status.as_u16() == 404 {
            return Ok(Vec::new());
        }
        if !status.is_success() {
            return Err(SyncError::Api {
                status: status.as_u16(),
                body,
            });
        }
        serde_json::from_str(&body).map_err(SyncError::Json)
    }

    /// Look up an item by an external provider ID.
    ///
    /// `provider` is one of `"imdb"`, `"tmdb"`, `"tvdb"`, `"trakt"`.
    /// `item_type` narrows to `"movie"`, `"show"`, or `"episode"` when `Some`.
    pub async fn id_lookup(
        &self,
        provider: &str,
        id: &str,
        item_type: Option<&str>,
    ) -> Result<Vec<serde_json::Value>> {
        let mut url = self.url(&format!("search/{}/{}", provider, id));
        if let Some(t) = item_type {
            // imdb does not support type filtering
            if provider != "imdb" {
                url = format!("{}?type={}", url, t);
            }
        }
        let resp = crate::curl::send_logged_with_retries(
            DOMAIN,
            self.http.get(&url).headers(self.auth_headers()),
            IDEMPOTENT_READ_MAX_RETRIES,
        )
        .await?;

        let (status, body) = crate::curl::read_logged(DOMAIN, resp).await?;
        if status.as_u16() == 404 {
            return Ok(Vec::new());
        }
        if !status.is_success() {
            return Err(SyncError::Api {
                status: status.as_u16(),
                body,
            });
        }
        serde_json::from_str(&body).map_err(SyncError::Json)
    }

    /// Resolve the numeric Trakt id for a movie/episode from its external
    /// provider ids.
    ///
    /// Three-state result (local deviation from upstream's `Option`, which
    /// collapsed the last two): `Ok(Some(id))` resolved, `Ok(None)` no
    /// provider id matched on Trakt, `Err(..)` every lookup that could have
    /// matched failed transiently (network/auth/5xx/parse), so callers can
    /// report a classified failure instead of "unmatched".
    ///
    /// Tries `tvdb` → `tmdb` → `imdb` in turn (tvdb matches episodes most
    /// reliably).
    pub async fn resolve_trakt_id(
        &self,
        kind: TraktItemKind,
        ids: &TraktIds,
    ) -> Result<Option<u64>> {
        let type_str = match kind {
            TraktItemKind::Movie => "movie",
            TraktItemKind::Episode => "episode",
        };
        self.resolve_id_for_type(type_str, ids).await
    }

    /// Resolve the numeric Trakt id for a **show** from its external provider
    /// ids; see [`Self::resolve_trakt_id`] for the three-state result.
    ///
    /// Used to address the whole-show watched-progress query
    /// ([`Self::show_watched_episodes`]); episodes are then matched by season and
    /// number rather than per-episode ids the media server often omits.
    pub async fn resolve_show_trakt_id(
        &self,
        ids: &TraktIds,
    ) -> Result<Option<u64>> {
        Ok(self.resolve_show_target(ids).await?.map(|r| r.trakt))
    }

    /// Resolve both the numeric Trakt id and web `slug` for a **show**;
    /// see [`Self::resolve_trakt_id`] for the three-state result.
    pub async fn resolve_show_target(
        &self,
        ids: &TraktIds,
    ) -> Result<Option<TraktResolvedIds>> {
        self.resolve_target_for_type("show", ids).await
    }

    /// Resolve both the numeric Trakt id and web `slug` for a **movie**;
    /// see [`Self::resolve_trakt_id`] for the three-state result.
    pub async fn resolve_movie_target(
        &self,
        ids: &TraktIds,
    ) -> Result<Option<TraktResolvedIds>> {
        self.resolve_target_for_type("movie", ids).await
    }

    /// Shared lookup: search `tvdb` → `tmdb` → `imdb` and return the first
    /// `{type}.ids.trakt` that resolves for the given Trakt item type.
    async fn resolve_id_for_type(
        &self,
        type_str: &str,
        ids: &TraktIds,
    ) -> Result<Option<u64>> {
        Ok(self
            .resolve_target_for_type(type_str, ids)
            .await?
            .map(|r| r.trakt))
    }

    /// Shared lookup returning both `{type}.ids.trakt` and `{type}.ids.slug`.
    ///
    /// A transient failure on one provider does not stop the remaining
    /// providers from resolving; it is only surfaced (the first such error)
    /// when nothing resolved, because that provider might have matched.
    /// `Ok(None)` therefore means every attempted lookup completed and none
    /// matched (including "no usable ids at all").
    async fn resolve_target_for_type(
        &self,
        type_str: &str,
        ids: &TraktIds,
    ) -> Result<Option<TraktResolvedIds>> {
        if let Some(trakt) = ids.trakt {
            let slug = ids
                .slug
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            return Ok(Some(TraktResolvedIds { trakt, slug }));
        }
        let lookups = [
            ("tvdb", ids.tvdb.map(|v| v.to_string())),
            ("tmdb", ids.tmdb.map(|v| v.to_string())),
            ("imdb", ids.imdb.clone()),
        ];
        let mut first_transient: Option<SyncError> = None;
        for (provider, id) in lookups {
            let Some(id) = id else {
                continue;
            };
            let results =
                match self.id_lookup(provider, &id, Some(type_str)).await {
                    Ok(results) => results,
                    Err(e) => {
                        if first_transient.is_none() {
                            first_transient = Some(e);
                        }
                        continue;
                    }
                };
            for r in &results {
                let Some(obj_ids) = r.get(type_str).and_then(|o| o.get("ids"))
                else {
                    continue;
                };
                if let Some(trakt) =
                    obj_ids.get("trakt").and_then(serde_json::Value::as_u64)
                {
                    let slug = obj_ids
                        .get("slug")
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    return Ok(Some(TraktResolvedIds { trakt, slug }));
                }
            }
        }
        match first_transient {
            Some(e) => Err(e),
            None => Ok(None),
        }
    }

    /// Fetch the authenticated user's watch history for a show.
    ///
    /// Calls `GET /sync/history/shows/{show_trakt_id}` with Trakt
    /// pagination (`page`/`limit`) and indexes watched episodes by both
    /// provider IDs and season/number. Returns an empty history on a
    /// first-page 404 (show unknown / not watched).
    ///
    /// Local deviation (P1-6): upstream fetched a single `limit=250`
    /// page, silently truncating long shows (and re-marking episodes
    /// beyond the first 250 history entries). This pages until a short
    /// page. The curl abstraction drops response headers, so
    /// `X-Pagination-*` totals are unavailable and a history whose size
    /// is an exact multiple of the page limit costs one extra empty-page
    /// request. Paging is capped (see `SHOW_HISTORY_MAX_PAGES`); hitting
    /// the cap, a mid-pagination 404/error, a non-array 200 body, or a
    /// server that ignores `page` (identical full page repeated) is an
    /// error, never a silently partial history — the caller skips
    /// backfill and reports the failure instead of re-marking episodes
    /// the truncated view could not see.
    pub async fn show_watch_history(
        &self,
        show_trakt_id: u64,
    ) -> Result<TraktShowHistory> {
        /// Entries per page (Trakt's documented maximum page size).
        const PAGE_LIMIT: usize = 250;
        /// Full pages accepted before the truncation probe: at most
        /// 40 * 250 = 10,000 history entries, plus one probe page so a
        /// history of exactly 10,000 (or up to 10,249) entries still
        /// succeeds; a full probe page means the history continues past
        /// the cap and is reported as an error.
        const MAX_PAGES: usize = 40;

        let path = format!("sync/history/shows/{show_trakt_id}");
        let mut history = TraktShowHistory::default();
        let mut prev_first_id: Option<u64> = None;

        let mut page = 0usize;
        loop {
            page += 1;
            let resp = crate::curl::send_logged_with_retries(
                DOMAIN,
                self.http
                    .get(self.url(&path))
                    .query(&[
                        ("page", page.to_string()),
                        ("limit", PAGE_LIMIT.to_string()),
                    ])
                    .headers(self.auth_headers()),
                IDEMPOTENT_READ_MAX_RETRIES,
            )
            .await?;

            let (status, body) = crate::curl::read_logged(DOMAIN, resp).await?;
            if status.as_u16() == 404 && page == 1 {
                return Ok(TraktShowHistory::default());
            }
            if !status.is_success() {
                return Err(SyncError::Api {
                    status: status.as_u16(),
                    body,
                });
            }
            let json: serde_json::Value =
                serde_json::from_str(&body).map_err(SyncError::Json)?;
            let Some(items) = json.as_array() else {
                // A 200 that is not a history array must not read as
                // "nothing watched" (that would re-mark everything).
                return Err(SyncError::MissingField {
                    field: "history array",
                });
            };

            // A server/proxy ignoring `page` repeats page 1 verbatim;
            // detect it on the second full page instead of burning the
            // whole page cap on duplicates.
            let first_id = items
                .first()
                .and_then(|item| item.get("id"))
                .and_then(serde_json::Value::as_u64);
            if page > 1 && first_id.is_some() && first_id == prev_first_id {
                return Err(SyncError::Api {
                    status: status.as_u16(),
                    body: format!(
                        "trakt show history pagination repeated page 1 at page {page}"
                    ),
                });
            }
            prev_first_id = first_id;

            for item in items {
                let Some(ep) = item.get("episode") else {
                    continue;
                };
                let season =
                    ep.get("season").and_then(serde_json::Value::as_u64);
                let number =
                    ep.get("number").and_then(serde_json::Value::as_u64);
                let season_number = match (season, number) {
                    (Some(s), Some(n)) => {
                        match (u32::try_from(s), u32::try_from(n)) {
                            (Ok(s), Ok(n)) => Some((s, n)),
                            _ => None,
                        }
                    }
                    _ => None,
                };
                if let Some(sn) = season_number {
                    history.season_episodes.insert(sn);
                    // Local deviation (P2-3): always record the kind
                    // mask (0 when the entry carries no usable id)
                    // so is_watched can distinguish asymmetric ids
                    // from an authoritative mismatch.
                    history.season_episode_id_kinds.entry(sn).or_insert(0);
                }
                if let Some(ids) = ep.get("ids") {
                    let mut kinds = 0u8;
                    if let Some(tvdb) =
                        ids.get("tvdb").and_then(serde_json::Value::as_u64)
                        && tvdb != 0
                    {
                        history.tvdb_ids.insert(tvdb);
                        kinds |= ID_KIND_TVDB;
                    }
                    if let Some(tmdb) =
                        ids.get("tmdb").and_then(serde_json::Value::as_u64)
                        && tmdb != 0
                    {
                        history.tmdb_ids.insert(tmdb);
                        kinds |= ID_KIND_TMDB;
                    }
                    if let Some(imdb) =
                        ids.get("imdb").and_then(serde_json::Value::as_str)
                        && usable_imdb(imdb)
                    {
                        history
                            .imdb_ids
                            .insert(imdb.trim().to_ascii_lowercase());
                        kinds |= ID_KIND_IMDB;
                    }
                    if let Some(sn) = season_number {
                        *history
                            .season_episode_id_kinds
                            .entry(sn)
                            .or_insert(0) |= kinds;
                    }
                }
            }

            if items.len() < PAGE_LIMIT {
                return Ok(history);
            }
            if page == MAX_PAGES + 1 {
                return Err(SyncError::Api {
                    status: status.as_u16(),
                    body: format!(
                        "trakt show history exceeds {} entries; refusing partial history",
                        MAX_PAGES * PAGE_LIMIT
                    ),
                });
            }
        }
    }

    /// Fetch the authenticated user's completed-episode progress for a show.
    ///
    /// Calls `GET /shows/{id}/progress/watched` (one request for the whole show)
    /// and returns every `(season, number)` the user has completed. An empty
    /// result means nothing watched, or the show is unknown to Trakt (`404`).
    pub async fn show_watched_episodes(
        &self,
        show_trakt_id: u64,
    ) -> Result<Vec<TraktEpisode>> {
        let path = format!("shows/{show_trakt_id}/progress/watched");
        let resp = crate::curl::send_logged_with_retries(
            DOMAIN,
            self.http
                .get(self.url(&path))
                .query(&[("hidden", "false"), ("specials", "false")])
                .headers(self.auth_headers()),
            IDEMPOTENT_READ_MAX_RETRIES,
        )
        .await?;

        let (status, body) = crate::curl::read_logged(DOMAIN, resp).await?;
        if status.as_u16() == 404 {
            return Ok(Vec::new());
        }
        if !status.is_success() {
            return Err(SyncError::Api {
                status: status.as_u16(),
                body,
            });
        }
        let json: serde_json::Value =
            serde_json::from_str(&body).map_err(SyncError::Json)?;

        let mut out: Vec<TraktEpisode> = Vec::new();
        let Some(seasons) = json.get("seasons").and_then(|v| v.as_array())
        else {
            return Ok(out);
        };
        for s in seasons {
            let Some(season) =
                s.get("number").and_then(serde_json::Value::as_u64)
            else {
                continue;
            };
            let Some(eps) = s.get("episodes").and_then(|v| v.as_array()) else {
                continue;
            };
            for e in eps {
                let completed = e
                    .get("completed")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                let Some(number) =
                    e.get("number").and_then(serde_json::Value::as_u64)
                else {
                    continue;
                };
                if let (true, Ok(season), Ok(number)) =
                    (completed, u32::try_from(season), u32::try_from(number))
                {
                    out.push(TraktEpisode { season, number });
                }
            }
        }
        Ok(out)
    }
}

// ── Sync orchestration ────────────────────────────────────────────────────────

/// Mark a list of episodes or movies as watched on Trakt.
///
/// Items already in the user's history are silently skipped.
/// Returns the number of items actually synced.
pub async fn sync_history(
    api: &TraktApi,
    items: Vec<TraktHistoryItem>,
) -> Result<usize> {
    if items.is_empty() {
        return Ok(0);
    }
    debug!(count = items.len(), "trakt: sync_history start");

    // Filter out items that already have a watch entry.
    let mut to_add: Vec<TraktHistoryItem> = Vec::new();
    for item in &items {
        if let Some(trakt_id) = item.ids.trakt {
            let kind_str = match item.kind {
                TraktItemKind::Movie => "movie",
                TraktItemKind::Episode => "episode",
            };
            let history = api.get_watch_history(kind_str, trakt_id).await?;
            if history.is_empty() {
                to_add.push(item.clone());
            } else {
                info!("trakt: already watched trakt_id={trakt_id}, skip");
            }
        } else {
            // No trakt_id to check; add unconditionally.
            to_add.push(item.clone());
        }
    }

    let count = to_add.len();
    if count > 0 {
        let result = api.add_to_history(&to_add).await?;
        info!("trakt: sync result: {result}");
    }
    Ok(count)
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::NamedTempFile;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn test_token() -> TraktToken {
        TraktToken {
            access_token: "acc123".into(),
            token_type: "Bearer".into(),
            expires_in: 7_776_000,
            refresh_token: "ref456".into(),
            created_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs(),
            redirect_uri: String::new(),
            client_id: String::new(),
        }
    }

    async fn make_api(server: &MockServer) -> TraktApi {
        let tmp = NamedTempFile::new().unwrap();
        // "cid"/"csec" is the user's own app: legacy unbound
        // test tokens stay usable, as in production custom setups.
        TraktApi::new(
            "cid",
            "csec",
            "user1",
            tmp.path(),
            server.uri(),
            crate::SyncProxy::default(),
        )
        .unwrap()
        .with_custom_client_id(true)
    }

    // ── Device-flow verification URL validation ─────────────────────────────

    #[test]
    fn verification_url_accepts_only_trakt_https_hosts() {
        for (input, expected) in [
            (
                "https://auth.trakt.tv/activate",
                "https://auth.trakt.tv/activate",
            ),
            ("https://trakt.tv/activate/", "https://trakt.tv/activate"),
            (
                "  https://AUTH.TRAKT.TV/activate  ",
                "https://auth.trakt.tv/activate",
            ),
            // Query/fragment cannot smuggle the code segment.
            (
                "https://trakt.tv/activate?next=/evil#frag",
                "https://trakt.tv/activate",
            ),
        ] {
            assert_eq!(
                TraktApi::validated_verification_url(input),
                expected,
                "input: {input}"
            );
        }
        for input in [
            "",
            "   ",
            "not a url",
            "http://auth.trakt.tv/activate",
            "https://evil.example/activate",
            "https://auth.trakt.tv.evil.example/activate",
            "https://evil-auth.trakt.tv/activate",
            // Userinfo tricks: the real host is evil.example, and
            // even a Trakt host with userinfo is not the plain
            // activation page.
            "https://auth.trakt.tv@evil.example/activate",
            "https://user@auth.trakt.tv/activate",
            "https://auth.trakt.tv:8443/activate",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "//auth.trakt.tv/activate",
        ] {
            assert_eq!(
                TraktApi::validated_verification_url(input),
                TraktApi::DEFAULT_ACTIVATE_URL,
                "input: {input}"
            );
        }
    }

    #[test]
    fn device_activation_url_encodes_user_code_as_one_segment() {
        assert_eq!(
            TraktApi::device_activation_url(
                "https://trakt.tv/activate",
                "ABCD-1234"
            ),
            "https://trakt.tv/activate/ABCD-1234"
        );
        assert_eq!(
            TraktApi::device_activation_url(
                "https://evil.example/activate",
                "ABCD-1234"
            ),
            "https://auth.trakt.tv/activate/ABCD-1234"
        );
        assert_eq!(
            TraktApi::device_activation_url("", "AB/CD?x=1#y z%2e"),
            "https://auth.trakt.tv/activate/AB%2FCD%3Fx%3D1%23y%20z%252e"
        );
    }

    // ── TraktToken::is_valid ──────────────────────────────────────────────────

    #[test]
    fn token_is_valid_when_fresh() {
        let tok = test_token();
        assert!(tok.is_valid());
    }

    #[test]
    fn token_is_invalid_when_expired() {
        let tok = TraktToken {
            access_token: "x".into(),
            token_type: "Bearer".into(),
            expires_in: 0,
            refresh_token: "y".into(),
            created_at: 0,
            redirect_uri: String::new(),
            client_id: String::new(),
        };
        assert!(!tok.is_valid());
    }

    #[test]
    fn fresh_24h_token_is_valid() {
        // Trakt's 2025 switch to 24-hour access tokens: a just-issued one must
        // count as valid. The old 7-day refresh margin exceeded the 24h
        // lifetime and reported it expired, forcing a refresh on every check.
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let tok = TraktToken {
            access_token: "x".into(),
            token_type: "Bearer".into(),
            expires_in: 86_400,
            refresh_token: "y".into(),
            created_at: now,
            redirect_uri: String::new(),
            client_id: String::new(),
        };
        assert!(tok.is_valid());
    }

    // ── save / load token ─────────────────────────────────────────────────────

    #[test]
    fn save_and_load_token_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let token_path = dir.path().join("trakt_token.json");
        let mut api = TraktApi::new(
            "c",
            "s",
            "u",
            &token_path,
            "http://x",
            crate::SyncProxy::default(),
        )
        .unwrap();
        let tok = test_token();
        api.write_token_locked(&tok).unwrap();
        assert!(api.load_token().unwrap());
        let loaded = api.token.as_ref().unwrap();
        assert_eq!(loaded.access_token, "acc123");
        assert_eq!(loaded.refresh_token, "ref456");
    }

    #[test]
    fn load_token_returns_false_when_missing() {
        let tmp = NamedTempFile::new().unwrap();
        let path = tmp.path().with_extension("nonexistent");
        let mut api = TraktApi::new(
            "c",
            "s",
            "u",
            &path,
            "http://x",
            crate::SyncProxy::default(),
        )
        .unwrap();
        assert!(!api.load_token().unwrap());
    }

    #[test]
    fn save_token_is_atomic_and_replaces_existing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(TraktApi::TOKEN_FILE_NAME);
        let mut api = TraktApi::new(
            "c",
            "s",
            "u",
            &path,
            "http://x",
            crate::SyncProxy::default(),
        )
        .unwrap();

        api.write_token_locked(&test_token()).unwrap();
        let mut second = test_token();
        second.access_token = "acc-new".into();
        second.refresh_token = "ref-new".into();
        api.write_token_locked(&second).unwrap();

        // Destination holds exactly the latest token JSON (atomically
        // replaced), with no leftover temporary files in the directory.
        let raw = std::fs::read_to_string(&path).unwrap();
        let parsed: TraktToken = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed.access_token, "acc-new");
        assert_eq!(parsed.refresh_token, "ref-new");
        let entries: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name())
            .collect();
        assert_eq!(
            entries,
            vec![std::ffi::OsString::from(TraktApi::TOKEN_FILE_NAME)]
        );
    }

    #[tokio::test]
    async fn token_binding_rejects_other_client_id_and_supports_guarded_remove()
    {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(TraktApi::TOKEN_FILE_NAME);
        let mut api_a = TraktApi::new(
            "client-a",
            "",
            "u",
            &path,
            "http://x",
            crate::SyncProxy::default(),
        )
        .unwrap();
        let api_b = TraktApi::new(
            "client-b",
            "",
            "u",
            &path,
            "http://x",
            crate::SyncProxy::default(),
        )
        .unwrap();
        let mut token = test_token();
        token.access_token = "access-a".into();
        api_a.save_token(&token).await.unwrap();

        assert_eq!(token_client_id_at(&path).as_deref(), Some("client-a"));
        let mut loader_b = api_b;
        assert!(
            !loader_b.load_token().unwrap(),
            "token bound to client-a must not load for client-b"
        );

        assert!(
            !remove_token_if_matches(&path, "other-access")
                .await
                .unwrap()
        );
        assert!(path.exists(), "non-matching token must stay on disk");
        assert!(remove_token_if_matches(&path, "access-a").await.unwrap());
        assert!(!path.exists(), "matching token must be removed");
    }

    #[tokio::test]
    async fn retry_once_recovers_from_transient_failure() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let attempts = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&attempts);
        let result = retry_once(|| {
            let counter = Arc::clone(&counter);
            async move {
                if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                    Err("transient")
                } else {
                    Ok(42)
                }
            }
        })
        .await;
        assert_eq!(result, Ok(42));
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn retry_once_surfaces_second_failure_without_more_attempts() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let attempts = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&attempts);
        let result: std::result::Result<(), &'static str> = retry_once(|| {
            let counter = Arc::clone(&counter);
            async move {
                let attempt = counter.fetch_add(1, Ordering::SeqCst);
                Err(if attempt == 0 { "first" } else { "second" })
            }
        })
        .await;
        assert_eq!(result, Err("second"));
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn remove_token_if_matches_errors_when_path_is_directory() {
        // Persistent failure shape: both attempts error and nothing is
        // removed (the retry must not turn an error into a false Ok).
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("token-dir");
        std::fs::create_dir(&path).unwrap();
        assert!(remove_token_if_matches(&path, "access-a").await.is_err());
        assert!(path.is_dir());
    }

    #[tokio::test]
    async fn legacy_unbound_token_usable_only_with_custom_client_id() {
        // Pre-binding token file (no client_id field at all): the
        // user's existing custom-app setup must keep working, but
        // switching to the built-in ID must not replay the grant
        // under Kiseki's ID — not authorized, zero network, file
        // untouched so restoring the custom ID revives it.
        let server = MockServer::start().await;
        let rotated = valid_token("rotated_acc", "rotated_ref");
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::to_value(&rotated).unwrap()),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/users/settings"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let token_path = dir.path().join(TraktApi::TOKEN_FILE_NAME);
        let legacy_json = |tok: &TraktToken| {
            serde_json::json!({
                "access_token": tok.access_token,
                "token_type": tok.token_type,
                "expires_in": tok.expires_in,
                "refresh_token": tok.refresh_token,
                "created_at": tok.created_at,
            })
            .to_string()
        };
        let write_legacy = |tok: &TraktToken| {
            std::fs::write(&token_path, legacy_json(tok)).unwrap();
        };
        let builtin_api = |token_path: &Path| {
            TraktApi::new(
                "builtin-id",
                "",
                "user1",
                token_path,
                server.uri(),
                crate::SyncProxy::default(),
            )
            .unwrap()
        };
        let custom_api = |token_path: &Path| {
            TraktApi::new(
                "my-id",
                "csec",
                "user1",
                token_path,
                server.uri(),
                crate::SyncProxy::default(),
            )
            .unwrap()
            .with_custom_client_id(true)
        };

        // Valid legacy token: builtin rejects without network,
        // custom loads and takes the fast token_path.
        write_legacy(&test_token());
        let before = std::fs::read_to_string(&token_path).unwrap();
        assert!(!token_file_usable_with(&token_path, "builtin-id", false));
        assert!(token_file_usable_with(&token_path, "my-id", true));
        let mut builtin = builtin_api(&token_path);
        assert!(!builtin.load_token().unwrap());
        assert!(!builtin.ensure_auth().await.unwrap());
        assert_eq!(std::fs::read_to_string(&token_path).unwrap(), before);
        let mut custom = custom_api(&token_path);
        assert!(custom.load_token().unwrap());
        assert!(custom.ensure_auth().await.unwrap());

        // Expired legacy token: custom refreshes and the rotation
        // gains the binding; builtin still refuses (the single
        // expected POST above is the custom refresh).
        let mut expired = test_token();
        expired.expires_in = 0;
        expired.created_at = 0;
        write_legacy(&expired);
        let mut builtin = builtin_api(&token_path);
        assert!(!builtin.ensure_auth().await.unwrap());
        assert_eq!(
            std::fs::read_to_string(&token_path).unwrap(),
            legacy_json(&expired)
        );
        let mut custom = custom_api(&token_path);
        assert!(custom.ensure_auth().await.unwrap());
        assert_eq!(token_client_id_at(&token_path).as_deref(), Some("my-id"));

        // A token actually bound to the built-in ID loads under it.
        let mut builtin = builtin_api(&token_path);
        builtin.save_token(&test_token()).await.unwrap();
        assert!(token_file_usable_with(&token_path, "builtin-id", false));
        let mut builtin = builtin_api(&token_path);
        assert!(builtin.load_token().unwrap());
        assert!(builtin.ensure_auth().await.unwrap());
    }

    #[tokio::test]
    async fn legacy_token_gate_blocks_other_custom_id_without_network() {
        // Known Client ID change + failed token deletion: the
        // gate recorded under the outgoing ID is enforcement —
        // the surviving unbound grant must not load, snapshot-
        // replay, or refresh under a different custom ID (zero
        // requests), while the known ID keeps working and its
        // refresh rotation binds the token and clears the gate.
        let server = MockServer::start().await;
        let rotated = valid_token("rotated_acc", "rotated_ref");
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::to_value(&rotated).unwrap()),
            )
            .expect(1)
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let token_path = dir.path().join(TraktApi::TOKEN_FILE_NAME);
        let gate_path = legacy_token_gate_path(&token_path);
        let write_legacy = |tok: &TraktToken| {
            let json = serde_json::json!({
                "access_token": tok.access_token,
                "token_type": tok.token_type,
                "expires_in": tok.expires_in,
                "refresh_token": tok.refresh_token,
                "created_at": tok.created_at,
            });
            std::fs::write(&token_path, json.to_string()).unwrap();
        };
        let custom_api = |client_id: &str| {
            TraktApi::new(
                client_id,
                "csec",
                "user1",
                &token_path,
                server.uri(),
                crate::SyncProxy::default(),
            )
            .unwrap()
            .with_custom_client_id(true)
        };

        // No gate: the user's existing custom setup works, and
        // recording a gate for a bound/missing token is a no-op.
        write_legacy(&test_token());
        assert!(token_file_usable_with(&token_path, "other-id", true));
        assert!(record_legacy_token_gate(&token_path, "my-id").unwrap());
        assert!(gate_path.is_file());
        // First known ID wins: a later change does not rewrite
        // provenance for the same grant.
        assert!(record_legacy_token_gate(&token_path, "other-id").unwrap());
        assert!(!token_file_usable_with(&token_path, "other-id", true));
        assert!(token_file_usable_with(&token_path, "my-id", true));

        // Expired gated token: other ID cannot load/refresh it,
        // including via a settlement snapshot of the same grant.
        let mut expired = test_token();
        expired.expires_in = 0;
        expired.created_at = 0;
        write_legacy(&expired);
        // Same grant halves, so the gate still applies.
        assert!(!token_file_usable_with(&token_path, "other-id", true));
        let mut other = custom_api("other-id");
        assert!(!other.load_token().unwrap());
        assert!(!other.ensure_auth().await.unwrap());
        let mut snapshot = custom_api("other-id");
        let content = std::fs::read_to_string(&token_path).unwrap();
        snapshot.set_snapshot_token(Some(expired.clone()), Some(content));
        assert!(!snapshot.ensure_auth().await.unwrap());
        assert_eq!(token_client_id_at(&token_path), None);

        // Known ID: refresh rotation succeeds (the one expected
        // POST), binds the token, and clears the gate.
        let mut mine = custom_api("my-id");
        assert!(mine.ensure_auth().await.unwrap());
        assert_eq!(token_client_id_at(&token_path).as_deref(), Some("my-id"));
        assert!(!gate_path.exists(), "bound save must clear the gate");

        // A stale gate for a different grant does not block a
        // newly dropped legacy token, and a malformed gate fails
        // closed for unbound tokens only.
        write_legacy(&test_token());
        assert!(record_legacy_token_gate(&token_path, "my-id").unwrap());
        let mut different = test_token();
        different.access_token = "different_acc".into();
        different.refresh_token = "different_ref".into();
        write_legacy(&different);
        assert!(token_file_usable_with(&token_path, "other-id", true));
        std::fs::write(&gate_path, "not json").unwrap();
        assert!(!token_file_usable_with(&token_path, "other-id", true));
        let mut bound = different.clone();
        bound.client_id = "other-id".into();
        std::fs::write(&token_path, serde_json::to_string(&bound).unwrap())
            .unwrap();
        assert!(token_file_usable_with(&token_path, "other-id", true));
        // Bound tokens are gated too, so hand-stripping the
        // binding cannot resurrect the grant under another ID.
        assert!(record_legacy_token_gate(&token_path, "my-id").unwrap());
        assert!(token_file_usable_with(&token_path, "other-id", true));
        write_legacy(&different);
        assert!(!token_file_usable_with(&token_path, "other-id", true));
        assert!(token_file_usable_with(&token_path, "my-id", true));
        std::fs::remove_file(&token_path).unwrap();
        assert!(
            !record_legacy_token_gate(&token_path, "my-id").unwrap(),
            "missing token needs no gate"
        );
    }

    /// Non-regular-file closure: a FIFO at the gate or token
    /// path must fail fast (gate unreadable => fail closed;
    /// token unreadable => error / not usable), never block
    /// the config/token locks. Thread + timeout so a
    /// regression fails instead of hanging the suite.
    #[cfg(unix)]
    #[test]
    fn fifo_gate_and_token_fail_fast_without_blocking() {
        fn without_hanging<T: Send + 'static>(
            f: impl FnOnce() -> T + Send + 'static,
        ) -> T {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(f());
            });
            rx.recv_timeout(std::time::Duration::from_secs(5))
                .expect("operation blocked (FIFO read regression?)")
        }
        fn make_fifo(path: &Path) {
            let status = std::process::Command::new("mkfifo")
                .arg(path)
                .status()
                .expect("run mkfifo");
            assert!(status.success(), "mkfifo {}", path.display());
        }

        let dir = tempfile::tempdir().unwrap();
        let token_path = dir.path().join(TraktApi::TOKEN_FILE_NAME);
        let gate_path = legacy_token_gate_path(&token_path);
        std::fs::write(
            &token_path,
            serde_json::to_string(&test_token()).unwrap(),
        )
        .unwrap();

        // FIFO gate + regular legacy token: fail closed under
        // every ID, exactly like a malformed gate.
        make_fifo(&gate_path);
        let p = token_path.clone();
        assert!(!without_hanging(move || {
            token_file_usable_with(&p, "my-id", true)
        }));
        // Recording the gate self-heals: the unreadable FIFO
        // gate is replaced by the recorded regular gate via
        // the atomic rename, and enforcement then applies.
        let p = token_path.clone();
        assert!(
            without_hanging(move || { record_legacy_token_gate(&p, "my-id") })
                .unwrap()
        );
        assert!(gate_path.is_file(), "FIFO gate replaced by real gate");
        assert!(token_file_usable_with(&token_path, "my-id", true));
        assert!(!token_file_usable_with(&token_path, "other-id", true));

        // FIFO token: every read entry point errors / reports
        // unusable promptly instead of blocking on open.
        std::fs::remove_file(&token_path).unwrap();
        make_fifo(&token_path);
        let p = token_path.clone();
        assert!(!without_hanging(move || {
            token_file_usable_with(&p, "my-id", true)
        }));
        let p = token_path.clone();
        assert_eq!(without_hanging(move || token_client_id_at(&p)), None);
        let p = token_path.clone();
        assert!(
            without_hanging(move || record_legacy_token_gate(&p, "my-id"))
                .is_err(),
            "FIFO token must surface as a gate-recording error"
        );
        let p = token_path.clone();
        assert!(
            without_hanging(move || {
                let mut api = TraktApi::new(
                    "my-id",
                    "csec",
                    "user1",
                    &p,
                    "http://x",
                    crate::SyncProxy::default(),
                )
                .unwrap()
                .with_custom_client_id(true);
                api.load_token()
            })
            .is_err()
        );
    }

    #[tokio::test]
    async fn refresh_aborts_without_request_when_file_deleted_or_rebound_after_load()
     {
        // Trakt P2-5: the token was loaded, then the file was
        // deleted / replaced by a token bound to a new Client ID /
        // replaced by an unusable different grant. Observing that
        // new state before the POST must not legitimize replaying
        // the loaded grant and overwriting/resurrecting the file:
        // abort with zero requests.
        for scenario in ["deleted", "new-id", "replaced"] {
            let server = MockServer::start().await;
            let rotated = valid_token("rotated_acc", "rotated_ref");
            Mock::given(method("POST"))
                .and(path("/oauth/token"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(serde_json::to_value(&rotated).unwrap()),
                )
                .expect(0)
                .mount(&server)
                .await;
            let dir = tempfile::tempdir().unwrap();
            let token_path = dir.path().join(TraktApi::TOKEN_FILE_NAME);
            let mut loaded = expired_token("shared_ref");
            loaded.client_id = "cid".into();
            std::fs::write(
                &token_path,
                serde_json::to_string_pretty(&loaded).unwrap(),
            )
            .unwrap();
            let mut api = api_at(&server, &token_path, "user1");
            assert!(api.load_token().unwrap());

            let after = match scenario {
                "deleted" => {
                    std::fs::remove_file(&token_path).unwrap();
                    None
                }
                "new-id" => {
                    let mut foreign = valid_token("foreign_acc", "foreign_ref");
                    foreign.client_id = "other-id".into();
                    let json = serde_json::to_string_pretty(&foreign).unwrap();
                    std::fs::write(&token_path, &json).unwrap();
                    Some(json)
                }
                _ => {
                    let json =
                        serde_json::to_string_pretty(&token_with("", "", 0, 0))
                            .unwrap();
                    std::fs::write(&token_path, &json).unwrap();
                    Some(json)
                }
            };

            let err = api.ensure_auth().await.unwrap_err();
            assert!(
                matches!(err, SyncError::InvalidRefreshToken),
                "scenario {scenario}: {err:?}"
            );
            assert!(api.token.is_none(), "scenario {scenario}");
            assert_eq!(
                std::fs::read_to_string(&token_path).ok(),
                after,
                "scenario {scenario}: file must be untouched"
            );
        }
    }

    #[tokio::test]
    async fn refresh_persist_never_overwrites_foreign_binding_token() {
        // Even a purely in-memory grant (nothing loaded from the
        // file) must not land its rotation on top of a token
        // bound to a different Client ID that was already on disk
        // before the POST.
        let server = MockServer::start().await;
        let rotated = valid_token("rotated_acc", "rotated_ref");
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::to_value(&rotated).unwrap()),
            )
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let token_path = dir.path().join(TraktApi::TOKEN_FILE_NAME);
        let mut foreign = valid_token("foreign_acc", "foreign_ref");
        foreign.client_id = "other-id".into();
        let foreign_json = serde_json::to_string_pretty(&foreign).unwrap();
        std::fs::write(&token_path, &foreign_json).unwrap();

        let mut api = api_at(&server, &token_path, "user1");
        api.token = Some(expired_token("shared_ref"));
        api.refresh_token().await.unwrap();
        assert_eq!(api.token.as_ref().unwrap().access_token, "rotated_acc");
        assert_eq!(
            std::fs::read_to_string(&token_path).unwrap(),
            foreign_json,
            "foreign-binding token must not be overwritten"
        );
    }

    #[tokio::test]
    async fn legacy_token_binds_only_on_successful_refresh() {
        // A valid legacy token's ensure_auth fast path proves
        // nothing about which custom app minted it: binding then
        // could irreversibly attach it to a just-switched wrong
        // ID. It stays unbound (zero requests) until a refresh
        // rotation succeeds under the minting app; the rotated
        // token carries the binding, and a later custom-to-custom
        // switch is detected at load with zero requests.
        let server = MockServer::start().await;
        let rotated = valid_token("rotated_acc", "rotated_ref");
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::to_value(&rotated).unwrap()),
            )
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let token_path = dir.path().join(TraktApi::TOKEN_FILE_NAME);
        let legacy = valid_token("legacy_acc", "legacy_ref");
        let legacy_json = serde_json::json!({
            "access_token": legacy.access_token,
            "token_type": legacy.token_type,
            "expires_in": legacy.expires_in,
            "refresh_token": legacy.refresh_token,
            "created_at": legacy.created_at,
        })
        .to_string();
        std::fs::write(&token_path, &legacy_json).unwrap();
        let custom_api = |client_id: &str| {
            TraktApi::new(
                client_id,
                "csec",
                "user1",
                &token_path,
                server.uri(),
                crate::SyncProxy::default(),
            )
            .unwrap()
            .with_custom_client_id(true)
        };
        // Fast path: usable, still unbound, file untouched.
        let mut api = custom_api("my-id");
        assert!(api.ensure_auth().await.unwrap());
        assert_eq!(token_client_id_at(&token_path), None);
        assert_eq!(std::fs::read_to_string(&token_path).unwrap(), legacy_json);
        // Expire it in place; the successful rotation binds.
        let mut expired = legacy.clone();
        expired.created_at = 0;
        expired.expires_in = 0;
        let expired_json = serde_json::json!({
            "access_token": expired.access_token,
            "token_type": expired.token_type,
            "expires_in": expired.expires_in,
            "refresh_token": expired.refresh_token,
            "created_at": expired.created_at,
        })
        .to_string();
        std::fs::write(&token_path, &expired_json).unwrap();
        let mut api = custom_api("my-id");
        assert!(api.ensure_auth().await.unwrap());
        assert_eq!(token_client_id_at(&token_path).as_deref(), Some("my-id"));
        // Custom-to-custom switch after binding: not authorized.
        let before = std::fs::read_to_string(&token_path).unwrap();
        let mut switched = custom_api("other-id");
        assert!(!switched.ensure_auth().await.unwrap());
        assert_eq!(std::fs::read_to_string(&token_path).unwrap(), before);
    }

    #[tokio::test]
    async fn legacy_fast_path_never_touches_changed_file() {
        // ensure_auth's fast path writes nothing: a legacy token
        // deleted or replaced after load stays deleted /
        // replaced, even though the in-memory access token is
        // still valid for this call.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        for scenario in ["deleted", "replaced"] {
            let dir = tempfile::tempdir().unwrap();
            let token_path = dir.path().join(TraktApi::TOKEN_FILE_NAME);
            let legacy = valid_token("legacy_acc", "legacy_ref");
            std::fs::write(
                &token_path,
                serde_json::to_string_pretty(&legacy).unwrap(),
            )
            .unwrap();
            let mut api = api_at(&server, &token_path, "user1");
            assert!(api.load_token().unwrap());
            let after = if scenario == "deleted" {
                std::fs::remove_file(&token_path).unwrap();
                None
            } else {
                let mut foreign = valid_token("foreign_acc", "foreign_ref");
                foreign.client_id = "other-id".into();
                let json = serde_json::to_string_pretty(&foreign).unwrap();
                std::fs::write(&token_path, &json).unwrap();
                Some(json)
            };
            assert!(api.ensure_auth().await.unwrap(), "scenario {scenario}");
            assert_eq!(
                std::fs::read_to_string(&token_path).ok(),
                after,
                "scenario {scenario}: fast path must not touch the file"
            );
        }
    }

    #[tokio::test]
    async fn token_file_lock_acquire_times_out_without_blocking_worker() {
        let dir = tempfile::tempdir().unwrap();
        let token_path = dir.path().join(TraktApi::TOKEN_FILE_NAME);
        let holder = TokenFileLock::acquire(&token_path).await.unwrap();

        // Contended acquisition polls asynchronously: on this
        // current-thread runtime a blocking flock would park the
        // only worker, so the sleep below could not progress
        // until the acquisition gave up.
        let contended_path = token_path.clone();
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let outcome = TokenFileLock::acquire_with_timeout(
                &contended_path,
                Duration::from_millis(400),
                Duration::from_millis(10),
            )
            .await;
            let _ = tx.send(outcome);
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            rx.try_recv().is_err(),
            "acquisition must still be waiting while the worker runs"
        );
        let (second, timed_out) = rx.await.unwrap();
        assert!(second.is_none());
        assert!(timed_out);

        drop(holder);
        let (third, timed_out) = TokenFileLock::acquire_with_timeout(
            &token_path,
            Duration::from_secs(5),
            Duration::from_millis(10),
        )
        .await;
        assert!(third.is_some());
        assert!(!timed_out);
    }

    #[tokio::test]
    async fn refresh_post_does_not_hold_token_file_lock() {
        // The cross-process flock covers only short file sections:
        // while the refresh POST is in flight another process must
        // be able to take it (previously it was held across the
        // POST, parking waiters for up to the client timeout).
        let server = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let token_path = dir.path().join(TraktApi::TOKEN_FILE_NAME);
        let flock_free =
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flock_free_clone = flock_free.clone();
        let lock_path = {
            let mut os = token_path.as_os_str().to_os_string();
            os.push(".lock");
            PathBuf::from(os)
        };
        let rotated = valid_token("rotated_acc", "rotated_ref");
        let rotated_json = serde_json::to_value(&rotated).unwrap();
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(move |_req: &wiremock::Request| {
                let free = std::fs::OpenOptions::new()
                    .create(true)
                    .truncate(false)
                    .read(true)
                    .write(true)
                    .open(&lock_path)
                    .is_ok_and(|f| f.try_lock().is_ok());
                flock_free_clone
                    .store(free, std::sync::atomic::Ordering::SeqCst);
                ResponseTemplate::new(200).set_body_json(rotated_json.clone())
            })
            .expect(1)
            .mount(&server)
            .await;

        let mut api = api_at(&server, &token_path, "user1");
        api.token = Some(expired_token("shared_ref"));
        api.refresh_token().await.unwrap();
        assert!(
            flock_free.load(std::sync::atomic::Ordering::SeqCst),
            "token file lock must be released during the refresh POST"
        );
        assert_eq!(api.token.as_ref().unwrap().access_token, "rotated_acc");
    }

    #[tokio::test]
    async fn refresh_adopts_cross_process_winner_after_invalid_grant() {
        // Another process rotates the same grant while our POST is
        // in flight: Trakt rejects our replayed grant, but the
        // winner's token is already on disk — adopt it instead of
        // surfacing a re-auth error.
        let server = MockServer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let token_path = dir.path().join(TraktApi::TOKEN_FILE_NAME);
        let mut winner = valid_token("winner_acc", "winner_ref");
        winner.client_id = "cid".into();
        let winner_json = serde_json::to_string_pretty(&winner).unwrap();
        let write_path = token_path.clone();
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(move |_req: &wiremock::Request| {
                std::fs::write(&write_path, &winner_json).unwrap();
                ResponseTemplate::new(400).set_body_json(
                    serde_json::json!({ "error": "invalid_grant" }),
                )
            })
            .expect(1)
            .mount(&server)
            .await;

        let mut api = api_at(&server, &token_path, "user1");
        api.token = Some(expired_token("shared_ref"));
        api.refresh_token().await.unwrap();
        assert_eq!(api.token.as_ref().unwrap().access_token, "winner_acc");
        let on_disk: TraktToken = serde_json::from_str(
            &std::fs::read_to_string(&token_path).unwrap(),
        )
        .unwrap();
        assert_eq!(on_disk.refresh_token, "winner_ref");
    }

    #[tokio::test]
    async fn refresh_persist_never_overwrites_concurrent_token() {
        // Our POST succeeds, but the file changed underneath it
        // (winner rotation / account switch): the persist recheck
        // must not overwrite the file token. Non-snapshot clients
        // adopt it; snapshot clients adopt only a verified
        // same-account token and otherwise keep their own
        // rotation in memory.
        for snapshot in [false, true] {
            let server = MockServer::start().await;
            let dir = tempfile::tempdir().unwrap();
            let token_path = dir.path().join(TraktApi::TOKEN_FILE_NAME);
            let mut winner = valid_token("winner_acc", "winner_ref");
            winner.client_id = "cid".into();
            let winner_json = serde_json::to_string_pretty(&winner).unwrap();
            let write_path = token_path.clone();
            let rotated = valid_token("rotated_acc", "rotated_ref");
            let rotated_json = serde_json::to_value(&rotated).unwrap();
            Mock::given(method("POST"))
                .and(path("/oauth/token"))
                .respond_with(move |_req: &wiremock::Request| {
                    std::fs::write(&write_path, &winner_json).unwrap();
                    ResponseTemplate::new(200)
                        .set_body_json(rotated_json.clone())
                })
                .expect(1)
                .mount(&server)
                .await;
            if snapshot {
                // Winner belongs to a different account.
                Mock::given(method("GET"))
                    .and(path("/users/settings"))
                    .respond_with(ResponseTemplate::new(200).set_body_json(
                        serde_json::json!({
                            "user": { "username": "someone-else" }
                        }),
                    ))
                    .expect(1)
                    .mount(&server)
                    .await;
            }

            let expired = expired_token("shared_ref");
            let content = serde_json::to_string_pretty(&expired).unwrap();
            std::fs::write(&token_path, &content).unwrap();
            let mut api = api_at(&server, &token_path, "user1");
            if snapshot {
                api.set_snapshot_token(Some(expired), Some(content));
            } else {
                api.token = Some(expired);
            }
            api.refresh_token().await.unwrap();
            let on_disk: TraktToken = serde_json::from_str(
                &std::fs::read_to_string(&token_path).unwrap(),
            )
            .unwrap();
            assert_eq!(
                on_disk.refresh_token, "winner_ref",
                "concurrent file token must not be overwritten                  (snapshot={snapshot})"
            );
            let expected = if snapshot {
                "rotated_acc"
            } else {
                "winner_acc"
            };
            assert_eq!(api.token.as_ref().unwrap().access_token, expected);
        }
    }

    #[tokio::test]
    async fn refresh_token_skips_when_disk_already_refreshed() {
        let server = MockServer::start().await;
        // No /oauth/token mock is mounted: any refresh attempt would fail.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(TraktApi::TOKEN_FILE_NAME);
        let mut writer = TraktApi::new(
            "cid",
            "csec",
            "user1",
            &path,
            server.uri(),
            crate::SyncProxy::default(),
        )
        .unwrap();
        let mut fresh = test_token();
        fresh.access_token = "fresh_acc".into();
        fresh.refresh_token = "fresh_ref".into();
        writer.write_token_locked(&fresh).unwrap();

        let mut api = TraktApi::new(
            "cid",
            "csec",
            "user1",
            &path,
            server.uri(),
            crate::SyncProxy::default(),
        )
        .unwrap();
        let mut stale = test_token();
        stale.access_token = "old_acc".into();
        stale.refresh_token = "old_ref".into();
        stale.expires_in = 0;
        stale.created_at = 0;
        api.token = Some(stale);

        api.refresh_token().await.unwrap();
        let tok = api.token.as_ref().unwrap();
        assert_eq!(tok.access_token, "fresh_acc");
        assert_eq!(tok.refresh_token, "fresh_ref");
    }

    #[tokio::test]
    async fn concurrent_ensure_auth_refreshes_once_and_shares_new_token() {
        let server = MockServer::start().await;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let expired = TraktToken {
            access_token: "old_acc".into(),
            token_type: "Bearer".into(),
            expires_in: 0,
            refresh_token: "old_ref".into(),
            created_at: 0,
            redirect_uri: String::new(),
            client_id: String::new(),
        };
        let fresh = TraktToken {
            access_token: "fresh_acc".into(),
            token_type: "Bearer".into(),
            expires_in: 86_400,
            refresh_token: "fresh_ref".into(),
            created_at: now,
            redirect_uri: String::new(),
            client_id: String::new(),
        };
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::to_value(&fresh).unwrap()),
            )
            .expect(1)
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(TraktApi::TOKEN_FILE_NAME);
        let mut api1 = TraktApi::new(
            "cid",
            "csec",
            "user1",
            &path,
            server.uri(),
            crate::SyncProxy::default(),
        )
        .unwrap()
        .with_custom_client_id(true);
        api1.write_token_locked(&expired).unwrap();
        let mut api2 = TraktApi::new(
            "cid",
            "csec",
            "user1",
            &path,
            server.uri(),
            crate::SyncProxy::default(),
        )
        .unwrap()
        .with_custom_client_id(true);
        // Simulate a stale token already loaded before api1 refreshed.
        api2.token = Some(expired);

        let (r1, r2) = tokio::join!(api1.ensure_auth(), api2.ensure_auth());
        assert!(r1.unwrap());
        assert!(r2.unwrap());
        assert_eq!(api1.token.as_ref().unwrap().access_token, "fresh_acc");
        assert_eq!(api2.token.as_ref().unwrap().access_token, "fresh_acc");
        assert_eq!(api2.token.as_ref().unwrap().refresh_token, "fresh_ref");
    }

    // ── authorize_url ─────────────────────────────────────────────────────────

    #[tokio::test]
    async fn authorize_url_encodes_redirect() {
        let server = MockServer::start().await;
        let api = make_api(&server).await;
        let url = api.authorize_url("http://localhost:58000/trakt_auth");
        assert!(url.starts_with("https://auth.trakt.tv/oauth/authorize?"));
        assert!(url.contains("response_type=code"));
        assert!(url.contains("client_id=cid"));
        // The redirect URI's reserved characters must be percent-encoded.
        assert!(url.contains(
            "redirect_uri=http%3A%2F%2Flocalhost%3A58000%2Ftrakt_auth"
        ));
    }

    #[test]
    fn pkce_s256_matches_rfc7636_appendix_b_vector() {
        // RFC 7636 Appendix B standard test vector.
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let expected = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
        assert_eq!(pkce_s256_challenge(verifier), expected);
    }

    #[test]
    fn generate_pkce_pair_properties_and_url() {
        let a = generate_pkce_pair().unwrap();
        let b = generate_pkce_pair().unwrap();
        assert_eq!(a.code_verifier.len(), 43);
        assert_eq!(a.state.len(), 32);
        assert_eq!(a.code_challenge, pkce_s256_challenge(&a.code_verifier));
        assert_ne!(a.code_verifier, b.code_verifier);
        assert_ne!(a.state, b.state);
        assert!(
            a.code_verifier
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        );

        let dbg = format!("{a:?}");
        assert!(!dbg.contains(&a.code_verifier));
        assert!(!dbg.contains(&a.code_challenge));
        assert!(!dbg.contains(&a.state));

        let url = trakt_pkce_authorize_url(
            "cid",
            "http://localhost:58000/trakt_auth",
            &a.state,
            &a.code_challenge,
        );
        assert!(url.starts_with("https://auth.trakt.tv/oauth/authorize?"));
        assert!(url.contains("response_type=code"));
        assert!(url.contains("client_id=cid"));
        assert!(url.contains(
            "redirect_uri=http%3A%2F%2Flocalhost%3A58000%2Ftrakt_auth"
        ));
        assert!(url.contains(&format!("state={}", a.state)));
        assert!(url.contains(&format!("code_challenge={}", a.code_challenge)));
        assert!(url.contains("code_challenge_method=S256"));
    }

    #[tokio::test]
    async fn oauth_and_data_requests_use_separate_hosts() {
        let dir = tempfile::tempdir().unwrap();
        let token_path = dir.path().join("trakt_token.json");
        let prod = TraktApi::new(
            "cid",
            "",
            "user1",
            &token_path,
            TraktApi::DEFAULT_BASE_URL,
            crate::SyncProxy::default(),
        )
        .unwrap();
        assert_eq!(prod.base_url, "https://api.trakt.tv");
        assert_eq!(prod.auth_base_url, "https://auth.trakt.tv");

        let api_server = MockServer::start().await;
        let auth_server = MockServer::start().await;

        let tok = test_token();
        Mock::given(method("POST"))
            .and(path("/oauth/device/code"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "device_code":      "dcode",
                    "user_code":        "ABCD-1234",
                    "verification_url": "https://auth.trakt.tv/activate",
                    "expires_in":       600,
                    "interval":         5,
                }),
            ))
            .expect(1)
            .mount(&auth_server)
            .await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::to_value(&tok).unwrap()),
            )
            .expect(2)
            .mount(&auth_server)
            .await;
        Mock::given(method("POST"))
            .and(path("/sync/history"))
            .respond_with(
                ResponseTemplate::new(201)
                    .set_body_json(serde_json::json!({"added": {"movies": 1}})),
            )
            .expect(1)
            .mount(&api_server)
            .await;

        let mut api = TraktApi::new(
            "cid",
            "",
            "user1",
            &token_path,
            api_server.uri(),
            crate::SyncProxy::default(),
        )
        .unwrap()
        .with_auth_base_url(auth_server.uri());

        let _ = api.request_device_code().await.unwrap();
        let _ = api
            .exchange_code_with_pkce(
                "code123",
                "http://localhost:58000/trakt_auth",
                "verifier123",
            )
            .await
            .unwrap();
        api.refresh_token().await.unwrap();
        let _ = api
            .add_to_history(&[TraktHistoryItem {
                kind: TraktItemKind::Movie,
                ids: TraktIds {
                    tmdb: Some(1),
                    ..Default::default()
                },
                watched_at: None,
                episode: None,
            }])
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn exchange_code_with_pkce_omits_empty_client_secret() {
        let server = MockServer::start().await;
        let tok = test_token();
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .and(wiremock::matchers::body_json(serde_json::json!({
                "code": "auth_code_1",
                "client_id": "cid",
                "redirect_uri": "http://localhost:58000/trakt_auth",
                "grant_type": "authorization_code",
                "code_verifier": "verifier_abc",
            })))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::to_value(&tok).unwrap()),
            )
            .expect(1)
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let token_path = dir.path().join("trakt_token.json");
        let mut api = TraktApi::new(
            "cid",
            "   ",
            "user1",
            &token_path,
            server.uri(),
            crate::SyncProxy::default(),
        )
        .unwrap();
        let got = api
            .exchange_code_with_pkce(
                "auth_code_1",
                "http://localhost:58000/trakt_auth",
                "verifier_abc",
            )
            .await
            .unwrap();
        assert_eq!(got.access_token, tok.access_token);
        // The exact authorization redirect_uri is persisted with
        // the token for the refresh grant.
        assert_eq!(got.redirect_uri, "http://localhost:58000/trakt_auth");
        let saved = std::fs::read_to_string(&token_path).unwrap();
        assert!(
            saved.contains("http://localhost:58000/trakt_auth"),
            "saved token file must carry redirect_uri: {saved}"
        );
    }

    #[tokio::test]
    async fn refresh_token_omits_secret_when_empty_and_keeps_legacy_fields_when_present()
     {
        let server = MockServer::start().await;
        let new_tok = TraktToken {
            access_token: "new_acc".into(),
            token_type: "Bearer".into(),
            expires_in: 86_400,
            refresh_token: "new_ref".into(),
            created_at: 1_000_000,
            redirect_uri: String::new(),
            client_id: String::new(),
        };

        // 1. Secret-less (PKCE public client) refresh omits
        // client_secret but must send the exact redirect_uri
        // stored at authorization time (custom port here, so a
        // reconstructed default would not match).
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .and(wiremock::matchers::body_json(serde_json::json!({
                "refresh_token": "ref456",
                "client_id": "cid",
                "redirect_uri": "http://localhost:58123/trakt_auth",
                "grant_type": "refresh_token",
            })))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::to_value(&new_tok).unwrap()),
            )
            .expect(1)
            .mount(&server)
            .await;

        let dir1 = tempfile::tempdir().unwrap();
        let path1 = dir1.path().join("trakt_token.json");
        let mut pkce_api = TraktApi::new(
            "cid",
            "",
            "user1",
            &path1,
            server.uri(),
            crate::SyncProxy::default(),
        )
        .unwrap()
        .with_custom_client_id(true);
        let mut stored = test_token();
        stored.redirect_uri = "http://localhost:58123/trakt_auth".into();
        pkce_api.token = Some(stored);
        pkce_api.refresh_token().await.unwrap();
        assert_eq!(pkce_api.token.as_ref().unwrap().access_token, "new_acc");
        // Stored redirect_uri survives refresh-token rotation.
        assert_eq!(
            pkce_api.token.as_ref().unwrap().redirect_uri,
            "http://localhost:58123/trakt_auth"
        );

        // 2. Legacy confidential client refresh includes client_secret and oob redirect_uri.
        let legacy_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .and(wiremock::matchers::body_json(serde_json::json!({
                "refresh_token": "ref456",
                "client_id": "cid",
                "client_secret": "csec",
                "redirect_uri": "urn:ietf:wg:oauth:2.0:oob",
                "grant_type": "refresh_token",
            })))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::to_value(&new_tok).unwrap()),
            )
            .expect(1)
            .mount(&legacy_server)
            .await;

        let mut legacy_api = make_api(&legacy_server).await;
        legacy_api.token = Some(test_token());
        legacy_api.refresh_token().await.unwrap();
        assert_eq!(legacy_api.token.as_ref().unwrap().access_token, "new_acc");
    }

    #[tokio::test]
    async fn pkce_refresh_falls_back_to_configured_redirect_uri() {
        // Token without a stored redirect_uri (device flow or a
        // token file predating the field): refresh sends the
        // configured redirect URI instead of omitting it.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .and(wiremock::matchers::body_json(serde_json::json!({
                "refresh_token": "ref456",
                "client_id": "cid",
                "redirect_uri": "http://localhost:59999/trakt_auth",
                "grant_type": "refresh_token",
            })))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::to_value(test_token()).unwrap()),
            )
            .expect(1)
            .mount(&server)
            .await;
        let tmp = NamedTempFile::new().unwrap();
        let mut api = TraktApi::new(
            "cid",
            "",
            "user1",
            tmp.path(),
            server.uri(),
            crate::SyncProxy::default(),
        )
        .unwrap()
        .with_custom_client_id(true)
        .with_redirect_uri("http://localhost:59999/trakt_auth");
        api.token = Some(test_token());
        api.refresh_token().await.unwrap();
    }

    #[test]
    fn old_token_file_without_redirect_uri_loads() {
        // Legacy pre-binding file under the user's custom app.
        // Pre-field token files must still parse (serde default).
        let tmp = NamedTempFile::new().unwrap();
        std::fs::write(
            tmp.path(),
            r#"{"access_token":"a","token_type":"Bearer","expires_in":86400,"refresh_token":"r","created_at":1000000}"#,
        )
        .unwrap();
        let mut api = TraktApi::new(
            "c",
            "",
            "u",
            tmp.path(),
            "http://x",
            crate::SyncProxy::default(),
        )
        .unwrap()
        .with_custom_client_id(true);
        assert!(api.load_token().unwrap());
        assert_eq!(api.token.as_ref().unwrap().redirect_uri, "");
    }

    #[test]
    fn device_poll_interval_slow_down_is_persistent() {
        let plenty = Duration::from_secs(3600);
        // Server interval is a minimum: never shortened.
        let mut interval = DevicePollInterval::new(120);
        assert_eq!(interval.pending_sleep(plenty, 0), Duration::from_secs(120));
        // slow_down adds 5s and the increase persists.
        assert_eq!(
            interval.slow_down_sleep(plenty, 0),
            Duration::from_secs(125)
        );
        assert_eq!(interval.pending_sleep(plenty, 0), Duration::from_secs(125));
        assert_eq!(
            interval.slow_down_sleep(plenty, 0),
            Duration::from_secs(130)
        );
        assert_eq!(interval.pending_sleep(plenty, 0), Duration::from_secs(130));
        // interval=0 floors at 1s instead of busy-polling.
        assert_eq!(
            DevicePollInterval::new(0).pending_sleep(plenty, 0),
            Duration::from_secs(1)
        );
        // Progressive backoff raises the floor for a small base
        // interval as authorization drags on, and a slow_down adds
        // 5s over the raised floor instead of being absorbed by it.
        let mut small = DevicePollInterval::new(5);
        assert_eq!(small.pending_sleep(plenty, 0), Duration::from_secs(5));
        assert_eq!(small.pending_sleep(plenty, 60), Duration::from_secs(10));
        assert_eq!(small.pending_sleep(plenty, 180), Duration::from_secs(15));
        assert_eq!(small.slow_down_sleep(plenty, 180), Duration::from_secs(20));
        assert_eq!(small.pending_sleep(plenty, 180), Duration::from_secs(20));
        // A malformed huge interval is capped at the time left
        // until the deadline, on both sleep paths, without
        // overflowing the +5s slow_down increase.
        let mut huge = DevicePollInterval::new(u64::MAX);
        assert_eq!(
            huge.pending_sleep(Duration::from_secs(7), 0),
            Duration::from_secs(7)
        );
        assert_eq!(
            huge.slow_down_sleep(Duration::from_secs(7), 0),
            Duration::from_secs(7)
        );
        assert_eq!(huge.pending_sleep(Duration::ZERO, 0), Duration::ZERO);
    }

    #[tokio::test]
    async fn poll_device_token_huge_interval_expires_at_deadline() {
        // Malformed interval=u64::MAX with a 1s expiry: the
        // pending sleep must cap at the deadline and time out
        // after ~1s with exactly one poll — no hang, no panic,
        // and no early second poll.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/device/token"))
            .respond_with(ResponseTemplate::new(400).set_body_json(
                serde_json::json!({"error": "authorization_pending"}),
            ))
            .expect(1)
            .mount(&server)
            .await;
        let mut api = make_api(&server).await;
        let started = std::time::Instant::now();
        let err = api
            .poll_device_token("dcode", u64::MAX, 1)
            .await
            .unwrap_err();
        assert!(matches!(err, SyncError::DeviceFlowTimeout));
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "huge interval must expire at the deadline, took {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn poll_device_token_slow_down_delays_next_poll() {
        // First poll: 400 slow_down. The next poll must wait
        // interval+5s (1+5=6s), not the original interval.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/device/token"))
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_json(serde_json::json!({"error": "slow_down"})),
            )
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/oauth/device/token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::to_value(test_token()).unwrap()),
            )
            .expect(1)
            .mount(&server)
            .await;
        let tmp = NamedTempFile::new().unwrap();
        let mut api = TraktApi::new(
            "cid",
            "",
            "user1",
            tmp.path(),
            server.uri(),
            crate::SyncProxy::default(),
        )
        .unwrap();
        let started = std::time::Instant::now();
        let got = api.poll_device_token("dcode", 1, 600).await.unwrap();
        assert_eq!(got.access_token, "acc123");
        assert!(
            started.elapsed() >= Duration::from_secs(6),
            "slow_down must delay next poll by interval+5s, took {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn secret_less_refresh_succeeds_without_user_name()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let server = MockServer::start().await;
        let new_tok = TraktToken {
            access_token: "builtin_acc".into(),
            token_type: "Bearer".into(),
            expires_in: 86_400,
            refresh_token: "builtin_ref".into(),
            created_at: 1_000_000,
            redirect_uri: String::new(),
            client_id: String::new(),
        };
        // The device-code (secret-less, username-less) client refreshes
        // without a user name; PPlayer's custom-app priority keeps the
        // configured redirect_uri fallback on the grant (the built-in
        // Client ID is empty in this build).
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .and(wiremock::matchers::body_json(serde_json::json!({
                "refresh_token": "ref456",
                "client_id": "cid",
                "redirect_uri": "http://localhost:58000/trakt_auth",
                "grant_type": "refresh_token",
            })))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::to_value(&new_tok)?),
            )
            .expect(1)
            .mount(&server)
            .await;

        let dir = tempfile::tempdir()?;
        let token_path = dir.path().join("trakt_token.json");
        let mut api = TraktApi::new(
            "cid",
            "",
            "",
            &token_path,
            server.uri(),
            crate::SyncProxy::default(),
        )?
        .with_custom_client_id(true);
        api.token = Some(test_token());
        api.refresh_token().await?;
        assert_eq!(
            api.token.as_ref().map(|t| t.access_token.as_str()),
            Some("builtin_acc")
        );
        Ok(())
    }

    #[tokio::test]
    async fn poll_device_token_omits_client_secret_when_empty() {
        let server = MockServer::start().await;
        let tok = test_token();
        Mock::given(method("POST"))
            .and(path("/oauth/device/token"))
            .and(wiremock::matchers::body_json(serde_json::json!({
                "code": "dcode",
                "client_id": "cid",
            })))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::to_value(&tok).unwrap()),
            )
            .expect(1)
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let token_path = dir.path().join("trakt_token.json");
        let mut api = TraktApi::new(
            "cid",
            "",
            "user1",
            &token_path,
            server.uri(),
            crate::SyncProxy::default(),
        )
        .unwrap();
        let got = api.poll_device_token("dcode", 0, 600).await.unwrap();
        assert_eq!(got.access_token, tok.access_token);
        let persisted =
            std::fs::read_to_string(&token_path).unwrap_or_default();
        assert!(
            persisted.is_empty(),
            "poll_device_token must defer persistence to the caller: {persisted}"
        );
    }

    #[tokio::test]
    async fn poll_device_token_fails_fast_on_terminal_400_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/device/token"))
            .respond_with(ResponseTemplate::new(400).set_body_json(
                serde_json::json!({
                    "error": "invalid_client",
                    "error_description": "Client authentication failed",
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        let tmp = NamedTempFile::new().unwrap();
        let mut api = TraktApi::new(
            "cid",
            "",
            "user1",
            tmp.path(),
            server.uri(),
            crate::SyncProxy::default(),
        )
        .unwrap();
        let err = api.poll_device_token("dcode", 0, 600).await.unwrap_err();
        assert!(matches!(err, SyncError::Api { status: 400, .. }));
    }

    #[test]
    fn percent_encode_preserves_unreserved() {
        assert_eq!(percent_encode("aZ09-_.~"), "aZ09-_.~");
        assert_eq!(percent_encode("a b/c"), "a%20b%2Fc");
    }

    // ── request_device_code ───────────────────────────────────────────────────

    #[tokio::test]
    async fn request_device_code_parses_response() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/device/code"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "device_code":      "dcode",
                    "user_code":        "ABCD-1234",
                    "verification_url": "https://trakt.tv/activate",
                    "expires_in":       600,
                    "interval":         5,
                }),
            ))
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let resp = api.request_device_code().await.unwrap();
        assert_eq!(resp.device_code, "dcode");
        assert_eq!(resp.user_code, "ABCD-1234");
        assert_eq!(resp.expires_in, 600);
        assert_eq!(resp.interval, 5);
    }

    #[tokio::test]
    async fn requests_use_unified_user_agent() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/device/code"))
            .and(wiremock::matchers::header(
                "user-agent",
                etlp_core::UA_KISEKI,
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "device_code":      "d",
                    "user_code":        "U",
                    "verification_url": "https://trakt.tv/activate",
                    "expires_in":       600,
                    "interval":         5,
                }),
            ))
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        // The mock only matches when the request carried `User-Agent: etlp`,
        // so a non-error result proves the unified agent was sent.
        assert!(api.request_device_code().await.is_ok());
    }

    #[tokio::test]
    async fn request_device_code_propagates_api_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/device/code"))
            .respond_with(
                ResponseTemplate::new(403).set_body_string("Forbidden"),
            )
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let err = api.request_device_code().await.unwrap_err();
        assert!(matches!(err, SyncError::Api { status: 403, .. }));
    }

    #[test]
    fn device_poll_sleep_secs_applies_progressive_backoff() {
        // Zero interval keeps mock tests instantaneous regardless of elapsed.
        assert_eq!(super::device_poll_sleep_secs(0, 0), 0);
        assert_eq!(super::device_poll_sleep_secs(0, 120), 0);
        assert_eq!(super::device_poll_sleep_secs(0, 300), 0);

        // base=5 backs off at 60s and 180s.
        assert_eq!(super::device_poll_sleep_secs(5, 0), 5);
        assert_eq!(super::device_poll_sleep_secs(5, 59), 5);
        assert_eq!(super::device_poll_sleep_secs(5, 60), 10);
        assert_eq!(super::device_poll_sleep_secs(5, 179), 10);
        assert_eq!(super::device_poll_sleep_secs(5, 180), 15);
        assert_eq!(super::device_poll_sleep_secs(5, 600), 15);

        // Server interval > backoff threshold is never shortened.
        assert_eq!(super::device_poll_sleep_secs(20, 0), 20);
        assert_eq!(super::device_poll_sleep_secs(20, 60), 20);
        assert_eq!(super::device_poll_sleep_secs(20, 180), 20);
    }

    // ── poll_device_token ─────────────────────────────────────────────────────

    #[tokio::test]
    async fn poll_device_token_succeeds_on_first_200() {
        let server = MockServer::start().await;
        let tok = test_token();
        Mock::given(method("POST"))
            .and(path("/oauth/device/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "access_token":  tok.access_token,
                    "token_type":    tok.token_type,
                    "expires_in":    tok.expires_in,
                    "refresh_token": tok.refresh_token,
                    "created_at":    tok.created_at,
                }),
            ))
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        let result = api.poll_device_token("dcode", 0, 600).await.unwrap();
        assert_eq!(result.access_token, "acc123");
    }

    #[tokio::test]
    async fn poll_device_token_times_out() {
        let server = MockServer::start().await;
        // Never respond with success.
        Mock::given(method("POST"))
            .and(path("/oauth/device/token"))
            .respond_with(ResponseTemplate::new(400).set_body_json(
                serde_json::json!({"error": "authorization_pending"}),
            ))
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        // expires_in=0 so the deadline is already past on first check.
        let err = api.poll_device_token("dcode", 0, 0).await.unwrap_err();
        assert!(matches!(err, SyncError::DeviceFlowTimeout));
    }

    // ── refresh_token ─────────────────────────────────────────────────────────

    #[tokio::test]
    async fn refresh_token_updates_stored_token() {
        let server = MockServer::start().await;
        let new_tok = TraktToken {
            access_token: "new_acc".into(),
            token_type: "Bearer".into(),
            expires_in: 7_776_000,
            refresh_token: "new_ref".into(),
            created_at: 1_000_000,
            redirect_uri: String::new(),
            client_id: String::new(),
        };
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::to_value(&new_tok).unwrap()),
            )
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        api.refresh_token().await.unwrap();
        assert_eq!(api.token.as_ref().unwrap().access_token, "new_acc");
    }

    #[tokio::test]
    async fn refresh_token_fails_without_token() {
        let server = MockServer::start().await;
        let mut api = make_api(&server).await;
        let err = api.refresh_token().await.unwrap_err();
        assert!(matches!(err, SyncError::InvalidRefreshToken));
    }

    #[tokio::test]
    async fn ensure_auth_propagates_refresh_failure() {
        let server = MockServer::start().await;
        // Trakt's real rejected/expired refresh-token response.
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(ResponseTemplate::new(400).set_body_json(
                serde_json::json!({
                    "error": "invalid_grant",
                    "error_description": "The provided authorization grant is invalid."
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        let mut expired = test_token();
        expired.expires_in = 0;
        expired.created_at = 0;
        api.token = Some(expired);

        let err = api.ensure_auth().await.unwrap_err();
        assert!(matches!(err, SyncError::InvalidRefreshToken));
    }

    #[tokio::test]
    async fn ensure_auth_blank_access_cold_load_falls_into_refresh() {
        // v14: a hand-edited / half-corrupt token file with a
        // blank (whitespace) access token but future expiry must
        // not take the fast path; it refreshes and self-heals.
        let server = MockServer::start().await;
        let new_tok = TraktToken {
            access_token: "new_acc".into(),
            token_type: "Bearer".into(),
            expires_in: 7_776_000,
            refresh_token: "new_ref".into(),
            created_at: 1_000_000,
            redirect_uri: String::new(),
            client_id: String::new(),
        };
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::to_value(&new_tok).unwrap()),
            )
            .expect(1)
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        let mut blank = test_token();
        blank.access_token = "  ".into();
        assert!(blank.is_valid());
        assert!(!blank.is_usable());
        api.write_token_locked(&blank).unwrap();
        api.token = None;

        assert!(api.ensure_auth().await.unwrap());
        assert_eq!(api.token.as_ref().unwrap().access_token, "new_acc");
    }

    #[tokio::test]
    async fn ensure_auth_valid_access_blank_refresh_stays_fast_path() {
        // Follow-up on 0550075: a held valid access token must
        // not be discarded for a blank refresh half — refreshing
        // with an empty grant earns invalid_grant / Device Flow
        // while the access token still works until expiry.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(ResponseTemplate::new(400))
            .expect(0)
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        let mut tok = test_token();
        tok.refresh_token = "  ".into();
        assert!(tok.is_valid());
        assert!(!tok.is_usable());
        api.write_token_locked(&tok).unwrap();
        api.token = None;

        assert!(api.ensure_auth().await.unwrap());
        assert_eq!(
            api.token.as_ref().unwrap().access_token,
            test_token().access_token
        );
    }

    #[tokio::test]
    async fn load_token_trims_padded_token_fields() {
        // Follow-up on 0550075: whitespace-padded halves are
        // normalized at load so the Authorization header never
        // carries the padding verbatim.
        let server = MockServer::start().await;
        let mut api = make_api(&server).await;
        let mut padded = test_token();
        padded.access_token = format!("  {}  ", padded.access_token);
        padded.refresh_token = format!("\t{}\n", padded.refresh_token);
        api.write_token_locked(&padded).unwrap();
        api.token = None;

        assert!(api.load_token().unwrap());
        let loaded = api.token.as_ref().unwrap();
        assert_eq!(loaded.access_token, test_token().access_token);
        assert_eq!(loaded.refresh_token, test_token().refresh_token);
    }

    // ── add_to_history ────────────────────────────────────────────────────────

    #[tokio::test]
    async fn add_to_history_posts_correct_payload() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/sync/history"))
            .respond_with(ResponseTemplate::new(201).set_body_json(
                serde_json::json!({
                    "added":     { "movies": 1, "episodes": 0 },
                    "not_found": { "movies": [], "episodes": [] },
                }),
            ))
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let items = vec![TraktHistoryItem {
            kind: TraktItemKind::Movie,
            ids: TraktIds {
                imdb: Some("tt1234567".into()),
                ..Default::default()
            },
            episode: None,
            watched_at: None,
        }];
        let resp = api.add_to_history(&items).await.unwrap();
        let added_movies = resp
            .get("added")
            .and_then(|a| a.get("movies"))
            .and_then(|m| m.as_u64());
        assert_eq!(added_movies, Some(1));
    }

    // ── scrobble ──────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn scrobble_stop_posts_progress_to_stop_endpoint() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/scrobble/stop"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "progress": 100.0,
                "episode": { "ids": { "tvdb": 42 } },
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(
                serde_json::json!({ "action": "scrobble", "progress": 100.0 }),
            ))
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let item = TraktHistoryItem {
            kind: TraktItemKind::Episode,
            ids: TraktIds {
                tvdb: Some(42),
                ..Default::default()
            },
            episode: None,
            watched_at: None,
        };
        let resp = api
            .scrobble(ScrobbleAction::Stop, &item, 100.0)
            .await
            .unwrap();
        assert_eq!(
            resp.get("action").and_then(|a| a.as_str()),
            Some("scrobble")
        );
    }

    #[tokio::test]
    async fn scrobble_pause_uses_pause_endpoint() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/scrobble/pause"))
            .respond_with(ResponseTemplate::new(201).set_body_json(
                serde_json::json!({ "action": "pause", "progress": 45.0 }),
            ))
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let item = TraktHistoryItem {
            kind: TraktItemKind::Episode,
            ids: TraktIds {
                tvdb: Some(7),
                ..Default::default()
            },
            episode: None,
            watched_at: None,
        };
        let resp = api
            .scrobble(ScrobbleAction::Pause, &item, 45.0)
            .await
            .unwrap();
        assert_eq!(resp.get("action").and_then(|a| a.as_str()), Some("pause"));
    }

    #[tokio::test]
    async fn scrobble_conflict_is_treated_as_noop() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/scrobble/stop"))
            .respond_with(ResponseTemplate::new(409))
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let item = TraktHistoryItem {
            kind: TraktItemKind::Movie,
            ids: TraktIds {
                imdb: Some("tt1".into()),
                ..Default::default()
            },
            episode: None,
            watched_at: None,
        };
        // A 409 (scrobble already in flight) must resolve to Ok, not an error.
        let resp = api
            .scrobble(ScrobbleAction::Stop, &item, 100.0)
            .await
            .unwrap();
        assert_eq!(
            resp.get("ignored").and_then(|v| v.as_str()),
            Some("conflict")
        );
    }

    #[tokio::test]
    async fn scrobble_episode_with_season_uses_show_format() {
        let server = MockServer::start().await;
        // An episode located by season/number must be sent as show + episode,
        // which is the match Trakt resolves reliably (no 404).
        Mock::given(method("POST"))
            .and(path("/scrobble/pause"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "progress": 35.0,
                "show": { "ids": { "tvdb": 121 } },
                "episode": { "season": 2, "number": 5 },
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(
                serde_json::json!({ "action": "pause", "progress": 35.0 }),
            ))
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let item = TraktHistoryItem {
            kind: TraktItemKind::Episode,
            ids: TraktIds {
                tvdb: Some(121),
                ..Default::default()
            },
            episode: Some(TraktEpisode {
                season: 2,
                number: 5,
            }),
            watched_at: None,
        };
        let resp = api
            .scrobble(ScrobbleAction::Pause, &item, 35.0)
            .await
            .unwrap();
        assert_eq!(resp.get("action").and_then(|a| a.as_str()), Some("pause"));
    }

    #[tokio::test]
    async fn add_to_history_episode_with_season_uses_shows() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/sync/history"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "shows": [{
                    "ids": { "tvdb": 121 },
                    "seasons": [{
                        "number": 2,
                        "episodes": [{ "number": 5 }],
                    }],
                }],
            })))
            .respond_with(ResponseTemplate::new(201).set_body_json(
                serde_json::json!({
                    "added": { "movies": 0, "episodes": 1 },
                }),
            ))
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let items = vec![TraktHistoryItem {
            kind: TraktItemKind::Episode,
            ids: TraktIds {
                tvdb: Some(121),
                ..Default::default()
            },
            episode: Some(TraktEpisode {
                season: 2,
                number: 5,
            }),
            watched_at: None,
        }];
        let resp = api.add_to_history(&items).await.unwrap();
        let added = resp
            .get("added")
            .and_then(|a| a.get("episodes"))
            .and_then(serde_json::Value::as_u64);
        assert_eq!(added, Some(1));
    }

    // ── get_watch_history ─────────────────────────────────────────────────────

    #[tokio::test]
    async fn get_watch_history_returns_list() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/me/history/movies/42"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([
                    { "id": 1, "watched_at": "2024-01-01T00:00:00Z",
                      "action": "watch", "type": "movie" }
                ]),
            ))
            .expect(1)
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let hist = api.get_watch_history("movie", 42).await.unwrap();
        assert_eq!(hist.len(), 1);
    }

    #[tokio::test]
    async fn get_watch_history_returns_empty_on_404() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/me/history/movies/99"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let hist = api.get_watch_history("movie", 99).await.unwrap();
        assert!(hist.is_empty());
    }

    #[tokio::test]
    async fn get_watch_history_uses_me_even_with_empty_user_name()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let server = MockServer::start().await;
        // The legacy per-user path must never be requested.
        Mock::given(method("GET"))
            .and(path("/users//history/episodes/7"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/users/me/history/episodes/7"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([
                    { "id": 3, "watched_at": "2025-02-02T00:00:00Z",
                      "action": "watch", "type": "episode" }
                ]),
            ))
            .expect(1)
            .mount(&server)
            .await;

        let tmp = NamedTempFile::new()?;
        let mut api = TraktApi::new(
            "cid",
            "",
            "",
            tmp.path(),
            server.uri(),
            crate::SyncProxy::default(),
        )?;
        api.token = Some(test_token());
        assert!(api.legacy_user_id().is_empty());
        let hist = api.get_watch_history("episode", 7).await?;
        assert_eq!(hist.len(), 1);
        Ok(())
    }

    // ── get_user_settings ─────────────────────────────────────────────────────

    #[tokio::test]
    async fn get_user_settings_parses_username_and_slug()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/settings"))
            .and(wiremock::matchers::header("authorization", "Bearer acc123"))
            .and(wiremock::matchers::header("trakt-api-key", "cid"))
            .and(wiremock::matchers::header("trakt-api-version", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "user": {
                        "username": "kiseki-tester",
                        "private": false,
                        "ids": { "slug": "kiseki-tester", "uuid": "abc" }
                    },
                    "account": { "timezone": "Asia/Shanghai" }
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let profile = api.get_user_settings().await?;
        assert_eq!(
            profile,
            TraktUserProfile {
                username: "kiseki-tester".to_owned(),
                slug: Some("kiseki-tester".to_owned()),
            }
        );
        Ok(())
    }

    #[tokio::test]
    async fn get_user_settings_tolerates_missing_slug()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/settings"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "user": { "username": "  solo  " } }),
            ))
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let profile = api.get_user_settings().await?;
        assert_eq!(profile.username, "solo");
        assert_eq!(profile.slug, None);
        Ok(())
    }

    #[tokio::test]
    async fn get_user_settings_errors_without_username()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/settings"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "user": { "private": false } }),
            ))
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let err = api.get_user_settings().await.err();
        assert!(matches!(
            err,
            Some(SyncError::MissingField {
                field: "user.username"
            })
        ));
        Ok(())
    }

    #[tokio::test]
    async fn get_user_settings_surfaces_api_errors()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/settings"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let err = api.get_user_settings().await.err();
        assert!(matches!(err, Some(SyncError::Api { status: 401, .. })));
        Ok(())
    }

    // ── id_lookup ─────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn id_lookup_returns_results() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search/imdb/tt0000001"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([
                    { "type": "movie",
                      "score": 1000,
                      "movie": { "title": "Test", "year": 2000,
                                 "ids": { "trakt": 1, "imdb": "tt0000001" } } }
                ]),
            ))
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let res = api.id_lookup("imdb", "tt0000001", None).await.unwrap();
        assert_eq!(res.len(), 1);
        assert_eq!(res.first().and_then(|v| v["type"].as_str()), Some("movie"));
    }

    // ── resolve_trakt_id ────────────────────────────────────────────────────────

    #[tokio::test]
    async fn resolve_trakt_id_extracts_episode_id_from_tvdb() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search/tvdb/555"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([
                    { "type": "episode",
                      "episode": { "season": 1, "number": 3,
                                   "ids": { "trakt": 42, "tvdb": 555 } },
                      "show": { "ids": { "trakt": 7 } } }
                ]),
            ))
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let ids = TraktIds {
            tvdb: Some(555),
            ..Default::default()
        };
        let resolved = api.resolve_trakt_id(TraktItemKind::Episode, &ids).await;
        // The episode's own Trakt id is returned, not the show's.
        assert_eq!(resolved.ok(), Some(Some(42)));
    }

    #[tokio::test]
    async fn resolve_trakt_id_returns_none_without_ids() {
        let server = MockServer::start().await;
        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let resolved = api
            .resolve_trakt_id(TraktItemKind::Episode, &TraktIds::default())
            .await;
        assert_eq!(resolved.ok(), Some(None));
    }

    #[tokio::test]
    async fn resolve_show_target_returns_trakt_id_and_slug() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search/tmdb/211089"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([
                    {
                        "type": "show",
                        "show": {
                            "title": "The Apothecary Diaries",
                            "ids": {
                                "trakt": 202569,
                                "slug": "the-apothecary-diaries",
                                "tmdb": 211089
                            }
                        }
                    }
                ]),
            ))
            .expect(1)
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let ids = TraktIds {
            tmdb: Some(211089),
            ..Default::default()
        };
        let resolved = api.resolve_show_target(&ids).await;
        assert_eq!(
            resolved.ok(),
            Some(Some(TraktResolvedIds {
                trakt: 202569,
                slug: Some("the-apothecary-diaries".to_owned()),
            }))
        );
    }

    // ── sync_history ──────────────────────────────────────────────────────────

    #[tokio::test]
    async fn sync_history_skips_already_watched() {
        let server = MockServer::start().await;
        // History check returns existing entry.
        Mock::given(method("GET"))
            .and(path("/users/me/history/episodes/7"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([{ "id": 99, "watched_at": "2024-01-01T00:00:00Z" }]),
            ))
            .mount(&server)
            .await;
        // /sync/history should NOT be called.

        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let items = vec![TraktHistoryItem {
            kind: TraktItemKind::Episode,
            ids: TraktIds {
                trakt: Some(7),
                ..Default::default()
            },
            episode: None,
            watched_at: None,
        }];
        let count = sync_history(&api, items).await.unwrap();
        assert_eq!(count, 0);
    }

    // ── TraktShowHistory ──────────────────────────────────────────────────────

    #[test]
    fn trakt_show_history_is_watched_matching() {
        let mut history = TraktShowHistory::default();
        history.tvdb_ids.insert(12345);
        history.tmdb_ids.insert(67890);
        history.imdb_ids.insert("tt9999999".into());
        history.season_episodes.insert((1, 5));

        // Matches by TVDB ID regardless of season/number
        let mut p1 = std::collections::BTreeMap::new();
        p1.insert("Tvdb".into(), "12345".into());
        assert!(history.is_watched(&p1, Some(2), Some(1)));

        // Matches by TMDB ID
        let mut p2 = std::collections::BTreeMap::new();
        p2.insert("tmdb".into(), "67890".into());
        assert!(history.is_watched(&p2, None, None));

        // Matches by IMDb ID
        let mut p3 = std::collections::BTreeMap::new();
        p3.insert("IMDb".into(), "tt9999999".into());
        assert!(history.is_watched(&p3, None, None));
        // IMDb ids compare case-insensitively (stored lowercased).
        let mut p3_upper = std::collections::BTreeMap::new();
        p3_upper.insert("imdb".into(), "TT9999999".into());
        assert!(history.is_watched(&p3_upper, None, None));

        // Fallback to (season, number)
        let empty_map = std::collections::BTreeMap::new();
        assert!(history.is_watched(&empty_map, Some(1), Some(5)));
        assert!(!history.is_watched(&empty_map, Some(1), Some(6)));
        assert!(!history.is_watched(&empty_map, Some(2), Some(5)));

        // Local deviation (P1-6): a present-but-unmatched provider id is
        // authoritative — the (1, 5) season/number hit must not rescue
        // an episode whose ids say it is a different episode.
        for (key, value) in [("tvdb", "99999"), ("tmdb", "99999")] {
            let mut mismatch = std::collections::BTreeMap::new();
            mismatch.insert(key.into(), value.into());
            assert!(
                !history.is_watched(&mismatch, Some(1), Some(5)),
                "{key} mismatch must not fall back to season/number"
            );
        }
        // One matching id among mismatches still matches.
        let mut mixed = std::collections::BTreeMap::new();
        mixed.insert("tvdb".into(), "99999".into());
        mixed.insert("tmdb".into(), "67890".into());
        assert!(history.is_watched(&mixed, Some(9), Some(9)));

        // Local deviation (P2-3): asymmetric id kinds fall back to
        // season/number instead of re-marking forever. History (1,5)
        // carries only tmdb; a tvdb-only query has nothing to compare.
        let mut asym = TraktShowHistory::default();
        asym.tmdb_ids.insert(67890);
        asym.season_episodes.insert((1, 5));
        asym.season_episode_id_kinds.insert((1, 5), ID_KIND_TMDB);
        let mut tvdb_only = std::collections::BTreeMap::new();
        tvdb_only.insert("tvdb".into(), "12345".into());
        assert!(
            asym.is_watched(&tvdb_only, Some(1), Some(5)),
            "disjoint id kinds must fall back to season/number"
        );
        // Same kind, different value: authoritative mismatch.
        let mut tmdb_other = std::collections::BTreeMap::new();
        tmdb_other.insert("tmdb".into(), "11111".into());
        assert!(!asym.is_watched(&tmdb_other, Some(1), Some(5)));
        // Placeholder-only history entry (mask 0): fallback applies
        // even with a usable query id.
        let mut placeholder = TraktShowHistory::default();
        placeholder.season_episodes.insert((1, 5));
        placeholder.season_episode_id_kinds.insert((1, 5), 0);
        assert!(placeholder.is_watched(&tvdb_only, Some(1), Some(5)));
        // Placeholder query id is unusable: fallback applies.
        let mut ph_query = std::collections::BTreeMap::new();
        for ph in ["tt0000000", "tt0", "TT000", "tt00000000"] {
            ph_query.insert("imdb".into(), ph.into());
            assert!(
                history.is_watched(&ph_query, Some(1), Some(5)),
                "{ph} placeholder must be unusable"
            );
        }

        // No *usable* id (unrelated key, blank, unparseable, sentinel 0)
        // keeps the season/number fallback.
        for (key, value) in [
            ("anidb", "123"),
            ("tvdb", "  "),
            ("tvdb", "not-a-number"),
            ("tmdb", "0"),
        ] {
            let mut unusable = std::collections::BTreeMap::new();
            unusable.insert(key.into(), value.into());
            assert!(
                history.is_watched(&unusable, Some(1), Some(5)),
                "{key}={value:?} is not usable; fallback must apply"
            );
        }
    }

    #[tokio::test]
    async fn show_watch_history_parses_response() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/sync/history/shows/42"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([
                    {
                        "id": 100,
                        "watched_at": "2026-01-01T00:00:00Z",
                        "action": "watch",
                        "type": "episode",
                        "episode": {
                            "season": 1,
                            "number": 2,
                            "title": "Ep 2",
                            "ids": {
                                "trakt": 200,
                                "tvdb": 11869967,
                                "tmdb": 7451589,
                                "imdb": "tt1234567"
                            }
                        }
                    }
                ]),
            ))
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let hist = api.show_watch_history(42).await.unwrap();
        assert!(hist.tvdb_ids.contains(&11869967));
        assert!(hist.tmdb_ids.contains(&7451589));
        assert!(hist.imdb_ids.contains("tt1234567"));
        assert!(hist.season_episodes.contains(&(1, 2)));
    }

    fn history_page(first_id: u64, count: u64) -> Vec<serde_json::Value> {
        (0..count)
            .map(|i| {
                serde_json::json!({
                    "id": first_id + i,
                    "type": "episode",
                    "episode": {
                        "season": 1,
                        "number": first_id + i,
                        "ids": { "tvdb": 900_000 + first_id + i }
                    }
                })
            })
            .collect()
    }

    #[tokio::test]
    async fn show_watch_history_paginates_beyond_first_page() {
        // Local deviation (P1-6): a full first page (250) must be
        // followed by page 2; upstream stopped at 250 entries.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/sync/history/shows/42"))
            .and(query_param("page", "1"))
            .and(query_param("limit", "250"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(history_page(1, 250)),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/sync/history/shows/42"))
            .and(query_param("page", "2"))
            .and(query_param("limit", "250"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(history_page(251, 2)),
            )
            .expect(1)
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let hist = api.show_watch_history(42).await.unwrap();
        assert_eq!(hist.season_episodes.len(), 252);
        assert!(hist.season_episodes.contains(&(1, 252)));
        assert!(hist.tvdb_ids.contains(&900_252));
    }

    #[tokio::test]
    async fn show_watch_history_exact_page_multiple_probes_empty_page() {
        // No X-Pagination headers in the curl abstraction: exactly 250
        // entries costs one extra (empty) page-2 request, then succeeds.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/sync/history/shows/42"))
            .and(query_param("page", "1"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(history_page(1, 250)),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/sync/history/shows/42"))
            .and(query_param("page", "2"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([])),
            )
            .expect(1)
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let hist = api.show_watch_history(42).await.unwrap();
        assert_eq!(hist.season_episodes.len(), 250);
    }

    #[tokio::test]
    async fn show_watch_history_repeated_page_is_error_not_partial() {
        // A server ignoring `page` repeats the full first page: error
        // after page 2 instead of silently indexing duplicates.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/sync/history/shows/42"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(history_page(1, 250)),
            )
            .expect(2)
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let err = api.show_watch_history(42).await.unwrap_err();
        assert!(
            matches!(err, SyncError::Api { status: 200, .. }),
            "repeated page must error, got {err:?}"
        );
    }

    #[tokio::test]
    async fn show_watch_history_page_cap_is_error_not_partial() {
        // Every page full with distinct ids: 40 capped pages + 1 probe
        // page, then an error rather than a truncated history.
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;
        let server = MockServer::start().await;
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = hits.clone();
        Mock::given(method("GET"))
            .and(path("/sync/history/shows/42"))
            .respond_with(move |req: &wiremock::Request| {
                hits_clone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let page: u64 = req
                    .url
                    .query_pairs()
                    .find(|(k, _)| k == "page")
                    .and_then(|(_, v)| v.parse().ok())
                    .unwrap_or(1);
                ResponseTemplate::new(200)
                    .set_body_json(history_page((page - 1) * 250 + 1, 250))
            })
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let err = api.show_watch_history(42).await.unwrap_err();
        assert!(
            matches!(err, SyncError::Api { status: 200, .. }),
            "page cap must error, got {err:?}"
        );
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 41);
    }

    #[tokio::test]
    async fn show_watch_history_404_first_page_empty_non_array_errors() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/sync/history/shows/4040"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/sync/history/shows/42"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "error": "not a history" }),
                ),
            )
            .expect(1)
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let hist = api.show_watch_history(4040).await.unwrap();
        assert!(hist.season_episodes.is_empty());
        // A non-array 200 must not read as "nothing watched".
        let err = api.show_watch_history(42).await.unwrap_err();
        assert!(
            matches!(err, SyncError::MissingField { .. }),
            "non-array history must error, got {err:?}"
        );
    }

    #[tokio::test]
    async fn idempotent_read_single_attempt_on_503() {
        // Local deviation (P1-5): Trakt GET reads share the Bangumi/TMDB
        // zero-retry budget — one attempt on a transient 503, the next
        // settlement is the retry.
        let server = MockServer::start().await;
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        Mock::given(method("GET"))
            .and(path("/search/tmdb/424242"))
            .respond_with(counting_503(hits.clone()))
            .mount(&server)
            .await;
        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        assert!(api.id_lookup("tmdb", "424242", Some("show")).await.is_err());
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn resolve_show_target_short_circuits_when_trakt_id_known_without_slug()
     {
        let server = MockServer::start().await;
        // Must NOT call /search when numeric `trakt` ID is already present.
        Mock::given(method("GET"))
            .and(path("/search/tmdb/211089"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;

        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let ids = TraktIds {
            trakt: Some(202569),
            tmdb: Some(211089),
            ..Default::default()
        };
        assert_eq!(
            api.resolve_show_target(&ids).await.ok(),
            Some(Some(TraktResolvedIds {
                trakt: 202569,
                slug: None,
            }))
        );
    }

    // ── Local deviation: three-state resolve (not-found vs transient) ────

    #[tokio::test]
    async fn resolve_show_target_not_found_is_ok_none() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search/tmdb/424242"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([])),
            )
            .expect(1)
            .mount(&server)
            .await;
        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let ids = TraktIds {
            tmdb: Some(424242),
            ..Default::default()
        };
        assert_eq!(api.resolve_show_target(&ids).await.ok(), Some(None));
    }

    #[tokio::test]
    async fn resolve_show_target_transient_failure_is_err_not_unmatched() {
        let server = MockServer::start().await;
        // 500 is not in the retryable set (502/503/504/429), so one attempt.
        Mock::given(method("GET"))
            .and(path("/search/tmdb/424242"))
            .respond_with(ResponseTemplate::new(500))
            .expect(1)
            .mount(&server)
            .await;
        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let ids = TraktIds {
            tmdb: Some(424242),
            ..Default::default()
        };
        let resolved = api.resolve_show_target(&ids).await;
        assert!(
            matches!(resolved, Err(SyncError::Api { status: 500, .. })),
            "transient resolve must surface as Err, got {resolved:?}"
        );
    }

    #[tokio::test]
    async fn resolve_show_target_transient_provider_falls_through_to_next() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search/tvdb/111"))
            .respond_with(ResponseTemplate::new(500))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/search/tmdb/222"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([{
                    "type": "show",
                    "show": { "ids": { "trakt": 333, "slug": "fallback-show" } }
                }]),
            ))
            .expect(1)
            .mount(&server)
            .await;
        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let ids = TraktIds {
            tvdb: Some(111),
            tmdb: Some(222),
            ..Default::default()
        };
        assert_eq!(
            api.resolve_show_target(&ids).await.ok(),
            Some(Some(TraktResolvedIds {
                trakt: 333,
                slug: Some("fallback-show".to_owned()),
            }))
        );
    }

    // ── Local deviation (P1-3): non-idempotent POST retry budget ─────────

    fn counting_503(
        hits: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) -> impl Fn(&wiremock::Request) -> ResponseTemplate {
        move |_req: &wiremock::Request| {
            hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            ResponseTemplate::new(503)
        }
    }

    #[tokio::test]
    async fn add_to_history_single_attempt_on_503() {
        let server = MockServer::start().await;
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        Mock::given(method("POST"))
            .and(path("/sync/history"))
            .respond_with(counting_503(hits.clone()))
            .mount(&server)
            .await;
        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let items = vec![TraktHistoryItem {
            kind: TraktItemKind::Movie,
            ids: TraktIds {
                imdb: Some("tt1234567".into()),
                ..Default::default()
            },
            episode: None,
            watched_at: None,
        }];
        assert!(api.add_to_history(&items).await.is_err());
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn scrobble_single_attempt_on_503() {
        let server = MockServer::start().await;
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        Mock::given(method("POST"))
            .and(path("/scrobble/stop"))
            .respond_with(counting_503(hits.clone()))
            .mount(&server)
            .await;
        let mut api = make_api(&server).await;
        api.token = Some(test_token());
        let item = TraktHistoryItem {
            kind: TraktItemKind::Movie,
            ids: TraktIds {
                imdb: Some("tt1".into()),
                ..Default::default()
            },
            episode: None,
            watched_at: None,
        };
        assert!(
            api.scrobble(ScrobbleAction::Stop, &item, 100.0)
                .await
                .is_err()
        );
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn refresh_single_attempt_on_503_and_not_invalid_grant() {
        // A 503 whose body even mentions invalid_grant is not a definitive
        // rejection: one attempt, generic Api error, no Device Flow.
        let server = MockServer::start().await;
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_clone = hits.clone();
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(move |_req: &wiremock::Request| {
                hits_clone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                ResponseTemplate::new(503).set_body_json(
                    serde_json::json!({ "error": "invalid_grant" }),
                )
            })
            .mount(&server)
            .await;
        let mut api = make_api(&server).await;
        let mut expired = test_token();
        expired.expires_in = 0;
        expired.created_at = 0;
        api.token = Some(expired);
        let err = api.ensure_auth().await.unwrap_err();
        assert!(
            matches!(err, SyncError::Api { status: 503, .. }),
            "503 must not classify as invalid_grant: {err:?}"
        );
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn refresh_transport_error_is_not_invalid_grant() {
        // Connection refused (nothing listening): transport error, never
        // InvalidRefreshToken, so no Device Flow on a network outage.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let tmp = NamedTempFile::new().unwrap();
        let mut api = TraktApi::new(
            "cid",
            "csec",
            "user1",
            tmp.path(),
            format!("http://{addr}"),
            crate::SyncProxy::default(),
        )
        .unwrap()
        .with_custom_client_id(true);
        let mut expired = test_token();
        expired.expires_in = 0;
        expired.created_at = 0;
        api.token = Some(expired);
        let err = api.ensure_auth().await.unwrap_err();
        assert!(
            matches!(err, SyncError::Http(_)),
            "transport error must stay generic: {err:?}"
        );
    }

    #[test]
    fn is_invalid_grant_requires_definitive_400() {
        assert!(is_invalid_grant(400, r#"{"error":"invalid_grant"}"#));
        assert!(!is_invalid_grant(503, r#"{"error":"invalid_grant"}"#));
        assert!(!is_invalid_grant(429, r#"{"error":"invalid_grant"}"#));
        assert!(!is_invalid_grant(400, r#"{"error":"invalid_client"}"#));
        assert!(!is_invalid_grant(
            400,
            r#"{"error_description":"invalid_grant"}"#
        ));
        assert!(!is_invalid_grant(400, "invalid_grant"));
        assert!(!is_invalid_grant(400, ""));
    }

    // ── Local deviation (P2-5/P2-7): auth lock + atomic token file ──

    fn token_with(
        access: &str,
        refresh: &str,
        expires_in: u64,
        created_at: u64,
    ) -> TraktToken {
        TraktToken {
            access_token: access.into(),
            token_type: "Bearer".into(),
            expires_in,
            refresh_token: refresh.into(),
            created_at,
            redirect_uri: String::new(),
            client_id: String::new(),
        }
    }

    fn now_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    fn expired_token(refresh: &str) -> TraktToken {
        token_with("old_acc", refresh, 0, 0)
    }

    fn valid_token(access: &str, refresh: &str) -> TraktToken {
        token_with(access, refresh, 86_400, now_secs())
    }

    fn api_at(server: &MockServer, path: &Path, user: &str) -> TraktApi {
        TraktApi::new(
            "cid",
            "csec",
            user,
            path,
            server.uri(),
            crate::SyncProxy::default(),
        )
        .unwrap()
        .with_custom_client_id(true)
    }

    fn dir_entry_names(dir: &Path) -> Vec<String> {
        // The cross-process token `.lock` file is a permanent
        // fixture beside the token (upstream), not a temp file;
        // these assertions are about save temps.
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| !n.ends_with(".lock"))
            .collect();
        names.sort();
        names
    }

    #[tokio::test]
    async fn concurrent_refresh_same_grant_posts_once() {
        // Settlement (snapshot) vs GUI test/auth (non-snapshot),
        // both holding the same expired token: exactly one refresh
        // POST may happen; the loser adopts the rotated token
        // instead of replaying the consumed grant into
        // invalid_grant. The snapshot loser additionally verifies
        // the account via users/settings (at most one GET).
        let server = MockServer::start().await;
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_clone = hits.clone();
        let rotated = valid_token("rotated_acc", "rotated_ref");
        let rotated_json = serde_json::to_value(&rotated).unwrap();
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(move |_req: &wiremock::Request| {
                hits_clone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                ResponseTemplate::new(200)
                    .set_body_json(rotated_json.clone())
                    .set_delay(Duration::from_millis(150))
            })
            .mount(&server)
            .await;
        let settings_hits =
            std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let settings_clone = settings_hits.clone();
        Mock::given(method("GET"))
            .and(path("/users/settings"))
            .respond_with(move |_req: &wiremock::Request| {
                settings_clone
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "user": { "username": "user1" } }),
                )
            })
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let token_path = dir.path().join(TraktApi::TOKEN_FILE_NAME);
        let expired = expired_token("shared_ref");
        let content = serde_json::to_string_pretty(&expired).unwrap();
        std::fs::write(&token_path, &content).unwrap();

        let mut gui = api_at(&server, &token_path, "user1");
        assert!(gui.load_token().unwrap());
        let mut settlement = api_at(&server, &token_path, "user1");
        settlement.set_snapshot_token(Some(expired), Some(content));

        let gui_task = tokio::spawn(async move {
            let result = gui.ensure_auth().await;
            (result, gui.token.map(|t| t.access_token))
        });
        let settlement_task = tokio::spawn(async move {
            let result = settlement.ensure_auth().await;
            (result, settlement.token.map(|t| t.access_token))
        });
        let (gui_result, gui_access) = gui_task.await.unwrap();
        let (settlement_result, settlement_access) =
            settlement_task.await.unwrap();
        assert!(gui_result.unwrap());
        assert!(settlement_result.unwrap());
        assert_eq!(gui_access.as_deref(), Some("rotated_acc"));
        assert_eq!(settlement_access.as_deref(), Some("rotated_acc"));
        assert_eq!(
            hits.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "loser must adopt, not replay the consumed grant"
        );
        assert!(
            settings_hits.load(std::sync::atomic::Ordering::SeqCst) <= 1,
            "only a snapshot loser verifies identity, once"
        );
        let on_disk: TraktToken = serde_json::from_str(
            &std::fs::read_to_string(&token_path).unwrap(),
        )
        .unwrap();
        assert_eq!(on_disk.refresh_token, "rotated_ref");
        assert_eq!(
            dir_entry_names(dir.path()),
            [TraktApi::TOKEN_FILE_NAME.to_owned()]
        );
    }

    #[tokio::test]
    async fn snapshot_refresh_adopts_verified_rotation_without_post() {
        // File already rotated by the winner before the settlement
        // refresh starts: verify username, adopt, zero refresh
        // POSTs, file untouched.
        let server = MockServer::start().await;
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(counting_503(hits.clone()))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/users/settings"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "user": { "username": "User1" } }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let token_path = dir.path().join(TraktApi::TOKEN_FILE_NAME);
        let candidate = valid_token("winner_acc", "winner_ref");
        let candidate_content =
            serde_json::to_string_pretty(&candidate).unwrap();
        std::fs::write(&token_path, &candidate_content).unwrap();

        let expired = expired_token("shared_ref");
        let snapshot_content = serde_json::to_string_pretty(&expired).unwrap();
        let mut api = api_at(&server, &token_path, "user1");
        api.set_snapshot_token(Some(expired), Some(snapshot_content));
        assert!(api.ensure_auth().await.unwrap());
        assert_eq!(api.token.as_ref().unwrap().access_token, "winner_acc");
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(
            std::fs::read_to_string(&token_path).unwrap(),
            candidate_content
        );
    }

    #[tokio::test]
    async fn snapshot_refresh_ignores_account_switch_and_keeps_file() {
        // Changed file belongs to a different account: the
        // settlement refreshes its own snapshot grant and the
        // guard keeps the switched account's token on disk.
        let server = MockServer::start().await;
        let rotated = valid_token("snapshot_acc", "snapshot_ref2");
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .and(wiremock::matchers::body_partial_json(
                serde_json::json!({ "refresh_token": "shared_ref" }),
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::to_value(&rotated).unwrap()),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/users/settings"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "user": { "username": "other" } }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let token_path = dir.path().join(TraktApi::TOKEN_FILE_NAME);
        let switched = valid_token("other_acc", "other_ref");
        let switched_content = serde_json::to_string_pretty(&switched).unwrap();
        std::fs::write(&token_path, &switched_content).unwrap();

        let expired = expired_token("shared_ref");
        let snapshot_content = serde_json::to_string_pretty(&expired).unwrap();
        let mut api = api_at(&server, &token_path, "user1");
        api.set_snapshot_token(Some(expired), Some(snapshot_content));
        assert!(api.ensure_auth().await.unwrap());
        assert_eq!(api.token.as_ref().unwrap().access_token, "snapshot_acc");
        assert_eq!(
            std::fs::read_to_string(&token_path).unwrap(),
            switched_content,
            "snapshot rotation must not overwrite the switched account"
        );
    }

    #[tokio::test]
    async fn snapshot_refresh_defers_when_changed_token_unverifiable() {
        // Changed-but-expired candidate, and valid candidate with
        // no configured username: neither replay the snapshot
        // grant (may be consumed) nor consume the file grant (may
        // be another account's). Generic 409, zero POSTs, and
        // never InvalidRefreshToken (no Device Flow trigger).
        for (candidate, user) in [
            (expired_token("winner_ref"), "user1"),
            (valid_token("winner_acc", "winner_ref"), ""),
        ] {
            let server = MockServer::start().await;
            let hits =
                std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            Mock::given(method("POST"))
                .and(path("/oauth/token"))
                .respond_with(counting_503(hits.clone()))
                .mount(&server)
                .await;
            let dir = tempfile::tempdir().unwrap();
            let token_path = dir.path().join(TraktApi::TOKEN_FILE_NAME);
            std::fs::write(
                &token_path,
                serde_json::to_string_pretty(&candidate).unwrap(),
            )
            .unwrap();
            let expired = expired_token("shared_ref");
            let snapshot_content =
                serde_json::to_string_pretty(&expired).unwrap();
            let mut api = api_at(&server, &token_path, user);
            api.set_snapshot_token(Some(expired), Some(snapshot_content));
            let err = api.ensure_auth().await.unwrap_err();
            assert!(
                matches!(err, SyncError::Api { status: 409, .. }),
                "unverifiable change must defer generically: {err:?}"
            );
            assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);
            assert_eq!(api.token.as_ref().unwrap().refresh_token, "shared_ref");
        }
    }

    #[tokio::test]
    async fn gui_refresh_adopts_valid_file_token_without_post() {
        let server = MockServer::start().await;
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(counting_503(hits.clone()))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let token_path = dir.path().join(TraktApi::TOKEN_FILE_NAME);
        let candidate = valid_token("winner_acc", "winner_ref");
        std::fs::write(
            &token_path,
            serde_json::to_string_pretty(&candidate).unwrap(),
        )
        .unwrap();
        let mut api = api_at(&server, &token_path, "user1");
        api.token = Some(expired_token("shared_ref"));
        assert!(api.ensure_auth().await.unwrap());
        assert_eq!(api.token.as_ref().unwrap().access_token, "winner_acc");
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn gui_refresh_uses_newer_expired_file_grant() {
        // File grant is newer but already expired: refresh that
        // grant, not the possibly-consumed in-memory one.
        let server = MockServer::start().await;
        let rotated = valid_token("rotated_acc", "rotated_ref");
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .and(wiremock::matchers::body_partial_json(
                serde_json::json!({ "refresh_token": "newer_ref" }),
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::to_value(&rotated).unwrap()),
            )
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let token_path = dir.path().join(TraktApi::TOKEN_FILE_NAME);
        std::fs::write(
            &token_path,
            serde_json::to_string_pretty(&expired_token("newer_ref")).unwrap(),
        )
        .unwrap();
        let mut api = api_at(&server, &token_path, "user1");
        api.token = Some(expired_token("shared_ref"));
        assert!(api.ensure_auth().await.unwrap());
        assert_eq!(api.token.as_ref().unwrap().access_token, "rotated_acc");
        let on_disk: TraktToken = serde_json::from_str(
            &std::fs::read_to_string(&token_path).unwrap(),
        )
        .unwrap();
        assert_eq!(on_disk.refresh_token, "rotated_ref");
    }

    /// Local deviation (v13): rename retries sharing/access
    /// errors a bounded number of times, then gives up;
    /// non-retryable errors fail immediately.
    #[test]
    fn rename_with_retry_bounds_attempts() {
        use std::cell::Cell;
        let calls = Cell::new(0);
        let result = super::rename_with_retry(5, || {
            calls.set(calls.get() + 1);
            if calls.get() < 3 {
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            } else {
                Ok(())
            }
        });
        assert!(result.is_ok());
        assert_eq!(calls.get(), 3);

        let calls = Cell::new(0);
        let result = super::rename_with_retry(5, || {
            calls.set(calls.get() + 1);
            Err::<(), _>(std::io::Error::from(
                std::io::ErrorKind::PermissionDenied,
            ))
        });
        assert!(result.is_err());
        assert_eq!(calls.get(), 5);

        let calls = Cell::new(0);
        let result = super::rename_with_retry(5, || {
            calls.set(calls.get() + 1);
            Err::<(), _>(std::io::Error::from(std::io::ErrorKind::NotFound))
        });
        assert!(result.is_err());
        assert_eq!(calls.get(), 1);
    }

    /// Local deviation (v13): a file candidate with an empty
    /// access token is never adopted, even with a future expiry —
    /// the in-memory grant refreshes instead.
    #[tokio::test]
    async fn gui_refresh_does_not_adopt_empty_access_candidate() {
        let server = MockServer::start().await;
        let rotated = valid_token("rotated_acc", "rotated_ref");
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .and(wiremock::matchers::body_partial_json(
                serde_json::json!({ "refresh_token": "shared_ref" }),
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::to_value(&rotated).unwrap()),
            )
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let token_path = dir.path().join(TraktApi::TOKEN_FILE_NAME);
        std::fs::write(
            &token_path,
            serde_json::to_string_pretty(&valid_token("", "newer_ref"))
                .unwrap(),
        )
        .unwrap();
        let mut api = api_at(&server, &token_path, "user1");
        api.token = Some(expired_token("shared_ref"));
        assert!(api.ensure_auth().await.unwrap());
        assert_eq!(api.token.as_ref().unwrap().access_token, "rotated_acc");
    }

    /// Local deviation (v13): same-grant but expired file
    /// candidate updates the snapshot tracking, so the refresh
    /// rotation persists instead of being refused by the
    /// snapshot guard as a phantom account switch.
    #[tokio::test]
    async fn snapshot_same_grant_expired_candidate_updates_snapshot() {
        let server = MockServer::start().await;
        let rotated = valid_token("rotated_acc", "rotated_ref");
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::to_value(&rotated).unwrap()),
            )
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let token_path = dir.path().join(TraktApi::TOKEN_FILE_NAME);
        // Same refresh grant, rewritten (expired) after capture.
        let candidate = token_with("rewritten_acc", "shared_ref", 0, 0);
        std::fs::write(
            &token_path,
            serde_json::to_string_pretty(&candidate).unwrap(),
        )
        .unwrap();
        let expired = expired_token("shared_ref");
        let snapshot_content = serde_json::to_string_pretty(&expired).unwrap();
        let mut api = api_at(&server, &token_path, "user1");
        api.set_snapshot_token(Some(expired), Some(snapshot_content));
        assert!(api.ensure_auth().await.unwrap());
        let on_disk: TraktToken = serde_json::from_str(
            &std::fs::read_to_string(&token_path).unwrap(),
        )
        .unwrap();
        assert_eq!(
            on_disk.refresh_token, "rotated_ref",
            "rotation must persist past the snapshot guard"
        );
    }

    #[test]
    fn save_token_atomic_overwrite_leaves_no_temp() {
        let dir = tempfile::tempdir().unwrap();
        let token_path = dir.path().join(TraktApi::TOKEN_FILE_NAME);
        let mut api = TraktApi::new(
            "c",
            "s",
            "u",
            &token_path,
            "http://x",
            crate::SyncProxy::default(),
        )
        .unwrap();
        api.write_token_locked(&valid_token("acc1", "ref1"))
            .unwrap();
        api.write_token_locked(&valid_token("acc2", "ref2"))
            .unwrap();
        let on_disk: TraktToken = serde_json::from_str(
            &std::fs::read_to_string(&token_path).unwrap(),
        )
        .unwrap();
        assert_eq!(on_disk.access_token, "acc2");
        assert_eq!(
            dir_entry_names(dir.path()),
            [TraktApi::TOKEN_FILE_NAME.to_owned()]
        );
    }

    #[test]
    fn snapshot_save_guard_blocks_overwrite_and_cleans_temp() {
        let dir = tempfile::tempdir().unwrap();
        let token_path = dir.path().join(TraktApi::TOKEN_FILE_NAME);
        let switched_content =
            serde_json::to_string_pretty(&valid_token("other", "other_ref"))
                .unwrap();
        std::fs::write(&token_path, &switched_content).unwrap();
        let mut api = TraktApi::new(
            "c",
            "s",
            "u",
            &token_path,
            "http://x",
            crate::SyncProxy::default(),
        )
        .unwrap();
        api.set_snapshot_token(
            Some(expired_token("shared_ref")),
            Some(
                serde_json::to_string_pretty(&expired_token("shared_ref"))
                    .unwrap(),
            ),
        );
        api.write_token_locked(&valid_token("snapshot_acc", "snapshot_ref2"))
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&token_path).unwrap(),
            switched_content
        );
        assert_eq!(
            dir_entry_names(dir.path()),
            [TraktApi::TOKEN_FILE_NAME.to_owned()],
            "guarded save must remove its temp file"
        );
    }

    #[test]
    fn concurrent_saves_leave_one_whole_token_and_no_temp() {
        let dir = tempfile::tempdir().unwrap();
        let token_path = dir.path().join(TraktApi::TOKEN_FILE_NAME);
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let path = token_path.clone();
                std::thread::spawn(move || {
                    let mut api = TraktApi::new(
                        "c",
                        "s",
                        "u",
                        &path,
                        "http://x",
                        crate::SyncProxy::default(),
                    )
                    .unwrap();
                    api.write_token_locked(&valid_token(
                        &format!("acc{i}"),
                        &format!("ref{i}"),
                    ))
                    .unwrap();
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        // Whoever renamed last wins whole; never a torn mix.
        let on_disk: TraktToken = serde_json::from_str(
            &std::fs::read_to_string(&token_path).unwrap(),
        )
        .unwrap();
        let suffix = on_disk.access_token.strip_prefix("acc").unwrap();
        assert_eq!(on_disk.refresh_token, format!("ref{suffix}"));
        assert_eq!(
            dir_entry_names(dir.path()),
            [TraktApi::TOKEN_FILE_NAME.to_owned()]
        );
    }

    #[tokio::test]
    async fn exchange_code_saves_token_atomically() {
        let server = MockServer::start().await;
        let tok = valid_token("exchanged_acc", "exchanged_ref");
        Mock::given(method("POST"))
            .and(path("/oauth/token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::to_value(&tok).unwrap()),
            )
            .expect(1)
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let token_path = dir.path().join(TraktApi::TOKEN_FILE_NAME);
        let mut api = api_at(&server, &token_path, "user1");
        let exchanged = api
            .exchange_code("code", "http://localhost/trakt_auth")
            .await
            .unwrap();
        assert_eq!(exchanged.access_token, "exchanged_acc");
        let on_disk: TraktToken = serde_json::from_str(
            &std::fs::read_to_string(&token_path).unwrap(),
        )
        .unwrap();
        assert_eq!(on_disk.refresh_token, "exchanged_ref");
        assert_eq!(
            dir_entry_names(dir.path()),
            [TraktApi::TOKEN_FILE_NAME.to_owned()]
        );
    }
}
