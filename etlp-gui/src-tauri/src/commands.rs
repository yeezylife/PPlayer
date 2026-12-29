//! Tauri command handlers exposed to the frontend.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};

use tauri::State;
use tower::Layer;
use tower_http::normalize_path::NormalizePathLayer;
use tracing::{debug, error, info, warn};

use etlp_config::Config;

pub const APP_LOG_FILE: &str = "kiseki.log";
pub const MPV_LOG_FILE: &str = "mpv.log";
use etlp_download::{
    DEFAULT_MAX_CONCURRENT, DEFAULT_MAX_PER_DOMAIN, DownloadManager,
};
use etlp_net::{HttpClient, HttpClientBuilder, build_media_download_client};
use etlp_server::{AppState, SharedState, build_router, platform};

use crate::config_patch::patch_field;

// ── Localized error helpers ───────────────────────────────────────────────────

fn err_no_config_dir() -> String {
    if crate::sys_is_chinese() {
        "无法确定配置目录路径".to_owned()
    } else {
        "cannot determine config directory".to_owned()
    }
}

fn err_no_data_dir() -> String {
    if crate::sys_is_chinese() {
        "无法确定数据目录路径".to_owned()
    } else {
        "cannot determine data directory".to_owned()
    }
}

fn err_create_config_dir(e: impl std::fmt::Display) -> String {
    if crate::sys_is_chinese() {
        format!("无法创建配置目录：{e}")
    } else {
        format!("create config dir: {e}")
    }
}

fn err_create_data_dir(e: impl std::fmt::Display) -> String {
    if crate::sys_is_chinese() {
        format!("无法创建数据目录：{e}")
    } else {
        format!("create data dir: {e}")
    }
}

fn err_icon_too_small(width: u32, height: u32) -> String {
    format!("ICON_TOO_SMALL:{width}x{height}")
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct CustomIconInfo {
    pub data_url: String,
}

fn custom_icon_path() -> Result<PathBuf, String> {
    let data_dir = platform::data_dir().ok_or_else(err_no_data_dir)?;
    crate::elevated_fs::create_dir_all(&data_dir)
        .map_err(err_create_data_dir)?;
    Ok(data_dir.join(crate::CUSTOM_APP_ICON_FILE))
}

fn custom_icon_info_from_bytes(bytes: &[u8]) -> CustomIconInfo {
    use base64::Engine as _;
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    CustomIconInfo {
        data_url: format!("data:image/png;base64,{encoded}"),
    }
}

fn validate_custom_icon(bytes: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    let (rgba, width, height) = crate::decode_png_icon(bytes)
        .map_err(|e| format!("ICON_INVALID:{e}"))?;
    if width < 512 || height < 512 {
        return Err(err_icon_too_small(width, height));
    }
    Ok((rgba, width, height))
}

fn io_error_kind(error: &std::io::Error) -> &'static str {
    match error.kind() {
        std::io::ErrorKind::NotFound => "not_found",
        std::io::ErrorKind::PermissionDenied => "permission_denied",
        std::io::ErrorKind::WouldBlock => "would_block",
        std::io::ErrorKind::AlreadyExists => "already_exists",
        std::io::ErrorKind::InvalidInput => "invalid_input",
        std::io::ErrorKind::InvalidData => "invalid_data",
        std::io::ErrorKind::TimedOut => "timed_out",
        std::io::ErrorKind::Interrupted => "interrupted",
        std::io::ErrorKind::Unsupported => "unsupported",
        std::io::ErrorKind::UnexpectedEof => "unexpected_eof",
        std::io::ErrorKind::OutOfMemory => "out_of_memory",
        _ => "other",
    }
}

fn log_file_diagnostic(path: &std::path::Path) -> serde_json::Value {
    let metadata = std::fs::metadata(path);
    let parent = path.parent();
    serde_json::json!({
        "path": path.to_string_lossy(),
        "exists": path.exists(),
        "parent": parent.map(|p| p.to_string_lossy().into_owned()),
        "parent_exists": parent.is_some_and(|p| p.exists()),
        "metadata_readable": metadata.is_ok(),
        "readonly": metadata.as_ref().map(|m| m.permissions().readonly()).unwrap_or(false),
        "len": metadata.as_ref().map(|m| m.len()).unwrap_or(0),
    })
}

fn log_clear_error(
    path: &std::path::Path,
    stage: &str,
    error: &std::io::Error,
) -> String {
    let diagnostic = log_file_diagnostic(path);
    tracing::warn!(
        path = %path.display(),
        stage,
        kind = io_error_kind(error),
        error = %error,
        diagnostic = %diagnostic,
        "clear log file failed"
    );
    serde_json::json!({
        "code": "LOG_CLEAR_FAILED",
        "stage": stage,
        "kind": io_error_kind(error),
        "message": error.to_string(),
        "diagnostic": diagnostic,
    })
    .to_string()
}

fn log_clear_elevation_error(
    path: &std::path::Path,
    stage: &str,
    error: &std::io::Error,
    elevated_error: &str,
) -> String {
    let diagnostic = log_file_diagnostic(path);
    tracing::warn!(
        path = %path.display(),
        stage,
        kind = io_error_kind(error),
        error = %error,
        elevated_error,
        diagnostic = %diagnostic,
        "clear log file elevation failed"
    );
    serde_json::json!({
        "code": "LOG_CLEAR_FAILED",
        "stage": stage,
        "kind": io_error_kind(error),
        "message": error.to_string(),
        "elevated_error": elevated_error,
        "diagnostic": diagnostic,
    })
    .to_string()
}

fn truncate_log_file_with_diagnostics(
    path: &std::path::Path,
    open_stage: &str,
    truncate_stage: &str,
) -> Result<(), String> {
    match std::fs::OpenOptions::new().write(true).open(path) {
        Ok(file) => match file.set_len(0) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                crate::elevated_fs::truncate_file(path).map_err(|elevated| {
                    log_clear_elevation_error(
                        path,
                        truncate_stage,
                        &e,
                        &elevated,
                    )
                })
            }
            Err(e) => Err(log_clear_error(path, truncate_stage, &e)),
        },
        // Nothing written yet -> nothing to clear.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            crate::elevated_fs::truncate_file(path).map_err(|elevated| {
                log_clear_elevation_error(path, open_stage, &e, &elevated)
            })
        }
        Err(e) => Err(log_clear_error(path, open_stage, &e)),
    }
}

// ── Managed state ─────────────────────────────────────────────────────────────

/// Maximum number of recent sync records kept in memory.
pub const SYNC_HISTORY_MAX: usize = 20;

/// Append actionable records from `batch` into the bounded front-ordered ring
/// buffer `history`.
pub(crate) fn push_recent_syncs(
    history: &std::sync::Mutex<
        std::collections::VecDeque<etlp_server::SyncRecord>,
    >,
    batch: &etlp_server::SyncBatchSummary,
) {
    if let Ok(mut buf) = history.lock() {
        for item in batch.items.iter().rev() {
            buf.push_front(item.clone());
        }
        while buf.len() > SYNC_HISTORY_MAX {
            let _ = buf.pop_back();
        }
    }
}

/// Overview-navigation handshake state shared between native notification
/// activation and the main WebView mount lifecycle.
const OVERVIEW_NAV_NOT_READY: u8 = 0;
const OVERVIEW_NAV_PENDING: u8 = 1;
const OVERVIEW_NAV_READY: u8 = 2;

pub struct GuiState {
    pub running: AtomicBool,
    pub app_state: Mutex<Option<SharedState>>,
    pub shutdown_tx: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    pub lifecycle_lock: tokio::sync::Mutex<()>,
    /// Serializes `update_config_field` and `reload_config` so concurrent UI
    /// edits (e.g. proxy input blur + proxy toggle click) cannot apply stale
    /// config snapshots out of order.
    pub config_lock: tokio::sync::Mutex<()>,
    pub port: AtomicU16,
    /// Monotonic instant the service last started, or `None` while stopped.
    /// Lives in the backend so uptime survives window reloads but resets on a
    /// process restart (the in-process server dies with the app), keeping the
    /// reported uptime tied to the service's real lifecycle rather than a
    /// client-persisted timestamp.
    pub started_at: Mutex<Option<std::time::Instant>>,
    pub log_file: Mutex<PathBuf>,
    pub log_read_pos: Mutex<u64>,
    pub log_handle: Mutex<Option<etlp_logging::LogHandle>>,
    /// Single-flight flag preventing concurrent `download_and_apply_update`
    /// calls from racing on the update staging directory.
    pub update_in_progress: AtomicBool,
    /// Set when the user triggers "About" from the tray before the frontend
    /// listener is ready (window not yet created, or created but not yet
    /// mounted); consumed once by the frontend.
    pub pending_about: AtomicBool,
    /// Atomic 3-state handshake (`OVERVIEW_NAV_NOT_READY` / `_PENDING` /
    /// `_READY`) coordinating notification-click Overview navigation with
    /// frontend `"navigate-overview"` listener readiness without TOCTOU races.
    pub overview_nav_state: std::sync::atomic::AtomicU8,
    /// In-memory ring buffer of recent actionable sync outcomes (newest first).
    /// Lives on `GuiState` so restarting/reloading the embedded server does not
    /// wipe history. Local deviation: seeded at startup from the persisted
    /// JSONL history in the data directory and appended on each settlement,
    /// so history also survives process restarts.
    pub sync_history:
        Arc<Mutex<std::collections::VecDeque<etlp_server::SyncRecord>>>,
    /// Append-only JSONL store backing `sync_history` (dual-file rotation,
    /// 10 MiB total cap) in the platform data directory — `<exe_dir>\data`
    /// on Windows Portable, `%LOCALAPPDATA%\kiseki` installed.
    pub sync_history_store: Arc<Mutex<etlp_server::SyncHistoryStore>>,
    /// Reusable channel sender attached to each newly created `AppState`.
    pub sync_notify_tx: Mutex<Option<etlp_server::SyncNotifySender>>,
}

/// RAII guard that resets [`GuiState::update_in_progress`] when dropped.
pub struct UpdateInProgressGuard<'a>(&'a AtomicBool);

impl Drop for UpdateInProgressGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl Default for GuiState {
    fn default() -> Self {
        let data = platform::data_dir().unwrap_or_else(|| PathBuf::from("."));
        let initial_port = platform::config_dir()
            .and_then(|d| etlp_config::Config::load_from_dir(&d).ok())
            .and_then(|c| u16::try_from(c.server.listen_port).ok())
            .unwrap_or(etlp_config::DEFAULT_LISTEN_PORT as u16);
        let mut sync_history_store =
            etlp_server::SyncHistoryStore::new(data.clone());
        let sync_history = sync_history_store.load_recent(SYNC_HISTORY_MAX);
        Self {
            running: AtomicBool::new(false),
            app_state: Mutex::new(None),
            shutdown_tx: Mutex::new(None),
            lifecycle_lock: tokio::sync::Mutex::new(()),
            config_lock: tokio::sync::Mutex::new(()),
            port: AtomicU16::new(initial_port),
            started_at: Mutex::new(None),
            log_file: Mutex::new(
                platform::log_dir_in(&data).join(APP_LOG_FILE),
            ),
            log_read_pos: Mutex::new(0),
            log_handle: Mutex::new(None),
            update_in_progress: AtomicBool::new(false),
            pending_about: AtomicBool::new(false),
            overview_nav_state: std::sync::atomic::AtomicU8::new(
                OVERVIEW_NAV_NOT_READY,
            ),
            sync_history: Arc::new(Mutex::new(sync_history)),
            sync_history_store: Arc::new(Mutex::new(sync_history_store)),
            sync_notify_tx: Mutex::new(None),
        }
    }
}

impl GuiState {
    /// Return the count of currently active player sessions, or 0 when idle/stopped.
    #[must_use]
    pub fn active_players(&self) -> usize {
        self.app_state
            .lock()
            .ok()
            .and_then(|g| {
                g.as_ref().map(|s| s.active_players.load(Ordering::Acquire))
            })
            .unwrap_or(0)
    }

    /// Claim the single-flight update lock, returning a guard that releases it
    /// automatically on drop. Returns `None` if an update is already running.
    pub fn try_begin_update(&self) -> Option<UpdateInProgressGuard<'_>> {
        self.update_in_progress
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| UpdateInProgressGuard(&self.update_in_progress))
    }

    /// Return `true` while an in-app update is actively running.
    #[must_use]
    pub fn is_update_in_progress(&self) -> bool {
        self.update_in_progress.load(Ordering::Acquire)
    }

    /// Mark that the About modal should open once the frontend is ready.
    pub fn set_pending_about(&self) {
        self.pending_about.store(true, Ordering::Release);
    }

    /// Atomically consume and clear the pending About modal flag.
    pub fn take_pending_about_flag(&self) -> bool {
        self.pending_about.swap(false, Ordering::AcqRel)
    }

    /// Coordinate an Overview navigation request with frontend readiness.
    ///
    /// Returns `true` when the main window exists and its frontend listener is
    /// already ready (caller should emit `"navigate-overview"`). Otherwise
    /// atomically records `OVERVIEW_NAV_PENDING` so the upcoming frontend mount
    /// consumes it via [`Self::mark_main_window_ready_and_take_pending_overview`]
    /// without any TOCTOU window.
    #[cfg(target_os = "windows")]
    pub fn request_overview_navigation(&self, window_exists: bool) -> bool {
        if !window_exists {
            self.overview_nav_state
                .store(OVERVIEW_NAV_PENDING, Ordering::Release);
            return false;
        }
        let mut cur = self.overview_nav_state.load(Ordering::Acquire);
        loop {
            if cur == OVERVIEW_NAV_READY {
                return true;
            }
            match self.overview_nav_state.compare_exchange_weak(
                cur,
                OVERVIEW_NAV_PENDING,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return false,
                Err(next) => cur = next,
            }
        }
    }

    /// Clear `OVERVIEW_NAV_READY` when the main window is being created or
    /// destroyed, while preserving any already-queued `OVERVIEW_NAV_PENDING`.
    pub fn mark_main_window_not_ready(&self) {
        let _ = self.overview_nav_state.compare_exchange(
            OVERVIEW_NAV_READY,
            OVERVIEW_NAV_NOT_READY,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    /// Drop a queued `OVERVIEW_NAV_PENDING` (e.g. the window could not be
    /// created to honour it) so a later, unrelated window open does not
    /// jump to Overview. A live `READY` frontend is left untouched.
    pub fn clear_pending_overview_navigation(&self) {
        let _ = self.overview_nav_state.compare_exchange(
            OVERVIEW_NAV_PENDING,
            OVERVIEW_NAV_NOT_READY,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    /// Atomically mark the main frontend ready for live navigation events and
    /// return whether an Overview navigation request was queued before mount.
    pub fn mark_main_window_ready_and_take_pending_overview(&self) -> bool {
        self.overview_nav_state
            .swap(OVERVIEW_NAV_READY, Ordering::AcqRel)
            == OVERVIEW_NAV_PENDING
    }
}

/// Return recent actionable sync records (newest first) from in-memory state.
#[tauri::command]
pub fn get_recent_syncs(
    state: State<'_, GuiState>,
) -> Vec<etlp_server::SyncRecord> {
    state
        .sync_history
        .lock()
        .map(|buf| buf.iter().cloned().collect())
        .unwrap_or_default()
}

/// Append `batch` to the persisted history and the in-memory list as
/// one critical section (Local deviation): the store lock is held
/// across both, and the epoch captured at receive time is checked
/// under it, so a clear landing in between drops the batch from both
/// file and memory instead of letting it resurrect in either. Lock
/// order is always store → history. Returns `Ok(false)` when the
/// batch was dropped as stale; a persist failure is returned but the
/// in-memory push still happens (history display must not depend on
/// the file), matching the previous consumer behaviour.
pub(crate) fn append_and_push_recent_syncs(
    store: &Mutex<etlp_server::SyncHistoryStore>,
    history: &Mutex<std::collections::VecDeque<etlp_server::SyncRecord>>,
    batch: &etlp_server::SyncBatchSummary,
    epoch: u64,
) -> Result<bool, String> {
    let mut store = store
        .lock()
        .map_err(|_| "sync history store lock poisoned".to_owned())?;
    match store.append_batch_if_epoch(batch, epoch) {
        Ok(false) => Ok(false),
        Ok(true) => {
            push_recent_syncs(history, batch);
            Ok(true)
        }
        Err(e) => {
            push_recent_syncs(history, batch);
            Err(e.to_string())
        }
    }
}

/// Clear persisted + in-memory history as one critical section under
/// the store lock (Local deviation, see
/// [`append_and_push_recent_syncs`]). Persisted clear failure is
/// returned and the in-memory list is kept, instead of silently
/// resurrecting on restart; a poisoned store lock is likewise an
/// error rather than a memory-only clear.
pub(crate) fn clear_recent_syncs_locked(
    store: &Mutex<etlp_server::SyncHistoryStore>,
    history: &Mutex<std::collections::VecDeque<etlp_server::SyncRecord>>,
) -> Result<(), String> {
    let mut store = store
        .lock()
        .map_err(|_| "sync history store lock poisoned".to_owned())?;
    store.clear().map_err(|e| e.to_string())?;
    // Poisoned history lock: still clear via into_inner, or the
    // in-memory list would resurrect what the file no longer holds.
    history.lock().unwrap_or_else(|e| e.into_inner()).clear();
    Ok(())
}

/// Clear all recent sync records, in memory and persisted.
#[tauri::command]
pub fn clear_recent_syncs(state: State<'_, GuiState>) -> Result<(), String> {
    clear_recent_syncs_locked(&state.sync_history_store, &state.sync_history)
}

/// Consume whether the tray "About" action was triggered before the frontend
/// finished mounting.
#[tauri::command]
pub fn take_pending_about(state: State<'_, GuiState>) -> bool {
    state.take_pending_about_flag()
}

/// Mark the main frontend as ready for live navigation events and return
/// whether a desktop notification click requested opening Overview before mount.
#[tauri::command]
pub fn take_pending_overview(state: State<'_, GuiState>) -> bool {
    state.mark_main_window_ready_and_take_pending_overview()
}

// ── Config DTO ─────────────────────────────────────────────────────────────────

/// Flat, serialisable representation of all user-visible config fields.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ConfigDto {
    // [server]
    pub listen_port: u32,
    // [emby]
    pub player: String,
    pub fullscreen: bool,
    pub disable_audio: bool,
    // [dev] – player
    pub player_path: String,
    // [dev] – version/subtitle
    pub version_prefer: Vec<String>,
    pub subtitle_priority: Vec<String>,
    pub sub_extract_priority: Vec<String>,
    // [dev] – behaviour
    pub pretty_title: bool,
    pub kill_process_at_start: bool,
    pub last_ep_disable_playlist: bool,
    pub version_prefer_for_playlist: bool,
    // [dev] – network
    pub proxy_http: String,
    pub proxy_https: String,
    pub proxy_enabled: bool,
    pub redirect_check_host: Vec<String>,
    pub skip_certificate_verify: bool,
    // [dev] – misc
    pub log_level: String,
    pub log_max_size_mb: u64,
    pub log_max_files: usize,
    pub user_agent: String,
    pub mix_log: bool,
    pub disable_progress_report: bool,
    pub completion_percent: u32,
    pub resume_rewind_sec: u32,
    pub chapters_priority: String,
    // [playlist]
    pub item_limit: u32,
    pub version_filter: String,
    // [gui]
    pub speed_limit_mb: u64,
    pub download_dir: String,
    pub silent_start: bool,
    pub check_update: bool,
    pub update_channel: String,
    pub sync_notify_mode: String,
    // [trakt]
    pub trakt_client_id: String,
    pub trakt_client_secret: String,
    pub trakt_user_name: String,
    pub trakt_enabled: bool,
    pub trakt_enable_host: String,
    pub trakt_allow_duplicate: bool,
    pub trakt_duplicate_throttle_secs: u64,
    // [bangumi]
    pub bangumi_access_token: String,
    pub bangumi_enabled: bool,
    pub bangumi_enable_host: String,
    pub bangumi_username: String,
    pub bangumi_private: bool,
    pub bangumi_genres: String,
    pub bangumi_subject_map: Vec<String>,
    pub bangumi_mark_watching: bool,
    pub bangumi_auto_mark_subject_watched: bool,
    pub bangumi_history_follow_media_server: bool,
    pub bangumi_allow_duplicate: bool,
    pub bangumi_duplicate_throttle_secs: u64,
    pub bangumi_date_preference: String,
    // [tmdb]
    pub tmdb_api_key: String,
    // runtime (not from config file)
    pub config_path: String,
}

impl From<&Config> for ConfigDto {
    fn from(c: &Config) -> Self {
        Self {
            listen_port: c.server.listen_port,
            player: c.emby.player.clone(),
            fullscreen: c.emby.fullscreen,
            disable_audio: c.emby.disable_audio,
            player_path: c.dev.player_path.clone().unwrap_or_default(),
            version_prefer: c.dev.version_prefer.clone(),
            subtitle_priority: c.dev.subtitle_priority.clone(),
            sub_extract_priority: c.dev.sub_extract_priority.clone(),
            pretty_title: c.dev.pretty_title,
            kill_process_at_start: c.dev.kill_process_at_start,
            last_ep_disable_playlist: c.dev.last_ep_disable_playlist,
            version_prefer_for_playlist: c.dev.version_prefer_for_playlist,
            proxy_http: c.dev.proxy_http.clone().unwrap_or_default(),
            proxy_https: c.dev.proxy_https.clone().unwrap_or_default(),
            proxy_enabled: c.dev.proxy_enabled,
            redirect_check_host: c.dev.redirect_check_host.clone(),
            skip_certificate_verify: c.dev.skip_certificate_verify,
            log_level: c.dev.log_level.clone(),
            log_max_size_mb: c.dev.log_max_size_mb,
            log_max_files: c.dev.log_max_files,
            user_agent: c.dev.user_agent.clone().unwrap_or_default(),
            mix_log: c.dev.mix_log,
            disable_progress_report: c.dev.disable_progress_report,
            completion_percent: c.dev.completion_percent,
            resume_rewind_sec: c.dev.resume_rewind_sec,
            chapters_priority: match c.dev.chapters_priority {
                etlp_config::ChaptersPriority::Fallback => {
                    "fallback".to_string()
                }
                etlp_config::ChaptersPriority::Override => {
                    "override".to_string()
                }
                etlp_config::ChaptersPriority::Off => "off".to_string(),
            },
            item_limit: c.playlist.item_limit,
            version_filter: c.playlist.version_filter.clone(),
            speed_limit_mb: c.gui.speed_limit_mb,
            download_dir: c
                .gui
                .download_dir
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            silent_start: c.gui.silent_start,
            check_update: c.gui.check_update,
            update_channel: match effective_update_channel(
                c.gui.update_channel,
                BUILD_CHANNEL,
            ) {
                etlp_config::UpdateChannel::Stable => "stable".to_string(),
                etlp_config::UpdateChannel::Nightly => "nightly".to_string(),
            },
            sync_notify_mode: c.gui.sync_notify_mode.as_str().to_string(),
            trakt_client_id: c.trakt.client_id.clone(),
            trakt_client_secret: c.trakt.client_secret.clone(),
            trakt_user_name: c.trakt.user_name.clone(),
            trakt_enabled: c.trakt.enabled,
            trakt_enable_host: c.trakt.enable_host.clone(),
            trakt_allow_duplicate: c.trakt.allow_duplicate,
            trakt_duplicate_throttle_secs: c.trakt.duplicate_throttle_secs,
            bangumi_access_token: c.bangumi.access_token.clone(),
            bangumi_enabled: c.bangumi.enabled,
            // Local deviation: report the stored value verbatim. An
            // empty enable_host means sync is disabled for every host
            // and must display as no tags / unconfigured; only a real
            // "." in the config is the all-servers wildcard tag.
            bangumi_enable_host: c.bangumi.enable_host.clone(),
            bangumi_username: c.bangumi.username.clone(),
            bangumi_private: c.bangumi.private,
            bangumi_genres: c.bangumi.genres.clone(),
            bangumi_subject_map: c.bangumi.subject_map.clone(),
            bangumi_mark_watching: c.bangumi.mark_watching,
            bangumi_auto_mark_subject_watched: c
                .bangumi
                .auto_mark_subject_watched,
            bangumi_history_follow_media_server: c
                .bangumi
                .history_follow_media_server,
            bangumi_allow_duplicate: c.bangumi.allow_duplicate,
            bangumi_duplicate_throttle_secs: c.bangumi.duplicate_throttle_secs,
            bangumi_date_preference: match c.bangumi.date_preference {
                etlp_config::DatePreference::Emby => "emby".to_string(),
                etlp_config::DatePreference::Tmdb => "tmdb".to_string(),
            },
            tmdb_api_key: c.tmdb.api_key.clone().unwrap_or_default(),
            config_path: c.path().to_string_lossy().into_owned(),
        }
    }
}

// ── Server lifecycle ───────────────────────────────────────────────────────────

#[tauri::command]
pub async fn start_server(
    app: tauri::AppHandle,
    state: State<'_, GuiState>,
) -> Result<u16, String> {
    let _guard = state.lifecycle_lock.lock().await;
    let port = start_server_locked(&state).await?;
    crate::write_server_state(&app, true);
    Ok(port)
}

/// Return the running server's state, starting the local
/// service first when it is stopped. Idempotent: an
/// already-running service is returned as-is, and
/// concurrent callers serialize on the lifecycle lock so
/// the service starts at most once. Used by the
/// new-episode toast click, whose retry must restart the
/// service before it can play.
pub(crate) async fn ensure_server_running(
    app: &tauri::AppHandle,
    state: &GuiState,
) -> Result<SharedState, String> {
    let current = |state: &GuiState| {
        state.app_state.lock().ok().and_then(|slot| slot.clone())
    };
    // Fast path only for a genuinely running service: a
    // state left behind by a failed start (app_state
    // written, then a later step errored before `running`
    // was set) must not be handed out as if serving.
    if state.running.load(Ordering::Acquire)
        && let Some(app_state) = current(state)
    {
        return Ok(app_state);
    }
    let _guard = state.lifecycle_lock.lock().await;
    if state.running.load(Ordering::Acquire) {
        if let Some(app_state) = current(state) {
            return Ok(app_state);
        }
        // Running flag set but no state (inconsistent
        // half-stopped service): reset before starting,
        // otherwise start_server_locked would no-op and
        // leave the state missing.
        stop_server_locked(state).await?;
    } else if current(state).is_some() {
        // Orphan state from a failed start: stop_server_locked
        // no-ops while `running` is false, so clear the
        // slots manually (signalling any serve task that
        // did spawn) before starting fresh.
        if let Ok(mut slot) = state.app_state.lock() {
            *slot = None;
        }
        let tx = state
            .shutdown_tx
            .lock()
            .ok()
            .and_then(|mut guard| guard.take());
        if let Some(tx) = tx {
            let _ = tx.send(());
        }
    }
    start_server_locked(state).await?;
    crate::write_server_state(app, true);
    current(state).ok_or_else(|| "service started without state".to_owned())
}

async fn start_server_locked(state: &GuiState) -> Result<u16, String> {
    if state.running.load(Ordering::Acquire) {
        return Ok(state.port.load(Ordering::Acquire));
    }

    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    std::fs::create_dir_all(&cfg_dir).map_err(err_create_config_dir)?;

    let data_dir = platform::data_dir().ok_or_else(err_no_data_dir)?;
    std::fs::create_dir_all(&data_dir).map_err(err_create_data_dir)?;
    // Relocate any legacy flat-layout files and ensure the log/ dir exists.
    platform::migrate_layout(&data_dir);
    std::fs::create_dir_all(platform::log_dir_in(&data_dir)).ok();

    let config = load_or_default_config(&cfg_dir)?;

    // Apply the configured log level now that we have a running config.
    {
        let guard = state
            .log_handle
            .lock()
            .map_err(|e| format!("lock log_handle: {e}"))?;
        if let Some(handle) = guard.as_ref() {
            handle.set_level(&config.dev.log_level);
            handle.set_rotation(etlp_logging::LogRotation::from_mb(
                config.dev.log_max_size_mb,
                config.dev.log_max_files,
            ));
            handle.set_mix_log(config.dev.mix_log);
            handle.set_mask_users(&[
                &config.bangumi.username,
                &config.trakt.user_name,
            ]);
        }
    }

    let cert_verify = !config.dev.skip_certificate_verify;
    let http_client = HttpClientBuilder::new()
        .proxy_http(config.dev.proxy_http.clone())
        .proxy_https(config.dev.proxy_https.clone())
        .proxy_enabled(config.dev.proxy_enabled)
        .cert_verify(cert_verify)
        .user_agent(None)
        .build()
        .map_err(|e| format!("build http client: {e}"))?;

    let speed_limit: u64 = config.gui.speed_limit_mb * 1024 * 1024;
    let cache_path = config
        .gui
        .server_cache_path
        .clone()
        .unwrap_or_else(|| data_dir.join("cache"));

    let dl_client = etlp_net::build_media_download_client(
        config.dev.proxy_http.clone(),
        config.dev.proxy_https.clone(),
        config.dev.proxy_enabled,
        cert_verify,
    )
    .map_err(|e| format!("build dl client: {e}"))?;
    let dl_manager = DownloadManager::new(
        cache_path,
        speed_limit,
        DEFAULT_MAX_CONCURRENT,
        DEFAULT_MAX_PER_DOMAIN,
        dl_client,
    );
    dl_manager.start_update_db_loop(30);

    let port = u16::try_from(config.server.listen_port)
        .map_err(|e| format!("invalid listen port: {e}"))?;
    let app_state =
        Arc::new(AppState::new(config, dl_manager, http_client, data_dir));
    if let Ok(tx_guard) = state.sync_notify_tx.lock() {
        app_state.set_sync_notify_sender(tx_guard.clone());
    }
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| format!("bind {addr}: {e}"))?;

    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let router = build_router(Arc::clone(&app_state));

    {
        let mut st = state
            .app_state
            .lock()
            .map_err(|e| format!("lock app_state: {e}"))?;
        *st = Some(app_state);

        let mut tx = state
            .shutdown_tx
            .lock()
            .map_err(|e| format!("lock shutdown_tx: {e}"))?;
        *tx = Some(shutdown_tx);
    }

    state.port.store(port, Ordering::Release);
    if let Ok(mut started) = state.started_at.lock() {
        *started = Some(std::time::Instant::now());
    }
    state.running.store(true, Ordering::Release);

    // NormalizePathLayer strips trailing slashes before routing, so
    // /embyToLocalPlayer/ and /embyToLocalPlayer both resolve correctly.
    let app = NormalizePathLayer::trim_trailing_slash().layer(router);

    tauri::async_runtime::spawn(async move {
        let serve = axum::serve(
        listener,
        axum::ServiceExt::<axum::http::Request<axum::body::Body>>::into_make_service_with_connect_info::<std::net::SocketAddr>(app),
    )
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.await;
            });
        if let Err(e) = serve.await {
            warn!("axum server exited: {e}");
        }
    });

    Ok(port)
}

