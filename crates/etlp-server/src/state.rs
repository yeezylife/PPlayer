//! Shared application state threaded through axum route handlers.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use tokio::sync::Mutex;

use etlp_config::Config;
use etlp_download::DownloadManager;
use etlp_net::{HttpClient, RedirectCache};

/// All cross-request shared state.
///
/// Always accessed as `Arc<AppState>` via axum's `State<SharedState>`
/// extractor. Each field uses the minimal synchronisation primitive
/// required for its access pattern.
pub struct AppState {
    /// Counts currently active player subprocesses; zero means idle.
    pub active_players: AtomicUsize,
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
    pub recent_syncs: RwLock<HashMap<String, Instant>>,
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
            redirect_cache: RedirectCache::new(),
            miss_runtime: RwLock::new(HashMap::new()),
            dl_manager: Mutex::new(dl_manager),
            http_client: RwLock::new(http_client),
            config: RwLock::new(config),
            working_dir,
            device_id: crate::platform::device_id::load_or_create(),
            recent_syncs: RwLock::new(HashMap::new()),
            active_sessions: std::sync::Mutex::new(initial_sessions),
            alt_media_sources_support: RwLock::new(HashMap::new()),
        }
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

    /// Whether syncing `key` should be skipped because it was already synced
    /// within `window`.
    ///
    /// - When `window` is zero, throttling is disabled and this always returns
    ///   `false` without mutating other keys.
    /// - When `window` is `Duration::MAX`, `key` is deduplicated for the entire
    ///   lifetime of this process (until restart).
    /// - On a `false` return (not throttled) the call records `key`'s timestamp,
    ///   so an immediate repeat for the same item is throttled. A poisoned lock
    ///   fails open (returns `false`) so a lock error never blocks legitimate
    ///   syncs.
    pub fn sync_recently_done(&self, key: &str, window: Duration) -> bool {
        if window.is_zero() {
            return false;
        }
        let now = Instant::now();
        let Ok(mut map) = self.recent_syncs.write() else {
            return false;
        };
        if let Some(&t) = map.get(key)
            && now.duration_since(t) < window
        {
            return true;
        }
        map.insert(key.to_owned(), now);
        false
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
    pub fn save_active_session(&self, session: etlp_core::ActiveSession) {
        if let Ok(mut map) = self.active_sessions.lock() {
            map.insert(session.session_id, session);
            Self::persist_sessions_to_disk(&self.working_dir, &map);
        }
    }

    /// Remove a finished player session from memory and disk.
    pub fn remove_active_session(&self, session_id: usize) {
        if let Ok(mut map) = self.active_sessions.lock() {
            map.remove(&session_id);
            Self::persist_sessions_to_disk(&self.working_dir, &map);
        }
    }

    fn persist_sessions_to_disk(
        working_dir: &std::path::Path,
        map: &HashMap<usize, etlp_core::ActiveSession>,
    ) {
        let path = working_dir.join("active_sessions.json");
        if map.is_empty() {
            let _ = std::fs::remove_file(&path);
            return;
        }
        if let Ok(json) = serde_json::to_string_pretty(map) {
            let _ = std::fs::write(&path, json);
        }
    }

    /// Load persisted active sessions from disk (used on startup).
    #[must_use]
    pub fn load_active_sessions_from_disk(
        working_dir: &std::path::Path,
    ) -> HashMap<usize, etlp_core::ActiveSession> {
        let path = working_dir.join("active_sessions.json");
        let Ok(data) = std::fs::read_to_string(&path) else {
            return HashMap::new();
        };
        serde_json::from_str(&data).unwrap_or_default()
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

    #[test]
    fn sync_recently_done_handles_max_zero_and_isolated_windows() {
        let (state, _dir) = test_state();

        // Duration::MAX blocks repeats for the lifetime of the process.
        assert!(!state.sync_recently_done("trakt:h:1", Duration::MAX));
        assert!(state.sync_recently_done("trakt:h:1", Duration::MAX));

        // Duration::ZERO never throttles and must not evict other keys.
        assert!(!state.sync_recently_done("bangumi:h:1", Duration::ZERO));
        assert!(!state.sync_recently_done("bangumi:h:1", Duration::ZERO));
        assert!(state.sync_recently_done("trakt:h:1", Duration::MAX));

        // A finite window throttles its own key without evicting others.
        assert!(
            !state.sync_recently_done("bangumi:h:2", Duration::from_secs(60))
        );
        assert!(
            state.sync_recently_done("bangumi:h:2", Duration::from_secs(60))
        );
        assert!(state.sync_recently_done("trakt:h:1", Duration::MAX));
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
}
