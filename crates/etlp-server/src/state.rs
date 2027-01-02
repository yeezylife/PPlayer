//! Shared application state threaded through axum route handlers.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};

use tokio::sync::Mutex;
use tracing::{debug, info, warn};

use etlp_config::Config;
use etlp_download::DownloadManager;
use etlp_net::{HttpClient, RedirectCache};

#[derive(Clone, Copy)]
struct RecentSyncEntry {
    at: Instant,
    window: Duration,
    /// True while the corresponding `SyncGuard` is still in flight. Pending
    /// entries are never pruned by the throttle window so a slow sync cannot
    /// be duplicated by a concurrent request.
    pending: bool,
}

type RecentSyncMap = Arc<RwLock<HashMap<String, RecentSyncEntry>>>;

/// How long a deterministic Bangumi `Unmatched` result is negatively cached
/// per item/episode so permanent misses do not re-run the full resolution chain
/// or repeat failure notifications on every playback.
const BANGUMI_UNMATCHED_TTL: Duration = Duration::from_secs(30 * 60);
/// Upper bound on the in-memory Bangumi unmatched negative cache.
const BANGUMI_UNMATCHED_CAP: usize = 1024;
/// Upper bound on per-series Bangumi Phase 2 probe-rotation cursors.
const BANGUMI_PROBE_CURSOR_CAP: usize = 1024;

/// Cross-settlement Trakt show-ids cache, keyed by
/// `(server, scheme, netloc, user_id, series_id)` — the account and
/// server-kind dimensions keep one user's id view from polluting
/// another account or server type on the same host.
type TraktShowIdsCache = RwLock<
    HashMap<
        (String, String, String, String, String),
        (etlp_sync::TraktIds, Instant),
    >,
>;

/// Lifetime of a pending Trakt PKCE (`S256`) authorization session.
const TRAKT_PKCE_TTL: Duration = Duration::from_secs(600);

/// Maximum number of concurrent pending Trakt PKCE sessions kept in memory.
const TRAKT_PKCE_MAX_ENTRIES: usize = 8;

/// Single-use in-memory Trakt PKCE (`S256`) session awaiting `/trakt_auth`.
#[derive(Clone)]
pub struct PendingTraktPkce {
    pub code_verifier: String,
    pub redirect_uri: String,
    pub created_at: Instant,
}

impl std::fmt::Debug for PendingTraktPkce {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingTraktPkce")
            .field("code_verifier", &"[REDACTED]")
            .field("redirect_uri", &self.redirect_uri)
            .field("created_at", &self.created_at)
            .finish()
    }
}

/// RAII guard for an in-flight watch-history sync slot.
///
/// Acquiring a guard atomically reserves `key` in `AppState::recent_syncs` so
/// concurrent requests for the same item are throttled immediately. Call
/// [`SyncGuard::commit`] once the sync succeeds; if the guard is dropped
/// without committing (e.g. network error or early return), the reservation
/// is rolled back as long as it has not been superseded by a newer token.
pub struct SyncGuard {
    recent_syncs: Option<RecentSyncMap>,
    key: String,
    token: Instant,
    committed: bool,
}

impl SyncGuard {
    fn noop() -> Self {
        Self {
            recent_syncs: None,
            key: String::new(),
            token: Instant::now(),
            committed: true,
        }
    }

    /// Mark the sync as succeeded so its throttle timestamp is retained on drop.
    ///
    /// The throttle window is measured from completion, not reservation, so a
    /// long-running sync still protects the full configured window afterwards.
    pub fn commit(self) {
        self.commit_at(Instant::now());
    }

    fn commit_at(mut self, now: Instant) {
        if let Some(recent_syncs) = &self.recent_syncs
            && let Ok(mut map) = recent_syncs.write()
            && let Some(entry) = map.get_mut(&self.key)
            && entry.pending
            && entry.at == self.token
        {
            entry.at = now;
            entry.pending = false;
        }
        self.committed = true;
    }
}

impl Drop for SyncGuard {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let Some(recent_syncs) = &self.recent_syncs else {
            return;
        };
        if let Ok(mut map) = recent_syncs.write()
            && map
                .get(&self.key)
                .is_some_and(|e| e.pending && e.at == self.token)
        {
            map.remove(&self.key);
        }
    }
}

/// Local deviation: maximum settlements (running + queued) held as
/// in-memory tasks at once. One settlement can take minutes when
/// Trakt/Bangumi blackhole (30 s timeouts, retries), so 32 pending
/// already represents hours of backlog; beyond that, spawning more
/// tasks only grows memory. Overflow is not lost: the settlement
/// intent is persisted to disk before enqueueing (see
/// `routes::play`), stays there while the queue is full, and is
/// replayed when the queue drains or on the next startup.
pub const SETTLEMENT_QUEUE_CAP: usize = 32;

/// Local deviation: bounded, coalescing registry of pending
/// settlement tasks, shared process-wide (see
/// [`AppState::settlement_queue`]).
///
/// A key identifies one settlement (an intent id, or a session id
/// for the generic path). Enqueueing a key that is already pending
/// coalesces into the existing task instead of spawning a duplicate
/// — this is what makes crash-replay / drain-pump re-enqueues safe.
/// Depth counts running + queued settlements and is logged on every
/// enqueue/dequeue so a stuck sync backlog is visible in the log
/// instead of silently delaying later marks.
pub struct SettlementQueue {
    cap: usize,
    pending: std::sync::Mutex<HashSet<String>>,
}

/// RAII handle for one pending settlement; dropping it dequeues the
/// key and logs the new depth. Held by the settlement task for its
/// whole lifetime (queued behind the settlement lock + running).
pub struct SettlementTicket {
    queue: Arc<SettlementQueue>,
    key: String,
}

impl SettlementQueue {
    #[must_use]
    pub fn new(cap: usize) -> Self {
        Self {
            cap,
            pending: std::sync::Mutex::new(HashSet::new()),
        }
    }

    /// Current pending count (running + queued).
    #[must_use]
    pub fn depth(&self) -> usize {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Whether `key` is already pending (running or queued).
    /// Replay must skip such intents entirely: the in-memory task
    /// owns them, and re-resolving/dropping from the replay path
    /// would race it.
    #[must_use]
    pub fn contains(&self, key: &str) -> bool {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(key)
    }

    /// Register `key` as pending, or return `None` when it is
    /// already pending (coalesced) or the queue is at capacity
    /// (caller keeps the persisted intent for later replay).
    #[must_use]
    pub fn try_enqueue(
        self: &Arc<Self>,
        key: &str,
    ) -> Option<SettlementTicket> {
        let depth = {
            let mut pending = self
                .pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if pending.contains(key) {
                debug!(
                    settlement_key = %key,
                    depth = pending.len(),
                    "settlement enqueue coalesced: already pending"
                );
                return None;
            }
            if pending.len() >= self.cap {
                warn!(
                    settlement_key = %key,
                    depth = pending.len(),
                    cap = self.cap,
                    "settlement queue full; intent stays on disk                      for drain/startup replay"
                );
                return None;
            }
            pending.insert(key.to_owned());
            pending.len()
        };
        info!(
            settlement_key = %key,
            depth,
            cap = self.cap,
            "settlement enqueued"
        );
        Some(SettlementTicket {
            queue: Arc::clone(self),
            key: key.to_owned(),
        })
    }
}

impl Drop for SettlementTicket {
    fn drop(&mut self) {
        let depth = {
            let mut pending = self
                .queue
                .pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            pending.remove(&self.key);
            pending.len()
        };
        info!(
            settlement_key = %self.key,
            depth,
            "settlement dequeued"
        );
    }
}

/// Local deviation (P1-4): process-global registry of live player
/// sessions that already have a manager (`run_player_chain` or a
/// `recover_active_sessions` reconnect) driving progress loops and
/// settlement for them.
///
/// `build_router` spawns session recovery on every router build, so
/// an in-process server restart (GUI stop/start, config rebuild)
/// while mpv is still playing used to reconnect to the persisted
/// session and start a *second* `PlayerManager` on the same player:
/// two progress loops reporting `Playing` to the media server, and
/// two settlements/intents/records for one playback. The registry
/// makes the second manager stand down instead.
///
/// A claim is keyed by both halves of the session identity: the
/// `session_id` and, for mpv-family players, the IPC pipe path.
/// Either half colliding rejects the claim — same id with a
/// different pipe is the restart counter race (a fresh play reusing
/// an orphan's id before recovery bumps the counter), and same pipe
/// with a different id is a user-configured static IPC pipe shared
/// by the orphan and a new play. Non-mpv players have no pipe and
/// claim by id alone (their sessions are never persisted, so
/// recovery never meets them; the claim only guards id reuse).
#[derive(Default)]
struct LiveSessionClaims {
    session_ids: HashSet<usize>,
    ipc_paths: HashSet<PathBuf>,
}

/// RAII handle for one claimed live session; dropping it releases
/// the claim so the session/pipe can be claimed again (the next
/// play on a static pipe, or a later recovery after this manager
/// finished). Held for the manager's whole lifetime — player exit
/// plus settlement hand-off — not through the background settlement
/// sync, so a new play is never blocked by a slow sync.
#[must_use = "dropping the claim immediately releases the session"]
pub struct LiveSessionClaim {
    session_id: usize,
    ipc_path: Option<PathBuf>,
}

fn live_session_claims() -> &'static std::sync::Mutex<LiveSessionClaims> {
    static CLAIMS: OnceLock<std::sync::Mutex<LiveSessionClaims>> =
        OnceLock::new();
    CLAIMS.get_or_init(|| std::sync::Mutex::new(LiveSessionClaims::default()))
}

/// Claim `session_id` (and `ipc_path`, when the player has one) for
/// the calling manager, or return `None` when another live manager
/// already owns either half of the identity. The caller that gets
/// `None` must not start progress loops or settle the session; the
/// existing owner does both exactly once.
/// Which half of the live-session identity collided (P2-4 surfacing).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimCollision {
    SessionId,
    IpcPipe,
}

pub fn try_claim_live_session(
    session_id: usize,
    ipc_path: Option<&std::path::Path>,
) -> Option<LiveSessionClaim> {
    try_claim_live_session_detailed(session_id, ipc_path).ok()
}

/// Like [`try_claim_live_session`] but reports which half collided,
/// so a refused launch can tell the user why.
pub fn try_claim_live_session_detailed(
    session_id: usize,
    ipc_path: Option<&std::path::Path>,
) -> Result<LiveSessionClaim, ClaimCollision> {
    let mut claims = live_session_claims()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if claims.session_ids.contains(&session_id) {
        return Err(ClaimCollision::SessionId);
    }
    if ipc_path.is_some_and(|p| claims.ipc_paths.contains(p)) {
        return Err(ClaimCollision::IpcPipe);
    }
    claims.session_ids.insert(session_id);
    if let Some(p) = ipc_path {
        claims.ipc_paths.insert(p.to_path_buf());
    }
    Ok(LiveSessionClaim {
        session_id,
        ipc_path: ipc_path.map(std::path::Path::to_path_buf),
    })
}