#[tauri::command]
pub async fn stop_server(
    app: tauri::AppHandle,
    state: State<'_, GuiState>,
) -> Result<(), String> {
    let _guard = state.lifecycle_lock.lock().await;
    stop_server_locked(&state).await?;
    crate::write_server_state(&app, false);
    Ok(())
}

async fn stop_server_locked(state: &GuiState) -> Result<(), String> {
    if !state.running.load(Ordering::Acquire) {
        return Ok(());
    }

    let tx = {
        let mut guard = state
            .shutdown_tx
            .lock()
            .map_err(|e| format!("lock shutdown_tx: {e}"))?;
        guard.take()
    };
    if let Some(tx) = tx {
        let _ = tx.send(());
    }

    {
        let mut guard = state
            .app_state
            .lock()
            .map_err(|e| format!("lock app_state: {e}"))?;
        *guard = None;
    }

    state.running.store(false, Ordering::Release);
    if let Ok(mut started) = state.started_at.lock() {
        *started = None;
    }
    Ok(())
}

#[tauri::command]
pub fn get_server_status(state: State<'_, GuiState>) -> serde_json::Value {
    let running = state.running.load(Ordering::Acquire);
    // Authoritative uptime: elapsed since the service started, or null while
    // stopped. Computed from a monotonic clock so it is correct across window
    // reloads and immune to wall-clock adjustments.
    let uptime_secs = running
        .then(|| {
            state
                .started_at
                .lock()
                .ok()
                .and_then(|g| g.map(|t| t.elapsed().as_secs()))
        })
        .flatten();
    let active_players = state.active_players();
    serde_json::json!({
        "running":        running,
        "port":           state.port.load(Ordering::Acquire),
        "uptime_secs":    uptime_secs,
        "active_players": active_players,
    })
}

// ── Config ─────────────────────────────────────────────────────────────────────

/// Return all user-visible config fields, loading from disk.
///
/// If no config file exists, writes a default one first so the UI always has
/// something to show and subsequent `update_config_field` calls have a file to
/// patch into.
#[tauri::command]
pub async fn get_config(
    state: State<'_, GuiState>,
) -> Result<ConfigDto, String> {
    // Local deviation (config-writer closure): get_config may seed a
    // default config, so it takes config_lock like every other config
    // writer instead of racing update/restore/reset.
    let _cfg_guard = state.config_lock.lock().await;
    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    std::fs::create_dir_all(&cfg_dir).map_err(err_create_config_dir)?;

    // Local deviation from upstream: an existing but unreadable/invalid
    // config is reported (Settings surfaces it as a toast) instead of
    // silently showing defaults, which hid hand-edit breakage. Only a
    // missing file falls through to the write-defaults path.
    if let Some(path) = etlp_config::existing_config_path(&cfg_dir) {
        let config = Config::load_file(&path).map_err(|e| {
            error!(path = %path.display(), "config load failed: {e}");
            format!("config {} is invalid: {e}", path.display())
        })?;
        return Ok(ConfigDto::from(&config));
    }
    let config = load_or_default_config(&cfg_dir)?;
    Ok(ConfigDto::from(&config))
}

/// Re-read the log-rotation settings from disk and push them to the live
/// writer so a size/count change takes effect without a restart.
///
/// Both fields are read together because [`LogHandle::set_rotation`] needs the
/// full policy, while a field patch only carries the one key that changed.
fn apply_log_rotation(state: &GuiState, cfg_dir: &std::path::Path) {
    let Ok(config) = load_or_default_config(cfg_dir) else {
        return;
    };
    let rotation = etlp_logging::LogRotation::from_mb(
        config.dev.log_max_size_mb,
        config.dev.log_max_files,
    );
    if let Ok(guard) = state.log_handle.lock()
        && let Some(handle) = guard.as_ref()
    {
        handle.set_rotation(rotation);
        info!(
            max_size_mb = config.dev.log_max_size_mb,
            max_files = config.dev.log_max_files,
            "log rotation applied live"
        );
    }
}

fn is_listen_port_field(section: &str, key: &str) -> bool {
    section == "server" && key == "listen_port"
}

/// Fields whose runtime objects (`HttpClient`, `DownloadManager`) are built
/// from config and therefore require [`reload_config`] to take effect live.
fn needs_server_reload(section: &str, key: &str) -> bool {
    matches!(
        (section, key),
        (
            "dev",
            "proxy_http"
                | "proxy_https"
                | "proxy_enabled"
                | "skip_certificate_verify"
                | "user_agent"
        ) | ("gui", "speed_limit_mb")
    )
}

fn config_listen_port(config: &Config) -> Result<u16, String> {
    u16::try_from(config.server.listen_port)
        .map_err(|e| format!("invalid listen port: {e}"))
}

fn configured_listen_port(cfg_dir: &std::path::Path) -> Result<u16, String> {
    let config = load_or_default_config(cfg_dir)?;
    config_listen_port(&config)
}

fn listen_port_changed(previous: u16, next: u16) -> bool {
    previous != next
}

/// Patch exactly one field in the config file without rewriting the rest.
///
/// `section` is the TOML table name (e.g. `"emby"`, `"dev"`, `"playlist"`).
/// `key` is the key within that table.
/// `value` is a JSON value that is converted to the appropriate TOML type.
#[tauri::command]
pub async fn update_config_field(
    state: State<'_, GuiState>,
    section: String,
    key: String,
    value: serde_json::Value,
) -> Result<(), String> {
    let _cfg_guard = state.config_lock.lock().await;
    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    // The app reads and writes the same single `config.toml`, so the path we
    // patch always matches the one that was loaded.
    let path = etlp_config::existing_config_path(&cfg_dir)
        .unwrap_or_else(|| cfg_dir.join("config.toml"));

    // If the file does not exist yet, seed the default template so
    // toml_edit has a valid document to patch into. Seeding never
    // overwrites (atomic create-new), so a file appearing concurrently
    // is patched, not clobbered.
    seed_default_config(&path)?;

    let previous_listen_port = if is_listen_port_field(&section, &key) {
        Some(configured_listen_port(&cfg_dir)?)
    } else {
        None
    };

    match patch_field(&path, &section, &key, &value) {
        Ok(()) => {
            debug!(
                path = %path.display(),
                section = %section,
                key = %key,
                "config field saved"
            );
            // A log-level change takes effect immediately — the logging
            // subscriber uses a reload handle, so no restart is needed.
            if section == "dev"
                && key == "log_level"
                && let Some(level) = value.as_str()
                && let Ok(guard) = state.log_handle.lock()
                && let Some(handle) = guard.as_ref()
            {
                handle.set_level(level);
                info!(level, "log level applied live");
            }
            // Log-rotation changes apply live too: the writer reads its budget
            // from a shared handle, so re-read both fields and push them down.
            if section == "dev"
                && (key == "log_max_size_mb" || key == "log_max_files")
            {
                apply_log_rotation(&state, &cfg_dir);
            }
            if ((section == "dev" && key == "mix_log")
                || (section == "bangumi" && key == "username")
                || (section == "trakt" && key == "user_name"))
                && let Ok(new_config) = load_or_default_config(&cfg_dir)
                && let Ok(guard) = state.log_handle.lock()
                && let Some(handle) = guard.as_ref()
            {
                handle.set_mix_log(new_config.dev.mix_log);
                handle.set_mask_users(&[
                    &new_config.bangumi.username,
                    &new_config.trakt.user_name,
                ]);
                info!(
                    enabled = new_config.dev.mix_log,
                    "log masking rules applied live"
                );
            }
            let should_reload = if let Some(previous) = previous_listen_port {
                let next = configured_listen_port(&cfg_dir)?;
                if listen_port_changed(previous, next) {
                    true
                } else {
                    debug!(
                        port = next,
                        "listen port unchanged; skipping server reload"
                    );
                    false
                }
            } else {
                needs_server_reload(&section, &key)
            };
            if should_reload {
                reload_config_locked(&state).await?;
            } else {
                // Keep the running server's in-memory config in sync for fields
                // that don't require rebuilding HTTP/download clients.
                let app_state = state
                    .app_state
                    .lock()
                    .ok()
                    .and_then(|guard| guard.as_ref().cloned());
                if let Some(app_state) = app_state {
                    let new_config = match Config::load_file(&path) {
                        Ok(cfg) => cfg,
                        Err(e) => {
                            warn!(
                                path = %path.display(),
                                "config reload failed; keeping existing in-memory config: {e}"
                            );
                            return Err(format!(
                                "reload config {}: {e}",
                                path.display()
                            ));
                        }
                    };
                    let (bangumi_or_tmdb_changed, old_bgm_cache) = {
                        let mut cfg = app_state
                            .config
                            .write()
                            .map_err(|e| format!("lock config: {e}"))?;
                        let changed = cfg.bangumi != new_config.bangumi
                            || cfg.tmdb != new_config.tmdb;
                        let auth_changed = cfg.bangumi.username
                            != new_config.bangumi.username
                            || cfg.bangumi.access_token
                                != new_config.bangumi.access_token;
                        *cfg = new_config;
                        let old_cache = if auth_changed {
                            Some(app_state.replace_bgm_read_cache())
                        } else {
                            None
                        };
                        (changed, old_cache)
                    };
                    if bangumi_or_tmdb_changed {
                        app_state.clear_bangumi_unmatched();
                    }
                    if let Some(old) = old_bgm_cache {
                        old.invalidate_all();
                    }
                }
            }
            Ok(())
        }
        Err(e) => {
            error!(
                path = %path.display(),
                section = %section,
                key = %key,
                "config field save failed: {e}"
            );
            Err(e)
        }
    }
}

/// Validate one Bangumi subject-mapping line and return its canonical form.
///
/// On success returns the normalised single-line DSL (ready to append to the
/// list). On failure returns a stable i18n key (e.g. `map_err_provider`) the
/// frontend localises, including `map_err_duplicate` when the entry's key
/// collides with one already in `existing`.
#[tauri::command]
pub fn validate_bangumi_mapping(
    line: String,
    existing: Vec<String>,
) -> Result<String, String> {
    let parsed =
        etlp_sync::parse_mapping(&line).map_err(|e| e.code().to_owned())?;

    // Reject a duplicate key (same provider + id + kind + season + ep_range).
    let collides = etlp_sync::parse_mappings(&existing).iter().any(|m| {
        m.provider == parsed.provider
            && m.provider_id == parsed.provider_id
            && m.is_movie == parsed.is_movie
            && m.season == parsed.season
            && m.ep_range == parsed.ep_range
    });
    if collides {
        return Err("map_err_duplicate".to_owned());
    }
    Ok(parsed.to_canonical())
}

// ── Bangumi ID mapping export / import ────────────────────────────────────────

/// Merge an imported mapping list into the existing one.
///
/// Returns `(merged_list, added, replaced)`.
/// When `prefer_imported` is `false` (default), local entries win on conflict.
/// When `prefer_imported` is `true`, the imported entry overwrites the local one.
///
/// Two entries conflict when they share the same (provider, id, is_movie,
/// season, ep_range) key — that is, when `validate_bangumi_mapping` would
/// return `map_err_duplicate` for the second one.
fn merge_bangumi_maps(
    existing: &[String],
    imported: &[String],
    prefer_imported: bool,
) -> (Vec<String>, usize, usize) {
    use etlp_sync::{SubjectMapping, parse_mapping, strip_group_prefix};

    // Build a mutable working list.  Each slot stores the raw stored string
    // (with optional group prefix) and its parsed key for comparison.
    let mut slots: Vec<(String, SubjectMapping)> = existing
        .iter()
        .filter_map(|raw| {
            let stripped = strip_group_prefix(raw);
            parse_mapping(stripped).ok().map(|m| (raw.clone(), m))
        })
        .collect();

    let mut added: usize = 0;
    let mut replaced: usize = 0;

    for raw_import in imported {
        let stripped = strip_group_prefix(raw_import);
        let Ok(imp) = parse_mapping(stripped) else {
            continue; // drop invalid
        };
        let pos = slots.iter().position(|(_, m)| {
            m.provider == imp.provider
                && m.provider_id == imp.provider_id
                && m.is_movie == imp.is_movie
                && m.season == imp.season
                && m.ep_range == imp.ep_range
        });
        match pos {
            Some(idx) => {
                if prefer_imported {
                    slots[idx] = (raw_import.clone(), imp);
                    replaced += 1;
                }
                // else: local wins; do nothing
            }
            None => {
                slots.push((raw_import.clone(), imp));
                added += 1;
            }
        }
    }

    let merged = slots.into_iter().map(|(raw, _)| raw).collect();
    (merged, added, replaced)
}

/// Export the current `bangumi_subject_map` to a minified JSON file chosen by
/// the user via a save dialog.
///
/// Returns `true` if the file was saved, `false` if the user cancelled the
/// dialog.
#[tauri::command]
pub async fn export_bangumi_map(app: tauri::AppHandle) -> Result<bool, String> {
    use tauri_plugin_dialog::DialogExt as _;

    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    let config = crate::commands::load_or_default_config(&cfg_dir)?;
    let subject_map = config.bangumi.subject_map.clone();

    let json = serde_json::to_string(&subject_map)
        .map_err(|e| format!("JSON serialisation error: {e}"))?;

    let Some(dest) = app
        .dialog()
        .file()
        .set_title("导出 Bangumi ID 映射")
        .add_filter("JSON", &["json"])
        .set_file_name("bangumi_map.json")
        .blocking_save_file()
    else {
        return Ok(false);
    };

    let path_str = dest.to_string();
    // Ensure .json extension.
    let path = if path_str.to_lowercase().ends_with(".json") {
        std::path::PathBuf::from(&path_str)
    } else {
        std::path::PathBuf::from(format!("{path_str}.json"))
    };

    std::fs::write(&path, json).map_err(|e| format!("write error: {e}"))?;
    debug!(path = %path.display(), "bangumi map exported");
    Ok(true)
}

/// Import `bangumi_subject_map` entries from a JSON file chosen by the user.
///
/// On success returns `{ subject_map, added, replaced }` so the frontend can
/// update its in-memory state and show a summary toast.  Returns `null` when
/// the user cancels the dialog.
#[tauri::command]
pub async fn import_bangumi_map(
    app: tauri::AppHandle,
    prefer_imported: bool,
) -> Result<Option<serde_json::Value>, String> {
    use tauri_plugin_dialog::DialogExt as _;

    let Some(src) = app
        .dialog()
        .file()
        .set_title("导入 Bangumi ID 映射")
        .add_filter("JSON", &["json"])
        .blocking_pick_file()
    else {
        return Ok(None);
    };

    let path_str = src.to_string();
    let content = std::fs::read_to_string(&path_str)
        .map_err(|e| format!("read error: {e}"))?;
    let imported: Vec<String> = serde_json::from_str(&content)
        .map_err(|e| format!("JSON parse error: {e}"))?;

    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    let config = crate::commands::load_or_default_config(&cfg_dir)?;
    let existing = config.bangumi.subject_map.clone();

    let (merged, added, replaced) =
        merge_bangumi_maps(&existing, &imported, prefer_imported);

    debug!(
        added,
        replaced,
        total = merged.len(),
        "bangumi map import merged"
    );

    Ok(Some(serde_json::json!({
        "subject_map": merged,
        "added": added,
        "replaced": replaced,
    })))
}

/// Import `bangumi_subject_map` entries from a remote JSON URL.
///
/// Fetches `url`, parses it as `Vec<String>`, and merges it into the current
/// config using the same logic as [`import_bangumi_map`].  On success returns
/// `{ subject_map, added, replaced }`.
#[tauri::command]
pub async fn import_bangumi_map_url(
    url: String,
    prefer_imported: bool,
) -> Result<serde_json::Value, String> {
    let content = build_proxied_http_client()?
        .get_text(&url, &[])
        .await
        .map_err(|e| format!("fetch error: {e}"))?;
    let imported: Vec<String> = serde_json::from_str(&content)
        .map_err(|e| format!("JSON parse error: {e}"))?;

    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    let config = crate::commands::load_or_default_config(&cfg_dir)?;
    let existing = config.bangumi.subject_map.clone();

    let (merged, added, replaced) =
        merge_bangumi_maps(&existing, &imported, prefer_imported);

    debug!(
        added,
        replaced,
        total = merged.len(),
        "bangumi map url import merged"
    );

    Ok(serde_json::json!({
        "subject_map": merged,
        "added": added,
        "replaced": replaced,
    }))
}

/// Return the persisted custom app icon, if the user has configured one.
#[tauri::command]
pub fn get_custom_app_icon() -> Result<Option<CustomIconInfo>, String> {
    let path = custom_icon_path()?;
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = std::fs::read(&path).map_err(|e| format!("ICON_READ:{e}"))?;
    validate_custom_icon(&bytes)?;
    Ok(Some(custom_icon_info_from_bytes(&bytes)))
}

/// Pick, validate, persist, and apply a custom PNG app icon.
///
/// The bundled app executable and tray/menu-bar icons stay fixed. The selected
/// PNG is persisted for the in-window brand header only.
#[tauri::command]
pub async fn pick_custom_app_icon(
    app: tauri::AppHandle,
) -> Result<Option<CustomIconInfo>, String> {
    use tauri_plugin_dialog::DialogExt as _;

    let Some(src) = app
        .dialog()
        .file()
        .set_title("Choose App Icon")
        .add_filter("PNG", &["png"])
        .blocking_pick_file()
    else {
        return Ok(None);
    };

    let src_path = PathBuf::from(src.to_string());
    let bytes =
        std::fs::read(&src_path).map_err(|e| format!("ICON_READ:{e}"))?;
    validate_custom_icon(&bytes)?;
    let dest = custom_icon_path()?;
    crate::elevated_fs::write_file(&dest, &bytes)
        .map_err(|e| format!("ICON_WRITE:{e}"))?;
    Ok(Some(custom_icon_info_from_bytes(&bytes)))
}

/// Remove the custom brand icon. The tray/menu-bar icon is always fixed.
#[tauri::command]
pub fn reset_custom_app_icon() -> Result<(), String> {
    let path = custom_icon_path()?;
    crate::elevated_fs::remove_file_if_exists(&path)
        .map_err(|e| format!("ICON_REMOVE:{e}"))?;
    Ok(())
}

/// Validate a `version_filter` regular expression against the same engine the
/// server uses (the Rust `regex` crate, which—unlike JS—has no lookaround or
/// backreferences). Newlines are stripped first to mirror `version_filter`'s
/// own preprocessing. Returns `Ok(())` when valid, or the engine's error detail.
#[tauri::command]
pub fn validate_regex(pattern: String) -> Result<(), String> {
    let single_line: String = pattern.split('\n').collect();
    regex::Regex::new(&single_line)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Reload the in-memory config from disk and push to a running server.
///
/// Also applies any log-level change immediately so the new level takes
/// effect without requiring a full server restart.
#[tauri::command]
pub async fn reload_config(state: State<'_, GuiState>) -> Result<(), String> {
    let _cfg_guard = state.config_lock.lock().await;
    reload_config_locked(&state).await
}

async fn reload_config_locked(state: &GuiState) -> Result<(), String> {
    let working_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    let path = etlp_config::existing_config_path(&working_dir)
        .unwrap_or_else(|| working_dir.join("config.toml"));
    let new_config = match Config::load_file(&path) {
        Ok(cfg) => cfg,
        Err(e) => {
            warn!(
                path = %path.display(),
                "config reload failed; keeping existing in-memory config: {e}"
            );
            return Err(format!("reload config {}: {e}", path.display()));
        }
    };
    let new_port = u16::try_from(new_config.server.listen_port)
        .map_err(|e| format!("invalid listen port: {e}"))?;

    // Apply log level before writing the new config so the level change is
    // visible in the logs that follow.
    {
        let guard = state
            .log_handle
            .lock()
            .map_err(|e| format!("lock log_handle: {e}"))?;
        if let Some(handle) = guard.as_ref() {
            handle.set_level(&new_config.dev.log_level);
            handle.set_rotation(etlp_logging::LogRotation::from_mb(
                new_config.dev.log_max_size_mb,
                new_config.dev.log_max_files,
            ));
            handle.set_mix_log(new_config.dev.mix_log);
            handle.set_mask_users(&[
                &new_config.bangumi.username,
                &new_config.trakt.user_name,
            ]);
        }
    }

    if state.running.load(Ordering::Acquire)
        && state.port.load(Ordering::Acquire) != new_port
    {
        let _guard = state.lifecycle_lock.lock().await;
        if state.running.load(Ordering::Acquire)
            && state.port.load(Ordering::Acquire) != new_port
        {
            stop_server_locked(state).await?;
            tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
            start_server_locked(state).await?;
        }
        return Ok(());
    }
    state.port.store(new_port, Ordering::Release);

    // Rebuild the upstream and download clients from the new proxy/cert config
    // so toggling the proxy switch applies without restarting the server.
    let cert_verify = !new_config.dev.skip_certificate_verify;
    let new_http_client = HttpClientBuilder::new()
        .proxy_http(new_config.dev.proxy_http.clone())
        .proxy_https(new_config.dev.proxy_https.clone())
        .proxy_enabled(new_config.dev.proxy_enabled)
        .cert_verify(cert_verify)
        .user_agent(None)
        .build()
        .map_err(|e| format!("rebuild http client: {e}"))?;
    let new_dl_client = etlp_net::build_media_download_client(
        new_config.dev.proxy_http.clone(),
        new_config.dev.proxy_https.clone(),
        new_config.dev.proxy_enabled,
        cert_verify,
    )
    .map_err(|e| format!("rebuild download client: {e}"))?;

    // Clone the Arc out and drop the std guard before any await below.
    let app_state = {
        let guard = state
            .app_state
            .lock()
            .map_err(|e| format!("lock app_state: {e}"))?;
        guard.as_ref().cloned()
    };

    if let Some(app_state) = app_state {
        let new_speed_limit =
            new_config.gui.speed_limit_mb.saturating_mul(1024 * 1024);
        let (bangumi_or_tmdb_changed, old_bgm_cache) = {
            let mut cfg = app_state
                .config
                .write()
                .map_err(|e| format!("lock config: {e}"))?;
            let changed = cfg.bangumi != new_config.bangumi
                || cfg.tmdb != new_config.tmdb;
            let auth_changed = cfg.bangumi.username
                != new_config.bangumi.username
                || cfg.bangumi.access_token != new_config.bangumi.access_token;
            *cfg = new_config;
            let old_cache = if auth_changed {
                Some(app_state.replace_bgm_read_cache())
            } else {
                None
            };
            (changed, old_cache)
        };
        // Clear cached Bangumi Unmatched entries only when Bangumi/TMDB config
        // changed so unrelated reloads (e.g. proxy or speed limit) keep the
        // 30-minute negative cache intact.
        if bangumi_or_tmdb_changed {
            app_state.clear_bangumi_unmatched();
        }
        if let Some(old) = old_bgm_cache {
            old.invalidate_all();
        }
        {
            let mut http = app_state
                .http_client
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *http = new_http_client;
        }
        let mut dl_mgr = app_state.dl_manager.lock().await;
        dl_mgr.set_client(new_dl_client);
        dl_mgr.set_speed_limit(new_speed_limit);
    }

    Ok(())
}

/// Stop, wait briefly, then restart the server to pick up config changes.
#[tauri::command]
pub async fn restart_server(
    app: tauri::AppHandle,
    state: State<'_, GuiState>,
) -> Result<u16, String> {
    let _guard = state.lifecycle_lock.lock().await;
    if state.running.load(Ordering::Acquire) {
        stop_server_locked(&state).await?;
        tokio::time::sleep(tokio::time::Duration::from_millis(300)).await;
    }
    let port = start_server_locked(&state).await?;
    crate::write_server_state(&app, true);
    Ok(port)
}

/// Open the configuration directory in the system file manager.
#[tauri::command]
pub async fn open_config_folder(app: tauri::AppHandle) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt as _;
    let dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    std::fs::create_dir_all(&dir).map_err(err_create_config_dir)?;
    app.opener()
        .open_path(dir.to_string_lossy(), None::<&str>)
        .map_err(|e| format!("open folder: {e}"))
}

/// Launch the editor the user has associated with `.toml` files on Windows.
///
/// Uses the shell "open" verb, exactly as double-clicking the file in Explorer
/// would, so a user-configured association is honoured. Returns `false` when no
/// application is associated with the extension (`SE_ERR_NOASSOC`), letting the
/// caller fall back to a built-in editor.
#[cfg(target_os = "windows")]
fn open_with_association(path: &std::path::Path) -> bool {
    use std::os::windows::ffi::OsStrExt as _;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{PCWSTR, w};

    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    // SAFETY: `wide` is a valid null-terminated UTF-16 buffer that lives for
    // the duration of the call; the verb literal and null params are constant.
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecuteW returns a value greater than 32 on success; values <= 32
    // are error codes such as SE_ERR_NOASSOC (no associated application).
    result.0.addr() > 32
}

/// Open the config file in the user's editor of choice.
///
/// On Windows we first honour the file association via the shell "open" verb
/// and only fall back to `notepad.exe` when `.toml` has no associated app, so a
/// user who set their own editor gets it instead of always landing in Notepad.
#[tauri::command]
pub async fn edit_config(
    state: State<'_, GuiState>,
    app: tauri::AppHandle,
) -> Result<(), String> {
    // Local deviation (config-writer closure): seeding takes
    // config_lock; the guard is held across the editor launch (spawn
    // only, never waits on the editor) so no writer interleaves.
    let _cfg_guard = state.config_lock.lock().await;
    let path = config_file_path()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(err_create_config_dir)?;
    }
    seed_default_config(&path)?;
    #[cfg(target_os = "windows")]
    {
        // `app` drives the opener on other platforms; the shell verb and the
        // Notepad fallback need no handle.
        let _ = &app;
        if open_with_association(&path) {
            return Ok(());
        }
        std::process::Command::new("notepad.exe")
            .arg(&path)
            .spawn()
            .map_err(|e| format!("open notepad: {e}"))?;
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        use tauri_plugin_opener::OpenerExt as _;
        app.opener()
            .open_path(path.to_string_lossy(), None::<&str>)
            .map_err(|e| format!("open config file: {e}"))
    }
}

// ── Third-party authorization ───────────────────────────────────────────────────

/// Sentinel returned when the provider has no credentials configured yet. The
/// frontend maps it to a localized "not configured" message.
pub const ERR_NOT_CONFIGURED: &str = "NOT_CONFIGURED";

/// Sentinel returned when an action requires the embedded HTTP server to be
/// running (e.g. Trakt PKCE `/trakt_auth` callback).
pub const ERR_SERVICE_NOT_RUNNING: &str = "SERVICE_NOT_RUNNING";

/// Refresh-result sentinel: existing credentials are already valid.
pub const AUTH_VALID: &str = "AUTH_VALID";

/// Refresh-result sentinel: an authorization page was opened for the user to
/// complete the flow in a browser.
pub const AUTH_OPENED: &str = "AUTH_OPENED";

/// Build a [`TraktApi`] from the saved config, pointing at the data-dir token.
///
/// Returns `Ok(None)` when Trakt is not configured (empty `client_id`).
fn build_trakt_api() -> Result<Option<etlp_sync::TraktApi>, String> {
    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    let config = load_or_default_config(&cfg_dir)?;
    let client_id = config.trakt.client_id.trim();
    if client_id.is_empty() {
        return Ok(None);
    }
    let token_dir = platform::data_dir().ok_or_else(err_no_data_dir)?;
    let _ = std::fs::create_dir_all(&token_dir);
    let token_path = token_dir.join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
    let api = etlp_sync::TraktApi::new(
        client_id,
        config.trakt.client_secret.trim(),
        &config.trakt.user_name,
        &token_path,
        etlp_sync::TraktApi::DEFAULT_BASE_URL,
        etlp_sync::SyncProxy::new(
            config.dev.proxy_http.clone(),
            config.dev.proxy_https.clone(),
            config.dev.proxy_enabled,
        ),
    )
    .map_err(|e| format!("init trakt client: {e}"))?
    .with_redirect_uri(config.trakt.redirect_uri.clone());
    Ok(Some(api))
}

/// Build a [`BangumiApi`] from the saved config.
///
/// Returns `Ok(None)` when Bangumi is not configured (empty `access_token`).
fn build_bangumi_api() -> Result<Option<etlp_sync::BangumiApi>, String> {
    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    let config = load_or_default_config(&cfg_dir)?;
    if config.bangumi.access_token.is_empty() {
        return Ok(None);
    }
    let api = etlp_sync::BangumiApi::new(
        &config.bangumi.username,
        &config.bangumi.access_token,
        config.bangumi.private,
        etlp_sync::BangumiApi::DEFAULT_BASE_URL,
        etlp_sync::new_bgm_read_cache(),
        etlp_sync::SyncProxy::new(
            config.dev.proxy_http.clone(),
            config.dev.proxy_https.clone(),
            config.dev.proxy_enabled,
        ),
    )
    .map_err(|e| format!("init bangumi client: {e}"))?;
    Ok(Some(api))
}

fn trakt_device_activation_url(
    verification_url: &str,
    user_code: &str,
) -> String {
    let base = verification_url.trim().trim_end_matches('/');
    if base.is_empty() {
        format!("{}/{user_code}", etlp_sync::TraktApi::DEFAULT_ACTIVATE_URL)
    } else {
        format!("{base}/{user_code}")
    }
}

/// Prepare a single-use Trakt PKCE (`S256`) session on the running embedded
/// HTTP server and build the browser authorization URL.
fn prepare_trakt_pkce_auth(
    state: &GuiState,
    client_id: &str,
    fallback_port: u32,
) -> Result<(SharedState, String, String, String), String> {
    if !state.running.load(Ordering::Acquire) {
        return Err(format!(
            "{ERR_SERVICE_NOT_RUNNING}: start the local service before authorizing Trakt"
        ));
    }
    let app_state = {
        let guard = state
            .app_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clone()
    }
    .ok_or_else(|| {
        format!(
            "{ERR_SERVICE_NOT_RUNNING}: start the local service before authorizing Trakt"
        )
    })?;

    let running_port = u32::from(state.port.load(Ordering::Acquire));
    let effective_port = if running_port > 0 {
        running_port
    } else {
        fallback_port
    };
    let redirect_uri = etlp_config::trakt_redirect_uri(effective_port);
    let pkce = etlp_sync::generate_pkce_pair()
        .map_err(|e| format!("generate trakt PKCE pair: {e}"))?;
    app_state.register_trakt_pkce(
        &pkce.state,
        &pkce.code_verifier,
        &redirect_uri,
    );
    let auth_url = etlp_sync::trakt_pkce_authorize_url(
        client_id,
        &redirect_uri,
        &pkce.state,
        &pkce.code_challenge,
    );
    Ok((app_state, pkce.state, redirect_uri, auth_url))
}

/// Start the Trakt OAuth Authorization Code + PKCE (`S256`) flow via the
/// running local `/trakt_auth` callback.
fn begin_trakt_pkce_flow(
    app: &tauri::AppHandle,
    state: &GuiState,
    client_id: &str,
    fallback_port: u32,
) -> Result<String, String> {
    use tauri_plugin_opener::OpenerExt as _;

    let (app_state, pkce_state, redirect_uri, auth_url) =
        prepare_trakt_pkce_auth(state, client_id, fallback_port)?;
    info!(
        redirect_uri = %redirect_uri,
        "refresh_trakt_auth: opening PKCE authorize page"
    );
    if let Err(e) = app.opener().open_url(&auth_url, None::<&str>) {
        let _ = app_state.take_trakt_pkce(&pkce_state);
        return Err(format!("open trakt authorize page: {e}"));
    }
    Ok(AUTH_OPENED.to_owned())
}

/// Start the Trakt OAuth Device Code flow: request a code, open the activation
/// page, and poll in the background until authorized.
async fn begin_trakt_device_flow(
    app: &tauri::AppHandle,
    mut api: etlp_sync::TraktApi,
) -> Result<String, String> {
    use tauri_plugin_opener::OpenerExt as _;

    let code_resp = api
        .request_device_code()
        .await
        .map_err(|e| format!("request trakt device code: {e}"))?;
    let url = trakt_device_activation_url(
        &code_resp.verification_url,
        &code_resp.user_code,
    );
    info!(
        user_code = %code_resp.user_code,
        verification_url = %url,
        "refresh_trakt_auth: opening device activation page"
    );
    app.opener()
        .open_url(&url, None::<&str>)
        .map_err(|e| format!("open trakt authorize page: {e}"))?;

    tauri::async_runtime::spawn(async move {
        match api
            .poll_device_token(
                &code_resp.device_code,
                code_resp.interval,
                code_resp.expires_in,
            )
            .await
        {
            Ok(_token) => {
                info!("refresh_trakt_auth: trakt token acquired");
            }
            Err(e) => {
                warn!("refresh_trakt_auth: device flow failed: {e}");
            }
        }
    });
    Ok(AUTH_OPENED.to_owned())
}

/// Refresh the Trakt authorization.
///
/// Loads the saved token and tries to refresh it; when interactive
/// authorization is required:
/// - Empty `client_secret`: opens the RFC 7636 PKCE (`S256`) authorization
///   page on `https://auth.trakt.tv` and completes token exchange via the
///   running local `/trakt_auth` callback.
/// - Non-empty `client_secret`: initiates the Device Code flow on
///   `https://auth.trakt.tv` and polls in the background until authorized.
/// Returns [`AUTH_VALID`] or [`AUTH_OPENED`].
#[tauri::command]
pub async fn refresh_trakt_auth(
    app: tauri::AppHandle,
    state: State<'_, GuiState>,
) -> Result<String, String> {
    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    let config = load_or_default_config(&cfg_dir)?;
    let client_id = config.trakt.client_id.trim().to_owned();
    if client_id.is_empty() {
        return Err(ERR_NOT_CONFIGURED.to_owned());
    }
    let client_secret = config.trakt.client_secret.trim().to_owned();
    let token_dir = platform::data_dir().ok_or_else(err_no_data_dir)?;
    let _ = std::fs::create_dir_all(&token_dir);
    let token_path = token_dir.join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
    let mut api = etlp_sync::TraktApi::new(
        &client_id,
        &client_secret,
        &config.trakt.user_name,
        &token_path,
        etlp_sync::TraktApi::DEFAULT_BASE_URL,
        etlp_sync::SyncProxy::new(
            config.dev.proxy_http.clone(),
            config.dev.proxy_https.clone(),
            config.dev.proxy_enabled,
        ),
    )
    .map_err(|e| format!("init trakt client: {e}"))?
    .with_redirect_uri(config.trakt.redirect_uri.clone());

    let has_token = match api.load_token() {
        Ok(has_token) => has_token,
        Err(e) => return Err(format!("trakt auth failed: {e}")),
    };
    if has_token {
        match api.ensure_auth().await {
            Ok(true) => {
                info!("refresh_trakt_auth: authorization valid");
                return Ok(AUTH_VALID.to_owned());
            }
            Ok(false) => {}
            Err(etlp_sync::SyncError::InvalidRefreshToken) => {
                warn!(
                    "refresh_trakt_auth: refresh token rejected, starting interactive auth"
                );
            }
            Err(e) => {
                warn!("refresh_trakt_auth: token refresh failed: {e}");
                return Err(format!("trakt auth failed: {e}"));
            }
        }
    }

    if client_secret.is_empty() {
        begin_trakt_pkce_flow(
            &app,
            &state,
            &client_id,
            config.server.listen_port,
        )
    } else {
        begin_trakt_device_flow(&app, api).await
    }
}

/// Refresh the Bangumi authorization.
///
/// bgm.tv uses a long-lived personal token, so "refresh" means re-validating
/// it; when invalid, the token page is opened. Returns [`AUTH_VALID`] or
/// [`AUTH_OPENED`].
#[tauri::command]
pub async fn refresh_bangumi_auth(
    app: tauri::AppHandle,
) -> Result<String, String> {
    use tauri_plugin_opener::OpenerExt as _;

    let Some(api) = build_bangumi_api()? else {
        return Err(ERR_NOT_CONFIGURED.to_owned());
    };

    match api.verify_token().await {
        Ok(_) => {
            info!("refresh_bangumi_auth: authorization valid");
            Ok(AUTH_VALID.to_owned())
        }
        Err(etlp_sync::SyncError::Unauthorized) => {
            info!("refresh_bangumi_auth: token invalid, opening token page");
            app.opener()
                .open_url(etlp_sync::BangumiApi::TOKEN_PAGE_URL, None::<&str>)
                .map_err(|e| format!("open bangumi token page: {e}"))?;
            Ok(AUTH_OPENED.to_owned())
        }
        Err(e) => Err(format!("bangumi auth check failed: {e}")),
    }
}

/// Test whether the Trakt authorization currently works.
///
/// Returns `true` when a valid (or refreshable) token is present, `false` when
/// interactive re-authorization is required.
#[tauri::command]
pub async fn test_trakt_auth() -> Result<bool, String> {
    let Some(mut api) = build_trakt_api()? else {
        return Err(ERR_NOT_CONFIGURED.to_owned());
    };
    let has_token = match api.load_token() {
        Ok(has_token) => has_token,
        Err(e) => return Err(format!("{e}")),
    };
    if !has_token {
        info!(ok = false, "test_trakt_auth");
        return Ok(false);
    }
    let ok = match api.ensure_auth().await {
        Ok(ok) => ok,
        Err(
            e @ (etlp_sync::SyncError::Io(_) | etlp_sync::SyncError::Json(_)),
        ) => return Err(format!("{e}")),
        Err(e) => {
            warn!(
                "test_trakt_auth: token refresh failed, treating as unauthorized: {e}"
            );
            false
        }
    };
    info!(ok, "test_trakt_auth");
    Ok(ok)
}

/// Test whether the Bangumi access token currently works.
#[tauri::command]
pub async fn test_bangumi_auth() -> Result<bool, String> {
    let Some(api) = build_bangumi_api()? else {
        return Err(ERR_NOT_CONFIGURED.to_owned());
    };
    match api.verify_token().await {
        Ok(_) => {
            info!("test_bangumi_auth: ok");
            Ok(true)
        }
        Err(etlp_sync::SyncError::Unauthorized) => {
            info!("test_bangumi_auth: unauthorized");
            Ok(false)
        }
        Err(e) => Err(format!("bangumi auth check failed: {e}")),
    }
}

// ── Logs ───────────────────────────────────────────────────────────────────────

/// Resolve the log path to read: an explicit `path`, else the default app log.
fn resolve_log_path(
    state: &GuiState,
    path: Option<String>,
) -> Result<PathBuf, String> {
    match path {
        Some(p) if !p.is_empty() => Ok(PathBuf::from(p)),
        _ => Ok(state
            .log_file
            .lock()
            .map_err(|e| format!("lock log_file: {e}"))?
            .clone()),
    }
}

/// Read up to `max_lines` whole lines ending at byte offset `end`, scanning the
/// file backwards in fixed chunks so a multi-hundred-MB log is never fully
/// loaded. Returns `(start_offset, lines)` where bytes `[start_offset, end)`
/// exactly cover the returned lines (each line excludes its trailing `\n`).
/// `start_offset == 0` means the file head was reached (no older lines remain).
fn read_lines_before(
    path: &std::path::Path,
    end: u64,
    max_lines: usize,
) -> std::io::Result<(u64, Vec<String>)> {
    use std::io::{Read as _, Seek as _, SeekFrom};

    const CHUNK: u64 = 64 * 1024;
    let mut file = std::fs::File::open(path)?;
    let mut start = end;
    let mut buf: Vec<u8> = Vec::new();

    // Grow `buf` backwards until it holds more than `max_lines` newlines (so the
    // last `max_lines` lines are fully contained) or the file head is reached.
    while start > 0 {
        let read = CHUNK.min(start);
        start -= read;
        file.seek(SeekFrom::Start(start))?;
        let mut chunk = vec![0u8; read as usize];
        file.read_exact(&mut chunk)?;
        chunk.extend_from_slice(&buf);
        buf = chunk;
        if buf.iter().filter(|&&b| b == b'\n').count() > max_lines {
            break;
        }
    }

    // Split `buf` (covering [start, end)) into lines, tracking absolute offsets.
    let mut lines: Vec<(u64, &[u8])> = Vec::new();
    let mut line_start = 0usize;
    for (i, &b) in buf.iter().enumerate() {
        if b == b'\n' {
            lines.push((start + line_start as u64, &buf[line_start..i]));
            line_start = i + 1;
        }
    }
    if line_start < buf.len() {
        lines.push((start + line_start as u64, &buf[line_start..]));
    }

    let keep_from = lines.len().saturating_sub(max_lines);
    let kept = lines.get(keep_from..).unwrap_or(&[]);
    let start_offset = kept.first().map(|&(o, _)| o).unwrap_or(end);
    let out: Vec<String> = kept
        .iter()
        .map(|&(_, s)| {
            String::from_utf8_lossy(s.strip_suffix(b"\r").unwrap_or(s))
                .into_owned()
        })
        .collect();
    Ok((start_offset, out))
}

/// Return the newest `max_lines` lines of the log (the initial page).
///
/// `path` selects the file (default app log when absent). Returns
/// `{ lines, start_bytes, next_bytes }`:
/// - `next_bytes`: current file length — pass to [`get_log_lines`] to live-tail.
/// - `start_bytes`: byte offset where the returned block begins — pass to
///   [`read_log_before`] to page in older lines (`0` ⇒ no older lines).
#[tauri::command]
pub async fn tail_log(
    state: State<'_, GuiState>,
    max_lines: usize,
    path: Option<String>,
) -> Result<serde_json::Value, String> {
    let log_path = resolve_log_path(&state, path)?;
    if !log_path.exists() {
        return Ok(serde_json::json!({
            "lines": [], "start_bytes": 0u64, "next_bytes": 0u64,
        }));
    }
    let len = std::fs::metadata(&log_path)
        .map_err(|e| format!("stat log file: {e}"))?
        .len();
    let (start_bytes, lines) = read_lines_before(&log_path, len, max_lines)
        .map_err(|e| format!("read log file: {e}"))?;
    Ok(serde_json::json!({
        "lines": lines,
        "start_bytes": start_bytes,
        "next_bytes": len,
    }))
}

/// Page in up to `max_lines` older lines ending just before `before_bytes`.
///
/// Returns `{ lines, start_bytes }` where `start_bytes` is the new oldest
/// offset (`0` ⇒ the file head was reached).
#[tauri::command]
pub async fn read_log_before(
    state: State<'_, GuiState>,
    before_bytes: u64,
    max_lines: usize,
    path: Option<String>,
) -> Result<serde_json::Value, String> {
    let log_path = resolve_log_path(&state, path)?;
    if !log_path.exists() || before_bytes == 0 {
        return Ok(serde_json::json!({ "lines": [], "start_bytes": 0u64 }));
    }
    let (start_bytes, lines) =
        read_lines_before(&log_path, before_bytes, max_lines)
            .map_err(|e| format!("read log file: {e}"))?;
    Ok(serde_json::json!({
        "lines": lines,
        "start_bytes": start_bytes,
    }))
}

/// Live-tail: return only the bytes appended since `since_bytes`.
///
/// Seeks straight to `since_bytes` so only the new tail is read, not the whole
/// file. Returns `{ lines: [...], next_bytes: u64 }`.
#[tauri::command]
pub async fn get_log_lines(
    state: State<'_, GuiState>,
    since_bytes: u64,
    path: Option<String>,
) -> Result<serde_json::Value, String> {
    use std::io::{Read as _, Seek as _, SeekFrom};

    let log_path = resolve_log_path(&state, path)?;
    if !log_path.exists() {
        return Ok(serde_json::json!({ "lines": [], "next_bytes": 0u64 }));
    }

    let mut file = std::fs::File::open(&log_path)
        .map_err(|e| format!("open log file: {e}"))?;
    let len = file
        .metadata()
        .map_err(|e| format!("stat log file: {e}"))?
        .len();

    // Truncation/rotation guard: if the file shrank below our cursor, restart.
    let from = if since_bytes > len { 0 } else { since_bytes };
    if from >= len {
        return Ok(serde_json::json!({ "lines": [], "next_bytes": len }));
    }

    file.seek(SeekFrom::Start(from))
        .map_err(|e| format!("seek log file: {e}"))?;
    let mut buf = Vec::with_capacity((len - from) as usize);
    file.read_to_end(&mut buf)
        .map_err(|e| format!("read log file: {e}"))?;

    let text = String::from_utf8_lossy(&buf);
    let lines: Vec<&str> = text.lines().collect();

    Ok(serde_json::json!({
        "lines": lines,
        "next_bytes": len,
    }))
}

/// Clear the log position counter so the next `get_log_lines(0)` re-reads all.
#[tauri::command]
pub async fn clear_log_position(
    state: State<'_, GuiState>,
) -> Result<(), String> {
    let mut pos = state
        .log_read_pos
        .lock()
        .map_err(|e| format!("lock log_read_pos: {e}"))?;
    *pos = 0;
    Ok(())
}

/// Empty a log file in place (the "Clear" button in the Logs tab).
///
/// `path` selects the file, matching [`tail_log`]'s resolution: absent/empty
/// means the app log. The app log is held open by this process's logger, so it
/// is truncated through the shared [`LogHandle`] — that takes the writer's lock
/// and rewinds the cursor, avoiding a torn write or a sparse hole. Other files
/// (e.g. the mpv log, written by an external process) are truncated directly.
#[tauri::command]
pub async fn clear_log_file(
    state: State<'_, GuiState>,
    path: Option<String>,
) -> Result<(), String> {
    let target = resolve_log_path(&state, path)?;
    let app_log = state
        .log_file
        .lock()
        .map_err(|e| format!("lock log_file: {e}"))?
        .clone();

    // The app log: clear it through the logger so the in-process write cursor is
    // reset in lock-step with the truncation.
    if target == app_log
        && let Some(handle) = state
            .log_handle
            .lock()
            .map_err(|e| format!("lock log_handle: {e}"))?
            .as_ref()
    {
        match handle.clear_log_file() {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                crate::elevated_fs::truncate_file(&target).map_err(
                    |elevated| {
                        log_clear_elevation_error(
                            &target,
                            "clear_app_log_handle",
                            &e,
                            &elevated,
                        )
                    },
                )?;
                return Ok(());
            }
            Err(e) => {
                return Err(log_clear_error(
                    &target,
                    "clear_app_log_handle",
                    &e,
                ));
            }
        }
    }

    // Any other file (or a missing logger handle): a plain truncate is enough,
    // since no in-process handle holds a stale cursor into it.
    truncate_log_file_with_diagnostics(
        &target,
        "open_log_file",
        "truncate_log_file",
    )
}

/// Open the directory containing the application log file.
#[tauri::command]
pub async fn open_log_folder(
    app: tauri::AppHandle,
    state: State<'_, GuiState>,
) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt as _;
    let log_path = state
        .log_file
        .lock()
        .map_err(|e| format!("lock log_file: {e}"))?
        .clone();
    let dir = log_path
        .parent()
        .ok_or_else(|| "log file has no parent directory".to_owned())?;
    crate::elevated_fs::create_dir_all(dir)
        .map_err(|e| format!("create log dir: {e}"))?;
    app.opener()
        .open_path(dir.to_string_lossy(), None::<&str>)
        .map_err(|e| format!("open folder: {e}"))
}

// ── File picker ────────────────────────────────────────────────────────────────

/// Open a native file-picker and return the selected path as a string.
///
/// Returns `None` when the user cancels.
#[tauri::command]
pub async fn pick_player_path(
    app: tauri::AppHandle,
) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt as _;

    let path = app
        .dialog()
        .file()
        .set_title("选择播放器可执行文件")
        .blocking_pick_file();

    Ok(path.map(|p| p.to_string()))
}

/// Open a native folder-picker dialog and return the chosen directory path.
#[tauri::command]
pub async fn pick_folder(
    app: tauri::AppHandle,
) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt as _;

    let path = app
        .dialog()
        .file()
        .set_title("选择下载目录")
        .blocking_pick_folder();

    Ok(path.map(|p| p.to_string()))
}

/// Return the system default downloads directory path, or an empty string if
/// the platform cannot determine one. Used as a placeholder in the GUI.
#[tauri::command]
pub fn default_download_dir() -> String {
    dirs::download_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Return the log file paths the GUI knows about.
///
/// Returns `{ app_log: String|null, mpv_log: String|null }`.
#[tauri::command]
pub async fn get_log_paths(
    state: State<'_, GuiState>,
) -> Result<serde_json::Value, String> {
    let app_log = state
        .log_file
        .lock()
        .map_err(|e| format!("lock log_file: {e}"))?
        .to_string_lossy()
        .into_owned();

    let mpv_log = platform::log_dir().map(|d| d.join(MPV_LOG_FILE));

    Ok(serde_json::json!({
        "app_log": app_log,
        "mpv_log": mpv_log.map(|p| p.to_string_lossy().into_owned()),
    }))
}

/// Check whether a file path exists on disk.
#[tauri::command]
pub fn path_exists(path: String) -> bool {
    std::path::Path::new(&path).exists()
}

// ── Cache ──────────────────────────────────────────────────────────────────────

/// Sentinel error returned by [`clear_cache`] when the service is still running.
/// The frontend maps this to a localized "stop the service first" message.
pub const ERR_SERVICE_RUNNING: &str = "SERVICE_RUNNING";

/// Log files that count as clearable cache: the app log (`kiseki.log`) and the
/// mpv log (`mpv.log`), both written under the `log/` sub-directory.
fn cache_log_paths(state: &GuiState) -> Result<Vec<PathBuf>, String> {
    let app_log = state
        .log_file
        .lock()
        .map_err(|e| format!("lock log_file: {e}"))?
        .clone();
    let mut paths = vec![app_log];
    if let Some(log) = platform::log_dir() {
        paths.push(log.join(MPV_LOG_FILE));
    }
    Ok(paths)
}

/// Recursively sum the byte size of every regular file under `dir`, skipping
/// `exclude` (and anything beneath it).
///
/// Missing directories contribute zero so a fresh install reports no cache.
/// `exclude` keeps config backups out of the cache total even if they were ever
/// nested inside the cache tree.
fn dir_size(dir: &std::path::Path, exclude: Option<&std::path::Path>) -> u64 {
    let mut total = 0u64;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if exclude.is_some_and(|ex| path == ex) {
            continue;
        }
        match entry.file_type() {
            Ok(ft) if ft.is_dir() => total += dir_size(&path, exclude),
            Ok(ft) if ft.is_file() => {
                total += entry.metadata().map(|m| m.len()).unwrap_or(0);
            }
            _ => {}
        }
    }
    total
}

/// Total clearable cache size: the log files plus everything under `cache/`.
#[tauri::command]
pub async fn get_cache_size(state: State<'_, GuiState>) -> Result<u64, String> {
    let mut total: u64 = cache_log_paths(&state)?
        .iter()
        .filter_map(|p| std::fs::metadata(p).ok())
        .map(|m| m.len())
        .sum();
    if let Some(cache) = platform::cache_dir() {
        // Config backups are not cache — never count them.
        total += dir_size(&cache, platform::backup_dir().as_deref());
    }
    Ok(total)
}

/// Clear the cache: truncate the log files and delete everything under `cache/`.
///
/// Refuses while the service is running (returns [`ERR_SERVICE_RUNNING`]).
/// Logs are truncated rather than deleted — that is race-safe against a logger
/// that still holds the file open. The `cache/` tree (download cache, bangumi
/// subject cache, future per-feature caches) is removed entirely and recreated
/// empty, since the service is stopped and holds no handles into it.
/// Returns the number of bytes freed.
#[tauri::command]
pub async fn clear_cache(state: State<'_, GuiState>) -> Result<u64, String> {
    if state.running.load(Ordering::Acquire) {
        return Err(ERR_SERVICE_RUNNING.to_owned());
    }
    let mut freed = 0u64;
    let mut errors: Vec<String> = Vec::new();
    let app_log = state
        .log_file
        .lock()
        .map_err(|e| format!("lock log_file: {e}"))?
        .clone();
    for path in cache_log_paths(&state)? {
        let size = match std::fs::metadata(&path) {
            Ok(meta) => meta.len(),
            Err(_) => continue, // missing file → nothing to clear
        };
        if path == app_log {
            match clear_log_file(state.clone(), None).await {
                Ok(()) => freed += size,
                Err(e) => errors.push(format!("{}: {e}", path.display())),
            }
            continue;
        }
        match truncate_log_file_with_diagnostics(
            &path,
            "open_cache_log_file",
            "truncate_cache_log_file",
        ) {
            Ok(()) => freed += size,
            Err(e) => errors.push(format!("{}: {e}", path.display())),
        }
    }
    if let Some(cache) = platform::cache_dir()
        && cache.is_dir()
    {
        // Clear the cache tree entry-by-entry, preserving config backups: they
        // are not cache and must survive a cache clear (they live under
        // `backup/`, but skip the dir explicitly so the guarantee holds even if
        // that ever moves under `cache/`).
        let backup = platform::backup_dir();
        freed += dir_size(&cache, backup.as_deref());
        if let Ok(entries) = std::fs::read_dir(&cache) {
            for entry in entries.flatten() {
                let path = entry.path();
                if backup.as_deref().is_some_and(|ex| path == ex) {
                    continue;
                }
                let is_dir =
                    entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false);
                let res = if is_dir {
                    std::fs::remove_dir_all(&path)
                } else {
                    std::fs::remove_file(&path)
                };
                if let Err(e) = res {
                    if e.kind() != std::io::ErrorKind::PermissionDenied {
                        errors.push(format!("{}: {e}", path.display()));
                        continue;
                    }
                    let elevated = if is_dir {
                        crate::elevated_fs::remove_dir_all(&path)
                    } else {
                        crate::elevated_fs::remove_file(&path)
                    };
                    if let Err(elevated_err) = elevated {
                        errors.push(format!(
                            "{}: {e}; elevated: {elevated_err}",
                            path.display()
                        ));
                    }
                }
            }
        }
    }
    if errors.is_empty() {
        info!(freed, "cache cleared");
        Ok(freed)
    } else {
        Err(errors.join("; "))
    }
}

// ── Config backup / restore / reset ──────────────────────────────────────────────

/// List existing config backups, newest first.
#[tauri::command]
pub async fn list_config_backups()
-> Result<Vec<crate::backup::BackupEntry>, String> {
    crate::backup::list_backups()
}

/// Create a timestamped backup of the current config; returns the new entry.
///
/// The underlying I/O is synchronous (zip + write); `spawn_blocking` keeps
/// it off the async executor thread so the Tokio runtime stays responsive.
#[tauri::command]
pub async fn backup_config(
    state: State<'_, GuiState>,
) -> Result<crate::backup::BackupEntry, String> {
    // Local deviation (config-writer closure): create_backup may seed
    // a default config when none exists, and must snapshot a config
    // that no concurrent writer is mid-way through replacing.
    let _cfg_guard = state.config_lock.lock().await;
    let entry =
        tauri::async_runtime::spawn_blocking(crate::backup::create_backup)
            .await
            .map_err(|e| format!("backup task panicked: {e}"))??;
    debug!(name = %entry.name, "config backed up");
    Ok(entry)
}