impl LiveSessionClaim {
    /// Release only the IPC-pipe half (local deviation P2-4). Called
    /// once the player has exited: the pipe is free for the next
    /// play (static pipe) while the session-id half stays claimed
    /// through progress writeback/settlement hand-off, so recovery
    /// still cannot double-manage this session. Without this, a
    /// legitimate next play on a static pipe during writeback
    /// collided with the previous manager's claim.
    pub fn release_ipc(&mut self) {
        if let Some(p) = self.ipc_path.take() {
            let mut claims = live_session_claims()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            claims.ipc_paths.remove(&p);
        }
    }
}

impl Drop for LiveSessionClaim {
    fn drop(&mut self) {
        let mut claims = live_session_claims()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        claims.session_ids.remove(&self.session_id);
        if let Some(p) = &self.ipc_path {
            claims.ipc_paths.remove(p);
        }
    }
}

/// Local deviation (P1-4): serializes active-session store writes
/// across `AppState` instances in this process. Each instance keeps
/// its own in-memory map, so without this lock two instances (the
/// pre- and post-restart servers) could persist concurrently —
/// interleaving/truncating `active_sessions.json` — or persist a
/// stale map over a newer one, dropping a live session's record or
/// resurrecting a finished one. Holders merge against the on-disk
/// map under this lock (see `save_active_session`), making the file
/// the cross-instance source of truth; lock order is always this
/// lock, then the instance map lock.
fn session_store_lock() -> &'static std::sync::Mutex<()> {
    static LOCK: OnceLock<std::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
}

/// Local deviation (P2-5): last intended session-store map per
/// working dir, process-global. Once a save/remove has run, this —
/// not a re-read of the file — is the merge base: if persisting
/// failed (disk full, permissions), the file still holds the stale
/// map, and merging against it on the next write would resurrect
/// removed sessions / drop saved ones. The next write retries
/// persisting the full intended map. Guarded by
/// `session_store_lock` (always acquired first).
fn session_store_cache() -> &'static std::sync::Mutex<
    HashMap<PathBuf, HashMap<usize, etlp_core::ActiveSession>>,
> {
    static CACHE: OnceLock<
        std::sync::Mutex<
            HashMap<PathBuf, HashMap<usize, etlp_core::ActiveSession>>,
        >,
    > = OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

/// Local deviation (P2-5 precision): ops applied while the store
/// file was unreadable, per working dir. They land in the instance
/// map immediately but cannot merge/persist; without a replay queue
/// the next readable write merged against the repaired file and
/// swallowed the pending save / resurrected the pending remove
/// (corrupt→repair→second-write). Replayed in order onto the
/// recovered base before the current op. Guarded by
/// `session_store_lock`.
enum PendingSessionOp {
    Save(Box<etlp_core::ActiveSession>),
    Remove(usize),
}

impl PendingSessionOp {
    fn apply(&self, map: &mut HashMap<usize, etlp_core::ActiveSession>) {
        match self {
            Self::Save(session) => {
                map.insert(session.session_id, (**session).clone());
            }
            Self::Remove(id) => {
                map.remove(id);
            }
        }
    }
}

fn session_store_pending()
-> &'static std::sync::Mutex<HashMap<PathBuf, Vec<PendingSessionOp>>> {
    static PENDING: OnceLock<
        std::sync::Mutex<HashMap<PathBuf, Vec<PendingSessionOp>>>,
    > = OnceLock::new();
    PENDING.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

/// Local deviation: the settlement lock is process-global, not
/// per-`AppState`. A server restart inside one process (GUI stop /
/// start, config-driven rebuild) creates a fresh `AppState` while a
/// settlement from the previous instance may still be running;
/// per-instance locks would let the new instance's settlements —
/// including startup replay of persisted intents — overlap the old
/// one, double-marking history and racing subject-map writes.
fn global_settlement_lock() -> Arc<Mutex<()>> {
    static LOCK: OnceLock<Arc<Mutex<()>>> = OnceLock::new();
    Arc::clone(LOCK.get_or_init(|| Arc::new(Mutex::new(()))))
}

/// Local deviation: same reasoning as [`global_settlement_lock`] —
/// the pending-settlement registry (bound + coalescing) must also
/// survive an in-process `AppState` rebuild, or replay after a
/// restart could double-enqueue an intent the previous instance is
/// still settling.
fn global_settlement_queue() -> Arc<SettlementQueue> {
    static QUEUE: OnceLock<Arc<SettlementQueue>> = OnceLock::new();
    Arc::clone(
        QUEUE.get_or_init(|| {
            Arc::new(SettlementQueue::new(SETTLEMENT_QUEUE_CAP))
        }),
    )
}

/// What one [`AppState::reload_config_from_disk`] call observed and did.
///
/// Returned for tests and diagnostics; production callers may ignore it
/// because the helper itself applies every side effect (cache swap,
/// negative-cache clear, logging).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ConfigReloadOutcome {
    /// The file parsed, passed enabled-proxy validation, and replaced
    /// the in-memory config. `false` means the previous in-memory
    /// config was kept (parse/IO failure, illegal enabled proxy, or
    /// poisoned config lock).
    pub reloaded: bool,
    /// `[bangumi]` or `[tmdb]` differed from the in-memory snapshot, so the
    /// Bangumi unmatched negative cache was cleared.
    pub bangumi_or_tmdb_changed: bool,
    /// `bangumi.username` or `bangumi.access_token` differed, so the shared
    /// Bangumi read cache was swapped for a fresh instance.
    pub bangumi_auth_changed: bool,
}

/// All cross-request shared state.
///
/// Always accessed as `Arc<AppState>` via axum's `State<SharedState>`
/// extractor. Each field uses the minimal synchronisation primitive
/// required for its access pattern.
pub struct AppState {
    /// Counts player subprocesses that have not exited yet; zero means
    /// no player is running. Local deviation: decremented at player
    /// exit, before the Trakt/Bangumi settlement sync, so the local
    /// selector's play gate releases once playback ends instead of
    /// waiting out a slow or failing sync.
    pub active_players: AtomicUsize,
    /// Serializes post-playback settlement syncs (Trakt/Bangumi) with
    /// each other while playback itself is unblocked: settlements run
    /// in a background task holding this lock, so toast/Overview
    /// ordering and subject-map writes stay serial exactly as when
    /// settlement blocked the play chain. Local deviation: the lock
    /// itself is process-global (shared across `AppState` instances)
    /// so an in-process server restart cannot overlap settlements
    /// from the previous instance.
    pub settlement_lock: Arc<Mutex<()>>,
    /// Bounded/coalescing pending-settlement registry, likewise
    /// process-global. Local deviation; see [`SettlementQueue`].
    pub settlement_queue: Arc<SettlementQueue>,
    /// Redirect URL cache (internally `Arc<RwLock<…>>`—cheap to clone).
    pub redirect_cache: RedirectCache,
    /// Maps `"{netloc}-{item_id}"` → override start-second.
    pub miss_runtime: RwLock<HashMap<String, i64>>,
    /// Download manager shared across all routes.
    pub dl_manager: Mutex<DownloadManager>,
    /// HTTP client for upstream media-server calls. Behind an `RwLock` so a
    /// proxy-config reload can swap it without restarting the server.
    pub http_client: RwLock<HttpClient>,
    /// Live configuration; reloaded on each incoming request.
    pub config: RwLock<Config>,
    /// Platform data directory — runtime files (logs, device_id, cache) live here.
    /// Follows XDG_DATA_HOME on Linux, ~/Library/… on macOS, %LOCALAPPDATA% on Windows.
    pub working_dir: PathBuf,
    /// Persistent device identifier; used as fallback when the request
    /// does not carry a DeviceId query parameter.
    pub device_id: String,
    /// Timestamps of recent third-party watch-history syncs, keyed by
    /// `"{provider}:{netloc}:{item_id}"`. Used to throttle repeated marks of the
    /// same item when it is finished several times in quick succession.
    recent_syncs: RecentSyncMap,
    /// Successful per-series Trakt ID lookups from the media server, keyed by
    /// `(server, scheme, netloc, user_id, series_id)`, paired with the
    /// fetch time. Shared across
    /// settlement batches so Trakt link enrichment and backfill do not issue a
    /// fresh Emby/Jellyfin series lookup for every playback. Failures are not
    /// stored here, so a transient media-server error can recover immediately.
    pub trakt_show_ids: TraktShowIdsCache,
    /// Active player sessions persisted to disk so the service can recover
    /// tracking across restarts (e.g. updater or crash).
    pub active_sessions:
        std::sync::Mutex<HashMap<usize, etlp_core::ActiveSession>>,
    /// Per-server (`netloc`) cache of whether the Emby `Shows/{id}/Episodes`
    /// endpoint supports `Fields=AlternateMediaSources` (collapsed shape),
    /// paired with the timestamp when recorded so negative entries can expire.
    pub alt_media_sources_support: RwLock<HashMap<String, (bool, Instant)>>,
    /// Local selection page client (sessions + disk cache).
    pub local: std::sync::Arc<crate::routes::local::LocalClient>,
    /// Deterministic Bangumi `Unmatched` results cached with a short TTL so
    /// permanently unresolvable items do not re-run the full search/chain
    /// traversal or spam failure notifications on every playback. Cleared when
    /// Bangumi mapping/matching settings change; transient errors are never
    /// inserted here.
    bangumi_unmatched: RwLock<HashMap<String, Instant>>,
    /// Local deviation: per-series Phase 2 probe-rotation cursor —
    /// the last episode index whose resolve ended in a skip
    /// (unmatched / skipped / failed subject). Anchor selection
    /// resumes after the cursor and wraps, so a deterministic
    /// resolve-skip head longer than the per-settlement cap cannot
    /// starve the tail across settlements. This records probe
    /// order only; it never suppresses a resolve by itself, so
    /// degraded unmatched results keep their no-negative-cache
    /// semantics (the head is re-probed once rotation wraps).
    bangumi_probe_cursor: RwLock<HashMap<String, (i64, Instant)>>,
    /// Shared read-only Bangumi API cache (10-minute TTL) swapped atomically
    /// when `bangumi.username` or `bangumi.access_token` changes so in-flight
    /// requests from a previous account cannot backfill the new account's
    /// cache. Holds no `/users/` private collection data, only subject,
    /// episode, relation, and search responses.
    bgm_read_cache: RwLock<etlp_sync::BgmReadCache>,
    /// Last config-reload failure already logged, used to deduplicate the
    /// warning. The local selector polls `local_api` every 3 s, so a
    /// persistently broken hand-edit would otherwise emit the same warning
    /// on every poll. Cleared by the next successful reload, so a later
    /// failure is logged again. Only ever locked while holding the `config`
    /// write lock (or when that lock is poisoned), i.e. lock order is
    /// `config` -> `last_config_reload_error`, never the reverse.
    last_config_reload_error: RwLock<Option<String>>,
    /// Optional host channel receiving aggregated Bangumi / Trakt sync batch
    /// outcomes. `None` in headless CLI mode.
    pub sync_notify_sink: RwLock<Option<crate::sync_notify::SyncNotifySink>>,
    /// New-episode toasts already shown, keyed by
    /// `server|user_id|series_id|episode_id`: the mid-playback tail
    /// check notifies once per episode per process, even
    /// across sessions that reach the same tail again.
    tail_notify_seen: std::sync::Mutex<VecDeque<String>>,
    /// Bounded, TTL-scoped map of pending single-use Trakt PKCE (`S256`)
    /// sessions keyed by CSRF `state`.
    trakt_pkce_pending: std::sync::Mutex<HashMap<String, PendingTraktPkce>>,
}