/// Restore the config from a backup archive at `path`, then reload the server.
///
/// Same rationale as `backup_config`: sync zip + write wrapped in
/// `spawn_blocking`.
#[tauri::command]
pub async fn restore_config(
    state: State<'_, GuiState>,
    path: String,
) -> Result<(), String> {
    // Serialize with update_config_field/reload_config so a concurrent UI
    // edit cannot interleave with the restore write + reload.
    let _cfg_guard = state.config_lock.lock().await;
    let path_clone = path.clone();
    tauri::async_runtime::spawn_blocking(move || {
        crate::backup::restore_backup(&path_clone)
    })
    .await
    .map_err(|e| format!("restore task panicked: {e}"))??;
    debug!(path = %path, "config restored from backup");
    // Push the restored config into a running server, if any. The backup
    // was validated as a Config before overwriting, so this reload can
    // only fail operationally (e.g. port rebind), not on config content.
    reload_config_locked(&state)
        .await
        .map_err(|e| format!("apply restored config: {e}"))?;
    Ok(())
}

/// Delete a backup archive at `path`.
#[tauri::command]
pub async fn delete_config_backup(path: String) -> Result<(), String> {
    crate::backup::delete_backup(&path)?;
    debug!(path = %path, "config backup deleted");
    Ok(())
}

/// Reveal a backup archive in the system file manager (selects the file).
#[tauri::command]
pub async fn reveal_config_backup(
    app: tauri::AppHandle,
    path: String,
) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt as _;
    app.opener()
        .reveal_item_in_dir(&path)
        .map_err(|e| format!("reveal backup: {e}"))
}

/// Reset the config to the bundled default, then reload the server.
#[tauri::command]
pub async fn reset_config(state: State<'_, GuiState>) -> Result<(), String> {
    // Local deviation (config-writer closure): reset is a config
    // writer; hold config_lock across the overwrite + reload so a
    // concurrent field edit cannot land between them (and use the
    // already-locked reload to avoid re-acquiring).
    let _cfg_guard = state.config_lock.lock().await;
    crate::backup::reset_config()?;
    debug!("config reset to default");
    let _ = reload_config_locked(&state).await;
    Ok(())
}

// ── App info ───────────────────────────────────────────────────────────────────

/// Return the running application version string: `nightly-<short_sha>` for
/// nightly builds (when a build SHA is embedded), or `CARGO_PKG_VERSION` for
/// stable builds.
#[tauri::command]
pub fn get_app_version() -> String {
    if BUILD_CHANNEL.eq_ignore_ascii_case("nightly") && !BUILD_SHA.is_empty() {
        format!("nightly-{}", short_sha(BUILD_SHA))
    } else {
        env!("CARGO_PKG_VERSION").to_owned()
    }
}

/// GitHub repository stable releases are checked against, in `owner/repo` form.
const GITHUB_REPO: &str = "PiliPili-Squad/Kiseki";
/// GitHub repository nightly pre-releases are checked against, in `owner/repo` form.
const NIGHTLY_GITHUB_REPO: &str = "PiliPili-Squad/Kiseki";
const NIGHTLY_TAG: &str = "nightly";
const BUILD_CHANNEL: &str = env!("ETLP_BUILD_CHANNEL");
const BUILD_SHA: &str = env!("ETLP_BUILD_SHA");
const GITHUB_WEB_BASE: &str = "https://github.com";
const GITHUB_API_BASE: &str = "https://api.github.com";
const GITHUB_LATEST_RELEASE_PAGE: &str =
    "https://github.com/%s/releases/latest";
const GITHUB_TAGGED_RELEASE_PAGE: &str =
    "https://github.com/%s/releases/tag/%s";
const GITHUB_API_RETRY_LIMIT: usize = 3;
const GITHUB_RETRY_BASE_DELAY_MS: u64 = 300;
const ERR_UPDATE_RATE_LIMITED: &str = "github rate limited";
const ERR_UPDATE_CHECKSUM_MISMATCH: &str = "update checksum mismatch";

/// Result of an update check surfaced to the frontend.
#[derive(Debug, Clone, serde::Serialize)]
pub struct UpdateInfo {
    /// The running version.
    pub current: String,
    /// The latest release tag (without a leading `v`); empty when unknown.
    pub latest: String,
    /// Whether `latest` is newer than `current`.
    pub has_update: bool,
    /// The release page to open when the user chooses to update.
    pub url: String,
    /// Channel providing this update (`"stable"` or `"nightly"`).
    pub channel: String,
}

/// Live progress of the update pipeline, broadcast on the `update-progress`
/// event so the frontend can render a download bar and an "installing" toast.
#[derive(Debug, Clone, serde::Serialize)]
pub struct UpdateProgress {
    /// Pipeline stage: `"download"`, `"extract"`, or `"install"`.
    pub phase: &'static str,
    /// Units processed so far (bytes while downloading, entries while
    /// extracting).
    pub received: u64,
    /// Total units; `0` when the size is unknown (renders as indeterminate).
    pub total: u64,
}

/// Broadcast a single [`UpdateProgress`] frame; emit failures are non-fatal.
fn emit_update_progress(
    app: &tauri::AppHandle,
    phase: &'static str,
    received: u64,
    total: u64,
) {
    use tauri::Emitter as _;
    let _ = app.emit(
        "update-progress",
        UpdateProgress {
            phase,
            received,
            total,
        },
    );
}

/// Whether dotted-numeric version `a` is strictly newer than `b`.
///
/// Compares component by component (`0.0.3` > `0.0.2`); non-numeric suffixes on
/// a component are ignored. Missing trailing components count as zero.
fn version_gt(a: &str, b: &str) -> bool {
    let parse = |s: &str| -> Vec<u64> {
        s.split('.')
            .map(|p| {
                p.chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
                    .parse::<u64>()
                    .unwrap_or(0)
            })
            .collect()
    };
    let (av, bv) = (parse(a), parse(b));
    for i in 0..av.len().max(bv.len()) {
        let x = av.get(i).copied().unwrap_or(0);
        let y = bv.get(i).copied().unwrap_or(0);
        if x != y {
            return x > y;
        }
    }
    false
}

/// Whether dotted-numeric versions `a` and `b` are equal, ignoring a
/// leading `v`/`V` and missing trailing components (`v0.4` == `0.4.0`).
///
/// Known residual (recorded 2026-12-28, not fixed): suffix-blind —
/// `0.4.0-alpha`/`0.4.0+build` compare equal to `0.4.0`, so a nightly
/// could be offered an alpha stable of the same number. Mitigated by
/// GitHub `latest` excluding prereleases and the exact-string meta
/// check; needs a publisher mis-release to trigger. `version_gt`
/// shares the blindness; fix both with one strict parser if revisited.
fn version_eq(a: &str, b: &str) -> bool {
    let norm = |s: &str| {
        s.trim()
            .trim_start_matches(['v', 'V'])
            .split('.')
            .map(|p| {
                p.chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
                    .parse::<u64>()
                    .unwrap_or(0)
            })
            .collect::<Vec<_>>()
    };
    let (av, bv) = (norm(a), norm(b));
    (0..av.len().max(bv.len())).all(|i| {
        av.get(i).copied().unwrap_or(0) == bv.get(i).copied().unwrap_or(0)
    })
}

/// Build a HTTP client for outbound GUI requests that honours the saved
/// proxy settings.
///
/// The config is read on every call, so toggling the proxy switch takes effect
/// immediately without restarting the app. The standard [`etlp_core::UA_KISEKI`]
/// user agent is always used — callers must not hand-craft one.
fn build_proxied_http_client() -> Result<HttpClient, String> {
    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    let config = load_or_default_config(&cfg_dir)?;
    HttpClientBuilder::new()
        .proxy_http(config.dev.proxy_http.clone())
        .proxy_https(config.dev.proxy_https.clone())
        .proxy_enabled(config.dev.proxy_enabled)
        .cert_verify(!config.dev.skip_certificate_verify)
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| format!("build http client: {e}"))
}

fn build_proxied_download_client() -> Result<reqwest::Client, String> {
    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    let config = load_or_default_config(&cfg_dir)?;
    build_media_download_client(
        config.dev.proxy_http.clone(),
        config.dev.proxy_https.clone(),
        config.dev.proxy_enabled,
        !config.dev.skip_certificate_verify,
    )
    .map_err(|e| format!("build download client: {e}"))
}

#[derive(Debug, serde::Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    target_commitish: Option<String>,
    html_url: Option<String>,
    #[serde(default)]
    assets: Vec<GithubReleaseAsset>,
}

#[derive(Debug, serde::Deserialize)]
struct GithubReleaseAsset {
    name: String,
    browser_download_url: String,
}

fn latest_release_page_url_for(repo: &str) -> String {
    GITHUB_LATEST_RELEASE_PAGE.replace("%s", repo)
}

fn tagged_release_page_url_for(repo: &str, tag: &str) -> String {
    GITHUB_TAGGED_RELEASE_PAGE
        .replacen("%s", repo, 1)
        .replacen("%s", tag, 1)
}

fn is_hex_sha(s: &str) -> bool {
    (7..=40).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn short_sha(s: &str) -> String {
    s.chars().take(7).collect::<String>().to_ascii_lowercase()
}

fn extract_nightly_sha(release: &GithubRelease) -> Option<String> {
    if let Some(name) = release.name.as_deref() {
        for segment in name.split('(').skip(1) {
            if let Some(candidate) = segment.split(')').next() {
                let trimmed = candidate.trim();
                if is_hex_sha(trimmed) {
                    return Some(short_sha(trimmed));
                }
            }
        }
    }

    if let Some(commitish) = release.target_commitish.as_deref() {
        let trimmed = commitish.trim();
        if is_hex_sha(trimmed) {
            return Some(short_sha(trimmed));
        }
    }

    None
}

fn current_version_label(
    pkg_ver: &str,
    build_channel: &str,
    build_sha: &str,
) -> String {
    if build_channel.eq_ignore_ascii_case("nightly") {
        let sha = build_sha.trim();
        if sha.is_empty() {
            format!("{pkg_ver}-nightly")
        } else {
            format!("{pkg_ver}-nightly+{}", short_sha(sha))
        }
    } else {
        pkg_ver.to_owned()
    }
}

fn resolve_stable_update(
    pkg_ver: &str,
    build_channel: &str,
    build_sha: &str,
    release: GithubRelease,
) -> UpdateInfo {
    let current = current_version_label(pkg_ver, build_channel, build_sha);
    let url = release
        .html_url
        .unwrap_or_else(|| latest_release_page_url_for(GITHUB_REPO));
    let latest = release.tag_name.trim_start_matches(['v', 'V']).to_owned();
    let has_update = !latest.is_empty() && version_gt(&latest, pkg_ver);
    UpdateInfo {
        current,
        latest,
        has_update,
        url,
        channel: "stable".to_owned(),
    }
}

fn resolve_nightly_update(
    pkg_ver: &str,
    build_channel: &str,
    build_sha: &str,
    nightly: Option<GithubRelease>,
    stable: Option<GithubRelease>,
) -> Option<UpdateInfo> {
    if let Some(ref stable_release) = stable {
        let stable_latest = stable_release
            .tag_name
            .trim_start_matches(['v', 'V'])
            .to_owned();
        if !stable_latest.is_empty() && version_gt(&stable_latest, pkg_ver) {
            let url = stable_release
                .html_url
                .clone()
                .unwrap_or_else(|| latest_release_page_url_for(GITHUB_REPO));
            return Some(UpdateInfo {
                current: current_version_label(
                    pkg_ver,
                    build_channel,
                    build_sha,
                ),
                latest: stable_latest,
                has_update: true,
                url,
                channel: "stable".to_owned(),
            });
        }
    }

    if let Some(nightly_release) = nightly {
        let current = current_version_label(pkg_ver, build_channel, build_sha);
        let remote_sha = extract_nightly_sha(&nightly_release);
        let latest = match &remote_sha {
            Some(sha) => format!("nightly-{sha}"),
            None => NIGHTLY_TAG.to_owned(),
        };
        let is_running_nightly = build_channel.eq_ignore_ascii_case("nightly");
        let local_sha = short_sha(build_sha.trim());
        let has_update = match &remote_sha {
            Some(sha) => !is_running_nightly || local_sha != *sha,
            None => !is_running_nightly,
        };
        let url = nightly_release.html_url.unwrap_or_else(|| {
            tagged_release_page_url_for(NIGHTLY_GITHUB_REPO, NIGHTLY_TAG)
        });
        return Some(UpdateInfo {
            current,
            latest,
            has_update,
            url,
            channel: "nightly".to_owned(),
        });
    }

    None
}

fn default_update_channel_for(
    build_channel: &str,
) -> etlp_config::UpdateChannel {
    if build_channel.eq_ignore_ascii_case("nightly") {
        etlp_config::UpdateChannel::Nightly
    } else {
        etlp_config::UpdateChannel::Stable
    }
}

fn effective_update_channel(
    configured: Option<etlp_config::UpdateChannel>,
    build_channel: &str,
) -> etlp_config::UpdateChannel {
    configured.unwrap_or_else(|| default_update_channel_for(build_channel))
}

fn configured_update_channel() -> etlp_config::UpdateChannel {
    let configured = platform::config_dir()
        .and_then(|dir| load_or_default_config(&dir).ok())
        .and_then(|cfg| cfg.gui.update_channel);
    effective_update_channel(configured, BUILD_CHANNEL)
}

fn portable_asset_version(filename: &str) -> Option<&str> {
    const SUFFIX: &str = ".zip";

    filename
        .strip_prefix("Kiseki-portable-x64-")
        .or_else(|| filename.strip_prefix("Genshin-portable-x64-"))?
        .strip_suffix(SUFFIX)
}

// Residual (accepted): aliasing is one-way Genshin* -> Kiseki*. A
// transition release still publishing only Genshin*-named assets/meta
// would be refused fail-closed by a Kiseki client; normal releases
// already publish Kiseki* names, so this is not widened.
fn compatible_asset_names(filename: &str) -> Vec<String> {
    let mut names = Vec::new();
    let is_legacy_genshin = filename.starts_with("Genshin");

    if let Some(rest) = filename.strip_prefix("Genshin") {
        names.push(format!("Kiseki{rest}"));
    }
    names.push(filename.to_owned());

    if let Some(version) = portable_asset_version(filename)
        && !version.eq_ignore_ascii_case("nightly")
    {
        let alt_version = version
            .strip_prefix('v')
            .or_else(|| version.strip_prefix('V'))
            .map(str::to_owned)
            .unwrap_or_else(|| format!("v{version}"));
        names.push(format!("Kiseki-portable-x64-{alt_version}.zip"));
        if is_legacy_genshin {
            names.push(format!("Genshin-portable-x64-{alt_version}.zip"));
        }
    }

    let mut deduped = Vec::with_capacity(names.len());
    for name in names {
        if !deduped.contains(&name) {
            deduped.push(name);
        }
    }
    deduped
}

#[cfg(test)]
fn find_release_asset<'a>(
    release: &'a GithubRelease,
    filename: &str,
) -> Option<&'a GithubReleaseAsset> {
    if let Some(asset) =
        release.assets.iter().find(|asset| asset.name == filename)
    {
        return Some(asset);
    }

    let compatible_names = compatible_asset_names(filename)
        .into_iter()
        .map(|name| name.to_ascii_lowercase())
        .collect::<Vec<_>>();

    release.assets.iter().find(|asset| {
        compatible_names.contains(&asset.name.to_ascii_lowercase())
    })
}

#[cfg(test)]
fn available_asset_summary(release: &GithubRelease) -> String {
    const MAX_NAMES: usize = 6;

    let mut names = release
        .assets
        .iter()
        .map(|asset| asset.name.as_str())
        .collect::<Vec<_>>();
    names.sort();

    let shown = names
        .iter()
        .take(MAX_NAMES)
        .copied()
        .collect::<Vec<_>>()
        .join(", ");
    let remaining = names.len().saturating_sub(MAX_NAMES);
    if remaining == 0 {
        shown
    } else {
        format!("{shown}, ... (+{remaining} more)")
    }
}

#[derive(Debug, Clone)]
struct UpdateEndpoints {
    web_base: String,
    api_base: String,
}

impl UpdateEndpoints {
    fn github() -> Self {
        Self {
            web_base: GITHUB_WEB_BASE.to_owned(),
            api_base: GITHUB_API_BASE.to_owned(),
        }
    }

    fn latest_release_page(&self, repo: &str) -> String {
        format!("{}/{repo}/releases/latest", self.web_base)
    }

    fn tagged_release_page(&self, repo: &str, tag: &str) -> String {
        format!("{}/{repo}/releases/tag/{tag}", self.web_base)
    }

    fn release_download(
        &self,
        repo: &str,
        tag: &str,
        filename: &str,
    ) -> String {
        format!(
            "{}/{repo}/releases/download/{tag}/{filename}",
            self.web_base
        )
    }

    fn latest_release_api(&self, repo: &str) -> String {
        format!("{}/repos/{repo}/releases/latest", self.api_base)
    }

    fn tagged_release_api(&self, repo: &str, tag: &str) -> String {
        format!("{}/repos/{repo}/releases/tags/{tag}", self.api_base)
    }
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize, PartialEq, Eq)]
struct UpdateMeta {
    #[serde(default)]
    schema: u32,
    #[serde(default)]
    channel: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    tag: String,
    #[serde(default)]
    sha: Option<String>,
    filename: String,
    #[serde(default)]
    sha256: Option<String>,
    #[serde(default)]
    size: Option<u64>,
}

#[derive(Debug, serde::Deserialize)]
struct GithubLatestWebJson {
    tag_name: String,
}

#[derive(Debug, Clone)]
enum UpdateFetchError {
    RateLimited { status: u16, url: String },
    Other(String),
}

impl UpdateFetchError {
    fn is_rate_limited(&self) -> bool {
        matches!(self, Self::RateLimited { .. })
    }

    fn into_message(self) -> String {
        match self {
            Self::RateLimited { status, url } => {
                format!("{ERR_UPDATE_RATE_LIMITED} (HTTP {status}): {url}")
            }
            Self::Other(msg) => msg,
        }
    }
}

fn is_rate_limited_status(status: u16) -> bool {
    status == 403 || status == 429
}

fn should_retry_net_error(err: &etlp_net::NetError) -> bool {
    match err {
        etlp_net::NetError::Status { status, .. } => *status >= 500,
        etlp_net::NetError::Request { .. } => true,
        etlp_net::NetError::Build(_) | etlp_net::NetError::Decode { .. } => {
            false
        }
    }
}

fn update_meta_filename(target_id: &str) -> String {
    format!("update-meta-{target_id}.json")
}

fn is_safe_asset_filename(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && !name.chars().any(char::is_control)
}

fn normalize_sha256(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(trimmed.to_ascii_lowercase())
    } else {
        None
    }
}

fn tag_from_redirect_location(location: &str) -> Option<String> {
    let (_, after) = location.split_once("/releases/tag/")?;
    let trimmed = after
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_end_matches('/')
        .trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

async fn fetch_json_with_policy<T: serde::de::DeserializeOwned>(
    client: &HttpClient,
    url: &str,
    treat_404_as_none: bool,
) -> Result<Option<T>, UpdateFetchError> {
    let mut last_error = String::new();
    for attempt in 1..=GITHUB_API_RETRY_LIMIT {
        match client.get_json::<T>(url, &[]).await {
            Ok(val) => return Ok(Some(val)),
            Err(etlp_net::NetError::Status { status, url })
                if is_rate_limited_status(status) =>
            {
                warn!(status, url = %url, "github update request rate-limited; stopping retries");
                return Err(UpdateFetchError::RateLimited { status, url });
            }
            Err(etlp_net::NetError::Status { status: 404, .. })
                if treat_404_as_none =>
            {
                return Ok(None);
            }
            Err(e) => {
                let retryable = should_retry_net_error(&e);
                last_error = e.to_string();
                debug!(
                    attempt,
                    max_attempts = GITHUB_API_RETRY_LIMIT,
                    url,
                    retryable,
                    error = %last_error,
                    "github update request failed"
                );
                if !retryable || attempt == GITHUB_API_RETRY_LIMIT {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(
                    GITHUB_RETRY_BASE_DELAY_MS * attempt as u64,
                ))
                .await;
            }
        }
    }
    warn!(
        attempts = GITHUB_API_RETRY_LIMIT,
        url,
        error = %last_error,
        "github update request failed"
    );
    Err(UpdateFetchError::Other(format!(
        "github release request failed: {last_error}"
    )))
}

async fn github_release_optional_with_client(
    client: &HttpClient,
    api: &str,
) -> Result<Option<GithubRelease>, UpdateFetchError> {
    fetch_json_with_policy::<GithubRelease>(client, api, true).await
}

/// What a fetched `update-meta-<target>.json` must agree with before it
/// may vouch for a download. Every field the producer emits is checked
/// against the release the client actually asked about, so a stale,
/// cross-channel, or cross-platform meta cannot redirect the download
/// to a different asset.
struct UpdateMetaExpectation<'a> {
    channel: &'a str,
    tag: &'a str,
    /// Expected release version (stable only; nightly meta carries the
    /// in-development package version, which the client cannot predict).
    version: Option<&'a str>,
    /// Expected asset filename for this platform; the meta filename must
    /// be one of its compatible (Genshin/Kiseki, v-prefix) spellings.
    expected_filename: Option<&'a str>,
}

/// Validate update metadata, returning the normalized SHA-256 the
/// download must match. Fail-closed: unknown schema, channel/tag/version
/// mismatch, a filename for another platform/version, a zero size, or a
/// missing/malformed `sha256` all reject — never downgrade to an
/// unverified download.
fn validate_update_meta(
    meta: &UpdateMeta,
    expected: &UpdateMetaExpectation<'_>,
) -> Result<String, String> {
    if meta.schema != 1 {
        return Err(format!("unsupported update-meta schema {}", meta.schema));
    }
    if !meta.channel.trim().eq_ignore_ascii_case(expected.channel) {
        return Err(format!(
            "update-meta channel {:?} does not match {:?}",
            meta.channel, expected.channel
        ));
    }
    if meta.tag.trim() != expected.tag {
        return Err(format!(
            "update-meta tag {:?} does not match {:?}",
            meta.tag, expected.tag
        ));
    }
    let meta_version = meta.version.trim().trim_start_matches(['v', 'V']);
    if meta_version.is_empty() {
        return Err("update-meta version is empty".to_owned());
    }
    if let Some(version) = expected.version {
        let expected_version = version.trim().trim_start_matches(['v', 'V']);
        if meta_version != expected_version {
            return Err(format!(
                "update-meta version {:?} does not match {:?}",
                meta.version, version
            ));
        }
    }
    let filename = meta.filename.trim();
    if !is_safe_asset_filename(filename) {
        return Err(format!("update-meta filename {filename:?} is unsafe"));
    }
    if let Some(expected_filename) = expected.expected_filename
        && !compatible_asset_names(expected_filename)
            .iter()
            .any(|name| name.eq_ignore_ascii_case(filename))
    {
        return Err(format!(
            "update-meta filename {filename:?} is not a compatible spelling of {expected_filename:?}"
        ));
    }
    if meta.size == Some(0) {
        return Err("update-meta size is zero".to_owned());
    }
    meta.sha256
        .as_deref()
        .and_then(normalize_sha256)
        .ok_or_else(|| "update-meta sha256 is missing or malformed".to_owned())
}

async fn fetch_update_meta(
    client: &HttpClient,
    url: &str,
    expected: &UpdateMetaExpectation<'_>,
    invalid_as_none: bool,
) -> Result<Option<UpdateMeta>, UpdateFetchError> {
    let Some(meta) =
        fetch_json_with_policy::<UpdateMeta>(client, url, true).await?
    else {
        return Ok(None);
    };
    if let Err(reason) = validate_update_meta(&meta, expected) {
        warn!(url, reason, "rejecting invalid update metadata");
        // Check side: an invalid meta means "not ready yet" (schema
        // drift, partially published release), never a hard error and
        // never an installable update. Download side stays fail-closed
        // with an explicit refusal.
        if invalid_as_none {
            return Ok(None);
        }
        return Err(UpdateFetchError::Other(format!(
            "invalid update metadata: {reason}"
        )));
    }
    Ok(Some(meta))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum LatestTagProbe {
    Found(String),
    NotFound,
    Fallback,
}

async fn probe_latest_stable_tag(
    client: &HttpClient,
    endpoints: &UpdateEndpoints,
    repo: &str,
) -> Result<LatestTagProbe, UpdateFetchError> {
    let latest_url = endpoints.latest_release_page(repo);
    let mut head_not_found = false;
    match client.head_probe(&latest_url).await {
        Ok((status, Some(loc))) if (300..400).contains(&status) => {
            if let Some(tag) = tag_from_redirect_location(&loc) {
                return Ok(LatestTagProbe::Found(tag));
            }
        }
        Ok((status, _)) if is_rate_limited_status(status) => {
            warn!(status, url = %latest_url, "github release page probe rate-limited");
            return Err(UpdateFetchError::RateLimited {
                status,
                url: latest_url,
            });
        }
        Ok((404, _)) => {
            head_not_found = true;
            debug!(
                url = %latest_url,
                "HEAD /releases/latest returned 404; verifying with web JSON"
            );
        }
        Ok((status, _)) => {
            debug!(
                status,
                url = %latest_url,
                "HEAD /releases/latest did not yield redirect tag; trying web JSON"
            );
        }
        Err(e) => {
            debug!(
                url = %latest_url,
                error = %e,
                "HEAD /releases/latest failed; trying web JSON"
            );
        }
    }

    // get_json sends `Accept: application/json`, which is what makes
    // github.com answer this page URL with the web JSON payload
    // instead of HTML.
    match fetch_json_with_policy::<GithubLatestWebJson>(
        client,
        &latest_url,
        true,
    )
    .await
    {
        Ok(Some(web)) => {
            let tag = web.tag_name.trim();
            if tag.is_empty() {
                Ok(LatestTagProbe::Fallback)
            } else {
                Ok(LatestTagProbe::Found(tag.to_owned()))
            }
        }
        Ok(None) if head_not_found => Ok(LatestTagProbe::NotFound),
        Ok(None) => Ok(LatestTagProbe::Fallback),
        Err(err) if err.is_rate_limited() => Err(err),
        Err(err) => {
            debug!(
                url = %latest_url,
                error = %err.into_message(),
                "web JSON /releases/latest failed; falling back to API"
            );
            Ok(LatestTagProbe::Fallback)
        }
    }
}

fn resolve_nightly_from_meta(
    pkg_ver: &str,
    build_channel: &str,
    build_sha: &str,
    meta: &UpdateMeta,
    page_url: String,
) -> UpdateInfo {
    let current = current_version_label(pkg_ver, build_channel, build_sha);
    let remote_sha = meta
        .sha
        .as_deref()
        .map(str::trim)
        .filter(|s| is_hex_sha(s))
        .map(short_sha);
    let latest = match &remote_sha {
        Some(sha) => format!("nightly-{sha}"),
        None => NIGHTLY_TAG.to_owned(),
    };
    let is_running_nightly = build_channel.eq_ignore_ascii_case("nightly");
    let local_sha = short_sha(build_sha.trim());
    let has_update = match &remote_sha {
        Some(sha) => !is_running_nightly || local_sha != *sha,
        None => !is_running_nightly,
    };
    UpdateInfo {
        current,
        latest,
        has_update,
        url: page_url,
        channel: "nightly".to_owned(),
    }
}

#[derive(Debug, Clone, Copy)]
struct BuildIdentity<'a> {
    pkg_ver: &'a str,
    channel: &'a str,
    sha: &'a str,
}

async fn check_stable_update_with(
    client: &HttpClient,
    endpoints: &UpdateEndpoints,
    build: BuildIdentity<'_>,
    target_id: Option<&str>,
    expected_asset_for_ver: &impl Fn(&str) -> String,
    allow_equal_from_nightly: bool,
) -> Result<UpdateInfo, UpdateFetchError> {
    let current =
        current_version_label(build.pkg_ver, build.channel, build.sha);
    let is_running_nightly = build.channel.eq_ignore_ascii_case("nightly");

    match probe_latest_stable_tag(client, endpoints, GITHUB_REPO).await? {
        LatestTagProbe::Found(tag) => {
            let latest = tag.trim_start_matches(['v', 'V']).to_owned();
            let page_url = endpoints.tagged_release_page(GITHUB_REPO, &tag);
            // A nightly build may move to the stable build of the
            // *same* version; an older stable release is never offered
            // as an update (no silent downgrade).
            let version_qualifies = !latest.is_empty()
                && (version_gt(&latest, build.pkg_ver)
                    || (allow_equal_from_nightly
                        && is_running_nightly
                        && version_eq(&latest, build.pkg_ver)));
            if !version_qualifies {
                return Ok(UpdateInfo {
                    current,
                    latest,
                    has_update: false,
                    url: page_url,
                    channel: "stable".to_owned(),
                });
            }

            // Asset-ready means a validated update-meta vouches for
            // this platform's asset (see validate_update_meta); a bare
            // asset existence probe no longer counts, since downloads
            // without a meta SHA-256 are refused.
            let asset_ready = match target_id {
                None => true,
                Some(tid) => {
                    let meta_url = endpoints.release_download(
                        GITHUB_REPO,
                        &tag,
                        &update_meta_filename(tid),
                    );
                    let expected_filename = expected_asset_for_ver(&latest);
                    fetch_update_meta(
                        client,
                        &meta_url,
                        &UpdateMetaExpectation {
                            channel: "stable",
                            tag: &tag,
                            version: Some(&latest),
                            expected_filename: (!expected_filename.is_empty())
                                .then_some(expected_filename.as_str()),
                        },
                        true,
                    )
                    .await?
                    .is_some()
                }
            };

            return Ok(UpdateInfo {
                current,
                latest,
                has_update: asset_ready,
                url: page_url,
                channel: "stable".to_owned(),
            });
        }
        LatestTagProbe::NotFound => {
            debug!(
                repo = GITHUB_REPO,
                "stable release probe returned 404; treating as no update available"
            );
            return Ok(UpdateInfo {
                latest: current.clone(),
                current,
                has_update: false,
                url: endpoints.latest_release_page(GITHUB_REPO),
                channel: "stable".to_owned(),
            });
        }
        LatestTagProbe::Fallback => {}
    }

    let api = endpoints.latest_release_api(GITHUB_REPO);
    let Some(release) =
        github_release_optional_with_client(client, &api).await?
    else {
        debug!(
            repo = GITHUB_REPO,
            "stable release API returned 404; treating as no update available"
        );
        return Ok(UpdateInfo {
            latest: current.clone(),
            current,
            has_update: false,
            url: endpoints.latest_release_page(GITHUB_REPO),
            channel: "stable".to_owned(),
        });
    };
    let tag = release.tag_name.clone();
    let mut info =
        resolve_stable_update(build.pkg_ver, build.channel, build.sha, release);
    // Same rule as the probe path: nightly -> stable qualifies only
    // for a strictly newer version, or the same version when the
    // caller allows the equal-version channel switch. An older
    // stable release is never offered (no silent downgrade).
    if allow_equal_from_nightly
        && is_running_nightly
        && version_eq(&info.latest, build.pkg_ver)
    {
        info.has_update = true;
    }
    // REST fallback must meet the same bar as the probe path and the
    // download side: no validated update-meta, no installable update.
    // A legacy/migration release without meta is "not ready", not an
    // update that only fails when the user clicks install.
    if info.has_update
        && let Some(tid) = target_id
    {
        let meta_url = endpoints.release_download(
            GITHUB_REPO,
            &tag,
            &update_meta_filename(tid),
        );
        let expected_filename = expected_asset_for_ver(&info.latest);
        info.has_update = fetch_update_meta(
            client,
            &meta_url,
            &UpdateMetaExpectation {
                channel: "stable",
                tag: &tag,
                version: Some(&info.latest),
                expected_filename: (!expected_filename.is_empty())
                    .then_some(expected_filename.as_str()),
            },
            true,
        )
        .await?
        .is_some();
    }
    Ok(info)
}

async fn check_nightly_only_with(
    client: &HttpClient,
    endpoints: &UpdateEndpoints,
    build: BuildIdentity<'_>,
    target_id: Option<&str>,
    expected_asset_for_ver: &impl Fn(&str) -> String,
) -> Result<UpdateInfo, UpdateFetchError> {
    let page_url =
        endpoints.tagged_release_page(NIGHTLY_GITHUB_REPO, NIGHTLY_TAG);
    if let Some(tid) = target_id {
        let meta_url = endpoints.release_download(
            NIGHTLY_GITHUB_REPO,
            NIGHTLY_TAG,
            &update_meta_filename(tid),
        );
        // Nightly meta must vouch for this platform's nightly asset;
        // its version is the in-development package version, so it
        // cannot be pinned exactly, but a stale meta older than the
        // running build must not report ready.
        let expected_filename = expected_asset_for_ver(NIGHTLY_TAG);
        let meta = fetch_update_meta(
            client,
            &meta_url,
            &UpdateMetaExpectation {
                channel: "nightly",
                tag: NIGHTLY_TAG,
                version: None,
                expected_filename: (!expected_filename.is_empty())
                    .then_some(expected_filename.as_str()),
            },
            true,
        )
        .await?;
        if let Some(meta) = meta {
            let meta_version =
                meta.version.trim().trim_start_matches(['v', 'V']);
            if !version_gt(build.pkg_ver, meta_version) {
                return Ok(resolve_nightly_from_meta(
                    build.pkg_ver,
                    build.channel,
                    build.sha,
                    &meta,
                    page_url,
                ));
            }
            warn!(
                meta_version,
                pkg_ver = build.pkg_ver,
                "stale nightly update metadata; treating as not ready"
            );
        }
        // Known platform but no validated meta: not ready. Do not fall
        // back to the release API, which would report an update the
        // download side refuses as unverified.
        let current =
            current_version_label(build.pkg_ver, build.channel, build.sha);
        return Ok(UpdateInfo {
            latest: current.clone(),
            current,
            has_update: false,
            url: page_url,
            channel: "nightly".to_owned(),
        });
    }

    let api = endpoints.tagged_release_api(NIGHTLY_GITHUB_REPO, NIGHTLY_TAG);
    let Some(release) =
        github_release_optional_with_client(client, &api).await?
    else {
        debug!(
            repo = NIGHTLY_GITHUB_REPO,
            "nightly release API returned 404; treating as no update available"
        );
        let current =
            current_version_label(build.pkg_ver, build.channel, build.sha);
        return Ok(UpdateInfo {
            latest: current.clone(),
            current,
            has_update: false,
            url: page_url,
            channel: "nightly".to_owned(),
        });
    };
    resolve_nightly_update(
        build.pkg_ver,
        build.channel,
        build.sha,
        Some(release),
        None,
    )
    .ok_or_else(|| {
        UpdateFetchError::Other("failed to resolve nightly release".to_owned())
    })
}

async fn check_nightly_update_with(
    client: &HttpClient,
    endpoints: &UpdateEndpoints,
    build: BuildIdentity<'_>,
    target_id: Option<&str>,
    expected_asset_for_ver: &impl Fn(&str) -> String,
) -> Result<UpdateInfo, UpdateFetchError> {
    let (nightly_res, stable_res) = tokio::join!(
        check_nightly_only_with(
            client,
            endpoints,
            build,
            target_id,
            expected_asset_for_ver,
        ),
        check_stable_update_with(
            client,
            endpoints,
            build,
            target_id,
            expected_asset_for_ver,
            false,
        ),
    );

    match (nightly_res, stable_res) {
        // A validated stable update wins over nightly.
        (_, Ok(stable)) if stable.has_update => Ok(stable),
        // Nightly has an update: return it even if the stable
        // check failed.
        (Ok(nightly), _) if nightly.has_update => Ok(nightly),
        // Neither has an update but the stable check failed
        // (e.g. GitHub 429 / network): surface that error
        // instead of masquerading as "no update".
        (Ok(_), Err(stable_err)) => Err(stable_err),
        (Ok(nightly), Ok(_)) => Ok(nightly),
        (Err(nightly_err), _) => Err(nightly_err),
    }
}

struct DownloadTarget {
    filename: String,
    url: String,
    /// Always present: downloads are only resolved from validated
    /// update metadata carrying a SHA-256 (fail-closed, no unverified
    /// direct-asset or API fallback).
    expected_sha256: String,
}

async fn resolve_download_target_with(
    client: &HttpClient,
    endpoints: &UpdateEndpoints,
    is_nightly: bool,
    version: &str,
    fallback_filename: &str,
    target_id: Option<&str>,
) -> Result<DownloadTarget, UpdateFetchError> {
    let (repo, tag) = if is_nightly {
        (NIGHTLY_GITHUB_REPO, NIGHTLY_TAG.to_owned())
    } else {
        (
            GITHUB_REPO,
            format!("v{}", version.trim_start_matches(['v', 'V'])),
        )
    };

    let Some(tid) = target_id else {
        return Err(UpdateFetchError::Other(
            "automatic update is not supported on this platform".to_owned(),
        ));
    };
    let meta_url =
        endpoints.release_download(repo, &tag, &update_meta_filename(tid));
    let expectation = UpdateMetaExpectation {
        channel: if is_nightly { "nightly" } else { "stable" },
        tag: &tag,
        version: (!is_nightly).then_some(version),
        expected_filename: Some(fallback_filename),
    };
    let meta = fetch_update_meta(client, &meta_url, &expectation, false)
        .await?
        .ok_or_else(|| {
            UpdateFetchError::Other(
                "update metadata not found; refusing unverified download"
                    .to_owned(),
            )
        })?;
    // fetch_update_meta already validated; re-derive the normalized
    // digest for the download instead of trusting the raw field.
    let expected_sha256 = validate_update_meta(&meta, &expectation)
        .map_err(UpdateFetchError::Other)?;
    let filename = meta.filename.trim().to_owned();
    let url = endpoints.release_download(repo, &tag, &filename);
    Ok(DownloadTarget {
        filename,
        url,
        expected_sha256,
    })
}

#[cfg(test)]
fn release_asset_url(
    release: &GithubRelease,
    filename: &str,
) -> Result<String, String> {
    find_release_asset(release, filename)
        .map(|asset| asset.browser_download_url.clone())
        .ok_or_else(|| {
            let available = available_asset_summary(release);
            if available.is_empty() {
                format!("release asset not found: {filename}")
            } else {
                format!("release asset not found: {filename}; available: {available}")
            }
        })
}

/// Reset the update staging directory before downloading a fresh asset.
///
/// A previous interrupted download can leave a partial archive with the same
/// filename. Removing the whole staging tree first guarantees the following
/// extraction sees only files from the current update attempt.
fn reset_update_staging_dir(dir: &std::path::Path) -> Result<(), String> {
    if dir.exists() {
        std::fs::remove_dir_all(dir)
            .map_err(|e| format!("cleanup update directory: {e}"))?;
    }
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("create download directory: {e}"))
}

/// Check GitHub for the latest release and compare it to the running version.
///
/// Prefers `github.com` redirect probes and per-platform static metadata assets
/// so routine checks consume zero unauthenticated `api.github.com` quota, only
/// falling back to the REST API for legacy releases without static metadata.
#[tauri::command]
pub async fn check_update() -> Result<UpdateInfo, String> {
    let pkg_ver = env!("CARGO_PKG_VERSION");
    let channel = configured_update_channel();
    let client = build_proxied_http_client()?;
    let endpoints = UpdateEndpoints::github();
    let target_id = platform_target_id();

    let build = BuildIdentity {
        pkg_ver,
        channel: BUILD_CHANNEL,
        sha: BUILD_SHA,
    };

    let info = match channel {
        etlp_config::UpdateChannel::Stable => check_stable_update_with(
            &client,
            &endpoints,
            build,
            target_id,
            &platform_asset_filename,
            true,
        )
        .await
        .map_err(|e| {
            let msg = e.into_message();
            debug!(error = %msg, "update check failed");
            format!("check update: {msg}")
        })?,
        etlp_config::UpdateChannel::Nightly => check_nightly_update_with(
            &client,
            &endpoints,
            build,
            target_id,
            &platform_asset_filename,
        )
        .await
        .map_err(|e| {
            let msg = e.into_message();
            debug!(error = %msg, "nightly update check failed");
            format!("check update: {msg}")
        })?,
    };

    info!(
        current = %info.current,
        latest = %info.latest,
        channel = %info.channel,
        has_update = info.has_update,
        "update check"
    );
    Ok(info)
}

// ── Update download / install ─────────────────────────────────────────────────

/// Stable target identifier used for per-platform `update-meta-<target>.json`.
fn platform_target_id() -> Option<&'static str> {
    inner_target_id()
}

#[cfg(target_os = "macos")]
fn inner_target_id() -> Option<&'static str> {
    if cfg!(target_arch = "aarch64") {
        Some("macos-aarch64")
    } else {
        Some("macos-x64")
    }
}

#[cfg(target_os = "windows")]
fn inner_target_id() -> Option<&'static str> {
    if etlp_server::platform::is_portable() {
        Some("windows-portable")
    } else {
        Some("windows-setup-x64")
    }
}

#[cfg(target_os = "linux")]
fn inner_target_id() -> Option<&'static str> {
    Some("linux-amd64")
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "windows",
    target_os = "linux",
)))]
fn inner_target_id() -> Option<&'static str> {
    None
}

/// Asset filename for the current platform and installation mode.
fn platform_asset_filename(version: &str) -> String {
    inner_asset_name(version)
}

#[cfg(target_os = "macos")]
fn inner_asset_name(version: &str) -> String {
    let arch = if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        "x64"
    };
    format!("Kiseki_{version}_{arch}.dmg")
}

#[cfg(target_os = "windows")]
fn inner_asset_name(version: &str) -> String {
    if etlp_server::platform::is_portable() {
        format!("Kiseki-portable-x64-{version}.zip")
    } else {
        format!("Kiseki_{version}_x64-setup.exe")
    }
}

#[cfg(target_os = "linux")]
fn inner_asset_name(version: &str) -> String {
    format!("Kiseki_{version}_amd64.AppImage")
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "windows",
    target_os = "linux",
)))]
fn inner_asset_name(_version: &str) -> String {
    String::new()
}

/// Stream `url` into `dest` while computing SHA-256 in a single pass.
///
/// When `expected_sha256` is provided and does not match the downloaded bytes,
/// `dest` is closed and removed before returning an error so corrupt or
/// tampered archives never reach extraction/installation.
async fn download_to_path_with_sha256<F>(
    client: &reqwest::Client,
    url: &str,
    dest: &std::path::Path,
    expected_sha256: Option<&str>,
    mut on_progress: F,
) -> Result<(), String>
where
    F: FnMut(u64, u64),
{
    use sha2::{Digest as _, Sha256};
    use tokio::io::AsyncWriteExt as _;

    const PROGRESS_INTERVAL: std::time::Duration =
        std::time::Duration::from_millis(120);

    let mut resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("download request failed: {e}"))?;

    let status = resp.status().as_u16();
    if is_rate_limited_status(status) {
        return Err(format!(
            "{ERR_UPDATE_RATE_LIMITED} (HTTP {status}): {url}"
        ));
    }
    if !resp.status().is_success() {
        return Err(format!("download failed: HTTP {status}"));
    }

    // `Content-Length` is absent for chunked responses; `0` then renders as an
    // indeterminate bar on the frontend instead of a misleading percentage.
    let total = resp.content_length().unwrap_or(0);

    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("create download dir: {e}"))?;
    }
    let mut file = tokio::fs::File::create(dest)
        .await
        .map_err(|e| format!("create downloaded file: {e}"))?;

    let mut hasher = Sha256::new();
    let mut received: u64 = 0;
    let mut last_emit = std::time::Instant::now();
    on_progress(0, total);

    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("read response chunk: {e}"))?
    {
        file.write_all(&chunk)
            .await
            .map_err(|e| format!("write downloaded file: {e}"))?;
        hasher.update(&chunk);
        received += chunk.len() as u64;
        if last_emit.elapsed() >= PROGRESS_INTERVAL {
            on_progress(received, total);
            last_emit = std::time::Instant::now();
        }
    }

    file.flush()
        .await
        .map_err(|e| format!("flush downloaded file: {e}"))?;
    // Close the file handle before any potential Windows `remove_file`.
    drop(file);

    if let Some(expected) = expected_sha256 {
        let actual = sha256_hex(&hasher.finalize());
        if !actual.eq_ignore_ascii_case(expected) {
            let _ = tokio::fs::remove_file(dest).await;
            warn!(
                expected,
                actual,
                dest = %dest.display(),
                "downloaded update SHA-256 mismatch; removed corrupt file"
            );
            return Err(format!(
                "{ERR_UPDATE_CHECKSUM_MISMATCH}: expected {expected}, got {actual}"
            ));
        }
    }

    // Final frame: when the size was unknown, report `received` as the total so
    // the bar still settles at 100%.
    on_progress(received, received.max(total));
    Ok(())
}

/// Download `url` to `dest`, creating parent directories as needed.
///
/// Streams the body chunk by chunk so large assets are written incrementally
/// and `update-progress` events can report live download progress. Emits are
/// throttled to at most one per `PROGRESS_INTERVAL` to avoid flooding the
/// event channel on fast connections; the final 100% frame is always sent.
async fn download_file(
    app: &tauri::AppHandle,
    url: &str,
    dest: &std::path::Path,
    expected_sha256: Option<&str>,
) -> Result<(), String> {
    let client = build_proxied_download_client()?;
    download_to_path_with_sha256(
        &client,
        url,
        dest,
        expected_sha256,
        |received, total| {
            emit_update_progress(app, "download", received, total)
        },
    )
    .await
}

/// Extract a zip archive to `output_dir`.
///
/// Path components containing `..` are rejected to prevent zip-slip attacks.
#[cfg(target_os = "windows")]
fn extract_zip(
    app: &tauri::AppHandle,
    zip_path: &std::path::Path,
    output_dir: &std::path::Path,
) -> Result<(), String> {
    use std::io::Read as _;

    let file = std::fs::File::open(zip_path)
        .map_err(|e| format!("open zip archive: {e}"))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| format!("parse zip archive: {e}"))?;

    std::fs::create_dir_all(output_dir)
        .map_err(|e| format!("create extraction dir: {e}"))?;

    let entry_count = archive.len();
    emit_update_progress(app, "extract", 0, entry_count as u64);
    for i in 0..entry_count {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("read zip entry {i}: {e}"))?;

        let raw_name = entry.name().to_owned();
        let safe_rel: std::path::PathBuf = raw_name
            .trim_start_matches(['/', '\\'])
            .split(['/', '\\'])
            .filter(|seg| !seg.is_empty() && *seg != "..")
            .collect();
        let entry_path = output_dir.join(&safe_rel);

        if entry.is_dir() {
            std::fs::create_dir_all(&entry_path)
                .map_err(|e| format!("mkdir {}: {e}", entry_path.display()))?;
        } else {
            if let Some(parent) = entry_path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("mkdir parent: {e}"))?;
            }
            let mut out = std::fs::File::create(&entry_path)
                .map_err(|e| format!("create {}: {e}", entry_path.display()))?;
            let mut buf = Vec::new();
            entry
                .read_to_end(&mut buf)
                .map_err(|e| format!("read zip entry: {e}"))?;
            std::io::Write::write_all(&mut out, &buf)
                .map_err(|e| format!("write {}: {e}", entry_path.display()))?;
        }
        emit_update_progress(
            app,
            "extract",
            (i + 1) as u64,
            entry_count as u64,
        );
    }
    Ok(())
}

/// Launch the downloaded installer on the current platform.
///
/// Returns `Ok(true)` when the app is exiting to hand off to an installer or
/// helper script, or `Ok(false)` when a manual fallback (e.g. opening a DMG)
/// was launched while keeping the current app running.
fn apply_update_installer(
    app: &tauri::AppHandle,
    dest: &std::path::Path,
) -> Result<bool, String> {
    apply_installer_inner(app, dest)
}

#[cfg(any(target_os = "macos", test))]
const MACOS_UPDATE_SCRIPT: &str = r#"#!/bin/sh
# ETLP macOS auto-update: wait for the app to quit, atomically replace the
# installed bundle from the downloaded DMG (supporting cross-name rebrands such
# as Genshin.app -> Kiseki.app), then relaunch the new version.
set -e
PID="$1"
DMG="$2"
TARGET="${3%/}"
UPDATED=0
NEW=""
OLD=""
FINAL_TARGET="$TARGET"

# Wait for the running app to exit so its bundle can be replaced safely.
while kill -0 "$PID" 2>/dev/null; do sleep 0.3; done

MOUNT=$(mktemp -d /tmp/kiseki-update.XXXXXX)
cleanup() {
    rc=$?
    hdiutil detach "$MOUNT" >/dev/null 2>&1 || true
    rmdir "$MOUNT" 2>/dev/null || true
    if [ -n "$NEW" ]; then
        rm -rf "$NEW" 2>/dev/null || true
    fi
    if [ "$rc" -ne 0 ] && [ "$UPDATED" -eq 0 ]; then
        open "$DMG" >/dev/null 2>&1 || open -a "$TARGET" >/dev/null 2>&1 || true
    fi
    rm -f "$0"
}
trap cleanup EXIT

if ! hdiutil attach "$DMG" -nobrowse -noautoopen -mountpoint "$MOUNT" \
        >/dev/null 2>&1; then
    open "$DMG"
    UPDATED=1
    exit 0
fi

SRC=""
# Only known bundle names may become the new main app (cross-name rebrand
# Genshin.app -> Kiseki.app, or the currently installed name). An unknown
# sole .app from a bad package must never replace/delete the installed one;
# leaving SRC empty exits into the cleanup fallback (open DMG / old app).
TARGET_NAME=$(basename "$TARGET")
for wanted in "Kiseki.app" "$TARGET_NAME" "Genshin.app"; do
    if [ -d "$MOUNT/$wanted" ]; then
        SRC="$MOUNT/$wanted"
        break
    fi
done

if [ -z "$SRC" ]; then
    exit 1
fi

TARGET_DIR=$(dirname "$TARGET")
SRC_NAME=$(basename "$SRC")
FINAL_TARGET="${TARGET_DIR}/${SRC_NAME}"
NEW="${FINAL_TARGET}.new"
OLD="${FINAL_TARGET}.old"

rm -rf "$NEW" "$OLD"
ditto "$SRC" "$NEW"
xattr -dr com.apple.quarantine "$NEW" 2>/dev/null || true

TARGET_LOWER=$(printf '%s' "$TARGET" | tr '[:upper:]' '[:lower:]')
FINAL_LOWER=$(printf '%s' "$FINAL_TARGET" | tr '[:upper:]' '[:lower:]')

if [ "$FINAL_TARGET" = "$TARGET" ] || [ "$FINAL_LOWER" = "$TARGET_LOWER" ]; then
    mv "$TARGET" "$OLD"
    if mv "$NEW" "$FINAL_TARGET"; then
        rm -rf "$OLD"
        UPDATED=1
    else
        mv "$OLD" "$TARGET" || true
        exit 1
    fi
else
    HAD_EXISTING_FINAL=0
    if [ -e "$FINAL_TARGET" ] || [ -L "$FINAL_TARGET" ]; then
        mv "$FINAL_TARGET" "$OLD"
        HAD_EXISTING_FINAL=1
    fi
    if mv "$NEW" "$FINAL_TARGET"; then
        rm -rf "$OLD"
        UPDATED=1
        rm -rf "$TARGET" 2>/dev/null || true
    else
        if [ "$HAD_EXISTING_FINAL" -eq 1 ]; then
            mv "$OLD" "$FINAL_TARGET" || true
        fi
        exit 1
    fi
fi

open -a "$FINAL_TARGET"
"#;

#[cfg(target_os = "macos")]
fn apply_installer_inner(
    app: &tauri::AppHandle,
    dest: &std::path::Path,
) -> Result<bool, String> {
    // Resolve the running `.app` bundle from the executable path:
    // `<Bundle>.app/Contents/MacOS/<bin>` → the bundle is three levels up.
    let exe = std::env::current_exe()
        .map_err(|e| format!("resolve current exe: {e}"))?;
    let bundle = exe.ancestors().nth(3).filter(|p| {
        p.extension()
            .map(|e| e.eq_ignore_ascii_case("app"))
            .unwrap_or(false)
    });

    // Without a resolvable bundle (e.g. a `cargo run` dev build), fall back to
    // opening the DMG for a manual drag-install.
    let Some(bundle) = bundle else {
        open_dmg_fallback(dest)?;
        return Ok(false);
    };

    let pid = std::process::id();
    let script_path =
        std::env::temp_dir().join(format!("kiseki-update-{pid}.sh"));
    std::fs::write(&script_path, MACOS_UPDATE_SCRIPT)
        .map_err(|e| format!("write install script: {e}"))?;

    // Spawn detached via `/bin/sh` with positional arguments so arbitrary paths
    // (including `$`, backticks, quotes, or spaces) are never shell-expanded.
    std::process::Command::new("/bin/sh")
        .arg(&script_path)
        .arg(pid.to_string())
        .arg(dest)
        .arg(bundle)
        .spawn()
        .map_err(|e| format!("launch install script: {e}"))?;
    info!("macOS update helper launched; exiting to allow bundle swap");
    app.exit(0);
    Ok(true)
}

/// Open the DMG in Finder so the user can drag-install manually. Used as the
/// macOS fallback whenever the silent in-place swap cannot be performed.
#[cfg(target_os = "macos")]
fn open_dmg_fallback(dest: &std::path::Path) -> Result<(), String> {
    std::process::Command::new("open")
        .arg(dest)
        .spawn()
        .map_err(|e| format!("open DMG: {e}"))?;
    Ok(())
}

#[cfg(target_os = "windows")]
fn quote_windows_arg(arg: &str) -> String {
    if arg.is_empty()
        || arg
            .chars()
            .any(|c| c.is_ascii_whitespace() || matches!(c, '"' | '\\'))
    {
        let mut quoted = String::from("\"");
        let mut backslashes = 0usize;
        for ch in arg.chars() {
            match ch {
                '\\' => backslashes += 1,
                '"' => {
                    quoted.push_str(&"\\".repeat(backslashes * 2 + 1));
                    quoted.push('"');
                    backslashes = 0;
                }
                _ => {
                    quoted.push_str(&"\\".repeat(backslashes));
                    quoted.push(ch);
                    backslashes = 0;
                }
            }
        }
        quoted.push_str(&"\\".repeat(backslashes * 2));
        quoted.push('"');
        quoted
    } else {
        arg.to_owned()
    }
}

#[cfg(target_os = "windows")]
fn shell_execute_runas(
    exe: &std::path::Path,
    args: &[String],
) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{PCWSTR, w};

    let mut exe_wide: Vec<u16> = exe.as_os_str().encode_wide().collect();
    exe_wide.push(0);

    let arg_line = args
        .iter()
        .map(|arg| quote_windows_arg(arg))
        .collect::<Vec<_>>()
        .join(" ");
    let mut arg_wide: Vec<u16> = arg_line.encode_utf16().collect();
    arg_wide.push(0);

    // SAFETY: all UTF-16 buffers are null-terminated and outlive the call.
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("runas"),
            PCWSTR(exe_wide.as_ptr()),
            if args.is_empty() {
                PCWSTR::null()
            } else {
                PCWSTR(arg_wide.as_ptr())
            },
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if result.0.addr() > 32 {
        Ok(())
    } else {
        Err(format!(
            "runas failed with ShellExecuteW code {}",
            result.0.addr()
        ))
    }
}

#[cfg(target_os = "windows")]
fn should_retry_with_elevation(error: &std::io::Error) -> bool {
    const ERROR_ELEVATION_REQUIRED: i32 = 740;
    error.kind() == std::io::ErrorKind::PermissionDenied
        || error.raw_os_error() == Some(ERROR_ELEVATION_REQUIRED)
}

#[cfg(target_os = "windows")]
fn windows_silent_install_args() -> Vec<String> {
    vec![String::from("/S"), String::from("/R")]
}

#[cfg(target_os = "windows")]
fn apply_installer_inner(
    app: &tauri::AppHandle,
    dest: &std::path::Path,
) -> Result<bool, String> {
    // Silent NSIS install with `/R` so Tauri's `.onInstSuccess` relaunches
    // the updated app as the desktop user once file replacement finishes.
    // Exit immediately so the installer can replace the locked executable
    // without a file-lock conflict.
    shell_execute_runas(dest, &windows_silent_install_args())?;

    app.exit(0);
    Ok(true)
}