/// RAII owner of a single-play gate reservation (see
/// [`AppState::try_reserve_play_guard`]). Holds only a
/// weak reference so a leaked guard never extends the
/// state's lifetime.
pub struct PlayReservationGuard {
    state: std::sync::Weak<AppState>,
    armed: bool,
}

impl PlayReservationGuard {
    /// Hand the count to the spawned playback chain,
    /// which decrements it at player exit; dropping the
    /// guard afterwards releases nothing.
    pub fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PlayReservationGuard {
    fn drop(&mut self) {
        if self.armed
            && let Some(state) = self.state.upgrade()
        {
            state.release_play_reservation();
        }
    }
}

/// The shared handle used by every route handler.
pub type SharedState = Arc<AppState>;

impl AppState {
    /// Construct a new `AppState` from pre-built dependencies.
    pub fn new(
        config: Config,
        dl_manager: DownloadManager,
        http_client: HttpClient,
        working_dir: PathBuf,
    ) -> Self {
        let initial_sessions =
            Self::load_active_sessions_from_disk(&working_dir);
        let local = std::sync::Arc::new(
            crate::routes::local::LocalClient::new(&working_dir),
        );
        Self {
            local,
            active_players: AtomicUsize::new(0),
            settlement_lock: global_settlement_lock(),
            settlement_queue: global_settlement_queue(),
            redirect_cache: RedirectCache::new(),
            miss_runtime: RwLock::new(HashMap::new()),
            dl_manager: Mutex::new(dl_manager),
            http_client: RwLock::new(http_client),
            config: RwLock::new(config),
            working_dir,
            device_id: crate::platform::device_id::load_or_create(),
            recent_syncs: Arc::new(RwLock::new(HashMap::new())),
            trakt_show_ids: RwLock::new(HashMap::new()),
            active_sessions: std::sync::Mutex::new(initial_sessions),
            alt_media_sources_support: RwLock::new(HashMap::new()),
            bangumi_unmatched: RwLock::new(HashMap::new()),
            bangumi_probe_cursor: RwLock::new(HashMap::new()),
            bgm_read_cache: RwLock::new(etlp_sync::new_bgm_read_cache()),
            last_config_reload_error: RwLock::new(None),
            sync_notify_sink: RwLock::new(None),
            tail_notify_seen: std::sync::Mutex::new(VecDeque::new()),
            trakt_pkce_pending: std::sync::Mutex::new(HashMap::new()),
        }
    }

    /// Register a single-use Trakt PKCE session for the given CSRF `state`.
    ///
    /// Expired entries are pruned on write and total capacity is capped so
    /// abandoned browser flows cannot grow memory unboundedly.
    pub fn register_trakt_pkce(
        &self,
        state: impl Into<String>,
        code_verifier: impl Into<String>,
        redirect_uri: impl Into<String>,
    ) {
        self.register_trakt_pkce_at(
            state.into(),
            code_verifier.into(),
            redirect_uri.into(),
            Instant::now(),
        );
    }

    fn register_trakt_pkce_at(
        &self,
        state: String,
        code_verifier: String,
        redirect_uri: String,
        now: Instant,
    ) {
        let mut map = self
            .trakt_pkce_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.retain(|_, v| {
            now.saturating_duration_since(v.created_at) <= TRAKT_PKCE_TTL
        });
        if !map.contains_key(&state) {
            while map.len() >= TRAKT_PKCE_MAX_ENTRIES {
                let oldest_key = map
                    .iter()
                    .min_by_key(|(_, v)| v.created_at)
                    .map(|(k, _)| k.clone());
                let Some(key) = oldest_key else {
                    break;
                };
                let _ = map.remove(&key);
            }
        }
        let _ = map.insert(
            state,
            PendingTraktPkce {
                code_verifier,
                redirect_uri,
                created_at: now,
            },
        );
    }

    /// Atomically consume a pending unexpired Trakt PKCE session by `state`.
    ///
    /// Returns `None` if the state is unknown, expired, or already consumed.
    #[must_use]
    pub fn take_trakt_pkce(&self, state: &str) -> Option<PendingTraktPkce> {
        self.take_trakt_pkce_at(state, Instant::now())
    }

    fn take_trakt_pkce_at(
        &self,
        state: &str,
        now: Instant,
    ) -> Option<PendingTraktPkce> {
        let mut map = self
            .trakt_pkce_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.retain(|_, v| {
            now.saturating_duration_since(v.created_at) <= TRAKT_PKCE_TTL
        });
        map.remove(state).filter(|v| {
            now.saturating_duration_since(v.created_at) <= TRAKT_PKCE_TTL
        })
    }

    /// Install or clear the optional host channel for sync result
    /// events. The sink carries the history epoch batches are
    /// stamped with at emit time (Local deviation).
    pub fn set_sync_notify_sink(
        &self,
        sink: Option<crate::sync_notify::SyncNotifySink>,
    ) {
        if let Ok(mut slot) = self.sync_notify_sink.write() {
            *slot = sink;
        }
    }

    /// Emit an actionable aggregated sync batch to the host if subscribed.
    /// Non-blocking and best-effort: failures are silently dropped.
    pub fn emit_sync_batch(&self, batch: crate::sync_notify::SyncBatchSummary) {
        let batch = batch.retain_actionable();
        if batch.is_empty() {
            return;
        }
        let Ok(slot) = self.sync_notify_sink.read() else {
            return;
        };
        if let Some(sink) = slot.as_ref() {
            // Stamps the clear epoch now, at emit time: a clear
            // landing while the batch sits in the channel drops
            // it at the consumer instead of resurrecting history.
            let _ = sink.send_sync_batch(batch);
        }
    }

    /// Emit a refused/failed playback launch to the host toast
    /// channel (local deviation P2-4). Best-effort: headless mode
    /// has no sender and the warn log remains the record.
    pub fn emit_playback_launch_failed(
        &self,
        media_title: String,
        outcome: crate::sync_notify::PlaybackLaunchOutcome,
    ) {
        let Ok(slot) = self.sync_notify_sink.read() else {
            return;
        };
        if let Some(sink) = slot.as_ref() {
            let _ = sink.send(
                crate::sync_notify::HostEvent::PlaybackLaunchFailed {
                    media_title,
                    outcome,
                },
            );
        }
    }

    /// Emit a silent new-episode toast to the host, at most
    /// once per `dedupe_key` per process (the seen set is
    /// capped; only the oldest keys are evicted). Returns
    /// whether the toast was actually handed to the host
    /// channel: headless mode (no sender) and a closed
    /// channel claim nothing, so a later call with a live
    /// host can still notify.
    pub fn emit_new_episode_available(
        &self,
        dedupe_key: &str,
        series_name: String,
        season_number: Option<i64>,
        episode_index: i64,
        play_target: crate::sync_notify::NewEpisodePlayTarget,
    ) -> bool {
        // Sender first: claiming the key with nowhere to
        // deliver would burn the once-per-process slot.
        let sink = {
            let Ok(slot) = self.sync_notify_sink.read() else {
                return false;
            };
            let Some(sink) = slot.as_ref() else {
                return false;
            };
            sink.clone()
        };
        {
            let mut seen = self
                .tail_notify_seen
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if seen.iter().any(|k| k == dedupe_key) {
                return false;
            }
            while seen.len() >= 256 {
                seen.pop_front();
            }
            seen.push_back(dedupe_key.to_owned());
        }
        if sink
            .send(crate::sync_notify::HostEvent::NewEpisodeAvailable {
                series_name,
                season_number,
                episode_index,
                play_target,
            })
            .is_err()
        {
            // Channel closed between the check and the
            // send: roll the claim back.
            let mut seen = self
                .tail_notify_seen
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            seen.retain(|k| k != dedupe_key);
            return false;
        }
        true
    }