#[cfg(target_os = "windows")]
fn launch_portable_updater(
    updater_exe: &std::path::Path,
    pid: u32,
    tmp_dir: &std::path::Path,
    install_dir: &std::path::Path,
    current_exe: &std::path::Path,
) -> Result<(), String> {
    let args = vec![
        "--pid".to_owned(),
        pid.to_string(),
        "--update-dir".to_owned(),
        tmp_dir
            .to_str()
            .ok_or("update tmp dir contains non-UTF-8 path")?
            .to_owned(),
        "--install-dir".to_owned(),
        install_dir
            .to_str()
            .ok_or("install dir contains non-UTF-8 path")?
            .to_owned(),
        "--exe".to_owned(),
        current_exe
            .to_str()
            .ok_or("exe path contains non-UTF-8 path")?
            .to_owned(),
    ];

    use std::os::windows::process::CommandExt as _;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    match std::process::Command::new(updater_exe)
        .args(&args)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    {
        Ok(_) => Ok(()),
        Err(e) if should_retry_with_elevation(&e) => {
            shell_execute_runas(updater_exe, &args)
        }
        Err(e) => Err(format!("launch updater.exe: {e}")),
    }
}

#[cfg(target_os = "linux")]
fn apply_installer_inner(
    app: &tauri::AppHandle,
    dest: &std::path::Path,
) -> Result<bool, String> {
    use std::os::unix::fs::PermissionsExt as _;

    let mut perms = std::fs::metadata(dest)
        .map_err(|e| format!("stat AppImage: {e}"))?
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(dest, perms)
        .map_err(|e| format!("chmod AppImage: {e}"))?;

    let pid = std::process::id();

    // Wait for the running process to exit before launching the downloaded
    // AppImage so the single-instance lock is released first.
    let launch_downloaded = || -> Result<bool, String> {
        let script = r#"#!/bin/sh
set -e
PID="$1"
NEW="$2"
trap 'rm -f "$0"' EXIT
while kill -0 "$PID" 2>/dev/null; do sleep 0.3; done
"$NEW" &
"#;
        let script_path =
            std::env::temp_dir().join(format!("kiseki-update-launch-{pid}.sh"));
        std::fs::write(&script_path, script)
            .map_err(|e| format!("write launch script: {e}"))?;
        std::process::Command::new("/bin/sh")
            .arg(&script_path)
            .arg(pid.to_string())
            .arg(dest)
            .spawn()
            .map_err(|e| format!("launch AppImage helper: {e}"))?;
        app.exit(0);
        Ok(true)
    };

    // The `APPIMAGE` env var holds the path of the running `.AppImage` file
    // (`current_exe()` instead points into the temporary squashfs mount). When
    // present, overwrite that file atomically via a detached helper.
    let Some(target) = std::env::var_os("APPIMAGE") else {
        return launch_downloaded();
    };

    let script = r#"#!/bin/sh
# ETLP Linux auto-update: wait for the app to quit, atomically overwrite the
# installed AppImage with the downloaded one, then relaunch it.
set -e
PID="$1"
NEW="$2"
TARGET="$3"
STAGED="${TARGET}.new"
UPDATED=0

cleanup() {
    rc=$?
    rm -f "$0" "$STAGED"
    if [ "$rc" -ne 0 ] && [ "$UPDATED" -eq 0 ]; then
        "$TARGET" >/dev/null 2>&1 &
    fi
}
trap cleanup EXIT

while kill -0 "$PID" 2>/dev/null; do sleep 0.3; done

cp -f "$NEW" "$STAGED"
chmod 0755 "$STAGED"
mv -f "$STAGED" "$TARGET"
UPDATED=1
"$TARGET" &
"#;

    let script_path =
        std::env::temp_dir().join(format!("kiseki-update-{pid}.sh"));
    std::fs::write(&script_path, script)
        .map_err(|e| format!("write install script: {e}"))?;
    std::process::Command::new("/bin/sh")
        .arg(&script_path)
        .arg(pid.to_string())
        .arg(dest)
        .arg(&target)
        .spawn()
        .map_err(|e| format!("launch install script: {e}"))?;
    info!("Linux update helper launched; exiting to allow AppImage swap");
    app.exit(0);
    Ok(true)
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "windows",
    target_os = "linux",
)))]
fn apply_installer_inner(
    _app: &tauri::AppHandle,
    _dest: &std::path::Path,
) -> Result<bool, String> {
    Err("automatic update is not supported on this platform".to_owned())
}

/// Download the platform-appropriate release asset and launch the installer.
///
/// **Windows Portable**: downloads the portable zip, extracts it to
/// `update/tmp/`, launches `updater.exe` to perform the in-place swap while
/// the app exits, then quits.
///
/// **Installer builds** (NSIS / DMG / AppImage): downloads and launches the
/// platform installer. On Windows the app exits immediately so NSIS can
/// replace the locked executable.
#[tauri::command]
pub async fn download_and_apply_update(
    app: tauri::AppHandle,
    state: State<'_, GuiState>,
    version: String,
    channel: Option<String>,
) -> Result<bool, String> {
    let _update_guard = state
        .try_begin_update()
        .ok_or_else(|| "update already in progress".to_owned())?;

    let active_players = state.active_players();
    if active_players > 0 {
        warn!(
            active_players,
            "download_and_apply_update proceeding while player session is active"
        );
    }

    let is_nightly = channel
        .as_deref()
        .is_some_and(|c| c.eq_ignore_ascii_case("nightly"))
        || version.eq_ignore_ascii_case(NIGHTLY_TAG)
        || version.starts_with("nightly-");

    let asset_version = if is_nightly {
        NIGHTLY_TAG
    } else {
        version.as_str()
    };
    let filename = platform_asset_filename(asset_version);
    if filename.is_empty() {
        return Err(
            "automatic update is not supported on this platform".to_owned()
        );
    }

    let client = build_proxied_http_client()?;
    let endpoints = UpdateEndpoints::github();
    let target = resolve_download_target_with(
        &client,
        &endpoints,
        is_nightly,
        &version,
        &filename,
        platform_target_id(),
    )
    .await
    .map_err(UpdateFetchError::into_message)?;

    // Portable installations stage updates inside the exe directory;
    // installer builds use the system temp directory (auto-cleaned on reboot).
    let dl_dir = etlp_server::platform::portable_update_dir()
        .unwrap_or_else(|| std::env::temp_dir().join("kiseki-update"));

    let dl_dir_c = dl_dir.clone();
    tauri::async_runtime::spawn_blocking(move || {
        reset_update_staging_dir(&dl_dir_c)
    })
    .await
    .map_err(|e| format!("cleanup update directory task panicked: {e}"))??;

    let dest = dl_dir.join(&target.filename);
    info!(
        url = %target.url,
        dest = %dest.display(),
        has_sha256 = true,
        "downloading update asset"
    );
    download_file(&app, &target.url, &dest, Some(&target.expected_sha256))
        .await?;
    info!(dest = %dest.display(), "update asset downloaded");

    // Windows Portable: extract zip and delegate file-swap to updater.exe.
    #[cfg(target_os = "windows")]
    if etlp_server::platform::is_portable() {
        let tmp_dir = dl_dir.join("tmp");
        let dest_c = dest.clone();
        let tmp_c = tmp_dir.clone();
        let app_c = app.clone();
        tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
            if tmp_c.exists() {
                std::fs::remove_dir_all(&tmp_c)
                    .map_err(|e| format!("cleanup tmp dir: {e}"))?;
            }
            extract_zip(&app_c, &dest_c, &tmp_c)
        })
        .await
        .map_err(|e| format!("extract task panicked: {e}"))?
        .map_err(|e| format!("extract update zip: {e}"))?;

        // Signal the install stage so the frontend shows the "installing" toast
        // before the app exits to hand control to updater.exe.
        emit_update_progress(&app, "install", 0, 0);

        let current_exe = std::env::current_exe()
            .map_err(|e| format!("resolve current exe: {e}"))?;
        let install_dir = current_exe
            .parent()
            .ok_or("executable has no parent directory")?;
        let updater_exe = install_dir.join("updater.exe");

        if !updater_exe.exists() {
            return Err("updater.exe not found in the portable directory. \
                 Please re-download the portable package to get a version \
                 that includes the built-in updater."
                .to_owned());
        }

        // Run a staged copy of updater.exe from `update/` so the installed
        // `<install_dir>/updater.exe` is unlocked and can be overwritten by the
        // new release package without hitting a Windows sharing violation.
        let runner_exe = dl_dir.join("updater-runner.exe");
        std::fs::copy(&updater_exe, &runner_exe)
            .map_err(|e| format!("stage updater runner: {e}"))?;

        let pid = std::process::id();
        launch_portable_updater(
            &runner_exe,
            pid,
            &tmp_dir,
            install_dir,
            &current_exe,
        )?;

        info!("updater-runner.exe launched; exiting to allow file swap");
        app.exit(0);
        return Ok(true);
    }

    // Installer builds (DMG / NSIS / AppImage): announce the install stage, then
    // hand off to the platform installer (which relaunches the new version).
    emit_update_progress(&app, "install", 0, 0);
    apply_update_installer(&app, &dest)
}

/// Returns `true` when the process is running as a Windows Portable
/// installation (all paths are relative to the exe directory).
///
/// Always returns `false` on non-Windows platforms.
#[tauri::command]
pub fn check_is_portable() -> bool {
    etlp_server::platform::is_portable()
}

/// Font directories to scan, covering both system-wide and per-user locations.
///
/// User locations matter: fonts a user installs themselves (e.g. via Font Book
/// on macOS or the "Install for me" option on Windows) land under the home
/// directory and would otherwise be missed.
fn font_directories() -> Vec<std::path::PathBuf> {
    let mut dirs: Vec<std::path::PathBuf> = Vec::new();
    // Only macOS/Linux derive per-user font paths from the home directory;
    // Windows uses %LOCALAPPDATA% instead, so binding it there is unused.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let home = dirs::home_dir();

    #[cfg(target_os = "macos")]
    {
        dirs.push("/System/Library/Fonts".into());
        dirs.push("/System/Library/Fonts/Supplemental".into());
        dirs.push("/Library/Fonts".into());
        if let Some(h) = &home {
            dirs.push(h.join("Library/Fonts"));
        }
    }
    #[cfg(target_os = "windows")]
    {
        dirs.push(r"C:\Windows\Fonts".into());
        // Per-user fonts (Windows 10 1809+): %LOCALAPPDATA%\Microsoft\Windows\Fonts.
        if let Some(local) = dirs::data_local_dir() {
            dirs.push(local.join("Microsoft").join("Windows").join("Fonts"));
        }
    }
    #[cfg(target_os = "linux")]
    {
        dirs.push("/usr/share/fonts".into());
        dirs.push("/usr/local/share/fonts".into());
        if let Some(h) = &home {
            dirs.push(h.join(".fonts"));
            dirs.push(h.join(".local/share/fonts"));
        }
    }

    dirs
}

/// Collect font files under `dir` recursively, up to `depth` levels deep.
///
/// Font directories (notably on Linux) nest by foundry/family, so a flat scan
/// would miss most files; the depth bound keeps the walk cheap and avoids
/// pathological recursion.
fn collect_font_files(
    dir: &std::path::Path,
    depth: u8,
    out: &mut Vec<std::path::PathBuf>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if depth > 0 {
                collect_font_files(&path, depth - 1, out);
            }
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if matches!(ext.as_str(), "ttf" | "otf" | "ttc" | "dfont") {
            out.push(path);
        }
    }
}

/// Read a font file and return its family name(s), preferring the typographic
/// family and a Latin-script name so the value matches what CSS `font-family`
/// expects. Falls back to nothing on parse failure (the caller keeps the stem).
fn font_family_names(path: &std::path::Path) -> Vec<String> {
    let Ok(data) = std::fs::read(path) else {
        return Vec::new();
    };
    let face_count = ttf_parser::fonts_in_collection(&data).unwrap_or(1).max(1);
    let mut names: Vec<String> = Vec::new();
    for index in 0..face_count {
        if let Ok(face) = ttf_parser::Face::parse(&data, index)
            && let Some(name) = best_family_name(&face)
        {
            names.push(name);
        }
    }
    names
}

/// Pick the best family name from a parsed face: the typographic family (name
/// id 16) wins over the legacy family (id 1), and a Latin-script entry wins over
/// a localized one so the picker shows the Latin family name (e.g. "LXGW WenKai")
/// rather than its native-script name.
fn best_family_name(face: &ttf_parser::Face) -> Option<String> {
    use ttf_parser::name_id;
    let mut best: Option<(u8, bool, String)> = None;
    for name in face.names() {
        let priority = match name.name_id {
            name_id::TYPOGRAPHIC_FAMILY => 0u8,
            name_id::FAMILY => 1,
            _ => continue,
        };
        let Some(text) = name.to_string() else {
            continue;
        };
        let text = text.trim().to_owned();
        if text.is_empty() {
            continue;
        }
        let is_latin = text.is_ascii();
        // Lower priority value and Latin script are preferred.
        let better = match &best {
            None => true,
            Some((bp, bl, _)) => {
                priority < *bp || (priority == *bp && is_latin && !*bl)
            }
        };
        if better {
            best = Some((priority, is_latin, text));
        }
    }
    best.map(|(_, _, text)| text)
}

/// Scan the system and per-user font directories for available family names.
///
/// Reads each file's real family name from its `name` table (so a font appears
/// under the name CSS expects, not its filename). Common cross-platform fonts
/// are prepended so they appear at the top of any picker.
///
/// This is CPU- and I/O-bound (it parses every font file), so it must never run
/// on the UI thread — see [`list_system_fonts`], which offloads it.
fn scan_system_fonts() -> Vec<String> {
    let mut fonts: Vec<String> = Vec::new();

    let mut files: Vec<std::path::PathBuf> = Vec::new();
    for dir in font_directories() {
        collect_font_files(&dir, 4, &mut files);
    }
    for file in &files {
        let parsed = font_family_names(file);
        if parsed.is_empty() {
            // Parse failed (e.g. a .dfont resource fork): fall back to the stem.
            if let Some(stem) = file.file_stem().and_then(|s| s.to_str()) {
                fonts.push(stem.to_owned());
            }
        } else {
            fonts.extend(parsed);
        }
    }

    // Always include safe cross-platform presets at the top
    let presets = [
        "system-ui",
        "-apple-system",
        "SF Pro Text",
        "Helvetica Neue",
        "Arial",
        "Segoe UI",
        "Roboto",
        "Noto Sans CJK SC",
        "PingFang SC",
        "Microsoft YaHei",
        "Source Han Sans SC",
    ];
    for p in presets.iter().rev() {
        let s = p.to_string();
        if !fonts.contains(&s) {
            fonts.insert(0, s);
        }
    }

    fonts.sort();
    fonts.dedup();
    fonts
}

/// List the available font families on the current system.
///
/// The scan ([`scan_system_fonts`]) parses every installed font file, which can
/// take hundreds of milliseconds. As a synchronous Tauri command it would run on
/// the main thread and freeze the UI (notably when opening the System tab), so
/// it is offloaded to the blocking pool and the result is cached for the process
/// lifetime — repeat calls (e.g. revisiting the tab) return instantly.
#[tauri::command]
pub async fn list_system_fonts() -> Vec<String> {
    static CACHE: OnceLock<Vec<String>> = OnceLock::new();
    if let Some(cached) = CACHE.get() {
        return cached.clone();
    }
    let fonts = tauri::async_runtime::spawn_blocking(scan_system_fonts)
        .await
        .unwrap_or_default();
    CACHE.get_or_init(|| fonts).clone()
}

// ── System ─────────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn set_autostart(
    app: tauri::AppHandle,
    enabled: bool,
) -> Result<(), String> {
    use tauri_plugin_autostart::ManagerExt;
    if enabled {
        app.autolaunch()
            .enable()
            .map_err(|e| format!("enable autostart: {e}"))?;
    } else {
        app.autolaunch()
            .disable()
            .map_err(|e| format!("disable autostart: {e}"))?;
    }
    // The LaunchAgent backend reports its own state reliably, so the OS
    // registration is the single source of truth — nothing to persist.
    Ok(())
}

#[tauri::command]
pub async fn get_autostart(app: tauri::AppHandle) -> Result<bool, String> {
    use tauri_plugin_autostart::ManagerExt;
    // Query the OS directly: LaunchAgent's `is_enabled()` checks the registered
    // plist, so it is accurate (unlike the old AppleScript backend, which forced
    // us to mirror the choice in the config).
    app.autolaunch()
        .is_enabled()
        .map_err(|e| format!("query autostart: {e}"))
}

// ── Helpers ────────────────────────────────────────────────────────────────────

fn config_file_path() -> Result<PathBuf, String> {
    let dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    // Resolve to the config the app loaded so "edit config" opens the file the
    // user is actually using, not an empty shadow `config.toml`.
    Ok(etlp_config::existing_config_path(&dir)
        .unwrap_or_else(|| dir.join("config.toml")))
}

/// Load config, writing the default template only when no file exists at all.
///
/// IO errors and parse errors preserve the user's file on disk — we return
/// an in-memory default instead of overwriting potentially recoverable data.
pub(crate) fn load_or_default_config(
    cfg_dir: &std::path::Path,
) -> Result<Config, String> {
    use etlp_config::ConfigError;
    match Config::load_from_dir(cfg_dir) {
        Ok(c) => Ok(c),
        Err(ConfigError::NotFound(_)) => {
            let path = cfg_dir.join("config.toml");
            // Attempt to persist defaults; failure is non-fatal. This covers
            // the case where the user cleared the config directory but it still
            // exists — the app should start with defaults rather than erroring.
            // Seed only: never overwrite a file that appeared (or was
            // patched) since the load check above.
            let _ = seed_default_config(&path);
            match Config::load_file(&path) {
                Ok(c) => {
                    debug!(
                        path = %c.path().display(),
                        "default config written and loaded"
                    );
                    Ok(c)
                }
                Err(e) => {
                    // Write failed (e.g. read-only mount) or the file still
                    // doesn't exist — continue with in-memory defaults.
                    warn!(
                        path = %path.display(),
                        "cannot persist default config ({e}); running with \
                         in-memory defaults"
                    );
                    Ok(Config::with_defaults(path))
                }
            }
        }
        Err(ConfigError::Io { path, source }) => {
            error!(
                path = %path.display(),
                "config IO error: {source} — running with defaults"
            );
            Ok(Config::with_defaults(path))
        }
        Err(ConfigError::Parse { path, source }) => {
            error!(
                path = %path.display(),
                "config parse error: {source} — running with defaults"
            );
            Ok(Config::with_defaults(path))
        }
    }
}

/// Overwrite `path` with the default template (reset path). The
/// template — which may be a user-provided `~/Downloads/config.toml`
/// adopted verbatim — is validated as a full [`Config`] before
/// persisting, so an invalid template can never replace a live config
/// and only fail the subsequent reload (Local deviation:
/// config-writer closure).
pub(crate) fn write_default_config(
    path: &std::path::Path,
) -> Result<(), String> {
    write_default_config_with_template(path, &default_config_template())
}

fn validate_default_template(
    path: &std::path::Path,
    template: &str,
) -> Result<(), String> {
    Config::parse_toml(template, path).map(|_| ()).map_err(|e| {
        format!("default config template is invalid, not written: {e}")
    })
}

fn write_default_config_with_template(
    path: &std::path::Path,
    template: &str,
) -> Result<(), String> {
    validate_default_template(path, template)?;
    let template = template.to_owned();
    match etlp_config::write_config_str(path, &template) {
        Ok(()) => {
            debug!(path = %path.display(), "default config written");
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            let tmp = std::env::temp_dir().join(format!(
                "etlp-default-config-{}.toml",
                std::process::id()
            ));
            etlp_config::write_config_str(&tmp, &template)
                .map_err(|e| format!("write temp default config: {e}"))?;
            let result = crate::elevated_fs::copy_file(&tmp, path);
            let _ = std::fs::remove_file(&tmp);
            result.map_err(|e| {
                format!("write default config with elevation: {e}")
            })
        }
        Err(e) => {
            error!(path = %path.display(), "write default config failed: {e}");
            Err(format!("write default config: {e}"))
        }
    }
}

/// Seed the default template only when no config exists yet; returns
/// whether this call created the file. Never overwrites: the create
/// is atomic (`write_config_str_if_absent`), so seeding writers that
/// cannot take `config_lock` (the many `load_or_default_config`
/// readers) still cannot clobber a concurrent create/patch.
///
/// Local deviation: existence is checked first and returns `Ok(false)`
/// without even resolving the template, so an invalid user template in
/// `~/Downloads/config.toml` cannot block saves/edits when a live
/// config already exists. The template is validated as a full
/// [`Config`] only when actually seeding, like
/// [`write_default_config`]. Local deviation: config-writer closure.
pub(crate) fn seed_default_config(
    path: &std::path::Path,
) -> Result<bool, String> {
    if path.is_file() {
        return Ok(false);
    }
    seed_default_config_with_template(path, &default_config_template())
}

fn seed_default_config_with_template(
    path: &std::path::Path,
    template: &str,
) -> Result<bool, String> {
    // Local deviation (see seed_default_config): a live config wins
    // over template validation, including one that appeared after the
    // caller's existence check — re-check on validation failure so a
    // concurrent create is not reported as a template error.
    if path.is_file() {
        return Ok(false);
    }
    if let Err(e) = validate_default_template(path, template) {
        if path.is_file() {
            return Ok(false);
        }
        return Err(e);
    }
    match etlp_config::write_config_str_if_absent(path, template) {
        Ok(created) => {
            if created {
                debug!(path = %path.display(), "default config seeded");
            }
            Ok(created)
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            // Elevated copy overwrites unconditionally, so only use it
            // when the file is still absent; a file that appeared in
            // the meantime wins. (Residual: a create landing between
            // this check and the elevated copy can still be clobbered;
            // that path needs both a permission-denied config dir and
            // a concurrent creator.)
            if path.exists() {
                return Ok(false);
            }
            let tmp = std::env::temp_dir().join(format!(
                "etlp-default-config-{}.toml",
                std::process::id()
            ));
            etlp_config::write_config_str(&tmp, template)
                .map_err(|e| format!("write temp default config: {e}"))?;
            let result = crate::elevated_fs::copy_file(&tmp, path);
            let _ = std::fs::remove_file(&tmp);
            result
                .map(|()| true)
                .map_err(|e| format!("seed default config with elevation: {e}"))
        }
        Err(e) => {
            error!(path = %path.display(), "seed default config failed: {e}");
            Err(format!("seed default config: {e}"))
        }
    }
}

/// Resolve the template used to seed a brand-new config.
///
/// Prefers a user-provided `~/Downloads/config.toml` so users can drop in a
/// pre-filled file and have it adopted verbatim on first run; falls back to
/// the template embedded at build time when none is present (or unreadable).
fn default_config_template() -> String {
    if let Some(home) = dirs::home_dir() {
        let user_template = home.join("Downloads").join("config.toml");
        if user_template.is_file() {
            match std::fs::read_to_string(&user_template) {
                Ok(contents) => {
                    debug!(
                        path = %user_template.display(),
                        "seeding config from user template in Downloads"
                    );
                    return contents;
                }
                Err(e) => warn!(
                    path = %user_template.display(),
                    "read user template failed: {e} — using embedded default"
                ),
            }
        }
    }
    include_str!("../default_config.toml").to_owned()
}

#[cfg(test)]
mod tests {
    use super::{
        Config, ConfigDto, GithubRelease, GithubReleaseAsset, GuiState,
        OVERVIEW_NAV_PENDING, OVERVIEW_NAV_READY, configured_listen_port,
        effective_update_channel, is_listen_port_field, listen_port_changed,
        needs_server_reload, read_lines_before, release_asset_url,
        resolve_nightly_update, resolve_stable_update, scan_system_fonts,
        version_gt,
    };
    use std::io::Write as _;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    #[test]
    fn clear_pending_overview_drops_queue_but_keeps_ready() {
        let state = GuiState::default();
        state
            .overview_nav_state
            .store(OVERVIEW_NAV_PENDING, Ordering::Release);
        state.clear_pending_overview_navigation();
        assert!(
            !state.mark_main_window_ready_and_take_pending_overview(),
            "cleared pending must not navigate on a later open"
        );
        // READY (live listener) survives a clear.
        state.clear_pending_overview_navigation();
        assert_eq!(
            state.overview_nav_state.load(Ordering::Acquire),
            OVERVIEW_NAV_READY
        );
    }

    #[test]
    fn listen_port_field_is_detected_exactly() {
        assert!(is_listen_port_field("server", "listen_port"));
        assert!(!is_listen_port_field("server", "other"));
        assert!(!is_listen_port_field("dev", "listen_port"));
    }

    #[test]
    fn config_dto_serializes_resume_rewind_sec() {
        // The settings page reads this field from `get_config`; if the DTO
        // drops it, the UI silently falls back to the default (2) and no
        // longer reflects the value actually saved in the config file.
        let mut cfg =
            Config::with_defaults(std::path::PathBuf::from("config.toml"));
        cfg.dev.resume_rewind_sec = 5;
        let dto = ConfigDto::from(&cfg);
        assert_eq!(dto.resume_rewind_sec, 5);
        let json = serde_json::to_value(&dto).expect("serialize dto");
        assert_eq!(json["resume_rewind_sec"], 5);
    }

    #[test]
    fn config_dto_enable_host_empty_is_not_wildcard() {
        // Empty stored enable_host (sync disabled everywhere) must not
        // surface as the "." all-servers tag; a real "." and a host
        // list round-trip verbatim for both platforms.
        let mut cfg =
            Config::with_defaults(std::path::PathBuf::from("config.toml"));
        cfg.bangumi.enable_host = String::new();
        cfg.trakt.enable_host = String::new();
        let dto = ConfigDto::from(&cfg);
        assert_eq!(dto.bangumi_enable_host, "");
        assert_eq!(dto.trakt_enable_host, "");

        cfg.bangumi.enable_host = ".".into();
        cfg.trakt.enable_host = "emby.example.com, 192.168.".into();
        let dto = ConfigDto::from(&cfg);
        assert_eq!(dto.bangumi_enable_host, ".");
        assert_eq!(dto.trakt_enable_host, "emby.example.com, 192.168.");
    }

    #[test]
    fn server_reload_fields_cover_network_and_download_settings() {
        for (sec, key) in [
            ("dev", "proxy_http"),
            ("dev", "proxy_https"),
            ("dev", "proxy_enabled"),
            ("dev", "skip_certificate_verify"),
            ("dev", "user_agent"),
            ("gui", "speed_limit_mb"),
        ] {
            assert!(
                needs_server_reload(sec, key),
                "expected {sec}.{key} to trigger reload"
            );
        }
        assert!(!needs_server_reload("emby", "fullscreen"));
        assert!(!needs_server_reload("dev", "log_level"));
    }

    #[test]
    fn listen_port_change_detector_ignores_equal_ports() {
        assert!(!listen_port_changed(58_000, 58_000));
        assert!(listen_port_changed(58_000, 58_001));
    }

    #[test]
    fn configured_listen_port_reads_normalized_value() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[server]\nlisten_port = 70000\n")
            .expect("write config");

        let port = configured_listen_port(dir.path()).expect("port");
        assert_eq!(port, u16::MAX);
    }

    #[tokio::test]
    async fn lifecycle_lock_serializes_concurrent_port_work() {
        let state = Arc::new(GuiState::default());
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let mut tasks = Vec::new();

        for _ in 0..8 {
            let state = Arc::clone(&state);
            let active = Arc::clone(&active);
            let max_active = Arc::clone(&max_active);
            tasks.push(tokio::spawn(async move {
                let _guard = state.lifecycle_lock.lock().await;
                let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                max_active.fetch_max(now, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(5)).await;
                active.fetch_sub(1, Ordering::SeqCst);
            }));
        }

        for task in tasks {
            task.await.expect("task");
        }

        assert_eq!(max_active.load(Ordering::SeqCst), 1);
        assert_eq!(active.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn scan_always_includes_cross_platform_presets() {
        // Presets are prepended regardless of what is installed, so the picker
        // is never empty even on a machine with no scannable font files.
        let fonts = scan_system_fonts();
        for preset in ["system-ui", "Arial", "PingFang SC"] {
            assert!(
                fonts.iter().any(|f| f == preset),
                "missing preset: {preset}"
            );
        }
        // Output must be sorted and de-duplicated.
        let mut sorted = fonts.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(fonts, sorted);
    }

    #[test]
    fn version_gt_compares_numeric_components() {
        assert!(version_gt("0.0.3", "0.0.2"));
        assert!(version_gt("0.1.0", "0.0.9"));
        assert!(version_gt("1.0.0", "0.9.9"));
        assert!(!version_gt("0.0.2", "0.0.2"));
        assert!(!version_gt("0.0.2", "0.0.3"));
        // Missing trailing components count as zero.
        assert!(version_gt("1.2", "1.1.9"));
        assert!(!version_gt("1.2", "1.2.0"));
    }

    #[test]
    fn release_asset_url_uses_github_asset_metadata() {
        let release = GithubRelease {
            tag_name: "v0.4.0".to_owned(),
            name: None,
            target_commitish: None,
            html_url: None,
            assets: vec![
                GithubReleaseAsset {
                    name: "Kiseki_0.4.0_x64-setup.exe".to_owned(),
                    browser_download_url: "https://download/setup".to_owned(),
                },
                GithubReleaseAsset {
                    name: "Kiseki_0.4.0_aarch64.dmg".to_owned(),
                    browser_download_url: "https://download/dmg".to_owned(),
                },
                GithubReleaseAsset {
                    name: "Kiseki-portable-x64-v0.4.0.zip".to_owned(),
                    browser_download_url: "https://download/portable"
                        .to_owned(),
                },
            ],
        };

        assert_eq!(
            release_asset_url(&release, "Kiseki_0.4.0_aarch64.dmg")
                .expect("asset"),
            "https://download/dmg"
        );
        assert_eq!(
            release_asset_url(&release, "Kiseki-portable-x64-0.4.0.zip")
                .expect("portable asset"),
            "https://download/portable"
        );
        assert!(release_asset_url(&release, "missing.AppImage").is_err());
    }

    #[test]
    fn dual_channel_update_resolution() {
        let nightly = GithubRelease {
            tag_name: "nightly".to_owned(),
            name: Some("Nightly (abcdef1)".to_owned()),
            target_commitish: Some("main".to_owned()),
            html_url: Some("https://nightly/release".to_owned()),
            assets: vec![],
        };
        let stable_same = GithubRelease {
            tag_name: "v0.1.7".to_owned(),
            name: None,
            target_commitish: None,
            html_url: Some("https://stable/0.1.7".to_owned()),
            assets: vec![],
        };
        let stable_newer = GithubRelease {
            tag_name: "v0.1.8".to_owned(),
            name: None,
            target_commitish: None,
            html_url: Some("https://stable/0.1.8".to_owned()),
            assets: vec![],
        };

        // Stable build on Nightly channel picks up nightly when stable is not newer.
        let info = resolve_nightly_update(
            "0.1.7",
            "stable",
            "1111111",
            Some(nightly),
            Some(stable_same),
        )
        .expect("update info");
        assert!(info.has_update);
        assert_eq!(info.channel, "nightly");
        assert_eq!(info.latest, "nightly-abcdef1");

        // Nightly build with matching SHA is up to date.
        let nightly_same = GithubRelease {
            tag_name: "nightly".to_owned(),
            name: Some("Nightly (abcdef1)".to_owned()),
            target_commitish: None,
            html_url: None,
            assets: vec![],
        };
        let info = resolve_nightly_update(
            "0.1.7",
            "nightly",
            "abcdef1",
            Some(nightly_same),
            None,
        )
        .expect("update info");
        assert!(!info.has_update);
        assert_eq!(info.current, "0.1.7-nightly+abcdef1");
        assert_eq!(info.latest, "nightly-abcdef1");

        // Upstream newer stable takes priority even on Nightly channel.
        let nightly_old = GithubRelease {
            tag_name: "nightly".to_owned(),
            name: Some("Nightly (abcdef1)".to_owned()),
            target_commitish: None,
            html_url: None,
            assets: vec![],
        };
        let info = resolve_nightly_update(
            "0.1.7",
            "nightly",
            "abcdef1",
            Some(nightly_old),
            Some(stable_newer),
        )
        .expect("update info");
        assert!(info.has_update);
        assert_eq!(info.channel, "stable");
        assert_eq!(info.latest, "0.1.8");

        // Nightly build on Stable channel does not offer a same-version stable
        // downgrade, and only updates when a strictly newer stable is released.
        let stable_same_version = GithubRelease {
            tag_name: "v0.1.7".to_owned(),
            name: None,
            target_commitish: None,
            html_url: None,
            assets: vec![],
        };
        let info = resolve_stable_update(
            "0.1.7",
            "nightly",
            "abcdef1",
            stable_same_version,
        );
        assert!(!info.has_update);
        assert_eq!(info.channel, "stable");
        assert_eq!(info.latest, "0.1.7");

        let stable_newer_version = GithubRelease {
            tag_name: "v0.1.8".to_owned(),
            name: None,
            target_commitish: None,
            html_url: None,
            assets: vec![],
        };
        let info = resolve_stable_update(
            "0.1.7",
            "nightly",
            "abcdef1",
            stable_newer_version,
        );
        assert!(info.has_update);
        assert_eq!(info.channel, "stable");
        assert_eq!(info.latest, "0.1.8");

        // Unconfigured channel follows the running build's channel; explicit
        // user configuration always wins.
        assert_eq!(
            effective_update_channel(None, "nightly"),
            etlp_config::UpdateChannel::Nightly
        );
        assert_eq!(
            effective_update_channel(None, "stable"),
            etlp_config::UpdateChannel::Stable
        );
        assert_eq!(
            effective_update_channel(
                Some(etlp_config::UpdateChannel::Stable),
                "nightly"
            ),
            etlp_config::UpdateChannel::Stable
        );
        assert_eq!(
            effective_update_channel(
                Some(etlp_config::UpdateChannel::Nightly),
                "stable"
            ),
            etlp_config::UpdateChannel::Nightly
        );

        // When nightly fetch fails and upstream has no newer stable, do not
        // falsely offer a same-version stable downgrade.
        let stable_same_fallback = GithubRelease {
            tag_name: "v0.1.7".to_owned(),
            name: None,
            target_commitish: None,
            html_url: None,
            assets: vec![],
        };
        assert!(
            resolve_nightly_update(
                "0.1.7",
                "nightly",
                "abcdef1",
                None,
                Some(stable_same_fallback),
            )
            .is_none()
        );
    }

    #[test]
    fn update_resolution_gates_on_platform_asset_and_per_asset_sha() {
        // Stable release without the current platform's asset must not offer
        // an update yet (prevents 404 while slower runners are still building).
        let stable_pending = GithubRelease {
            tag_name: "v0.1.9".to_owned(),
            name: None,
            target_commitish: None,
            html_url: Some("https://stable/0.1.9".to_owned()),
            assets: vec![],
        };
        let info =
            resolve_stable_update("0.1.7", "stable", "abcdef1", stable_pending);
        assert!(!info.has_update);

        // Nightly release title moved to new commit `2222222`, but the current
        // platform's asset still carries `nightly-1111111` (e.g. macOS queued):
        // must not prompt a reinstall loop.
        let nightly_partial = GithubRelease {
            tag_name: "nightly".to_owned(),
            name: Some("Nightly (2222222)".to_owned()),
            target_commitish: Some("2222222".to_owned()),
            html_url: Some("https://nightly/release".to_owned()),
            assets: current_platform_asset("nightly", Some("nightly-1111111")),
        };
        let stable_pending_for_nightly = GithubRelease {
            tag_name: "v0.1.9".to_owned(),
            name: None,
            target_commitish: None,
            html_url: Some("https://stable/0.1.9".to_owned()),
            assets: vec![],
        };
        let info = resolve_nightly_update(
            "0.1.7",
            "nightly",
            "1111111",
            Some(nightly_partial),
            Some(stable_pending_for_nightly),
        )
        .expect("update info");
        assert!(!info.has_update);
        assert_eq!(info.channel, "nightly");
        assert_eq!(info.latest, "nightly-1111111");

        // Once the current platform's asset label updates to include the new
        // commit SHA (e.g. `<filename> (2222222)`), the client detects the
        // update.
        let nightly_updated = GithubRelease {
            tag_name: "nightly".to_owned(),
            name: Some("Nightly (2222222)".to_owned()),
            target_commitish: Some("2222222".to_owned()),
            html_url: Some("https://nightly/release".to_owned()),
            assets: current_platform_asset(
                "nightly",
                Some("Kiseki-portable-x64-nightly.zip (2222222)"),
            ),
        };
        let info = resolve_nightly_update(
            "0.1.7",
            "nightly",
            "1111111",
            Some(nightly_updated),
            None,
        )
        .expect("update info");
        assert!(info.has_update);
        assert_eq!(info.latest, "nightly-2222222");

        // Nightly release missing the current platform's asset must not offer
        // an update.
        let nightly_missing_asset = GithubRelease {
            tag_name: "nightly".to_owned(),
            name: Some("Nightly (2222222)".to_owned()),
            target_commitish: Some("2222222".to_owned()),
            html_url: None,
            assets: vec![],
        };
        let info = resolve_nightly_update(
            "0.1.7",
            "nightly",
            "1111111",
            Some(nightly_missing_asset),
            None,
        )
        .expect("update info");
        assert!(!info.has_update);
    }

    fn write_tmp(content: &str) -> tempfile::NamedTempFile {
        let mut f = tempfile::NamedTempFile::new().expect("tempfile");
        f.write_all(content.as_bytes()).expect("write");
        f.flush().expect("flush");
        f
    }

    #[test]
    fn tail_returns_last_n_lines() {
        let f = write_tmp("a\nb\nc\nd\ne\n");
        let len = f.path().metadata().unwrap().len();
        let (start, lines) = read_lines_before(f.path(), len, 2).unwrap();
        assert_eq!(lines, vec!["d".to_owned(), "e".to_owned()]);
        // "d\n" begins at byte 6 ("a\nb\nc\n" == 6 bytes).
        assert_eq!(start, 6);
    }

    #[test]
    fn tail_clamps_to_available_lines() {
        let f = write_tmp("only\ntwo\n");
        let len = f.path().metadata().unwrap().len();
        let (start, lines) = read_lines_before(f.path(), len, 10).unwrap();
        assert_eq!(lines, vec!["only".to_owned(), "two".to_owned()]);
        assert_eq!(start, 0); // file head reached
    }

    #[test]
    fn paging_before_offset_returns_older_lines() {
        let f = write_tmp("a\nb\nc\nd\ne\n");
        let len = f.path().metadata().unwrap().len();
        // First page: last 2 lines, starting at byte 6.
        let (start, _) = read_lines_before(f.path(), len, 2).unwrap();
        // Older page ending just before byte 6.
        let (older_start, older) =
            read_lines_before(f.path(), start, 2).unwrap();
        assert_eq!(older, vec!["b".to_owned(), "c".to_owned()]);
        assert_eq!(older_start, 2); // "b\n" begins at byte 2
    }

    #[test]
    fn crlf_endings_are_trimmed() {
        let f = write_tmp("x\r\ny\r\n");
        let len = f.path().metadata().unwrap().len();
        let (_, lines) = read_lines_before(f.path(), len, 5).unwrap();
        assert_eq!(lines, vec!["x".to_owned(), "y".to_owned()]);
    }

    #[test]
    fn update_in_progress_guard_prevents_reentry_and_releases_on_drop() {
        let state = GuiState::default();
        let guard = state.try_begin_update();
        assert!(guard.is_some());
        assert!(state.is_update_in_progress());
        assert!(state.try_begin_update().is_none());
        drop(guard);
        assert!(!state.is_update_in_progress());
        assert!(state.try_begin_update().is_some());
    }

    #[test]
    fn pending_about_flag_is_consumed_once() {
        let state = GuiState::default();
        assert!(!state.take_pending_about_flag());
        state.set_pending_about();
        assert!(state.take_pending_about_flag());
        assert!(!state.take_pending_about_flag());
    }

    #[test]
    fn push_recent_syncs_caps_buffer_at_max_newest_first() {
        let history = std::sync::Mutex::new(std::collections::VecDeque::new());
        for i in 1..=(super::SYNC_HISTORY_MAX as u64 + 5) {
            let batch = etlp_server::SyncBatchSummary {
                timestamp_ms: i,
                items: vec![etlp_server::SyncRecord {
                    id: i,
                    timestamp_ms: i,
                    title: format!("Show {i}"),
                    series_title: format!("Show {i}"),
                    season_label: Some("S1".to_owned()),
                    watched_summary: "E1".to_owned(),
                    backfill_count: 0,
                    is_movie: false,
                    results: vec![etlp_server::SyncPlatformResult {
                        platform: etlp_server::SyncPlatform::Bangumi,
                        outcome: etlp_server::SyncOutcome::Succeeded {
                            target_title: format!("Show {i}"),
                            current_summary: "E1".to_owned(),
                            backfill_summary: String::new(),
                            backfill_count: 0,
                            backfill_single_segment: false,
                            episodes_summary: "E1".to_owned(),
                            url: None,
                        },
                    }],
                }],
            };
            super::push_recent_syncs(&history, &batch);
        }
        let buf = history.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(buf.len(), super::SYNC_HISTORY_MAX);
        assert_eq!(
            buf.front().map(|r| r.id),
            Some(super::SYNC_HISTORY_MAX as u64 + 5)
        );
        assert_eq!(buf.back().map(|r| r.id), Some(6));
    }

    #[test]
    fn push_recent_syncs_preserves_intra_batch_order_and_keeps_primary_first() {
        let make_record = |id: u64| etlp_server::SyncRecord {
            id,
            timestamp_ms: id,
            title: format!("Show {id}"),
            series_title: format!("Show {id}"),
            season_label: Some("S1".to_owned()),
            watched_summary: "E1".to_owned(),
            backfill_count: 0,
            is_movie: false,
            results: vec![etlp_server::SyncPlatformResult {
                platform: etlp_server::SyncPlatform::Bangumi,
                outcome: etlp_server::SyncOutcome::Succeeded {
                    target_title: format!("Show {id}"),
                    current_summary: "E1".to_owned(),
                    backfill_summary: String::new(),
                    backfill_count: 0,
                    backfill_single_segment: false,
                    episodes_summary: "E1".to_owned(),
                    url: None,
                },
            }],
        };

        let history = std::sync::Mutex::new(std::collections::VecDeque::new());

        // First batch with 3 items: order within the batch must be preserved.
        super::push_recent_syncs(
            &history,
            &etlp_server::SyncBatchSummary {
                timestamp_ms: 100,
                items: vec![make_record(10), make_record(11), make_record(12)],
            },
        );
        // Second batch: newer batch precedes older batch, each keeping its own order.
        super::push_recent_syncs(
            &history,
            &etlp_server::SyncBatchSummary {
                timestamp_ms: 200,
                items: vec![make_record(20), make_record(21)],
            },
        );
        {
            let buf = history.lock().unwrap_or_else(|e| e.into_inner());
            let ids: Vec<u64> = buf.iter().map(|r| r.id).collect();
            assert_eq!(ids, vec![20, 21, 10, 11, 12]);
        }

        // Oversized single batch: primary item (first in batch) stays at front
        // and trailing items beyond SYNC_HISTORY_MAX are dropped instead.
        let large_items: Vec<_> = (1..=(super::SYNC_HISTORY_MAX as u64 + 5))
            .map(make_record)
            .collect();
        super::push_recent_syncs(
            &history,
            &etlp_server::SyncBatchSummary {
                timestamp_ms: 300,
                items: large_items,
            },
        );
        let buf = history.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(buf.len(), super::SYNC_HISTORY_MAX);
        assert_eq!(buf.front().map(|r| r.id), Some(1));
        assert_eq!(
            buf.back().map(|r| r.id),
            Some(super::SYNC_HISTORY_MAX as u64)
        );
    }

    #[test]
    fn write_default_config_rejects_invalid_template_without_writing() {
        // Local deviation (config-writer closure): a user template in
        // Downloads that is valid TOML but an invalid Config must not
        // be persisted over a live config (reset) or seeded.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let original = "[server]\nlisten_port = 58000\n";
        std::fs::write(&path, original).expect("write original");
        for template in [
            "[server]\nlisten_port = \"abc\"\n",
            "[gui]\nsync_notify_mode = \"loud\"\n",
            "[server\n",
        ] {
            let err =
                super::write_default_config_with_template(&path, template)
                    .expect_err("invalid template must be rejected");
            assert!(err.contains("not written"), "unexpected: {err}");
            assert_eq!(
                std::fs::read_to_string(&path).expect("read"),
                original,
                "rejected template must leave the file untouched"
            );
        }
        // The embedded template itself must validate and write.
        super::write_default_config_with_template(
            &path,
            include_str!("../default_config.toml"),
        )
        .expect("embedded template writes");
        Config::load_file(&path).expect("embedded template parses");
    }

    #[test]
    fn seed_default_config_skips_template_validation_when_config_exists() {
        // Local deviation: an invalid Downloads template must not block
        // saves when a live config exists (existence check first, no
        // validation), but must still be rejected when actually seeding.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let original = "[server]\nlisten_port = 58000\n";
        let invalid = "[server]\nlisten_port = \"abc\"\n";

        // Existing config + invalid template: Ok(false), untouched.
        std::fs::write(&path, original).expect("write original");
        assert_eq!(
            super::seed_default_config_with_template(&path, invalid)
                .expect("existing config must not validate template"),
            false
        );
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            original,
            "seed over existing config must leave the file untouched"
        );

        // Missing config + invalid template: Err, nothing seeded.
        std::fs::remove_file(&path).expect("remove original");
        let err = super::seed_default_config_with_template(&path, invalid)
            .expect_err("invalid template must be rejected when seeding");
        assert!(err.contains("not written"), "unexpected: {err}");
        assert!(!path.exists(), "rejected template must not be seeded");

        // Missing config + valid template: seeded once, then no-op.
        assert_eq!(
            super::seed_default_config_with_template(
                &path,
                include_str!("../default_config.toml"),
            )
            .expect("embedded template seeds"),
            true
        );
        Config::load_file(&path).expect("seeded template parses");
        assert_eq!(
            super::seed_default_config_with_template(&path, invalid)
                .expect("seeded config must not validate template"),
            false
        );
    }

    #[test]
    fn trakt_device_activation_url_falls_back_to_auth_trakt_tv() {
        assert_eq!(
            super::trakt_device_activation_url("", "ABCD-1234"),
            "https://auth.trakt.tv/activate/ABCD-1234"
        );
        assert_eq!(
            super::trakt_device_activation_url("   ", "ABCD-1234"),
            "https://auth.trakt.tv/activate/ABCD-1234"
        );
        assert_eq!(
            super::trakt_device_activation_url(
                "https://auth.trakt.tv/activate/",
                "ABCD-1234"
            ),
            "https://auth.trakt.tv/activate/ABCD-1234"
        );
    }

    #[test]
    fn clear_epoch_drops_in_flight_batch_from_memory_and_file() {
        // Local deviation: batch captured before clear resurrects in
        // neither memory nor file; batch after clear lands in both.
        let dir = tempfile::tempdir().expect("tempdir");
        let store = std::sync::Mutex::new(etlp_server::SyncHistoryStore::new(
            dir.path().to_path_buf(),
        ));
        let history = std::sync::Mutex::new(std::collections::VecDeque::new());
        let batch = |id: u64| etlp_server::SyncBatchSummary {
            timestamp_ms: id,
            items: vec![etlp_server::SyncRecord {
                id,
                timestamp_ms: id,
                title: format!("Show {id}"),
                series_title: format!("Show {id}"),
                season_label: None,
                watched_summary: "E1".to_owned(),
                backfill_count: 0,
                is_movie: false,
                results: vec![etlp_server::SyncPlatformResult {
                    platform: etlp_server::SyncPlatform::Bangumi,
                    outcome: etlp_server::SyncOutcome::Failed {
                        target_title: format!("Show {id}"),
                        reason: "x".to_owned(),
                        url: None,
                        open_mapping: false,
                        mapping_hint: None,
                        search_url: None,
                    },
                }],
            }],
        };
        let epoch0 = store.lock().unwrap().epoch();
        assert!(
            super::append_and_push_recent_syncs(
                &store,
                &history,
                &batch(1),
                epoch0
            )
            .unwrap()
        );
        // In-flight batch captured at epoch0; clear lands first.
        super::clear_recent_syncs_locked(&store, &history).unwrap();
        assert!(
            !super::append_and_push_recent_syncs(
                &store,
                &history,
                &batch(2),
                epoch0
            )
            .unwrap(),
            "stale batch must be dropped"
        );
        assert!(history.lock().unwrap().is_empty());
        assert!(
            !dir.path()
                .join(etlp_server::sync_notify::SYNC_HISTORY_FILE)
                .exists()
        );
        let epoch1 = store.lock().unwrap().epoch();
        assert!(
            super::append_and_push_recent_syncs(
                &store,
                &history,
                &batch(3),
                epoch1
            )
            .unwrap()
        );
        assert_eq!(history.lock().unwrap().front().map(|r| r.id), Some(3));
    }

    #[test]
    fn prepare_trakt_pkce_auth_requires_running_service_and_registers_state() {
        let gui = super::GuiState::default();
        let err = super::prepare_trakt_pkce_auth(&gui, "cid_1", 58_000)
            .err()
            .expect("stopped service must reject PKCE auth");
        assert!(err.contains(super::ERR_SERVICE_NOT_RUNNING));

        let dir = tempfile::tempdir().expect("tempdir");
        let cfg =
            etlp_config::Config::with_defaults(dir.path().join("config.toml"));
        let reqwest_client =
            reqwest::Client::builder().build().expect("client");
        let dl = etlp_download::DownloadManager::new(
            dir.path().to_path_buf(),
            0,
            etlp_download::DEFAULT_MAX_CONCURRENT,
            etlp_download::DEFAULT_MAX_PER_DOMAIN,
            reqwest_client,
        );
        let http = etlp_net::HttpClientBuilder::new()
            .build()
            .expect("http client");
        let app_state = std::sync::Arc::new(etlp_server::AppState::new(
            cfg,
            dl,
            http,
            dir.path().to_path_buf(),
        ));
        {
            let mut slot = gui.app_state.lock().unwrap();
            *slot = Some(app_state.clone());
        }
        gui.port.store(58_123, std::sync::atomic::Ordering::Release);
        gui.running
            .store(true, std::sync::atomic::Ordering::Release);

        let (_st, pkce_state, redirect_uri, auth_url) =
            super::prepare_trakt_pkce_auth(&gui, "cid_1", 58_000)
                .expect("running service should prepare PKCE auth");
        assert_eq!(redirect_uri, "http://localhost:58123/trakt_auth");
        assert!(auth_url.starts_with("https://auth.trakt.tv/oauth/authorize?"));
        assert!(auth_url.contains("client_id=cid_1"));
        assert!(auth_url.contains("code_challenge_method=S256"));
        assert!(auth_url.contains(&format!("state={pkce_state}")));

        let pending = app_state
            .take_trakt_pkce(&pkce_state)
            .expect("registered PKCE state must be retrievable");
        assert_eq!(pending.redirect_uri, "http://localhost:58123/trakt_auth");
        assert_eq!(pending.code_verifier.len(), 43);
        assert!(app_state.take_trakt_pkce(&pkce_state).is_none());
    }

    async fn spawn_mock_http(router: axum::Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock listener");
        let addr = listener.local_addr().expect("local addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        format!("http://{addr}")
    }

    #[test]
    fn tag_from_redirect_and_sha256_helpers_validate_inputs() {
        assert_eq!(
            super::tag_from_redirect_location(
                "https://github.com/PiliPili-Team/etlp/releases/tag/v0.4.0?foo=1"
            )
            .as_deref(),
            Some("v0.4.0")
        );
        assert_eq!(
            super::tag_from_redirect_location(
                "/PiliPili-Team/etlp/releases/tag/v1.2.3/"
            )
            .as_deref(),
            Some("v1.2.3")
        );
        assert!(
            super::tag_from_redirect_location("https://github.com/releases")
                .is_none()
        );

        let valid = "A".repeat(64);
        assert_eq!(
            super::normalize_sha256(&valid).as_deref(),
            Some("a".repeat(64).as_str())
        );
        assert!(super::normalize_sha256("short").is_none());
        assert!(super::normalize_sha256(&"g".repeat(64)).is_none());

        assert!(super::is_safe_asset_filename(
            "Kiseki-portable-x64-0.4.0.zip"
        ));
        assert!(!super::is_safe_asset_filename("../evil.zip"));
        assert!(!super::is_safe_asset_filename("dir/file.zip"));
        assert!(!super::is_safe_asset_filename(""));
    }

    #[tokio::test]
    async fn stable_check_uses_head_redirect_without_hitting_api() {
        let api_hits = Arc::new(AtomicUsize::new(0));
        let api_hits_c = Arc::clone(&api_hits);
        let base = spawn_mock_http(
            axum::Router::new()
                .route(
                    "/PiliPili-Squad/Kiseki/releases/latest",
                    axum::routing::head(|| async {
                        (
                            axum::http::StatusCode::FOUND,
                            [(
                                axum::http::header::LOCATION,
                                "https://github.com/PiliPili-Squad/Kiseki/releases/tag/v0.3.1",
                            )],
                        )
                    }),
                )
                .route(
                    "/repos/PiliPili-Squad/Kiseki/releases/latest",
                    axum::routing::get(move || {
                        let hits = Arc::clone(&api_hits_c);
                        async move {
                            hits.fetch_add(1, Ordering::SeqCst);
                            axum::http::StatusCode::INTERNAL_SERVER_ERROR
                        }
                    }),
                ),
        )
        .await;

        let client = etlp_net::HttpClientBuilder::new()
            .proxy_enabled(false)
            .build()
            .expect("http client");
        let endpoints = super::UpdateEndpoints {
            web_base: base.clone(),
            api_base: base,
        };

        let info = super::check_stable_update_with(
            &client,
            &endpoints,
            super::BuildIdentity {
                pkg_ver: "0.3.1",
                channel: "stable",
                sha: "",
            },
            Some("windows-portable"),
            &|v| format!("Kiseki-portable-x64-{v}.zip"),
            true,
        )
        .await
        .expect("stable check");
        assert!(!info.has_update);
        assert_eq!(info.latest, "0.3.1");
        assert_eq!(api_hits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn stable_from_nightly_allows_equal_version_never_older() {
        // allow_equal_from_nightly means exactly that: a nightly
        // build may switch to the stable build of the same version,
        // but an older stable release is never offered (no silent
        // downgrade) on either the probe or the REST fallback path.
        let client = etlp_net::HttpClientBuilder::new()
            .proxy_enabled(false)
            .build()
            .expect("http client");
        let build = super::BuildIdentity {
            pkg_ver: "0.4.0",
            channel: "nightly",
            sha: "aaaaaaa",
        };
        let asset = |v: &str| format!("Genshin-portable-x64-{v}.zip");
        let meta = |version: &str| {
            serde_json::json!({
                "schema": 1, "channel": "stable", "version": version,
                "tag": format!("v{version}"),
                "filename": format!("Kiseki-portable-x64-{version}.zip"),
                "sha256": "a".repeat(64), "size": 1024
            })
            .to_string()
        };

        // Probe path, older stable v0.3.1: not offered, meta not fetched.
        let meta_hits = Arc::new(AtomicUsize::new(0));
        let meta_hits_c = Arc::clone(&meta_hits);
        let base = spawn_mock_http(
            axum::Router::new()
                .route(
                    "/PiliPili-Squad/Kiseki/releases/latest",
                    axum::routing::head(|| async {
                        (
                            axum::http::StatusCode::FOUND,
                            [(
                                axum::http::header::LOCATION,
                                "https://github.com/PiliPili-Squad/Kiseki/releases/tag/v0.3.1",
                            )],
                        )
                    }),
                )
                .route(
                    "/PiliPili-Squad/Kiseki/releases/download/v0.3.1/update-meta-windows-portable.json",
                    axum::routing::get(move || {
                        let hits = Arc::clone(&meta_hits_c);
                        async move {
                            hits.fetch_add(1, Ordering::SeqCst);
                            axum::http::StatusCode::OK
                        }
                    }),
                ),
        )
        .await;
        let endpoints = super::UpdateEndpoints {
            web_base: base.clone(),
            api_base: base,
        };
        let info = super::check_stable_update_with(
            &client,
            &endpoints,
            build,
            Some("windows-portable"),
            &asset,
            true,
        )
        .await
        .expect("probe older stable");
        assert!(!info.has_update, "older stable must not be offered");
        assert_eq!(info.latest, "0.3.1");
        assert_eq!(meta_hits.load(Ordering::SeqCst), 0);

        // Probe path, equal stable v0.4.0 with validated meta: offered.
        let equal_meta = meta("0.4.0");
        let base = spawn_mock_http(
            axum::Router::new()
                .route(
                    "/PiliPili-Squad/Kiseki/releases/latest",
                    axum::routing::head(|| async {
                        (
                            axum::http::StatusCode::FOUND,
                            [(
                                axum::http::header::LOCATION,
                                "https://github.com/PiliPili-Squad/Kiseki/releases/tag/v0.4.0",
                            )],
                        )
                    }),
                )
                .route(
                    "/PiliPili-Squad/Kiseki/releases/download/v0.4.0/update-meta-windows-portable.json",
                    axum::routing::get(move || {
                        let body = equal_meta.clone();
                        async move { body }
                    }),
                ),
        )
        .await;
        let endpoints = super::UpdateEndpoints {
            web_base: base.clone(),
            api_base: base,
        };
        let info = super::check_stable_update_with(
            &client,
            &endpoints,
            build,
            Some("windows-portable"),
            &asset,
            true,
        )
        .await
        .expect("probe equal stable");
        assert!(info.has_update, "equal stable switch must be offered");
        assert_eq!(info.latest, "0.4.0");

        // REST fallback path, equal stable: same rule as probe.
        let equal_meta = meta("0.4.0");
        let base = spawn_mock_http(
            axum::Router::new()
                .route(
                    "/PiliPili-Squad/Kiseki/releases/latest",
                    axum::routing::head(|| async { axum::http::StatusCode::OK })
                        .get(|| async { "<html>latest</html>" }),
                )
                .route(
                    "/repos/PiliPili-Squad/Kiseki/releases/latest",
                    axum::routing::get(|| async {
                        axum::Json(serde_json::json!({
                            "tag_name": "v0.4.0",
                            "html_url": "https://example.invalid/v0.4.0",
                            "assets": []
                        }))
                    }),
                )
                .route(
                    "/PiliPili-Squad/Kiseki/releases/download/v0.4.0/update-meta-windows-portable.json",
                    axum::routing::get(move || {
                        let body = equal_meta.clone();
                        async move { body }
                    }),
                ),
        )
        .await;
        let endpoints = super::UpdateEndpoints {
            web_base: base.clone(),
            api_base: base,
        };
        let info = super::check_stable_update_with(
            &client,
            &endpoints,
            build,
            Some("windows-portable"),
            &asset,
            true,
        )
        .await
        .expect("REST equal stable");
        assert!(info.has_update, "REST equal stable must match probe rule");

        // REST fallback path, older stable: never offered.
        let base = spawn_mock_http(
            axum::Router::new()
                .route(
                    "/PiliPili-Squad/Kiseki/releases/latest",
                    axum::routing::head(|| async {
                        axum::http::StatusCode::OK
                    })
                    .get(|| async { "<html>latest</html>" }),
                )
                .route(
                    "/repos/PiliPili-Squad/Kiseki/releases/latest",
                    axum::routing::get(|| async {
                        axum::Json(serde_json::json!({
                            "tag_name": "v0.3.1",
                            "html_url": "https://example.invalid/v0.3.1",
                            "assets": []
                        }))
                    }),
                ),
        )
        .await;
        let endpoints = super::UpdateEndpoints {
            web_base: base.clone(),
            api_base: base,
        };
        let info = super::check_stable_update_with(
            &client,
            &endpoints,
            build,
            Some("windows-portable"),
            &asset,
            true,
        )
        .await
        .expect("REST older stable");
        assert!(!info.has_update, "REST older stable must not be offered");
        assert_eq!(info.latest, "0.3.1");
    }

    #[tokio::test]
    async fn nightly_check_isolates_per_platform_sha_without_api() {
        let api_hits = Arc::new(AtomicUsize::new(0));
        let api_hits_c = Arc::clone(&api_hits);
        let win_meta = serde_json::json!({
            "schema": 1,
            "channel": "nightly",
            "version": "0.4.0",
            "tag": "nightly",
            "sha": "bbbbbbb",
            "filename": "Kiseki-portable-x64-nightly.zip",
            "sha256": "a".repeat(64),
            "size": 1024
        })
        .to_string();
        let mac_meta = serde_json::json!({
            "schema": 1,
            "channel": "nightly",
            "version": "0.4.0",
            "tag": "nightly",
            "sha": "aaaaaaa",
            "filename": "Kiseki_nightly_aarch64.dmg",
            "sha256": "b".repeat(64),
            "size": 2048
        })
        .to_string();

        let base = spawn_mock_http(
            axum::Router::new()
                .route(
                    "/PiliPili-Squad/Kiseki/releases/latest",
                    axum::routing::head(|| async {
                        (
                            axum::http::StatusCode::FOUND,
                            [(
                                axum::http::header::LOCATION,
                                "https://github.com/PiliPili-Squad/Kiseki/releases/tag/v0.3.1",
                            )],
                        )
                    }),
                )
                .route(
                    "/PiliPili-Squad/Kiseki/releases/download/nightly/update-meta-windows-portable.json",
                    axum::routing::get(move || {
                        let body = win_meta.clone();
                        async move { body }
                    }),
                )
                .route(
                    "/PiliPili-Squad/Kiseki/releases/download/nightly/update-meta-macos-aarch64.json",
                    axum::routing::get(move || {
                        let body = mac_meta.clone();
                        async move { body }
                    }),
                )
                .route(
                    "/repos/PiliPili-Squad/Kiseki/releases/tags/nightly",
                    axum::routing::get(move || {
                        let hits = Arc::clone(&api_hits_c);
                        async move {
                            hits.fetch_add(1, Ordering::SeqCst);
                            axum::http::StatusCode::FORBIDDEN
                        }
                    }),
                ),
        )
        .await;

        let client = etlp_net::HttpClientBuilder::new()
            .proxy_enabled(false)
            .build()
            .expect("http client");
        let endpoints = super::UpdateEndpoints {
            web_base: base.clone(),
            api_base: base,
        };

        // Windows sees new commit bbbbbbb immediately.
        let win_info = super::check_nightly_update_with(
            &client,
            &endpoints,
            super::BuildIdentity {
                pkg_ver: "0.3.1",
                channel: "nightly",
                sha: "aaaaaaa",
            },
            Some("windows-portable"),
            &|v| format!("Kiseki-portable-x64-{v}.zip"),
        )
        .await
        .expect("win nightly check");
        assert!(win_info.has_update);
        assert_eq!(win_info.latest, "nightly-bbbbbbb");

        // macOS still sees aaaaaaa matching its local build => no false update loop.
        let mac_info = super::check_nightly_update_with(
            &client,
            &endpoints,
            super::BuildIdentity {
                pkg_ver: "0.3.1",
                channel: "nightly",
                sha: "aaaaaaa",
            },
            Some("macos-aarch64"),
            &|v| format!("Kiseki_{v}_aarch64.dmg"),
        )
        .await
        .expect("mac nightly check");
        assert!(!mac_info.has_update);
        assert_eq!(mac_info.latest, "nightly-aaaaaaa");
        assert_eq!(api_hits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn update_checks_treat_404_as_no_update_during_migration_window() {
        // Case 1: target repo does not exist yet (all endpoints return 404).
        let stable_api_hits = Arc::new(AtomicUsize::new(0));
        let stable_api_hits_c = Arc::clone(&stable_api_hits);
        let base_404 = spawn_mock_http(
            axum::Router::new()
                .route(
                    "/PiliPili-Squad/Kiseki/releases/latest",
                    axum::routing::head(|| async {
                        axum::http::StatusCode::NOT_FOUND
                    })
                    .get(|| async { axum::http::StatusCode::NOT_FOUND }),
                )
                .route(
                    "/repos/PiliPili-Squad/Kiseki/releases/latest",
                    axum::routing::get(move || {
                        let hits = Arc::clone(&stable_api_hits_c);
                        async move {
                            hits.fetch_add(1, Ordering::SeqCst);
                            axum::http::StatusCode::NOT_FOUND
                        }
                    }),
                )
                .route(
                    "/PiliPili-Squad/Kiseki/releases/download/nightly/update-meta-windows-portable.json",
                    axum::routing::get(|| async {
                        axum::http::StatusCode::NOT_FOUND
                    }),
                )
                .route(
                    "/repos/PiliPili-Squad/Kiseki/releases/tags/nightly",
                    axum::routing::get(|| async {
                        axum::http::StatusCode::NOT_FOUND
                    }),
                ),
        )
        .await;

        let client = etlp_net::HttpClientBuilder::new()
            .proxy_enabled(false)
            .build()
            .expect("http client");
        let endpoints_404 = super::UpdateEndpoints {
            web_base: base_404.clone(),
            api_base: base_404,
        };

        let stable_info = super::check_stable_update_with(
            &client,
            &endpoints_404,
            super::BuildIdentity {
                pkg_ver: "0.3.1",
                channel: "stable",
                sha: "",
            },
            Some("windows-portable"),
            &|v| format!("Kiseki-portable-x64-{v}.zip"),
            true,
        )
        .await
        .expect("stable 404 must not error");
        assert!(!stable_info.has_update);
        assert_eq!(stable_info.latest, "0.3.1");
        assert_eq!(stable_info.channel, "stable");
        assert_eq!(
            stable_api_hits.load(Ordering::SeqCst),
            0,
            "double-404 web probe should skip API fallback"
        );

        let nightly_info = super::check_nightly_update_with(
            &client,
            &endpoints_404,
            super::BuildIdentity {
                pkg_ver: "0.3.1",
                channel: "nightly",
                sha: "1234567",
            },
            Some("windows-portable"),
            &|v| format!("Kiseki-portable-x64-{v}.zip"),
        )
        .await
        .expect("nightly 404 must not error");
        assert!(!nightly_info.has_update);
        assert_eq!(nightly_info.latest, "0.3.1-nightly+1234567");
        assert_eq!(nightly_info.channel, "nightly");

        // Case 2: repo exists but has no releases yet (web redirects to
        // /releases without /tag/, API returns 404).
        let base_empty_repo = spawn_mock_http(
            axum::Router::new()
                .route(
                    "/PiliPili-Squad/Kiseki/releases/latest",
                    axum::routing::head(|| async {
                        (
                            axum::http::StatusCode::FOUND,
                            [(
                                axum::http::header::LOCATION,
                                "https://github.com/PiliPili-Squad/Kiseki/releases",
                            )],
                        )
                    })
                    .get(|| async { "<html>no releases</html>" }),
                )
                .route(
                    "/repos/PiliPili-Squad/Kiseki/releases/latest",
                    axum::routing::get(|| async {
                        axum::http::StatusCode::NOT_FOUND
                    }),
                ),
        )
        .await;
        let endpoints_empty = super::UpdateEndpoints {
            web_base: base_empty_repo.clone(),
            api_base: base_empty_repo,
        };
        let empty_info = super::check_stable_update_with(
            &client,
            &endpoints_empty,
            super::BuildIdentity {
                pkg_ver: "0.3.1",
                channel: "stable",
                sha: "",
            },
            Some("windows-portable"),
            &|v| format!("Kiseki-portable-x64-{v}.zip"),
            true,
        )
        .await
        .expect("empty repo 404 must not error");
        assert!(!empty_info.has_update);
        assert_eq!(empty_info.latest, "0.3.1");
    }

    #[tokio::test]
    async fn transitional_resolver_accepts_kiseki_assets_via_meta_and_rejects_unverified()
     {
        let meta = serde_json::json!({
            "schema": 1,
            "channel": "stable",
            "version": "0.4.0",
            "tag": "v0.4.0",
            "filename": "Kiseki-portable-x64-0.4.0.zip",
            "sha256": "c".repeat(64),
            "size": 4096
        })
        .to_string();

        let base = spawn_mock_http(
            axum::Router::new()
                .route(
                    "/PiliPili-Squad/Kiseki/releases/download/v0.4.0/update-meta-windows-portable.json",
                    axum::routing::get(move || {
                        let body = meta.clone();
                        async move { body }
                    }),
                )
                .route(
                    "/PiliPili-Squad/Kiseki/releases/download/v0.4.0/update-meta-macos-aarch64.json",
                    axum::routing::get(|| async {
                        axum::http::StatusCode::NOT_FOUND
                    }),
                )
                .route(
                    "/PiliPili-Squad/Kiseki/releases/download/v0.4.0/Kiseki_0.4.0_aarch64.dmg",
                    axum::routing::head(|| async { axum::http::StatusCode::OK }),
                ),
        )
        .await;

        let client = etlp_net::HttpClientBuilder::new()
            .proxy_enabled(false)
            .build()
            .expect("http client");
        let endpoints = super::UpdateEndpoints {
            web_base: base.clone(),
            api_base: base,
        };

        let win_target = super::resolve_download_target_with(
            &client,
            &endpoints,
            false,
            "0.4.0",
            "Genshin-portable-x64-0.4.0.zip",
            Some("windows-portable"),
        )
        .await
        .expect("resolve via meta");
        assert_eq!(win_target.filename, "Kiseki-portable-x64-0.4.0.zip");
        assert_eq!(win_target.expected_sha256, "c".repeat(64));

        // No meta for this platform: even though the Kiseki asset itself
        // exists, an unverified download (no SHA-256) is refused.
        let mac_err = super::resolve_download_target_with(
            &client,
            &endpoints,
            false,
            "0.4.0",
            "Genshin_0.4.0_aarch64.dmg",
            Some("macos-aarch64"),
        )
        .await
        .expect_err("missing meta must refuse unverified download");
        assert!(
            mac_err
                .into_message()
                .contains("refusing unverified download")
        );

        let nightly_names =
            super::compatible_asset_names("Genshin-portable-x64-nightly.zip");
        assert_eq!(
            nightly_names,
            vec![
                "Kiseki-portable-x64-nightly.zip".to_owned(),
                "Genshin-portable-x64-nightly.zip".to_owned(),
            ]
        );
    }

    #[tokio::test]
    async fn check_side_without_validated_meta_reports_not_ready() {
        let client = etlp_net::HttpClientBuilder::new()
            .proxy_enabled(false)
            .build()
            .expect("http client");
        let build = super::BuildIdentity {
            pkg_ver: "0.3.1",
            channel: "stable",
            sha: "",
        };
        let asset = |v: &str| format!("Genshin-portable-x64-{v}.zip");

        // Stable probe finds v0.4.0 but meta is invalid (schema drift):
        // not-ready, not a hard error, not an installable update.
        let bad_meta = serde_json::json!({
            "schema": 2, "channel": "stable", "version": "0.4.0",
            "tag": "v0.4.0", "filename": "Kiseki-portable-x64-0.4.0.zip",
            "sha256": "a".repeat(64), "size": 1024
        })
        .to_string();
        let base = spawn_mock_http(
            axum::Router::new()
                .route(
                    "/PiliPili-Squad/Kiseki/releases/latest",
                    axum::routing::head(|| async {
                        (
                            axum::http::StatusCode::FOUND,
                            [(
                                axum::http::header::LOCATION,
                                "https://github.com/PiliPili-Squad/Kiseki/releases/tag/v0.4.0",
                            )],
                        )
                    }),
                )
                .route(
                    "/PiliPili-Squad/Kiseki/releases/download/v0.4.0/update-meta-windows-portable.json",
                    axum::routing::get(move || {
                        let body = bad_meta.clone();
                        async move { body }
                    }),
                ),
        )
        .await;
        let endpoints = super::UpdateEndpoints {
            web_base: base.clone(),
            api_base: base,
        };
        let info = super::check_stable_update_with(
            &client,
            &endpoints,
            build,
            Some("windows-portable"),
            &asset,
            true,
        )
        .await
        .expect("invalid meta must not hard-error the check");
        assert!(!info.has_update);
        assert_eq!(info.latest, "0.4.0");

        // Stable REST fallback: release exists, meta missing (404).
        // Must not report an update the download side would refuse.
        let base = spawn_mock_http(
            axum::Router::new()
                .route(
                    "/PiliPili-Squad/Kiseki/releases/latest",
                    axum::routing::head(|| async { axum::http::StatusCode::OK })
                        .get(|| async { "<html>latest</html>" }),
                )
                .route(
                    "/repos/PiliPili-Squad/Kiseki/releases/latest",
                    axum::routing::get(|| async {
                        axum::Json(serde_json::json!({
                            "tag_name": "v0.4.0",
                            "html_url": "https://example.invalid/v0.4.0",
                            "assets": []
                        }))
                    }),
                )
                .route(
                    "/PiliPili-Squad/Kiseki/releases/download/v0.4.0/update-meta-windows-portable.json",
                    axum::routing::get(|| async {
                        axum::http::StatusCode::NOT_FOUND
                    }),
                ),
        )
        .await;
        let endpoints = super::UpdateEndpoints {
            web_base: base.clone(),
            api_base: base,
        };
        let info = super::check_stable_update_with(
            &client,
            &endpoints,
            build,
            Some("windows-portable"),
            &asset,
            true,
        )
        .await
        .expect("REST fallback check");
        assert!(!info.has_update, "no meta => not installable");
        assert_eq!(info.latest, "0.4.0");

        // Nightly meta missing: no API fallback for a known platform.
        let api_hits = Arc::new(AtomicUsize::new(0));
        let api_hits_c = Arc::clone(&api_hits);
        let base = spawn_mock_http(
            axum::Router::new()
                .route(
                    "/PiliPili-Squad/Kiseki/releases/latest",
                    axum::routing::head(|| async {
                        (
                            axum::http::StatusCode::FOUND,
                            [(
                                axum::http::header::LOCATION,
                                "https://github.com/PiliPili-Squad/Kiseki/releases/tag/v0.3.1",
                            )],
                        )
                    }),
                )
                .route(
                    "/PiliPili-Squad/Kiseki/releases/download/nightly/update-meta-windows-portable.json",
                    axum::routing::get(|| async {
                        axum::http::StatusCode::NOT_FOUND
                    }),
                )
                .route(
                    "/repos/PiliPili-Squad/Kiseki/releases/tags/nightly",
                    axum::routing::get(move || {
                        let hits = Arc::clone(&api_hits_c);
                        async move {
                            hits.fetch_add(1, Ordering::SeqCst);
                            axum::Json(serde_json::json!({
                                "tag_name": "nightly",
                                "name": "Nightly (bbbbbbb)",
                                "html_url": "https://example.invalid/nightly",
                                "assets": []
                            }))
                        }
                    }),
                ),
        )
        .await;
        let endpoints = super::UpdateEndpoints {
            web_base: base.clone(),
            api_base: base,
        };
        let info = super::check_nightly_update_with(
            &client,
            &endpoints,
            super::BuildIdentity {
                pkg_ver: "0.3.1",
                channel: "nightly",
                sha: "aaaaaaa",
            },
            Some("windows-portable"),
            &asset,
        )
        .await
        .expect("nightly no-meta check");
        assert!(!info.has_update);
        assert_eq!(api_hits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn nightly_check_does_not_swallow_stable_error() {
        // Stable check rate-limited (403) while nightly succeeds:
        // with no nightly update the stable error must surface
        // instead of masquerading as "no update"; with a nightly
        // update the nightly result wins.
        let client = etlp_net::HttpClientBuilder::new()
            .proxy_enabled(false)
            .build()
            .expect("http client");
        let asset = |v: &str| format!("Genshin-portable-x64-{v}.zip");
        let build = super::BuildIdentity {
            pkg_ver: "0.3.1",
            channel: "nightly",
            sha: "aaaaaaa",
        };

        for (meta_sha, expect_update) in [("aaaaaaa", false), ("bbbbbbb", true)]
        {
            let meta = serde_json::json!({
                "schema": 1, "channel": "nightly", "version": "0.4.0",
                "tag": "nightly", "sha": meta_sha,
                "filename": "Kiseki-portable-x64-nightly.zip",
                "sha256": "a".repeat(64), "size": 1024
            })
            .to_string();
            let base = spawn_mock_http(
                axum::Router::new()
                    .route(
                        "/PiliPili-Squad/Kiseki/releases/latest",
                        axum::routing::head(|| async {
                            axum::http::StatusCode::FORBIDDEN
                        })
                        .get(|| async {
                            axum::http::StatusCode::FORBIDDEN
                        }),
                    )
                    .route(
                        "/repos/PiliPili-Squad/Kiseki/releases/latest",
                        axum::routing::get(|| async {
                            axum::http::StatusCode::FORBIDDEN
                        }),
                    )
                    .route(
                        "/PiliPili-Squad/Kiseki/releases/download/nightly/update-meta-windows-portable.json",
                        axum::routing::get(move || {
                            let body = meta.clone();
                            async move { body }
                        }),
                    ),
            )
            .await;
            let endpoints = super::UpdateEndpoints {
                web_base: base.clone(),
                api_base: base,
            };
            let result = super::check_nightly_update_with(
                &client,
                &endpoints,
                build,
                Some("windows-portable"),
                &asset,
            )
            .await;
            if expect_update {
                let info = result.expect("nightly update wins");
                assert!(info.has_update);
                assert_eq!(info.latest, "nightly-bbbbbbb");
            } else {
                assert!(
                    result.is_err(),
                    "stable error must not be swallowed as no-update"
                );
            }
        }
    }

    #[tokio::test]
    async fn nightly_meta_must_match_platform_and_not_be_stale() {
        let client = etlp_net::HttpClientBuilder::new()
            .proxy_enabled(false)
            .build()
            .expect("http client");
        let asset = |v: &str| format!("Genshin-portable-x64-{v}.zip");
        let build = super::BuildIdentity {
            pkg_ver: "0.3.1",
            channel: "nightly",
            sha: "aaaaaaa",
        };

        for (version, filename) in [
            // Cross-platform asset must not vouch for windows-portable.
            ("0.4.0", "Kiseki_nightly_aarch64.dmg"),
            // Stale meta older than the running build.
            ("0.3.0", "Kiseki-portable-x64-nightly.zip"),
        ] {
            let meta = serde_json::json!({
                "schema": 1, "channel": "nightly", "version": version,
                "tag": "nightly", "sha": "bbbbbbb", "filename": filename,
                "sha256": "a".repeat(64), "size": 1024
            })
            .to_string();
            let base = spawn_mock_http(
                axum::Router::new()
                    .route(
                        "/PiliPili-Squad/Kiseki/releases/latest",
                        axum::routing::head(|| async {
                            (
                                axum::http::StatusCode::FOUND,
                                [(
                                    axum::http::header::LOCATION,
                                    "https://github.com/PiliPili-Squad/Kiseki/releases/tag/v0.3.1",
                                )],
                            )
                        }),
                    )
                    .route(
                        "/PiliPili-Squad/Kiseki/releases/download/nightly/update-meta-windows-portable.json",
                        axum::routing::get(move || {
                            let body = meta.clone();
                            async move { body }
                        }),
                    ),
            )
            .await;
            let endpoints = super::UpdateEndpoints {
                web_base: base.clone(),
                api_base: base,
            };
            let info = super::check_nightly_update_with(
                &client,
                &endpoints,
                build,
                Some("windows-portable"),
                &asset,
            )
            .await
            .expect("nightly meta check must not hard-error");
            assert!(
                !info.has_update,
                "version={version} filename={filename} must not report ready"
            );
        }
    }

    #[test]
    fn update_meta_validation_is_fail_closed() {
        let good = super::UpdateMeta {
            schema: 1,
            channel: "stable".to_owned(),
            version: "0.4.0".to_owned(),
            tag: "v0.4.0".to_owned(),
            sha: None,
            filename: "Kiseki-portable-x64-0.4.0.zip".to_owned(),
            sha256: Some("C".repeat(64)),
            size: Some(4096),
        };
        let expected = super::UpdateMetaExpectation {
            channel: "stable",
            tag: "v0.4.0",
            version: Some("0.4.0"),
            expected_filename: Some("Genshin-portable-x64-0.4.0.zip"),
        };
        assert_eq!(
            super::validate_update_meta(&good, &expected).unwrap(),
            "c".repeat(64)
        );

        let mut bad = good.clone();
        bad.schema = 2;
        assert!(super::validate_update_meta(&bad, &expected).is_err());
        let mut bad = good.clone();
        bad.channel = "nightly".to_owned();
        assert!(super::validate_update_meta(&bad, &expected).is_err());
        let mut bad = good.clone();
        bad.tag = "v0.3.9".to_owned();
        assert!(super::validate_update_meta(&bad, &expected).is_err());
        let mut bad = good.clone();
        bad.version = "0.3.9".to_owned();
        assert!(super::validate_update_meta(&bad, &expected).is_err());
        // Another platform's asset must not vouch for this download.
        let mut bad = good.clone();
        bad.filename = "Kiseki_0.4.0_aarch64.dmg".to_owned();
        assert!(super::validate_update_meta(&bad, &expected).is_err());
        let mut bad = good.clone();
        bad.filename = "../evil.zip".to_owned();
        assert!(super::validate_update_meta(&bad, &expected).is_err());
        let mut bad = good.clone();
        bad.size = Some(0);
        assert!(super::validate_update_meta(&bad, &expected).is_err());
        // Missing/malformed SHA-256 rejects, never downgrades.
        let mut bad = good.clone();
        bad.sha256 = None;
        assert!(super::validate_update_meta(&bad, &expected).is_err());
        let mut bad = good;
        bad.sha256 = Some("not-a-digest".to_owned());
        assert!(super::validate_update_meta(&bad, &expected).is_err());
    }

    #[test]
    fn macos_update_script_handles_cross_name_bundle_replacement() {
        let script = super::MACOS_UPDATE_SCRIPT;
        assert!(script.contains("TARGET_DIR=$(dirname \"$TARGET\")"));
        assert!(script.contains("SRC_NAME=$(basename \"$SRC\")"));
        assert!(script.contains("FINAL_TARGET=\"${TARGET_DIR}/${SRC_NAME}\""));
        assert!(script.contains("rm -rf \"$TARGET\" 2>/dev/null || true"));
        assert!(script.contains("open -a \"$FINAL_TARGET\""));
        assert!(
            script.contains(
                "open \"$DMG\" >/dev/null 2>&1 || open -a \"$TARGET\""
            )
        );
        // Identity gate: only known bundle names may be installed; an
        // unknown sole .app must not be picked up by a glob.
        assert!(script.contains(
            "for wanted in \"Kiseki.app\" \"$TARGET_NAME\" \"Genshin.app\""
        ));
        assert!(!script.contains("for candidate in \"$MOUNT\"/*.app"));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_silent_install_args_include_relaunch_flag() {
        let args = super::windows_silent_install_args();
        assert_eq!(args, vec![String::from("/S"), String::from("/R")]);
    }

    #[tokio::test]
    async fn rate_limited_403_and_429_stop_retrying_immediately() {
        for status_code in [
            axum::http::StatusCode::FORBIDDEN,
            axum::http::StatusCode::TOO_MANY_REQUESTS,
        ] {
            let hits = Arc::new(AtomicUsize::new(0));
            let hits_c = Arc::clone(&hits);
            let base = spawn_mock_http(axum::Router::new().route(
                "/limited",
                axum::routing::get(move || {
                    let h = Arc::clone(&hits_c);
                    async move {
                        h.fetch_add(1, Ordering::SeqCst);
                        status_code
                    }
                }),
            ))
            .await;

            let client = etlp_net::HttpClientBuilder::new()
                .proxy_enabled(false)
                .build()
                .expect("http client");
            let err = super::fetch_json_with_policy::<serde_json::Value>(
                &client,
                &format!("{base}/limited"),
                false,
            )
            .await
            .expect_err("rate limit must fail");
            assert!(err.is_rate_limited());
            assert!(
                err.into_message().contains(super::ERR_UPDATE_RATE_LIMITED)
            );
            assert_eq!(
                hits.load(Ordering::SeqCst),
                1,
                "must not retry HTTP {}",
                status_code.as_u16()
            );
        }
    }

    #[tokio::test]
    async fn download_verifies_sha256_and_deletes_corrupt_file_on_mismatch() {
        use sha2::{Digest as _, Sha256};

        let payload = b"etlp-verified-release-bytes";
        let expected = super::sha256_hex(&Sha256::digest(payload));
        let wrong = "0".repeat(64);

        let base = spawn_mock_http(axum::Router::new().route(
            "/asset.zip",
            axum::routing::get(|| async { payload.as_slice() }),
        ))
        .await;

        let dir = tempfile::tempdir().expect("tempdir");
        let client = reqwest::Client::builder().build().expect("reqwest");

        let ok_path = dir.path().join("ok.zip");
        super::download_to_path_with_sha256(
            &client,
            &format!("{base}/asset.zip"),
            &ok_path,
            Some(&expected),
            |_, _| {},
        )
        .await
        .expect("valid sha256 should pass");
        assert_eq!(std::fs::read(&ok_path).expect("read ok"), payload);

        let bad_path = dir.path().join("bad.zip");
        let err = super::download_to_path_with_sha256(
            &client,
            &format!("{base}/asset.zip"),
            &bad_path,
            Some(&wrong),
            |_, _| {},
        )
        .await
        .expect_err("mismatched sha256 must fail");
        assert!(err.contains(super::ERR_UPDATE_CHECKSUM_MISMATCH));
        assert!(
            !bad_path.exists(),
            "corrupt downloaded file must be deleted"
        );
    }
}