    /// Atomically reserve the single-play gate: CAS
    /// `active_players` 0 -> 1 before any payload fetch,
    /// so a double-click (selector or toast, or one of
    /// each) cannot both pass the gate and issue two
    /// play requests while the first payload is still
    /// being built. The reservation is the count the
    /// playback chain decrements at player exit.
    /// Production callers should prefer
    /// [`Self::try_reserve_play_guard`], whose RAII
    /// guard releases on drop (including handler
    /// cancellation); direct users of this raw form
    /// must release a failed reservation themselves
    /// via [`Self::release_play_reservation`].
    pub fn try_reserve_play(&self) -> bool {
        self.active_players
            .compare_exchange(
                0,
                1,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .is_ok()
    }

    /// Release a reservation from [`Self::try_reserve_play`]
    /// that never reached the playback chain. Saturating
    /// as a backstop: a double release must never underflow
    /// the count and wedge the gate at 409 until restart
    /// (single ownership at the call sites is the primary
    /// guarantee; this only bounds the damage).
    pub fn release_play_reservation(&self) {
        let mut current = self
            .active_players
            .load(std::sync::atomic::Ordering::Acquire);
        loop {
            match self.active_players.compare_exchange_weak(
                current,
                current.saturating_sub(1),
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
    }

    /// Reserve the single-play gate as an RAII guard:
    /// dropping it releases the reservation (saturating),
    /// so a handler future dropped mid-await — browser
    /// tab closed, request cancelled, panic — cannot
    /// wedge the gate at 409 until restart. Call
    /// [`PlayReservationGuard::disarm`] once the playback
    /// chain has spawned and owns the count.
    pub fn try_reserve_play_guard(
        self: &SharedState,
    ) -> Option<PlayReservationGuard> {
        self.try_reserve_play().then(|| PlayReservationGuard {
            state: std::sync::Arc::downgrade(self),
            armed: true,
        })
    }

    /// Clone the current upstream HTTP client.
    ///
    /// Held behind an `RwLock` so a proxy-config reload can swap it; readers
    /// take a cheap clone (the inner reqwest clients are `Arc`-backed). A
    /// poisoned lock is recovered rather than panicking.
    #[must_use]
    pub fn http_client(&self) -> HttpClient {
        self.http_client
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Atomically reserve `key` for an in-flight watch-history sync within
    /// `window`.
    ///
    /// - When `window` is zero, throttling is disabled and a no-op guard is
    ///   returned without mutating `recent_syncs`.
    /// - Under the write lock, expired *committed* entries are pruned first.
    ///   Pending (in-flight) reservations never expire. If `key` still has a
    ///   pending entry or a committed entry within `window`, returns `None`.
    /// - Otherwise records `Instant::now()` and returns a [`SyncGuard`] that
    ///   rolls back the reservation on drop unless [`SyncGuard::commit`] is
    ///   called.
    /// - A poisoned lock fails open so a lock error never blocks legitimate
    ///   syncs.
    #[must_use]
    pub fn try_begin_sync(
        &self,
        key: &str,
        window: Duration,
    ) -> Option<SyncGuard> {
        self.try_begin_sync_at(key, window, Instant::now())
    }

    fn try_begin_sync_at(
        &self,
        key: &str,
        window: Duration,
        now: Instant,
    ) -> Option<SyncGuard> {
        if window.is_zero() {
            return Some(SyncGuard::noop());
        }
        let Ok(mut map) = self.recent_syncs.write() else {
            return Some(SyncGuard::noop());
        };
        map.retain(|_, entry| {
            entry.pending
                || now.saturating_duration_since(entry.at) < entry.window
        });
        if let Some(entry) = map.get(key)
            && (entry.pending
                || now.saturating_duration_since(entry.at) < window)
        {
            return None;
        }
        map.insert(
            key.to_owned(),
            RecentSyncEntry {
                at: now,
                window,
                pending: true,
            },
        );
        Some(SyncGuard {
            recent_syncs: Some(Arc::clone(&self.recent_syncs)),
            key: key.to_owned(),
            token: now,
            committed: false,
        })
    }

    /// Whether `key` is currently suppressed by the deterministic Bangumi
    /// `Unmatched` TTL cache.
    #[must_use]
    pub fn is_bangumi_unmatched(&self, key: &str) -> bool {
        self.is_bangumi_unmatched_at(key, Instant::now())
    }

    fn is_bangumi_unmatched_at(&self, key: &str, now: Instant) -> bool {
        let Ok(map) = self.bangumi_unmatched.read() else {
            return false;
        };
        map.get(key).is_some_and(|at| {
            now.saturating_duration_since(*at) < BANGUMI_UNMATCHED_TTL
        })
    }

    /// Record a deterministic Bangumi `Unmatched` result for `key` with TTL
    /// and bounded capacity.
    pub fn mark_bangumi_unmatched(&self, key: &str) {
        self.mark_bangumi_unmatched_at(key, Instant::now());
    }

    fn mark_bangumi_unmatched_at(&self, key: &str, now: Instant) {
        let Ok(mut map) = self.bangumi_unmatched.write() else {
            return;
        };
        map.retain(|_, at| {
            now.saturating_duration_since(*at) < BANGUMI_UNMATCHED_TTL
        });
        if map.len() >= BANGUMI_UNMATCHED_CAP
            && !map.contains_key(key)
            && let Some(oldest) =
                map.iter().min_by_key(|(_, at)| *at).map(|(k, _)| k.clone())
        {
            map.remove(&oldest);
        }
        map.insert(key.to_owned(), now);
    }

    /// Clear all cached Bangumi `Unmatched` entries (e.g. after editing
    /// `bangumi.subject_map`). Probe-rotation cursors reset with
    /// them: a settings change can make the head matchable again,
    /// so rotation restarts from the oldest episode.
    pub fn clear_bangumi_unmatched(&self) {
        if let Ok(mut map) = self.bangumi_unmatched.write() {
            map.clear();
        }
        if let Ok(mut map) = self.bangumi_probe_cursor.write() {
            map.clear();
        }
    }

    /// Last resolve-skip episode index probed for this series key,
    /// if any. Phase 2 anchor selection resumes after it.
    #[must_use]
    pub fn bangumi_probe_cursor(&self, key: &str) -> Option<i64> {
        let map = self.bangumi_probe_cursor.read().ok()?;
        map.get(key).map(|(ep, _)| *ep)
    }

    /// Record that `ep` was probed and resolve-skipped, advancing
    /// the series rotation cursor to it.
    pub fn mark_bangumi_probed(&self, key: &str, ep: i64) {
        let Ok(mut map) = self.bangumi_probe_cursor.write() else {
            return;
        };
        if map.len() >= BANGUMI_PROBE_CURSOR_CAP
            && !map.contains_key(key)
            && let Some(oldest) = map
                .iter()
                .min_by_key(|(_, (_, at))| *at)
                .map(|(k, _)| k.clone())
        {
            map.remove(&oldest);
        }
        map.insert(key.to_owned(), (ep, Instant::now()));
    }

    /// Return a cloned handle to the current shared Bangumi API read cache.
    #[must_use]
    pub fn bgm_read_cache(&self) -> etlp_sync::BgmReadCache {
        self.bgm_read_cache
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Replace the shared Bangumi API read cache with a fresh instance and
    /// return the previous handle so callers holding a `config` write lock
    /// can call `invalidate_all()` after releasing that lock.
    ///
    /// Lock order: acquire `config` before `bgm_read_cache` so auth updates
    /// pair credentials and cache handles atomically.
    #[must_use]
    pub fn replace_bgm_read_cache(&self) -> etlp_sync::BgmReadCache {
        let fresh = etlp_sync::new_bgm_read_cache();
        let mut guard = self
            .bgm_read_cache
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::replace(&mut *guard, fresh)
    }

    /// Replace the shared Bangumi API read cache with a fresh instance and
    /// invalidate the previous handle immediately.
    pub fn clear_bgm_read_cache(&self) {
        self.replace_bgm_read_cache().invalidate_all();
    }

    /// Reload the config file into memory, applying the cache side effects
    /// a Bangumi/TMDB change requires.
    ///
    /// Local deviation: every config hot-reload entry point must go through
    /// this helper — the play routes and the local selector's per-request
    /// reload alike. A bare `Config::reload()` in the selector (which polls
    /// `version` every 3 s while open) loaded a hand-edited
    /// `bangumi.username`/`access_token`/`subject_map` into memory first;
    /// the play path's snapshot compare then saw memory-new vs file-new,
    /// concluded nothing changed, and never swapped the read cache or
    /// cleared the unmatched negative cache, pairing new credentials with
    /// the previous account's cached reads.
    ///
    /// Semantics, identical for both callers:
    /// - The file is loaded and compared against the in-memory snapshot
    ///   while holding the `config` write lock, so the compare/assign/swap
    ///   sequence is atomic against concurrent reloads. Lock order is
    ///   `config` -> `bgm_read_cache` (swap inside the lock, so no reader
    ///   can pair new credentials with the old account's cache) and
    ///   `config` -> `last_config_reload_error`; the unmatched clear and
    ///   old-cache invalidation run after the config lock is released.
    ///   Callers must not hold the `config` lock when calling this.
    /// - A parse/IO failure — or a hand-edited illegal *enabled*
    ///   proxy, which the GUI write paths reject but a text editor
    ///   can still land — keeps the previous in-memory config
    ///   untouched and swaps/clears nothing, so a bad hand-edit
    ///   never breaks the local API or playback and never silently
    ///   flips sync/mpv traffic to direct connections; the failure
    ///   is logged once until the error changes or a reload
    ///   succeeds (see `last_config_reload_error`). A disabled
    ///   proxy's retained addresses are inert and reload normally.
    /// - An unchanged file costs only what the previous bare reload
    ///   already paid on every poll (read + TOML parse + assign) plus two
    ///   section equality compares and one uncontended read lock: no cache
    ///   swap, no negative-cache clear, no allocation for logging.
    #[must_use = "reload side effects are applied internally; bind the outcome or explicitly ignore it"]
    pub fn reload_config_from_disk(&self) -> ConfigReloadOutcome {
        let (outcome, old_bgm_cache, failure_to_log) = match self.config.write()
        {
            Ok(mut cfg) => match etlp_config::Config::load_file(cfg.path())
                .map_err(|e| e.to_string())
                .and_then(|new_cfg| {
                    etlp_config::validate_enabled_proxy_config(&new_cfg)
                        .map(|()| new_cfg)
                }) {
                Ok(new_cfg) => {
                    let bangumi_or_tmdb_changed = cfg.bangumi
                        != new_cfg.bangumi
                        || cfg.tmdb != new_cfg.tmdb;
                    let bangumi_auth_changed = cfg.bangumi.username
                        != new_cfg.bangumi.username
                        || cfg.bangumi.access_token
                            != new_cfg.bangumi.access_token;
                    *cfg = new_cfg;
                    let old_cache = if bangumi_auth_changed {
                        Some(self.replace_bgm_read_cache())
                    } else {
                        None
                    };
                    if bangumi_or_tmdb_changed {
                        // Changed-only: the selector polls every 3 s,
                        // so logging every successful reload would
                        // flood debug logs with no-ops.
                        debug!(
                            "config reloaded from {} \
                                 (bangumi/tmdb changed)",
                            cfg.path().display()
                        );
                    }
                    self.note_config_reload_success();
                    (
                        ConfigReloadOutcome {
                            reloaded: true,
                            bangumi_or_tmdb_changed,
                            bangumi_auth_changed,
                        },
                        old_cache,
                        None,
                    )
                }
                Err(e) => {
                    let message = format!(
                        "config reload failed; keeping existing \
                             in-memory config: {e}"
                    );
                    let to_log = self.note_config_reload_failure(message);
                    (ConfigReloadOutcome::default(), None, to_log)
                }
            },
            Err(e) => {
                let message = format!(
                    "config write lock poisoned; keeping existing \
                         in-memory config: {e}"
                );
                let to_log = self.note_config_reload_failure(message);
                (ConfigReloadOutcome::default(), None, to_log)
            }
        };
        // Config lock released: log, clear, and invalidate without holding
        // it, so a slow log subscriber or cache invalidation cannot block
        // config readers.
        if let Some(message) = failure_to_log {
            warn!("{message}");
        }
        if outcome.bangumi_or_tmdb_changed {
            self.clear_bangumi_unmatched();
        }
        if let Some(old) = old_bgm_cache {
            old.invalidate_all();
        }
        outcome
    }

    /// Record a reload failure; returns the message to log when it differs
    /// from the last logged failure, `None` for an identical repeat.
    fn note_config_reload_failure(&self, message: String) -> Option<String> {
        let mut last = self
            .last_config_reload_error
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if last.as_deref() == Some(message.as_str()) {
            return None;
        }
        *last = Some(message.clone());
        Some(message)
    }

    /// Clear the logged-failure marker after a successful reload so the
    /// next failure is logged again. Read-lock fast path keeps the
    /// unchanged 3 s poll off the write lock.
    fn note_config_reload_success(&self) {
        if self
            .last_config_reload_error
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_none()
        {
            return;
        }
        *self
            .last_config_reload_error
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    /// Look up whether `netloc` is known to support `AlternateMediaSources`.
    ///
    /// Returns `None` if not yet probed, if a cached `false` entry has expired,
    /// or if the lock is poisoned.
    #[must_use]
    pub fn alt_media_sources_supported(&self, netloc: &str) -> Option<bool> {
        const NEGATIVE_TTL: Duration = Duration::from_secs(600);
        self.alt_media_sources_support.read().ok().and_then(|map| {
            let &(supported, recorded_at) = map.get(netloc)?;
            if supported || recorded_at.elapsed() < NEGATIVE_TTL {
                Some(supported)
            } else {
                None
            }
        })
    }

    /// Cache whether `netloc` supports `AlternateMediaSources`.
    pub fn set_alt_media_sources_supported(
        &self,
        netloc: &str,
        supported: bool,
    ) {
        if let Ok(mut map) = self.alt_media_sources_support.write() {
            map.insert(netloc.to_owned(), (supported, Instant::now()));
        }
    }

    /// Record a freshly launched player session to memory and disk.
    ///
    /// Local deviation (P1-4): the write is serialized process-wide
    /// and merged against the on-disk map, so a second `AppState`
    /// instance (in-process restart) persisting from its own stale
    /// in-memory map cannot drop this session's record — or another
    /// instance's — from `active_sessions.json`. The instance map is
    /// then synced to the merged result. Session writes are rare
    /// (play start / settlement end), so the extra file read is
    /// negligible; no server requests are involved.
    pub fn save_active_session(&self, session: etlp_core::ActiveSession) {
        self.update_active_sessions(PendingSessionOp::Save(Box::new(session)));
    }

    /// Remove a finished player session from memory and disk.
    /// Serialized and disk-merged like [`Self::save_active_session`],
    /// so removing one session never resurrects another instance's
    /// already-removed session or drops its live one.
    pub fn remove_active_session(&self, session_id: usize) {
        self.update_active_sessions(PendingSessionOp::Remove(session_id));
    }

    /// Highest persisted/live session id known to this instance, for
    /// synchronous session-counter initialization (local deviation
    /// P2-4): a fresh process must not allocate id 0 while a
    /// persisted orphan session 0 is still recoverable.
    #[must_use]
    pub fn max_active_session_id(&self) -> Option<usize> {
        self.active_sessions
            .lock()
            .ok()
            .and_then(|map| map.keys().max().copied())
    }

    fn update_active_sessions(&self, op: PendingSessionOp) {
        self.update_active_sessions_with(op, Self::persist_sessions_to_disk);
    }

    fn update_active_sessions_with(
        &self,
        op: PendingSessionOp,
        persist: impl FnOnce(
            &std::path::Path,
            &HashMap<usize, etlp_core::ActiveSession>,
        ) -> std::io::Result<()>,
    ) {
        let _store_guard = session_store_lock()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut cache = session_store_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let base = match cache.get(&self.working_dir) {
            Some(map) => Some(map.clone()),
            None => match Self::load_active_sessions_checked(&self.working_dir)
            {
                Ok(map) => Some(map),
                Err(e) => {
                    // Local deviation (P2-5): a read/parse failure is
                    // not an empty store. Falling back to an empty
                    // base and persisting would wipe other
                    // instances' live records from the file. Apply
                    // the change to this instance's own map only and
                    // leave the file untouched; a later write retries
                    // once the file is readable again.
                    warn!(
                        "active session store unreadable ({e}); \
                         keeping change in memory only"
                    );
                    None
                }
            },
        };
        let Some(mut map) = base else {
            // Queue for replay once the file is readable again, and
            // apply to this instance's map now.
            if let Ok(mut own) = self.active_sessions.lock() {
                op.apply(&mut own);
            }
            session_store_pending()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .entry(self.working_dir.clone())
                .or_default()
                .push(op);
            return;
        };
        // Replay unreadable-period ops onto the recovered base
        // before the current op, in original order.
        if let Some(pending) = session_store_pending()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.working_dir)
        {
            for pending_op in &pending {
                pending_op.apply(&mut map);
            }
        }
        op.apply(&mut map);
        if let Err(e) = persist(&self.working_dir, &map) {
            // Local deviation (P2-5): keep the intended map as the
            // process-global merge base (below) so the stale file
            // cannot resurrect/drop records on the next write; that
            // write retries persisting the full intended map.
            warn!("active session store persist failed: {e}");
        }
        cache.insert(self.working_dir.clone(), map.clone());
        if let Ok(mut own) = self.active_sessions.lock() {
            *own = map;
        }
    }

    fn persist_sessions_to_disk(
        working_dir: &std::path::Path,
        map: &HashMap<usize, etlp_core::ActiveSession>,
    ) -> std::io::Result<()> {
        let path = working_dir.join("active_sessions.json");
        if map.is_empty() {
            return match std::fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e),
            };
        }
        let json =
            serde_json::to_string_pretty(map).map_err(std::io::Error::other)?;
        // Regular-file write: this runs under the session-store
        // lock, so a FIFO swapped in after the load must fail
        // fast instead of wedging every session update.
        etlp_core::write_regular_file(&path, json.as_bytes())
    }

    /// Load persisted active sessions, distinguishing a missing file
    /// (empty store) from a read/parse failure (local deviation
    /// P2-5). Callers that merge-and-persist must not treat the
    /// latter as empty.
    fn load_active_sessions_checked(
        working_dir: &std::path::Path,
    ) -> Result<HashMap<usize, etlp_core::ActiveSession>, String> {
        let path = working_dir.join("active_sessions.json");
        // Regular-file read: a FIFO store is a read failure
        // (below), not a blocking open at startup / under the
        // session-store lock.
        let data = match etlp_core::read_regular_file_to_string(&path) {
            Ok(data) => data,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(HashMap::new());
            }
            Err(e) => return Err(e.to_string()),
        };
        serde_json::from_str(&data).map_err(|e| e.to_string())
    }

    /// Load persisted active sessions from disk (used on startup).
    #[must_use]
    pub fn load_active_sessions_from_disk(
        working_dir: &std::path::Path,
    ) -> HashMap<usize, etlp_core::ActiveSession> {
        Self::load_active_sessions_checked(working_dir).unwrap_or_default()
    }
}

#[cfg(test)]
pub mod test_helpers {
    use etlp_config::Config;
    use etlp_download::{
        DEFAULT_MAX_CONCURRENT, DEFAULT_MAX_PER_DOMAIN, DownloadManager,
    };
    use etlp_net::HttpClientBuilder;
    use std::io::Write as _;
    use tempfile::TempDir;

    use super::{AppState, SharedState};
    use std::sync::Arc;

    /// Minimal TOML content sufficient for most route tests.
    pub const MINIMAL_TOML: &str = "\
[emby]\nplayer = \"mpv\"\n\
[dev]\nskip_certificate_verify = false\n\
[trakt]\nenable_host = \"\"\n\
";

    /// Build a test [`SharedState`] backed by a temp directory.
    ///
    /// Returns the state and the `TempDir` guard (dropped when test ends).
    pub fn test_state() -> (SharedState, TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let toml_path = dir.path().join("config.toml");
        {
            let mut f = std::fs::File::create(&toml_path).expect("create toml");
            f.write_all(MINIMAL_TOML.as_bytes()).expect("write toml");
        }
        let config = Config::load_file(&toml_path).expect("load config");
        let client =
            reqwest::Client::builder().build().expect("reqwest client");
        let dl_manager = DownloadManager::new(
            dir.path().to_path_buf(),
            0,
            DEFAULT_MAX_CONCURRENT,
            DEFAULT_MAX_PER_DOMAIN,
            client,
        );
        let http_client =
            HttpClientBuilder::new().build().expect("http client");
        let state = Arc::new(AppState::new(
            config,
            dl_manager,
            http_client,
            dir.path().to_path_buf(),
        ));
        (state, dir)
    }
}

#[cfg(test)]
mod tests {
    use super::test_helpers::test_state;
    use std::time::Duration;
    use std::time::Instant;

    #[test]
    fn bangumi_unmatched_ttl_and_clear() {
        let (state, _dir) = test_state();
        let t0 = Instant::now();

        assert!(!state.is_bangumi_unmatched_at("bangumi:movie:h:1", t0));
        state.mark_bangumi_unmatched_at("bangumi:movie:h:1", t0);
        assert!(state.is_bangumi_unmatched_at(
            "bangumi:movie:h:1",
            t0 + Duration::from_secs(60)
        ));
        // Expires after 30 minutes.
        assert!(!state.is_bangumi_unmatched_at(
            "bangumi:movie:h:1",
            t0 + super::BANGUMI_UNMATCHED_TTL
        ));

        // Explicit invalidation clears active entries immediately.
        state.clear_bangumi_unmatched();
        assert!(!state.is_bangumi_unmatched_at("bangumi:movie:h:1", t0));
    }

    #[test]
    fn play_reservation_guard_releases_on_drop_until_disarmed() {
        use std::sync::atomic::Ordering;
        let (state, _dir) = test_state();
        // Dropped armed (handler cancelled mid-await):
        // the gate frees itself.
        let guard = state.try_reserve_play_guard().expect("reserve");
        assert!(state.try_reserve_play_guard().is_none());
        drop(guard);
        assert_eq!(state.active_players.load(Ordering::Acquire), 0);
        // Disarmed (chain spawned and owns the count):
        // drop releases nothing.
        let mut guard = state.try_reserve_play_guard().expect("reserve");
        guard.disarm();
        drop(guard);
        assert_eq!(state.active_players.load(Ordering::Acquire), 1);
        state.release_play_reservation();
    }

    #[test]
    fn new_episode_dedupe_claims_only_on_delivery() {
        let (state, _dir) = test_state();
        let target = crate::sync_notify::NewEpisodePlayTarget {
            server: "http://h".into(),
            user_id: "ua".into(),
            episode_id: "e13".into(),
        };
        // Headless: nothing delivered, key not burned.
        assert!(!state.emit_new_episode_available(
            "k1",
            "Show".into(),
            Some(1),
            13,
            target.clone(),
        ));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        *state.sync_notify_sink.write().expect("sink slot") =
            Some(crate::sync_notify::SyncNotifySink::new(
                tx,
                crate::sync_notify::SyncHistoryEpoch::default(),
            ));
        // Same key now delivers; second call dedupes.
        assert!(state.emit_new_episode_available(
            "k1",
            "Show".into(),
            Some(1),
            13,
            target.clone(),
        ));
        assert!(rx.try_recv().is_ok());
        assert!(!state.emit_new_episode_available(
            "k1",
            "Show".into(),
            Some(1),
            13,
            target,
        ));
    }

    #[test]
    fn new_episode_send_failure_rolls_back_claim() {
        let (state, _dir) = test_state();
        let target = crate::sync_notify::NewEpisodePlayTarget {
            server: "http://h".into(),
            user_id: "ua".into(),
            episode_id: "e13".into(),
        };
        // Sender installed but receiver already gone:
        // the send fails and must not burn the key.
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        drop(rx);
        *state.sync_notify_sink.write().expect("sink slot") =
            Some(crate::sync_notify::SyncNotifySink::new(
                tx,
                crate::sync_notify::SyncHistoryEpoch::default(),
            ));
        assert!(!state.emit_new_episode_available(
            "k1",
            "Show".into(),
            Some(1),
            13,
            target.clone(),
        ));
        // A later live host can still deliver the same key.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        *state.sync_notify_sink.write().expect("sink slot") =
            Some(crate::sync_notify::SyncNotifySink::new(
                tx,
                crate::sync_notify::SyncHistoryEpoch::default(),
            ));
        assert!(state.emit_new_episode_available(
            "k1",
            "Show".into(),
            Some(1),
            13,
            target,
        ));
        assert!(rx.try_recv().is_ok());
    }

    #[test]
    fn sync_batch_enqueued_before_clear_is_dropped_on_receive() {
        // Local deviation, discriminating order: emit (enqueue)
        // -> clear -> receive. The batch must carry the pre-clear
        // epoch stamped at emit time; capturing the epoch at
        // receive time (the old consumer behaviour) would stamp
        // the post-clear epoch and resurrect the batch in the
        // JSONL file and memory. A batch emitted after the clear
        // still lands.
        use crate::sync_notify::{
            HostEvent, SyncBatchSummary, SyncHistoryStore, SyncNotifySink,
            SyncOutcome, SyncPlatform, SyncPlatformResult, SyncRecord,
        };
        let (state, dir) = test_state();
        let mut store = SyncHistoryStore::new(dir.path().to_path_buf());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        state.set_sync_notify_sink(Some(SyncNotifySink::new(
            tx,
            store.epoch_handle(),
        )));
        let batch = |id: u64| SyncBatchSummary {
            timestamp_ms: id,
            items: vec![SyncRecord {
                id,
                timestamp_ms: id,
                title: format!("Show {id}"),
                series_title: format!("Show {id}"),
                season_label: None,
                watched_summary: "E1".to_owned(),
                backfill_count: 0,
                is_movie: false,
                results: vec![SyncPlatformResult {
                    platform: SyncPlatform::Bangumi,
                    outcome: SyncOutcome::Failed {
                        target_title: format!("Show {id}"),
                        reason: "x".to_owned(),
                        url: None,
                        open_mapping: false,
                        mapping_hint: None,
                        search_url: None,
                    },
                }],
                bangumi_diagnostic: None,
                playback: None,
            }],
        };
        // Enqueued before the clear, received after it.
        state.emit_sync_batch(batch(1));
        store.clear().expect("clear history");
        let event = rx.try_recv().expect("queued batch");
        let HostEvent::SyncBatch {
            batch: received,
            history_epoch,
        } = event
        else {
            panic!("expected a sync batch, got {event:?}");
        };
        assert_ne!(
            history_epoch,
            store.epoch(),
            "stamp must predate the clear, not the receive"
        );
        assert!(
            !store
                .append_batch_if_epoch(&received, history_epoch)
                .expect("append check"),
            "pre-clear batch must be dropped, not resurrected"
        );
        assert!(store.load_recent(20).is_empty());
        // Emitted after the clear: stamped fresh, lands normally.
        state.emit_sync_batch(batch(2));
        let event = rx.try_recv().expect("post-clear batch");
        let HostEvent::SyncBatch {
            batch: received,
            history_epoch,
        } = event
        else {
            panic!("expected a sync batch, got {event:?}");
        };
        assert_eq!(history_epoch, store.epoch());
        assert!(
            store
                .append_batch_if_epoch(&received, history_epoch)
                .expect("append")
        );
        let loaded: Vec<u64> =
            store.load_recent(20).iter().map(|r| r.id).collect();
        assert_eq!(loaded, vec![2]);
    }

    #[test]
    fn bangumi_probe_cursor_advances_and_clears_with_unmatched() {
        let (state, _dir) = test_state();
        assert_eq!(state.bangumi_probe_cursor("k"), None);
        state.mark_bangumi_probed("k", 64);
        assert_eq!(state.bangumi_probe_cursor("k"), Some(64));
        state.mark_bangumi_probed("k", 128);
        assert_eq!(state.bangumi_probe_cursor("k"), Some(128));
        // Settings-change invalidation resets rotation too.
        state.clear_bangumi_unmatched();
        assert_eq!(state.bangumi_probe_cursor("k"), None);
    }

    #[test]
    fn try_begin_sync_atomic_guard_lifecycle() {
        let (state, _dir) = test_state();

        // First reservation succeeds; concurrent second attempt is rejected.
        let guard = state.try_begin_sync("ep1", Duration::MAX);
        assert!(guard.is_some());
        assert!(state.try_begin_sync("ep1", Duration::MAX).is_none());

        // Different key is unaffected.
        let other = state.try_begin_sync("ep2", Duration::MAX);
        assert!(other.is_some());
        drop(other);

        // Dropping without commit rolls back the slot immediately.
        drop(guard);
        let guard2 = state.try_begin_sync("ep1", Duration::MAX);
        assert!(guard2.is_some());

        // Committing keeps the slot occupied within the window.
        if let Some(g) = guard2 {
            g.commit();
        }
        assert!(state.try_begin_sync("ep1", Duration::MAX).is_none());

        // Duration::ZERO bypasses throttling without evicting committed keys.
        assert!(state.try_begin_sync("ep1", Duration::ZERO).is_some());
        assert!(state.try_begin_sync("ep1", Duration::MAX).is_none());
    }

    #[test]
    fn try_begin_sync_pending_does_not_expire_and_commit_refreshes_window() {
        let (state, _dir) = test_state();
        let window = Duration::from_secs(10);
        let t0 = Instant::now();

        let guard = state
            .try_begin_sync_at("ep", window, t0)
            .expect("first reservation");
        // In-flight reservation must still block after the nominal window has
        // elapsed; otherwise a slow sync can be started twice concurrently.
        assert!(
            state
                .try_begin_sync_at("ep", window, t0 + Duration::from_secs(60))
                .is_none()
        );

        // Committing moves the throttle timestamp to completion time.
        guard.commit_at(t0 + Duration::from_secs(5));
        assert!(
            state
                .try_begin_sync_at("ep", window, t0 + Duration::from_secs(12))
                .is_none()
        );
        assert!(
            state
                .try_begin_sync_at("ep", window, t0 + Duration::from_secs(15))
                .is_some()
        );
    }

    #[test]
    fn alt_media_sources_support_caches_per_netloc() {
        let (state, _dir) = test_state();

        assert_eq!(state.alt_media_sources_supported("emby.a:8096"), None);
        assert_eq!(state.alt_media_sources_supported("emby.b:8096"), None);

        state.set_alt_media_sources_supported("emby.a:8096", false);
        state.set_alt_media_sources_supported("emby.b:8096", true);

        assert_eq!(
            state.alt_media_sources_supported("emby.a:8096"),
            Some(false)
        );
        assert_eq!(
            state.alt_media_sources_supported("emby.b:8096"),
            Some(true)
        );
        assert_eq!(state.alt_media_sources_supported("emby.c:8096"), None);
    }

    #[test]
    fn trakt_pkce_register_take_ttl_and_bound() {
        let (state, _dir) = test_state();
        let t0 = std::time::Instant::now();

        state.register_trakt_pkce_at(
            "st1".into(),
            "ver1".into(),
            "http://localhost:58000/trakt_auth".into(),
            t0,
        );
        // Debug representation must never leak code_verifier.
        let taken =
            state.take_trakt_pkce_at("st1", t0 + Duration::from_secs(5));
        let entry = taken.expect("valid state should be taken");
        assert_eq!(entry.code_verifier, "ver1");
        assert!(!format!("{entry:?}").contains("ver1"));

        // Replay must fail closed.
        assert!(
            state
                .take_trakt_pkce_at("st1", t0 + Duration::from_secs(6))
                .is_none()
        );

        // Expired entry must not be returned.
        state.register_trakt_pkce_at(
            "st_exp".into(),
            "ver_exp".into(),
            "http://localhost:58000/trakt_auth".into(),
            t0,
        );
        assert!(
            state
                .take_trakt_pkce_at(
                    "st_exp",
                    t0 + super::TRAKT_PKCE_TTL + Duration::from_secs(1),
                )
                .is_none()
        );

        // Capacity bound evicts the oldest entry.
        for i in 0..=super::TRAKT_PKCE_MAX_ENTRIES {
            state.register_trakt_pkce_at(
                format!("k{i}"),
                format!("v{i}"),
                "http://localhost:58000/trakt_auth".into(),
                t0 + Duration::from_secs(i as u64),
            );
        }
        assert!(
            state
                .take_trakt_pkce_at("k0", t0 + Duration::from_secs(20))
                .is_none(),
            "oldest entry should have been evicted"
        );
        assert!(
            state
                .take_trakt_pkce_at(
                    &format!("k{}", super::TRAKT_PKCE_MAX_ENTRIES),
                    t0 + Duration::from_secs(20),
                )
                .is_some(),
            "newest entry should be retained"
        );
    }

    #[tokio::test]
    async fn bgm_read_cache_shares_entries_across_api_instances()
    -> Result<(), Box<dyn std::error::Error>> {
        let (state, _dir) = test_state();
        let (other_state, _other_dir) = test_state();
        let proxy = etlp_sync::SyncProxy::default();
        let old_cache = state.bgm_read_cache();
        let api1 = etlp_sync::BangumiApi::new(
            "u",
            "t",
            false,
            etlp_sync::BangumiApi::DEFAULT_BASE_URL,
            old_cache.clone(),
            proxy.clone(),
        )?;
        let api2 = etlp_sync::BangumiApi::new(
            "u",
            "t",
            false,
            etlp_sync::BangumiApi::DEFAULT_BASE_URL,
            state.bgm_read_cache(),
            proxy.clone(),
        )?;
        let other_api = etlp_sync::BangumiApi::new(
            "u",
            "t",
            false,
            etlp_sync::BangumiApi::DEFAULT_BASE_URL,
            other_state.bgm_read_cache(),
            proxy.clone(),
        )?;

        assert_eq!(api1.cached_subject_title(420628).await, None);
        old_cache
            .insert(
                std::sync::Arc::from("subject:420628"),
                serde_json::json!({
                    "id": 420628,
                    "name": "Kusuriya no Hitorigoto",
                    "name_cn": "药屋少女的呢喃",
                }),
            )
            .await;

        assert_eq!(
            api1.cached_subject_title(420628).await.as_deref(),
            Some("药屋少女的呢喃")
        );
        assert_eq!(
            api2.cached_subject_title(420628).await.as_deref(),
            Some("药屋少女的呢喃")
        );
        // Separate AppState instances must not share cache entries.
        assert_eq!(other_api.cached_subject_title(420628).await, None);

        // Swapping replaces the handle with a fresh cache instance, avoiding
        // both late backfills from old handles and moka same-tick edge cases.
        state.clear_bgm_read_cache();
        let new_cache = state.bgm_read_cache();
        let api_after = etlp_sync::BangumiApi::new(
            "u2",
            "t2",
            false,
            etlp_sync::BangumiApi::DEFAULT_BASE_URL,
            new_cache.clone(),
            proxy,
        )?;
        assert_eq!(api_after.cached_subject_title(420628).await, None);

        // A late insert into the previous handle must not appear in the new one.
        old_cache
            .insert(
                std::sync::Arc::from("subject:999999"),
                serde_json::json!({
                    "id": 999999,
                    "name": "OldAccountOnly",
                    "name_cn": "旧账号条目",
                }),
            )
            .await;
        assert_eq!(api_after.cached_subject_title(999999).await, None);

        // New entries inserted into the swapped handle are isolated from old_cache.
        new_cache
            .insert(
                std::sync::Arc::from("subject:888888"),
                serde_json::json!({
                    "id": 888888,
                    "name": "NewAccountEntry",
                    "name_cn": "新账号条目",
                }),
            )
            .await;
        assert_eq!(
            api_after.cached_subject_title(888888).await.as_deref(),
            Some("新账号条目")
        );
        assert_eq!(api1.cached_subject_title(888888).await, None);
        Ok(())
    }

    async fn seed_bgm_entry(cache: &etlp_sync::BgmReadCache) {
        cache
            .insert(
                std::sync::Arc::from("subject:1"),
                serde_json::json!({"id": 1}),
            )
            .await;
    }

    async fn bgm_entry(
        cache: &etlp_sync::BgmReadCache,
    ) -> Option<serde_json::Value> {
        cache.get(&std::sync::Arc::<str>::from("subject:1")).await
    }

    #[tokio::test]
    async fn reload_config_from_disk_auth_change_swaps_cache_and_clears_unmatched()
    -> Result<(), Box<dyn std::error::Error>> {
        let (state, dir) = test_state();
        let config_path = dir.path().join("config.toml");
        let original = std::fs::read_to_string(&config_path)?;
        let key = "bangumi:series:h:1";
        let cache_before = state.bgm_read_cache();
        seed_bgm_entry(&cache_before).await;
        state.mark_bangumi_unmatched(key);

        // Hand-edit credentials + subject_map while the selector polls:
        // whichever entry point reloads first must apply the side effects.
        std::fs::write(
            &config_path,
            format!(
                "{original}\n[bangumi]\nusername = \"new-user\"\n\
                 access_token = \"new-token\"\n\
                 subject_map = [\"tmdb:1|type:tv -> bgm:2\"]\n"
            ),
        )?;
        let outcome = state.reload_config_from_disk();

        assert_eq!(
            outcome,
            super::ConfigReloadOutcome {
                reloaded: true,
                bangumi_or_tmdb_changed: true,
                bangumi_auth_changed: true,
            }
        );
        {
            let cfg = state.config.read().expect("config lock");
            assert_eq!(cfg.bangumi.username, "new-user");
            assert_eq!(cfg.bangumi.access_token, "new-token");
            assert_eq!(cfg.bangumi.subject_map.len(), 1);
        }
        let cache_after = state.bgm_read_cache();
        assert!(
            !std::sync::Arc::ptr_eq(&cache_before, &cache_after),
            "auth change must swap the Bangumi read cache"
        );
        assert_eq!(
            bgm_entry(&cache_after).await,
            None,
            "new account must not see the old account's cached reads"
        );
        assert!(
            !state.is_bangumi_unmatched(key),
            "auth/subject_map change must clear the negative cache"
        );

        // The play-path reload that follows sees no further change and
        // must not swap or clear again.
        state.mark_bangumi_unmatched(key);
        seed_bgm_entry(&cache_after).await;
        let play_outcome = state.reload_config_from_disk();
        assert_eq!(
            play_outcome,
            super::ConfigReloadOutcome {
                reloaded: true,
                bangumi_or_tmdb_changed: false,
                bangumi_auth_changed: false,
            }
        );
        assert!(std::sync::Arc::ptr_eq(
            &cache_after,
            &state.bgm_read_cache()
        ));
        assert!(state.is_bangumi_unmatched(key));
        assert!(bgm_entry(&cache_after).await.is_some());
        Ok(())
    }

    #[tokio::test]
    async fn reload_config_from_disk_unchanged_preserves_cache_and_unmatched()
    -> Result<(), Box<dyn std::error::Error>> {
        let (state, _dir) = test_state();
        let key = "bangumi:series:h:1";
        let cache_before = state.bgm_read_cache();
        seed_bgm_entry(&cache_before).await;
        state.mark_bangumi_unmatched(key);

        // The 3 s selector poll with an untouched file: no swap, no clear.
        for _ in 0..3 {
            let outcome = state.reload_config_from_disk();
            assert_eq!(
                outcome,
                super::ConfigReloadOutcome {
                    reloaded: true,
                    bangumi_or_tmdb_changed: false,
                    bangumi_auth_changed: false,
                }
            );
        }
        assert!(
            std::sync::Arc::ptr_eq(&cache_before, &state.bgm_read_cache()),
            "unchanged poll must preserve cache identity"
        );
        assert!(
            bgm_entry(&cache_before).await.is_some(),
            "unchanged poll must preserve cache contents"
        );
        assert!(
            state.is_bangumi_unmatched(key),
            "unchanged poll must preserve the negative cache"
        );
        Ok(())
    }

    #[tokio::test]
    async fn reload_config_from_disk_subject_map_only_clears_unmatched_without_swap()
    -> Result<(), Box<dyn std::error::Error>> {
        let (state, dir) = test_state();
        let config_path = dir.path().join("config.toml");
        let original = std::fs::read_to_string(&config_path)?;
        let key = "bangumi:series:h:1";
        let cache_before = state.bgm_read_cache();
        seed_bgm_entry(&cache_before).await;
        state.mark_bangumi_unmatched(key);

        std::fs::write(
            &config_path,
            format!(
                "{original}\n[bangumi]\n\
                 subject_map = [\"tmdb:1|type:tv -> bgm:2\"]\n"
            ),
        )?;
        let outcome = state.reload_config_from_disk();

        assert_eq!(
            outcome,
            super::ConfigReloadOutcome {
                reloaded: true,
                bangumi_or_tmdb_changed: true,
                bangumi_auth_changed: false,
            }
        );
        assert!(
            std::sync::Arc::ptr_eq(&cache_before, &state.bgm_read_cache()),
            "subject_map-only change must not swap the read cache"
        );
        assert!(bgm_entry(&cache_before).await.is_some());
        assert!(
            !state.is_bangumi_unmatched(key),
            "subject_map change must clear the negative cache"
        );
        Ok(())
    }

    #[tokio::test]
    async fn reload_config_from_disk_bad_hand_edit_keeps_old_config_and_caches()
    -> Result<(), Box<dyn std::error::Error>> {
        let (state, dir) = test_state();
        let config_path = dir.path().join("config.toml");
        let original = std::fs::read_to_string(&config_path)?;
        let key = "bangumi:series:h:1";

        std::fs::write(
            &config_path,
            format!(
                "{original}\n[bangumi]\nusername = \"old-user\"\n\
                 access_token = \"old-token\"\n"
            ),
        )?;
        let _ = state.reload_config_from_disk();
        let cache_before = state.bgm_read_cache();
        seed_bgm_entry(&cache_before).await;
        state.mark_bangumi_unmatched(key);

        // Broken hand-edit: previous config and both caches stay intact,
        // however often the selector polls.
        std::fs::write(&config_path, "[bangumi\naccess_token = ")?;
        for _ in 0..3 {
            assert_eq!(
                state.reload_config_from_disk(),
                super::ConfigReloadOutcome::default()
            );
        }
        {
            let cfg = state.config.read().expect("config lock");
            assert_eq!(cfg.bangumi.username, "old-user");
            assert_eq!(cfg.bangumi.access_token, "old-token");
        }
        assert!(std::sync::Arc::ptr_eq(
            &cache_before,
            &state.bgm_read_cache()
        ));
        assert!(bgm_entry(&cache_before).await.is_some());
        assert!(state.is_bangumi_unmatched(key));

        // Fixing the file recovers on the next reload, auth swap included.
        std::fs::write(
            &config_path,
            format!(
                "{original}\n[bangumi]\nusername = \"new-user\"\n\
                 access_token = \"new-token\"\n"
            ),
        )?;
        let outcome = state.reload_config_from_disk();
        assert!(outcome.reloaded && outcome.bangumi_auth_changed);
        assert!(!std::sync::Arc::ptr_eq(
            &cache_before,
            &state.bgm_read_cache()
        ));
        assert!(!state.is_bangumi_unmatched(key));
        Ok(())
    }

    #[tokio::test]
    async fn reload_config_from_disk_illegal_enabled_proxy_keeps_old_config()
    -> Result<(), Box<dyn std::error::Error>> {
        let (state, dir) = test_state();
        let config_path = dir.path().join("config.toml");
        let key = "bangumi:series:h:1";
        let cache_before = state.bgm_read_cache();
        seed_bgm_entry(&cache_before).await;
        state.mark_bangumi_unmatched(key);

        // Hand-edit an illegal enabled proxy together with a
        // Bangumi auth change: neither may be adopted — the old
        // config, read cache, and negative cache all stay, however
        // often the selector polls, instead of silently flipping
        // sync/mpv traffic to direct connections.
        let illegal = "[emby]\nplayer = \"mpv\"\n\
            [dev]\n\
            proxy_http = \"socks5://127.0.0.1:1080\"\n\
            proxy_enabled = true\n\
            [bangumi]\nusername = \"new-user\"\n"
            .to_owned();
        std::fs::write(&config_path, &illegal)?;
        for _ in 0..3 {
            assert_eq!(
                state.reload_config_from_disk(),
                super::ConfigReloadOutcome::default()
            );
        }
        {
            let cfg = state.config.read().expect("config lock");
            assert_ne!(cfg.bangumi.username, "new-user");
            assert!(!cfg.dev.proxy_enabled);
            assert_eq!(cfg.dev.proxy_http, None);
        }
        assert!(std::sync::Arc::ptr_eq(
            &cache_before,
            &state.bgm_read_cache()
        ));
        assert!(bgm_entry(&cache_before).await.is_some());
        assert!(state.is_bangumi_unmatched(key));

        // The same address retained while disabled is inert and
        // reloads normally, auth change included.
        std::fs::write(
            &config_path,
            illegal.replace("proxy_enabled = true", "proxy_enabled = false"),
        )?;
        let outcome = state.reload_config_from_disk();
        assert!(outcome.reloaded && outcome.bangumi_or_tmdb_changed);
        {
            let cfg = state.config.read().expect("config lock");
            assert_eq!(cfg.bangumi.username, "new-user");
            assert!(!cfg.dev.proxy_enabled);
        }

        // Fixing the address and re-enabling adopts the proxy.
        std::fs::write(
            &config_path,
            illegal.replace("socks5://127.0.0.1:1080", "http://127.0.0.1:7890"),
        )?;
        let outcome = state.reload_config_from_disk();
        assert!(outcome.reloaded);
        let cfg = state.config.read().expect("config lock");
        assert!(cfg.dev.proxy_enabled);
        assert_eq!(
            cfg.dev.proxy_http.as_deref(),
            Some("http://127.0.0.1:7890")
        );
        Ok(())
    }

    /// Local deviation: the settlement lock (and queue registry) is
    /// process-global, so two `AppState` instances — e.g. before and
    /// after an in-process server restart — serialize settlements
    /// against each other instead of overlapping.
    #[tokio::test]
    async fn settlement_lock_shared_across_app_states() {
        let (state_a, _dir_a) = test_state();
        let (state_b, _dir_b) = test_state();
        assert!(std::sync::Arc::ptr_eq(
            &state_a.settlement_lock,
            &state_b.settlement_lock
        ));
        assert!(std::sync::Arc::ptr_eq(
            &state_a.settlement_queue,
            &state_b.settlement_queue
        ));
        // Holding it via one instance blocks acquisition via the other.
        let guard = state_a.settlement_lock.lock().await;
        assert!(state_b.settlement_lock.try_lock().is_err());
        drop(guard);
        assert!(state_b.settlement_lock.try_lock().is_ok());
    }

    /// Local deviation: the settlement queue is bounded and
    /// coalesces duplicate keys; a ticket's drop dequeues.
    #[test]
    fn settlement_queue_bound_and_coalesce() {
        let queue = std::sync::Arc::new(super::SettlementQueue::new(2));
        let first = queue.try_enqueue("intent:1").expect("first fits");
        assert!(queue.contains("intent:1"));
        assert!(!queue.contains("intent:3"));
        // Same key again coalesces into the pending task.
        assert!(queue.try_enqueue("intent:1").is_none());
        let second = queue.try_enqueue("intent:2").expect("second fits");
        assert_eq!(queue.depth(), 2);
        // At capacity: a new key is refused (its persisted intent is
        // replayed on drain/startup instead of spawning a task).
        assert!(queue.try_enqueue("intent:3").is_none());
        assert_eq!(queue.depth(), 2);
        // Dequeue frees a slot and the key can enqueue again.
        drop(first);
        assert_eq!(queue.depth(), 1);
        let third = queue.try_enqueue("intent:3").expect("slot freed");
        assert_eq!(queue.depth(), 2);
        drop(second);
        drop(third);
        assert_eq!(queue.depth(), 0);
    }

    /// Local deviation (P1-4): a live session can be claimed by
    /// exactly one manager — a second claim on the same id, or on
    /// the same IPC pipe under a different id (static pipe), is
    /// rejected — and dropping the claim releases both halves so a
    /// later manager (next play / later recovery) can claim again.
    /// Ids/paths are unique to this test because the registry is
    /// process-global and tests run in parallel.
    #[test]
    fn live_session_claim_rejects_second_and_releases_on_drop() {
        use std::path::Path;
        let pipe = Path::new("/tmp/etlp-claim-test-41a2.sock");
        let other_pipe = Path::new("/tmp/etlp-claim-test-41a2-other.sock");
        let claim = super::try_claim_live_session(9_410_201, Some(pipe))
            .expect("first claim succeeds");
        // Same session identity again: rejected.
        assert!(super::try_claim_live_session(9_410_201, Some(pipe)).is_none());
        // Same id, different pipe (restart counter race): rejected.
        assert!(
            super::try_claim_live_session(9_410_201, Some(other_pipe))
                .is_none()
        );
        // Same pipe, different id (static IPC pipe): rejected.
        assert!(super::try_claim_live_session(9_410_202, Some(pipe)).is_none());
        // Id-only claim (non-mpv) on the claimed id: rejected; an
        // unrelated id+pipe pair is unaffected.
        assert!(super::try_claim_live_session(9_410_201, None).is_none());
        let unrelated =
            super::try_claim_live_session(9_410_203, Some(other_pipe))
                .expect("unrelated session claims fine");
        drop(unrelated);
        // Local deviation (P2-4): releasing the pipe half alone
        // lets the next play claim the static pipe while the
        // session id stays claimed through writeback.
        let mut claim = claim;
        claim.release_ipc();
        let next_on_pipe = super::try_claim_live_session(9_410_204, Some(pipe))
            .expect("pipe claimable after release_ipc");
        assert!(super::try_claim_live_session(9_410_201, None).is_none());
        drop(next_on_pipe);

        // Release on drop: the same identity can be claimed again.
        drop(claim);
        let reclaim = super::try_claim_live_session(9_410_201, Some(pipe))
            .expect("claim after release succeeds");
        drop(reclaim);
        assert!(super::try_claim_live_session(9_410_202, Some(pipe)).is_some());
    }

    /// Local deviation (P1-4): session-store writes merge against
    /// disk under the process-global lock, so two `AppState`
    /// instances sharing one working dir (in-process restart) do
    /// not drop each other's live records or resurrect removed
    /// ones when persisting from stale in-memory maps.
    #[test]
    fn session_store_writes_merge_across_app_states()
    -> Result<(), Box<dyn std::error::Error>> {
        use etlp_download::{
            DEFAULT_MAX_CONCURRENT, DEFAULT_MAX_PER_DOMAIN, DownloadManager,
        };
        use etlp_net::HttpClientBuilder;

        let (state_a, dir) = test_state();
        let session = |session_id: usize| etlp_core::ActiveSession {
            session_id,
            ipc_path: format!("/tmp/etlp-store-test-{session_id}.sock").into(),
            player_kind: etlp_core::PlayerKind::Mpv,
            data: etlp_core::PlaybackData::default(),
            episode_list: Vec::new(),
            ordered_episodes: Vec::new(),
            disable_progress_report: false,
            created_at: None,
        };
        state_a.save_active_session(session(1));

        // Second instance over the same dir, as after an in-process
        // restart; its in-memory map starts from disk ({1}).
        let config =
            etlp_config::Config::load_file(&dir.path().join("config.toml"))?;
        let client = reqwest::Client::builder().build()?;
        let state_b = std::sync::Arc::new(super::AppState::new(
            config,
            DownloadManager::new(
                dir.path().to_path_buf(),
                0,
                DEFAULT_MAX_CONCURRENT,
                DEFAULT_MAX_PER_DOMAIN,
                client,
            ),
            HttpClientBuilder::new().build()?,
            dir.path().to_path_buf(),
        ));

        // A saves another session after B was constructed; B's map
        // is now stale ({1}). B saving must not drop A's record.
        state_a.save_active_session(session(2));
        state_b.save_active_session(session(3));
        let on_disk =
            super::AppState::load_active_sessions_from_disk(dir.path());
        assert_eq!(on_disk.len(), 3, "no live record dropped: {on_disk:?}");
        assert!(on_disk.contains_key(&2));

        // A removes 2; B (stale map still holding 2) removing 1
        // must not resurrect 2.
        state_a.remove_active_session(2);
        state_b.remove_active_session(1);
        let on_disk =
            super::AppState::load_active_sessions_from_disk(dir.path());
        assert_eq!(on_disk.len(), 1, "removed record resurrected");
        assert!(on_disk.contains_key(&3));
        Ok(())
    }

    fn store_test_session(session_id: usize) -> etlp_core::ActiveSession {
        etlp_core::ActiveSession {
            session_id,
            ipc_path: format!("/tmp/etlp-store-test-{session_id}.sock").into(),
            player_kind: etlp_core::PlayerKind::Mpv,
            data: etlp_core::PlaybackData::default(),
            episode_list: Vec::new(),
            ordered_episodes: Vec::new(),
            disable_progress_report: false,
            created_at: None,
        }
    }

    /// Local deviation (P2-5): an unreadable/corrupt store file is
    /// not an empty store — a save must not persist an own-map-only
    /// file over other instances' live records.
    #[test]
    fn session_store_corrupt_file_is_not_overwritten() {
        let (state, dir) = test_state();
        let path = dir.path().join("active_sessions.json");
        std::fs::write(&path, "{not json").expect("write corrupt store");
        state.save_active_session(store_test_session(7));
        assert_eq!(
            std::fs::read_to_string(&path).expect("read store"),
            "{not json",
            "corrupt store must be left untouched"
        );
        // The change still lands in this instance's memory.
        assert_eq!(state.max_active_session_id(), Some(7));
    }

    /// Non-regular-file closure: a FIFO `active_sessions.json`
    /// is a read failure (not an empty store, not a blocking
    /// open at startup / under the session-store lock), and a
    /// persist onto a FIFO fails fast. Thread + timeout so a
    /// regression fails instead of hanging the suite.
    #[cfg(unix)]
    #[test]
    fn session_store_fifo_file_fails_fast_without_blocking() {
        let (state, dir) = test_state();
        let path = dir.path().join("active_sessions.json");
        let status = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .expect("run mkfifo");
        assert!(status.success(), "mkfifo {}", path.display());
        let working_dir = dir.path().to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let checked =
                super::AppState::load_active_sessions_checked(&working_dir);
            let from_disk =
                super::AppState::load_active_sessions_from_disk(&working_dir);
            let map: std::collections::HashMap<
                usize,
                etlp_core::ActiveSession,
            > = [(1, store_test_session(1))].into_iter().collect();
            let persist =
                super::AppState::persist_sessions_to_disk(&working_dir, &map);
            let _ = tx.send((checked.is_err(), from_disk.is_empty(), persist));
        });
        let (checked_err, disk_empty, persist) = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("active-session FIFO access blocked (regression?)");
        assert!(checked_err, "FIFO store must be a read failure");
        assert!(disk_empty, "startup load of a FIFO store is empty");
        assert!(persist.is_err(), "persist onto a FIFO must fail fast");
        // A save against the FIFO store stays memory-only (the
        // P2-5 unreadable path) instead of blocking or writing
        // into the pipe.
        state.save_active_session(store_test_session(7));
        assert_eq!(state.max_active_session_id(), Some(7));
        assert!(!path.is_file(), "FIFO store must be left untouched");
    }

    /// Local deviation (P2-5): when persisting fails, the intended
    /// map stays the merge base — the stale file must not resurrect
    /// a removed session on the next write.
    #[test]
    fn session_store_persist_failure_does_not_resurrect() {
        let (state, dir) = test_state();
        state.save_active_session(store_test_session(1));
        state.save_active_session(store_test_session(2));
        // Remove 1 with a failing persist: file still holds {1,2}.
        state.update_active_sessions_with(
            super::PendingSessionOp::Remove(1),
            |_, _| Err(std::io::Error::other("disk full")),
        );
        // Next write merges against the intended {2}, not the stale
        // file, and retries persisting the full map.
        state.save_active_session(store_test_session(3));
        let on_disk =
            super::AppState::load_active_sessions_from_disk(dir.path());
        assert_eq!(on_disk.len(), 2, "removed record resurrected");
        assert!(!on_disk.contains_key(&1));
        assert!(on_disk.contains_key(&2) && on_disk.contains_key(&3));
    }

    /// P2-5 precision: corrupt→repair→second-write must replay
    /// pending ops, not swallow save / resurrect remove.
    #[test]
    fn session_store_pending_ops_replay_after_repair() {
        let (state, dir) = test_state();
        state.save_active_session(store_test_session(1));
        state.save_active_session(store_test_session(2));
        // Simulate unreadable period: corrupt file, cache cleared
        // is not possible (intended map is base), so use a fresh
        // dir state whose cache entry does not exist yet.
        let (state2, dir2) = test_state();
        let path2 = dir2.path().join("active_sessions.json");
        // Seed a valid file with {1,2} via direct write, then corrupt.
        let seed: std::collections::HashMap<usize, etlp_core::ActiveSession> =
            [(1, store_test_session(1)), (2, store_test_session(2))]
                .into_iter()
                .collect();
        std::fs::write(&path2, serde_json::to_string(&seed).unwrap()).unwrap();
        std::fs::write(&path2, "{corrupt").unwrap();
        state2.save_active_session(store_test_session(3));
        state2.remove_active_session(1);
        assert_eq!(std::fs::read_to_string(&path2).unwrap(), "{corrupt");
        // Repair file to the pre-corruption content, then a second
        // write must replay pending save(3)+remove(1).
        std::fs::write(&path2, serde_json::to_string(&seed).unwrap()).unwrap();
        state2.save_active_session(store_test_session(4));
        let on_disk =
            super::AppState::load_active_sessions_from_disk(dir2.path());
        assert!(
            !on_disk.contains_key(&1),
            "pending remove resurrected: {on_disk:?}"
        );
        assert!(
            on_disk.contains_key(&2)
                && on_disk.contains_key(&3)
                && on_disk.contains_key(&4),
            "pending save swallowed: {on_disk:?}"
        );
        let _ = (state, dir);
    }
}
