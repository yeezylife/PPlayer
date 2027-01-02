//! Tauri command handlers exposed to the frontend.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};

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

use crate::config_patch::{
    normalize_proxy_input, patch_field, patch_fields,
    patch_fields_prevalidated, rollback_fields_preserving_concurrent_edits,
    validate_enabled_proxy_config,
};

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

#[cfg(any(target_os = "windows", test))]
fn is_key_down_bits(state: i16) -> bool {
    (state as u16 & 0x8000) != 0
}

#[cfg(any(target_os = "windows", test))]
fn resolve_primary_mouse_vk(swapped: bool, left_vk: i32, right_vk: i32) -> i32 {
    if swapped { right_vk } else { left_vk }
}

#[cfg(any(target_os = "windows", test))]
fn pack_cursor_lparam(x: i32, y: i32) -> isize {
    let lo = (x as u16) as u32;
    let hi = (y as u16) as u32;
    (lo | (hi << 16)) as isize
}

/// Start a native window move from a JS drag gesture.
///
/// On Windows, Tauri/tao's `startDragging()` bounces across async message queues
/// before entering Win32's move loop, so a quick release can leave the window
/// latched to the cursor (tao #1470/#1472). We schedule directly onto the UI
/// thread without blocking the IPC handler, re-check the live physical primary
/// mouse button (respecting left/right button swap) immediately before and
/// after `ReleaseCapture()`, and queue `WM_NCLBUTTONDOWN` via `PostMessageW`
/// with packed screen coordinates.
///
/// Using `PostMessageW` instead of `SendMessageW` is essential: `run_on_main_thread`
/// executes inside tao's `EventLoopRunner::call_event_handler`, where
/// `should_buffer()` stays `true` until the closure returns. A synchronous
/// `SendMessageW(WM_NCLBUTTONDOWN)` traps Win32's modal drag loop inside
/// `call_event_handler`, buffering `ScaleFactorChanged`, `Resized`, `Moved`,
/// and `UserEvent` (and deferring `RedrawWindow`) until mouse-up.
#[tauri::command]
pub fn start_window_drag(window: tauri::WebviewWindow) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        let hwnd_raw = window.hwnd().map_err(|e| e.to_string())?.0 as isize;
        window
            .run_on_main_thread(move || {
                use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
                use windows::Win32::UI::Input::KeyboardAndMouse::{
                    GetAsyncKeyState, ReleaseCapture, VK_LBUTTON, VK_RBUTTON,
                };
                use windows::Win32::UI::WindowsAndMessaging::{
                    GetCursorPos, GetSystemMetrics, HTCAPTION, IsWindow,
                    PostMessageW, SM_SWAPBUTTON, WM_NCLBUTTONDOWN,
                };

                // SAFETY: pure Win32 metric/key-state/cursor queries on the
                // window's owning UI thread.
                let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
                let vk = resolve_primary_mouse_vk(
                    swapped,
                    i32::from(VK_LBUTTON.0),
                    i32::from(VK_RBUTTON.0),
                );
                if !is_key_down_bits(unsafe { GetAsyncKeyState(vk) }) {
                    return;
                }

                let hwnd = HWND(hwnd_raw as *mut std::ffi::c_void);
                if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                    return;
                }

                let mut pt = POINT::default();
                let _ = unsafe { GetCursorPos(&mut pt) };
                let lparam = LPARAM(pack_cursor_lparam(pt.x, pt.y));

                let _ = unsafe { ReleaseCapture() };
                if !is_key_down_bits(unsafe { GetAsyncKeyState(vk) }) {
                    return;
                }
                let _ = unsafe {
                    PostMessageW(
                        Some(hwnd),
                        WM_NCLBUTTONDOWN,
                        WPARAM(HTCAPTION as usize),
                        lparam,
                    )
                };
            })
            .map_err(|e| e.to_string())
    }
    #[cfg(not(target_os = "windows"))]
    {
        window.start_dragging().map_err(|e| e.to_string())
    }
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

/// Ceiling on the encoded custom-icon PNG. The icon is persisted
/// and shipped to the frontend as a base64 data URL on every
/// load, so an unbounded file (e.g. megabytes of ancillary
/// chunks around a small image) would tax every startup; the
/// decoded-pixel ceiling lives in `decode_png_icon`.
const MAX_CUSTOM_ICON_BYTES: usize = 16 * 1024 * 1024;

fn validate_custom_icon(bytes: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    if bytes.len() > MAX_CUSTOM_ICON_BYTES {
        return Err(format!(
            "ICON_INVALID:icon file is {} bytes, over the \
             {MAX_CUSTOM_ICON_BYTES}-byte limit",
            bytes.len()
        ));
    }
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
    match etlp_core::open_regular_file_with_options(
        path,
        std::fs::OpenOptions::new().write(true),
    ) {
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

// ── Recent sync history (local scheme) ────────────────────────────────────────
//
// Local deviation from upstream: history is backed by the append-only
// JSONL store (`sync_history.jsonl` + rotated sibling, dual-file 10 MiB
// cap) in the platform data directory — `<exe_dir>\data` on Windows
// Portable, `%LOCALAPPDATA%\kiseki` installed — always persisted, with
// the in-memory / Overview list capped at the newest
// [`SYNC_HISTORY_MAX`] records. There are no `[gui]` persistence or
// retention controls. The store
// mutex is the
// disk lock: appends and clears hold it across the in-memory update
// (lock order always store → history), so a clear can never be
// overtaken by an in-flight batch resurrecting records in either place.

/// Maximum number of recent sync records kept in memory and shown on
/// the Overview (newest first). The JSONL files themselves are bounded
/// by size rotation, not by this count.
pub const SYNC_HISTORY_MAX: usize = 20;

/// Append actionable records from `batch` into the bounded front-ordered
/// ring buffer `history`, dropping the oldest beyond [`SYNC_HISTORY_MAX`].
pub(crate) fn push_recent_syncs(
    history: &Mutex<VecDeque<etlp_server::SyncRecord>>,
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

/// Copy `src` over `dest` through the regular-file
/// primitives (see `etlp_core::open_regular_file`): a FIFO
/// or device at either path fails fast instead of blocking,
/// and the destination keeps the source permissions like
/// `fs::copy`.
fn copy_regular_file(
    src: &std::path::Path,
    dest: &std::path::Path,
) -> std::io::Result<u64> {
    let mut source = etlp_core::open_regular_file(src)?;
    let permissions = source.metadata()?.permissions();
    let mut target = etlp_core::open_regular_file_with_options(
        dest,
        std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true),
    )?;
    let copied = std::io::copy(&mut source, &mut target)?;
    target.set_permissions(permissions)?;
    Ok(copied)
}

/// Write `body` to `path` through a sibling `.tmp` file + `sync_all` + rename so
/// a crash can never leave a half-written file behind.
///
/// Recorded accepted residual: when the first rename fails, the retry below
/// deletes the target before renaming again, so a second failure (or a crash
/// between delete and rename) loses the old file entirely. Callers are the
/// update-check cooldown stamp (losing it is harmless) and the window-state
/// saver (losing it only resets geometry to defaults), so this is not a
/// general-purpose atomic-write guarantee; do not reuse it for data whose
/// loss matters without closing that window first.
pub(crate) fn write_file_atomic(path: &Path, body: &str) -> Result<(), String> {
    use std::io::Write as _;

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create dir {}: {e}", parent.display()))?;
    }

    // Unpredictable-enough sibling temp (pid + counter,
    // `create_new`): the old fixed `<name>.tmp` could be
    // pre-placed as a symlink/FIFO in the data dir and the
    // truncating create would write through it or block.
    static TEMP_COUNTER: std::sync::atomic::AtomicU64 =
        std::sync::atomic::AtomicU64::new(0);
    let base_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut allocated = None;
    for _ in 0..16 {
        let seq =
            TEMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let candidate = path.with_file_name(format!(
            ".{base_name}.tmp-{}-{seq}",
            std::process::id()
        ));
        match etlp_core::open_regular_file_with_options(
            &candidate,
            std::fs::OpenOptions::new().write(true).create_new(true),
        ) {
            Ok(file) => {
                allocated = Some((candidate, file));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => {
                return Err(format!("create {}: {e}", candidate.display()));
            }
        }
    }
    let Some((tmp, mut file)) = allocated else {
        return Err(format!(
            "create temp file next to {}: name collision",
            path.display()
        ));
    };

    {
        if let Err(e) = file
            .write_all(body.as_bytes())
            .and_then(|()| file.sync_all())
        {
            drop(file);
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("write {}: {e}", tmp.display()));
        }
    }

    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(first) => {
            // Windows can refuse to replace a file another process (antivirus,
            // indexer) still holds open; drop the old file and retry once so the
            // write still lands instead of silently losing the record.
            if path.exists() {
                let _ = std::fs::remove_file(path);
                if std::fs::rename(&tmp, path).is_ok() {
                    return Ok(());
                }
            }
            let _ = std::fs::remove_file(&tmp);
            Err(format!("replace {}: {first}", path.display()))
        }
    }
}

/// Overview-navigation handshake state shared between native notification
/// activation and the main WebView mount lifecycle.
const OVERVIEW_NAV_NOT_READY: u8 = 0;
const OVERVIEW_NAV_PENDING: u8 = 1;
const OVERVIEW_NAV_READY: u8 = 2;

/// The single active Trakt device-auth session (see
/// [`GuiState::trakt_auth_session`]).
#[derive(Default)]
pub struct TraktDeviceAuthSession {
    /// Cancellation handle for the in-flight poll, installed once
    /// the device code has been requested.
    pub cancel: Option<tokio::sync::oneshot::Sender<()>>,
    /// Effective Client ID the session was started under. Recorded
    /// when the generation is claimed, before the device-code
    /// request, so a Client ID change landing during that request
    /// still cancels the session. `None` when no session is live.
    pub client_id: Option<String>,
}

pub struct GuiState {
    pub running: AtomicBool,
    pub app_state: Mutex<Option<SharedState>>,
    pub shutdown_tx: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    /// `Arc` so an owned guard can move into a `spawn_blocking`
    /// closure (see [`spawn_blocking_holding`]): a dropped
    /// command future must not release the lock while the
    /// detached blocking work (e.g. an elevated copy waiting on
    /// UAC) is still running.
    pub lifecycle_lock: Arc<tokio::sync::Mutex<()>>,
    /// Serializes `update_config_field` and `reload_config` so concurrent UI
    /// edits (e.g. proxy input blur + proxy toggle click) cannot apply stale
    /// config snapshots out of order. `Arc` for the same
    /// owned-guard-into-`spawn_blocking` reason as above.
    pub config_lock: Arc<tokio::sync::Mutex<()>>,
    /// Serializes `clear_cache`: two concurrent clears each
    /// spawned an elevated delete (double UAC), and a dropped
    /// clear future released nothing while its detached tree
    /// delete kept running. `Arc` like the locks above.
    pub clear_cache_lock: Arc<tokio::sync::Mutex<()>>,
    // Lock order (never reverse): config_lock -> lifecycle_lock
    // -> clear_cache_lock. Start/restart/ensure take config
    // before lifecycle so a config writer (restore/reset/proxy)
    // cannot land between start's config load and install;
    // clear_cache takes lifecycle before clear_cache_lock so
    // start/stop/restart/ensure/port-switch cannot interleave
    // with its stopped-service check + delete. Stop takes
    // lifecycle only (it reads no config).
    pub port: AtomicU16,
    /// Monotonic instant the service last started, or `None` while stopped.
    /// Lives in the backend so uptime survives window reloads but resets on a
    /// process restart (the in-process server dies with the app), keeping the
    /// reported uptime tied to the service's real lifecycle rather than a
    /// client-persisted timestamp.
    pub started_at: Mutex<Option<std::time::Instant>>,
    pub log_file: Mutex<PathBuf>,
    pub log_read_pos: Mutex<u64>,
    /// `Arc` so log-clearing commands can clone the handle
    /// into a `spawn_blocking` closure (the elevated truncate
    /// fallback waits on UAC off the executor).
    pub log_handle: Mutex<Option<Arc<etlp_logging::LogHandle>>>,
    /// Single-flight flag preventing concurrent `download_and_apply_update`
    /// calls from racing on the update staging directory.
    pub update_in_progress: AtomicBool,
    /// Monotonic generation counter bumped on every hide/show transition so a
    /// pending delayed-destroy task can tell whether the window was reopened
    /// before the idle grace period elapsed.
    pub window_hide_epoch: AtomicU64,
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
    pub sync_history: Arc<Mutex<VecDeque<etlp_server::SyncRecord>>>,
    /// Append-only JSONL store backing `sync_history` (dual-file rotation,
    /// 10 MiB total cap) in the platform data directory — `<exe_dir>\data`
    /// on Windows Portable, `%LOCALAPPDATA%\kiseki` installed. Its mutex
    /// is also the disk lock serializing appends and clears.
    pub sync_history_store: Arc<Mutex<etlp_server::SyncHistoryStore>>,
    /// Reusable host-event sink (channel + history clear epoch,
    /// bound together at setup) attached to each newly created
    /// `AppState`, so batches are stamped at emit time.
    pub sync_notify_sink: Mutex<Option<etlp_server::SyncNotifySink>>,
    /// Generation counter for the single active Trakt device-auth poll.
    pub trakt_auth_epoch: AtomicU64,
    /// Active Trakt device-auth session: cancellation handle plus
    /// the effective Client ID the poll was started under, so a
    /// Client ID change cancels it even when no token (or only a
    /// legacy unbound token) is on disk (Trakt P2-7).
    pub trakt_auth_session: Mutex<TraktDeviceAuthSession>,
    /// Active Trakt device-code authorization session paired with its epoch.
    pub trakt_pending_auth: Mutex<Option<(u64, TraktPendingAuth)>>,
    /// Last effective Trakt `Client ID` reconciled by this process. A change
    /// cancels any active device-auth poll, even when no token file exists.
    pub trakt_effective_client_id: Mutex<Option<String>>,
    /// Set once the one-shot startup session recovery has been launched, so
    /// stop/start and reload cycles never recover/track the same session twice.
    pub session_recovery_started: AtomicBool,
    /// Set once the one-shot `dev.kill_process_at_start` cleanup has run.
    pub kill_player_done: AtomicBool,
    /// Latest background startup update-check result, readable by the WebView
    /// whenever it mounts (including after a silent start).
    pub startup_update: Mutex<Option<UpdateInfo>>,
    /// Set right before programmatic application exit (tray quit, updater exit)
    /// so `CloseRequested` lets the window close instead of hiding to tray.
    /// Must never be set by idle WebView destruction (`RunEvent::ExitRequested`
    /// with `code: None`).
    pub app_exiting: AtomicBool,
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
        let initial_config = platform::config_dir()
            .and_then(|d| etlp_config::Config::load_from_dir(&d).ok());
        Self::from_initial_config(initial_config, data)
    }
}

impl GuiState {
    fn from_initial_config(
        initial_config: Option<etlp_config::Config>,
        data: PathBuf,
    ) -> Self {
        let initial_port = initial_config
            .as_ref()
            .and_then(|c| u16::try_from(c.server.listen_port).ok())
            .unwrap_or(etlp_config::DEFAULT_LISTEN_PORT as u16);
        // Seed the in-memory history from the persisted JSONL store so
        // the Overview list is populated on the very first render;
        // `load_recent` also seeds the record-id counter above every
        // restored id.
        let mut sync_history_store =
            etlp_server::SyncHistoryStore::new(data.clone());
        let sync_history = sync_history_store.load_recent(SYNC_HISTORY_MAX);
        let initial_trakt_client_id =
            initial_config.as_ref().map(effective_trakt_client_id);
        Self {
            running: AtomicBool::new(false),
            app_state: Mutex::new(None),
            shutdown_tx: Mutex::new(None),
            lifecycle_lock: Arc::new(tokio::sync::Mutex::new(())),
            config_lock: Arc::new(tokio::sync::Mutex::new(())),
            clear_cache_lock: Arc::new(tokio::sync::Mutex::new(())),
            port: AtomicU16::new(initial_port),
            started_at: Mutex::new(None),
            log_file: Mutex::new(
                platform::log_dir_in(&data).join(APP_LOG_FILE),
            ),
            log_read_pos: Mutex::new(0),
            log_handle: Mutex::new(None),
            update_in_progress: AtomicBool::new(false),
            window_hide_epoch: AtomicU64::new(0),
            pending_about: AtomicBool::new(false),
            overview_nav_state: std::sync::atomic::AtomicU8::new(
                OVERVIEW_NAV_NOT_READY,
            ),
            sync_history: Arc::new(Mutex::new(sync_history)),
            sync_history_store: Arc::new(Mutex::new(sync_history_store)),
            sync_notify_sink: Mutex::new(None),
            trakt_auth_epoch: AtomicU64::new(0),
            trakt_auth_session: Mutex::new(TraktDeviceAuthSession::default()),
            trakt_pending_auth: Mutex::new(None),
            trakt_effective_client_id: Mutex::new(initial_trakt_client_id),
            session_recovery_started: AtomicBool::new(false),
            kill_player_done: AtomicBool::new(false),
            startup_update: Mutex::new(None),
            app_exiting: AtomicBool::new(false),
        }
    }

    /// State for tests: never reads the host's config dir or data dir.
    #[cfg(test)]
    pub(crate) fn new_for_test() -> Self {
        Self::from_initial_config(None, PathBuf::from("."))
    }
    /// Return the count of currently active player sessions, or 0 when idle/stopped.
    #[must_use]
    pub fn active_players(&self) -> usize {
        if !self.running.load(Ordering::Acquire) {
            return 0;
        }
        self.app_state
            .lock()
            .ok()
            .and_then(|g| {
                g.as_ref().map(|s| s.active_players.load(Ordering::Acquire))
            })
            .unwrap_or(0)
    }

    /// Claim the one-shot startup session recovery. Returns `true` only for
    /// the first caller in this process.
    pub fn claim_session_recovery(&self) -> bool {
        !self.session_recovery_started.swap(true, Ordering::AcqRel)
    }

    /// Claim the one-shot `kill_process_at_start` cleanup. Returns `true` only
    /// for the first caller in this process.
    pub fn claim_kill_players_once(&self) -> bool {
        !self.kill_player_done.swap(true, Ordering::AcqRel)
    }

    /// Record that the application is performing an intentional programmatic
    /// exit (tray quit or update installer handoff).
    pub fn mark_app_exiting(&self) {
        self.app_exiting.store(true, Ordering::Release);
    }

    /// Return `true` once an intentional programmatic exit has started.
    #[must_use]
    pub fn is_app_exiting(&self) -> bool {
        self.app_exiting.load(Ordering::Acquire)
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

    /// Advance and return the monotonic window hide/show generation counter.
    pub fn bump_window_hide_epoch(&self) -> u64 {
        self.window_hide_epoch
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1)
    }

    /// Read the current window hide/show generation counter.
    #[must_use]
    pub fn current_window_hide_epoch(&self) -> u64 {
        self.window_hide_epoch.load(Ordering::Acquire)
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

/// Return recent actionable sync records (newest first, at most
/// [`SYNC_HISTORY_MAX`]) from in-memory state.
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

/// Append `batch` to the persisted JSONL history and the in-memory list
/// as one critical section (local scheme): the store lock is held
/// across both, and the epoch stamped at emit time is checked under
/// it, so a clear landing while the batch sat in the channel drops
/// it from both file and memory instead of letting it resurrect in
/// either.
/// Lock order is always store → history. Returns `Ok(false)` when the batch was
/// dropped as stale; a persist failure is returned but the in-memory
/// push still happens (history display must not depend on the file).
pub(crate) fn append_and_push_recent_syncs(
    store: &Mutex<etlp_server::SyncHistoryStore>,
    history: &Mutex<VecDeque<etlp_server::SyncRecord>>,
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
    history: &Mutex<VecDeque<etlp_server::SyncRecord>>,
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
///
/// Async + blocking pool: the JSONL store clear is file IO
/// under the store lock, and a sync command would run it on
/// the main thread.
#[tauri::command]
pub async fn clear_recent_syncs(
    state: State<'_, GuiState>,
) -> Result<(), String> {
    let store = Arc::clone(&state.sync_history_store);
    let history = Arc::clone(&state.sync_history);
    tokio::task::spawn_blocking(move || {
        clear_recent_syncs_locked(&store, &history)
    })
    .await
    .map_err(|e| format!("clear recent syncs task failed: {e}"))?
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
    pub local_playback_history: bool,
    // [trakt]
    pub trakt_client_id: String,
    pub trakt_client_secret: String,
    pub trakt_user_name: String,
    pub trakt_enabled: bool,
    pub trakt_enable_host: String,
    pub trakt_allow_duplicate: bool,
    pub trakt_duplicate_throttle_secs: u64,
    /// Whether a Trakt token usable with the effective `Client ID` is
    /// cached on disk (binding-aware local probe): lets the UI show
    /// Trakt readiness without a network refresh.
    pub trakt_token_present: bool,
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
            local_playback_history: c.gui.local_playback_history,
            trakt_client_id: c.trakt.client_id.clone(),
            trakt_client_secret: c.trakt.client_secret.clone(),
            trakt_user_name: c.trakt.user_name.clone(),
            trakt_enabled: c.trakt.enabled,
            trakt_enable_host: c.trakt.enable_host.clone(),
            trakt_allow_duplicate: c.trakt.allow_duplicate,
            trakt_duplicate_throttle_secs: c.trakt.duplicate_throttle_secs,
            trakt_token_present: trakt_token_file_present(c),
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
    // Config before lifecycle (lock order): start loads and
    // may materialize the config, so it must serialize with
    // config writers, not just lifecycle transitions.
    let guards = lock_config_then_lifecycle(&state).await;
    let (port, _guards) = start_server_locked(&state, Some(guards)).await?;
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
    // Fast path only for a genuinely running service.
    if state.running.load(Ordering::Acquire)
        && let Some(app_state) = current(state)
    {
        return Ok(app_state);
    }
    let guards = lock_config_then_lifecycle(state).await;
    if state.running.load(Ordering::Acquire) {
        if let Some(app_state) = current(state) {
            return Ok(app_state);
        }
        // Running flag set but no state (inconsistent half-stopped
        // service): reset before starting, otherwise
        // start_server_locked would no-op and leave the state missing.
        stop_server_locked(state).await?;
    }
    // A retained `app_state` while stopped is upstream's deliberate
    // reuse across stop/start (active player sessions stay tracked by
    // exactly one state); start_server_locked reuses it. Never clear
    // it here.
    let (_port, _guards) = start_server_locked(state, Some(guards)).await?;
    crate::write_server_state(app, true);
    current(state).ok_or_else(|| "service started without state".to_owned())
}

struct ServerClients {
    http: HttpClient,
    download: reqwest::Client,
}

/// Build the sync layer's proxy settings, validating first so a
/// hand-edited illegal address cannot silently go direct.
fn sync_proxy(config: &Config) -> Result<etlp_sync::SyncProxy, String> {
    validate_enabled_proxy_config(config)?;
    Ok(etlp_sync::SyncProxy::new(
        config.dev.proxy_http.clone(),
        config.dev.proxy_https.clone(),
        config.dev.proxy_enabled,
    ))
}

/// Build the upstream HTTP client and media download client from `config`,
/// honouring the saved proxy settings and certificate-verification flag.
fn build_server_clients(config: &Config) -> Result<ServerClients, String> {
    validate_enabled_proxy_config(config)?;
    let cert_verify = !config.dev.skip_certificate_verify;
    let http = HttpClientBuilder::new()
        .proxy_http(config.dev.proxy_http.clone())
        .proxy_https(config.dev.proxy_https.clone())
        .proxy_enabled(config.dev.proxy_enabled)
        .cert_verify(cert_verify)
        .user_agent(None)
        .build()
        .map_err(|e| format!("build http client: {e}"))?;
    let download = etlp_net::build_media_download_client(
        config.dev.proxy_http.clone(),
        config.dev.proxy_https.clone(),
        config.dev.proxy_enabled,
        cert_verify,
    )
    .map_err(|e| format!("build dl client: {e}"))?;
    Ok(ServerClients { http, download })
}

/// Push the logging-related fields from `config` to the live log handle.
fn apply_live_log_settings(
    state: &GuiState,
    config: &Config,
) -> Result<(), String> {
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
    Ok(())
}

/// Construct a fresh `AppState` and download manager for the first server
/// start in this process.
fn build_new_app_state(
    config: Config,
    clients: ServerClients,
    data_dir: &std::path::Path,
    state: &GuiState,
) -> SharedState {
    let speed_limit: u64 =
        config.gui.speed_limit_mb.saturating_mul(1024 * 1024);
    let cache_path = config
        .gui
        .server_cache_path
        .clone()
        .unwrap_or_else(|| data_dir.join("cache"));
    let dl_manager = DownloadManager::new(
        cache_path,
        speed_limit,
        DEFAULT_MAX_CONCURRENT,
        DEFAULT_MAX_PER_DOMAIN,
        clients.download,
    );
    dl_manager.start_update_db_loop(30);
    let app_state = Arc::new(AppState::new(
        config,
        dl_manager,
        clients.http,
        data_dir.to_path_buf(),
    ));
    if let Ok(sink_guard) = state.sync_notify_sink.lock() {
        app_state.set_sync_notify_sink(sink_guard.clone());
    }
    app_state
}

/// Apply a reloaded config and freshly built clients to a live `AppState`,
/// keeping player session tracking and caches intact.
async fn apply_config_to_app_state(
    app_state: &SharedState,
    new_config: Config,
    clients: ServerClients,
) -> Result<(), String> {
    // Central adoption guard: every reload/start/port-switch path
    // funnels through here, so no caller can swap an illegal
    // enabled proxy into the running server (whose sync/mpv
    // consumers would silently connect directly) even if it forgot
    // its own pre-validation. Rollback paths re-apply the
    // previously adopted config, which already passed this guard.
    validate_enabled_proxy_config(&new_config)?;
    let new_speed_limit =
        new_config.gui.speed_limit_mb.saturating_mul(1024 * 1024);
    let (bangumi_or_tmdb_changed, old_bgm_cache) = {
        let mut cfg = app_state
            .config
            .write()
            .map_err(|e| format!("lock config: {e}"))?;
        let changed =
            cfg.bangumi != new_config.bangumi || cfg.tmdb != new_config.tmdb;
        let auth_changed = cfg.bangumi.username != new_config.bangumi.username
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
    // changed so unrelated reloads keep the negative cache intact.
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
        *http = clients.http;
    }
    let mut dl_mgr = app_state.dl_manager.lock().await;
    dl_mgr.set_client(clients.download);
    dl_mgr.set_speed_limit(new_speed_limit);
    Ok(())
}

/// Publish `app_state` as the live server state and serve `router` on the
/// already-bound `listener`.
fn install_and_spawn_server(
    state: &GuiState,
    app_state: SharedState,
    port: u16,
    listener: tokio::net::TcpListener,
) -> Result<(), String> {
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
    Ok(())
}

type ConfigLifecycleGuards = (
    tokio::sync::OwnedMutexGuard<()>,
    tokio::sync::OwnedMutexGuard<()>,
);

/// Acquire `config_lock` then `lifecycle_lock` (the global
/// lock order) as owned guards, so they can ride into a
/// `spawn_blocking` closure via [`spawn_blocking_holding`].
async fn lock_config_then_lifecycle(state: &GuiState) -> ConfigLifecycleGuards {
    let cfg_guard = state.config_lock.clone().lock_owned().await;
    let lifecycle_guard = state.lifecycle_lock.clone().lock_owned().await;
    (cfg_guard, lifecycle_guard)
}

/// Caller holds config+lifecycle guards (lock order) and
/// passes them in: the one-shot kill-players work runs on
/// the blocking pool, and the guards must ride into that
/// closure so a dropped start future cannot release them
/// while the detached kill still runs (it could otherwise
/// kill a player launched after a reopened start/play).
async fn start_server_locked(
    state: &GuiState,
    mut guards: Option<ConfigLifecycleGuards>,
) -> Result<(u16, ConfigLifecycleGuards), String> {
    let port = start_server_locked_inner(state, &mut guards).await?;
    let guards = match guards {
        Some(guards) => guards,
        // The kill-players task panicked and took the guards
        // with it; nothing is detached anymore, so re-acquire
        // in lock order for the caller's post-work.
        None => lock_config_then_lifecycle(state).await,
    };
    Ok((port, guards))
}

async fn start_server_locked_inner(
    state: &GuiState,
    guards: &mut Option<ConfigLifecycleGuards>,
) -> Result<u16, String> {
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

    // External config edits can change the effective Trakt Client ID while the
    // app was idle, and materializing a missing config must cancel any active
    // device-auth poll. Cleanup/marker failure is non-fatal so a locked token
    // file cannot block server startup; the token is preserved on failure.
    // The materialize segment may wait on UAC, so the guards
    // ride into its blocking closure and come back here (see
    // `load_or_create_config_with_state`); restore them into
    // `guards` on every path so `start_server_locked` never
    // has to re-acquire after a failed start.
    let held = guards
        .take()
        .expect("start guards present before config load");
    let (load_result, held) =
        load_or_create_config_with_state(state, held, &cfg_dir).await;
    *guards = Some(held);
    let config = match load_result {
        Ok((config, cleanup)) => {
            if let Some(e) = cleanup {
                if e.blocks_adoption {
                    // Fail closed: an ungated legacy token survives
                    // under a known Client ID change, so starting
                    // the server would adopt the new ID and replay
                    // it. The tracker was not advanced, so fixing
                    // the gate/token file and retrying re-runs the
                    // gate. Non-blocking cleanup failures (e.g. a
                    // bound token that cannot be deleted yet, which
                    // its binding already keeps unusable) still do
                    // not block startup.
                    return Err(format!(
                        "trakt credential reconciliation failed at startup: {e}"
                    ));
                }
                warn!("trakt credential reconciliation failed at startup: {e}");
            }
            config
        }
        Err(e) if etlp_config::config_genuinely_missing(&cfg_dir) => {
            warn!(
                "cannot persist default config ({e}); running with in-memory defaults"
            );
            let defaults = Config::with_defaults(cfg_dir.join("config.toml"));
            let next = effective_trakt_client_id(&defaults);
            observe_trakt_effective_client_id_without_adoption(state, &next);
            defaults
        }
        Err(e) => return Err(e),
    };

    // Fail closed on an illegal enabled proxy before any live
    // side effect (log settings, kill-process cleanup): starting
    // anyway would silently connect directly.
    validate_enabled_proxy_config(&config)?;

    // Apply the configured log level now that we have a running config.
    apply_live_log_settings(state, &config)?;

    // One-shot desktop equivalent of the CLI's `kill_process_at_start`: run at
    // most once per app process, never on every server restart/reload.
    if config.dev.kill_process_at_start && state.claim_kill_players_once() {
        let held = guards
            .take()
            .expect("start guards present before kill-players");
        match spawn_blocking_holding(
            held,
            etlp_server::platform::kill::kill_player_processes,
        )
        .await
        {
            Ok((_killed, held)) => *guards = Some(held),
            // Task died with the guards; start_server_locked
            // re-acquires them. Kill failure never blocks start.
            Err(_) => {}
        }
    }

    let clients = build_server_clients(&config)?;
    let port = config_listen_port(&config)?;
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| format!("bind {addr}: {e}"))?;

    let existing_state = state
        .app_state
        .lock()
        .map_err(|e| format!("lock app_state: {e}"))?
        .clone();
    let (app_state, is_fresh) = match existing_state {
        Some(app_state) => {
            // Reuse the existing AppState across stop/start and reload cycles:
            // running player sessions stay tracked by exactly one state and no
            // stale session list is re-loaded from disk.
            apply_config_to_app_state(&app_state, config, clients).await?;
            (app_state, false)
        }
        None => {
            let app_state =
                build_new_app_state(config, clients, &data_dir, state);
            (app_state, true)
        }
    };

    install_and_spawn_server(state, Arc::clone(&app_state), port, listener)?;

    // Reconnect orphaned mpv sessions from a previous process at most once per
    // app process; this is the GUI's only recovery trigger.
    if is_fresh && state.claim_session_recovery() {
        let recovery_state = Arc::clone(&app_state);
        tauri::async_runtime::spawn(async move {
            etlp_server::routes::play::recover_active_sessions(recovery_state)
                .await;
        });
    }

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

    // Keep `app_state` alive so the next start reuses the same tracking state
    // (including active player sessions) instead of loading a stale copy from
    // disk and re-tracking/re-syncing the same sessions.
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
/// If no config file exists, writes a default one first (with the
/// unknown-baseline sentinel) and reconciles Trakt credentials so the UI always
/// has something to show and subsequent `update_config_field` calls have a file
/// to patch into.
#[tauri::command]
pub async fn get_config(
    state: State<'_, GuiState>,
) -> Result<ConfigDto, String> {
    // Local deviation (config-writer closure): get_config may
    // materialize a default config, so it takes config_lock like
    // every other config writer instead of racing update/restore/
    // reset. An existing but unreadable/invalid config is still
    // reported as an error by the read helper (never silently
    // replaced with defaults), and the helper reconciles Trakt
    // credentials for the loaded config.
    // Owned: materializing a missing config may wait on UAC,
    // so the guard rides into that blocking closure and comes
    // back (see `load_config_for_read`).
    let cfg_guard = state.config_lock.clone().lock_owned().await;
    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    std::fs::create_dir_all(&cfg_dir).map_err(err_create_config_dir)?;

    let (config, _cfg_guard) =
        load_config_for_read(&state, cfg_guard, &cfg_dir).await;
    Ok(ConfigDto::from(&config?))
}

/// Re-read the log-rotation settings from disk and push them to the live
/// writer so a size/count change takes effect without a restart.
///
/// Both fields are read together because [`LogHandle::set_rotation`] needs the
/// full policy, while a field patch only carries the one key that changed.
fn apply_log_rotation(state: &GuiState, config: &Config) {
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

#[cfg(test)]
fn configured_listen_port(cfg_dir: &std::path::Path) -> Result<u16, String> {
    let config = load_or_default_config(cfg_dir)?;
    config_listen_port(&config)
}

fn listen_port_changed(previous: u16, next: u16) -> bool {
    previous != next
}

/// Normalise a `server.listen_port` patch value the same way `Config` loading
/// does: `Null` removes the key (default port), integers clamp to the valid
/// range, and any other JSON type or out-of-range integer is rejected.
fn requested_listen_port(value: &serde_json::Value) -> Result<u16, String> {
    let raw = match value {
        serde_json::Value::Null => etlp_config::DEFAULT_LISTEN_PORT,
        serde_json::Value::Number(n) => {
            let i = n
                .as_i64()
                .ok_or_else(|| format!("invalid listen port: {n}"))?;
            u32::try_from(i).map_err(|_| format!("invalid listen port: {i}"))?
        }
        other => return Err(format!("invalid listen port: {other}")),
    };
    let clamped =
        raw.clamp(etlp_config::LISTEN_PORT_MIN, etlp_config::LISTEN_PORT_MAX);
    u16::try_from(clamped).map_err(|e| format!("invalid listen port: {e}"))
}

/// Switch a running server to `next_port`: bind the new port while the old
/// server is still serving, stop the old server only after the bind succeeds,
/// swap to the pre-bound listener, and finally persist the config patch. A
/// failure after the old server stopped restores it on the previous port; on a
/// persist failure the previous port is restored from the untouched file.
///
/// Caller passes its owned `config_lock` + `lifecycle_lock`
/// guards: the persist patch runs on the blocking pool, and
/// the guards must ride into that closure
/// ([`spawn_blocking_holding`]) so a dropped future cannot
/// release them while the detached patch (possibly waiting on
/// UAC) still runs.
async fn apply_running_port_change_locked(
    state: &GuiState,
    path: &Path,
    value: &serde_json::Value,
    previous_port: u16,
    next_port: u16,
    old_config: Config,
    mut guards: ConfigLifecycleGuards,
) -> Result<(), String> {
    let mut new_config = old_config.clone();
    new_config.server.listen_port = u32::from(next_port);

    // The port switch adopts the persisted config into the running
    // server, so it is an adoption path like reload: a hand-edited
    // Trakt Client ID must be reconciled first, and an ungated
    // legacy token surviving a known change blocks the switch
    // (the old server keeps serving untouched).
    let (reconcile_result, returned_guards) =
        reconcile_trakt_client_id(state, guards, &new_config).await;
    guards = returned_guards;
    if let Err(e) = reconcile_result {
        if e.blocks_adoption {
            return Err(format!("trakt credential reconciliation failed: {e}"));
        }
        warn!("trakt credential reconciliation failed during port change: {e}");
    }

    let clients = build_server_clients(&new_config)?;
    let addr = SocketAddr::from(([127, 0, 0, 1], next_port));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| format!("bind {addr}: {e}"))?;

    let app_state = state
        .app_state
        .lock()
        .map_err(|e| format!("lock app_state: {e}"))?
        .clone()
        .ok_or_else(|| "server state unavailable".to_owned())?;

    stop_server_locked(state).await?;
    if let Err(e) =
        apply_config_to_app_state(&app_state, new_config, clients).await
    {
        return Err(recover_failed_port_switch(
            state,
            &app_state,
            old_config,
            previous_port,
            format!("apply config: {e}"),
        )
        .await);
    }
    if let Err(e) = install_and_spawn_server(
        state,
        Arc::clone(&app_state),
        next_port,
        listener,
    ) {
        return Err(recover_failed_port_switch(
            state,
            &app_state,
            old_config,
            previous_port,
            format!("start server on port {next_port}: {e}"),
        )
        .await);
    }

    let patch_path = path.to_path_buf();
    let patch_value = value.clone();
    let (persist_result, _guards) =
        match spawn_blocking_holding(guards, move || {
            patch_fields_prevalidated(
                &patch_path,
                &[("server", "listen_port", &patch_value)],
            )
        })
        .await
        {
            Ok(pair) => pair,
            Err(e) => (
                Err(format!("config patch task failed: {e}")),
                // The closure (and its guards) died with the task,
                // so nothing is detached anymore; re-acquire (in the
                // original config-then-lifecycle order) so the
                // rollback below still runs serialized.
                (
                    state.config_lock.clone().lock_owned().await,
                    state.lifecycle_lock.clone().lock_owned().await,
                ),
            ),
        };
    if let Err(e) = persist_result {
        error!(
            path = %path.display(),
            previous_port,
            next_port,
            "listen port persist failed after switch; rolling back: {e}"
        );
        if let Err(rb) = rollback_running_port_change(
            state,
            &app_state,
            old_config,
            previous_port,
        )
        .await
        {
            warn!(error = %rb, "listen port rollback failed");
            return Err(format!(
                "{e}; restore previous server on port {previous_port} failed: {rb}"
            ));
        }
        return Err(e);
    }

    Ok(())
}

/// Restore the previous server after a port swap failed once the old listener
/// had already been stopped, returning a single error message that also
/// reports whether the recovery itself succeeded.
async fn recover_failed_port_switch(
    state: &GuiState,
    app_state: &SharedState,
    old_config: Config,
    previous_port: u16,
    failure: String,
) -> String {
    error!(
        previous_port,
        error = %failure,
        "port switch failed after stopping the old server; restoring previous server"
    );
    match rollback_running_port_change(
        state,
        app_state,
        old_config,
        previous_port,
    )
    .await
    {
        Ok(()) => format!(
            "{failure}; previous server restored on port {previous_port}"
        ),
        Err(rb) => {
            warn!(
                previous_port,
                error = %rb,
                "port switch recovery failed"
            );
            format!(
                "{failure}; restore previous server on port {previous_port} failed: {rb}"
            )
        }
    }
}

/// Best-effort restore of the previous server/port after a failed swap or a
/// post-switch persist error.
async fn rollback_running_port_change(
    state: &GuiState,
    app_state: &SharedState,
    old_config: Config,
    previous_port: u16,
) -> Result<(), String> {
    let clients = build_server_clients(&old_config)?;
    let addr = SocketAddr::from(([127, 0, 0, 1], previous_port));
    // The previous axum task may still be releasing its listener right after
    // shutdown, so retry briefly before giving up on the recovery bind.
    let mut listener = None;
    let mut last_err = None;
    for attempt in 0..10 {
        match tokio::net::TcpListener::bind(addr).await {
            Ok(bound) => {
                listener = Some(bound);
                break;
            }
            Err(e) => {
                last_err = Some(e);
                if attempt + 1 < 10 {
                    tokio::time::sleep(tokio::time::Duration::from_millis(20))
                        .await;
                }
            }
        }
    }
    let listener = match listener {
        Some(bound) => bound,
        None => {
            let reason = last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "unknown error".to_owned());
            return Err(format!("bind {addr}: {reason}"));
        }
    };
    stop_server_locked(state).await?;
    apply_config_to_app_state(app_state, old_config, clients).await?;
    install_and_spawn_server(
        state,
        Arc::clone(app_state),
        previous_port,
        listener,
    )
}

/// Atomically persist the unified proxy address to both `dev.proxy_http` and
/// `dev.proxy_https` in a single config write, then reload/reconcile.
///
/// Passing `None` or an empty/whitespace string clears both keys. If the config
/// file does not exist yet, the full default template is materialized first.
/// The address is normalized/validated in the backend before any
/// write. A post-write parse/validation failure rolls the
/// proxy fields back before reload runs, so runtime state is
/// untouched; a reload failure rolls them back and reapplies
/// the restored config so runtime side effects (log settings,
/// port, clients) do not diverge from disk. Rollback restores
/// the pre-write snapshot verbatim when nothing else changed,
/// and inverse-patches only the proxy fields when a concurrent
/// hand edit landed during the save window, so that edit is
/// never silently discarded.
#[tauri::command]
pub async fn update_proxy_url(
    state: State<'_, GuiState>,
    proxy_url: Option<String>,
) -> Result<(), String> {
    // Owned: the patch/rollback below move this guard into
    // their blocking closures and get it back, so dropping
    // this future while an elevated copy waits on UAC cannot
    // release the lock under the detached write (see
    // `spawn_blocking_holding`).
    let cfg_guard = state.config_lock.clone().lock_owned().await;
    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    let data_dir = platform::data_dir().ok_or_else(err_no_data_dir)?;
    let state_ref = state.inner();
    let reload_dir = cfg_dir.clone();
    update_proxy_url_in_dir(
        state_ref,
        cfg_guard,
        &cfg_dir,
        &data_dir,
        proxy_url,
        move |guard| {
            let reload_dir = reload_dir.clone();
            async move {
                reload_config_in_dir_locked(state_ref, guard, &reload_dir).await
            }
        },
    )
    .await
}

/// Roll the unified-proxy patch back on the blocking pool,
/// holding `cfg_guard` inside the closure: the rollback write
/// may wait on UAC, and a dropped save future must not release
/// `config_lock` under the detached rollback. Preserves a
/// concurrent hand edit outside the proxy fields (see
/// [`rollback_fields_preserving_concurrent_edits`]). Returns
/// the guard with the result; on a panicked task the guard is
/// re-acquired so the caller's error path stays serialized.
async fn rollback_proxy_patch(
    state: &GuiState,
    cfg_guard: tokio::sync::OwnedMutexGuard<()>,
    path: &Path,
    snapshot: &[u8],
) -> (Result<(), String>, tokio::sync::OwnedMutexGuard<()>) {
    let rollback_path = path.to_path_buf();
    let snapshot = snapshot.to_vec();
    match spawn_blocking_holding(cfg_guard, move || {
        rollback_fields_preserving_concurrent_edits(
            &rollback_path,
            &snapshot,
            &[("dev", "proxy_http"), ("dev", "proxy_https")],
        )
    })
    .await
    {
        Ok((result, guard)) => {
            if let Err(rb_err) = &result {
                error!(
                    path = %path.display(),
                    error = %rb_err,
                    "unified proxy rollback failed"
                );
            }
            (result, guard)
        }
        Err(e) => (
            Err(format!("unified proxy rollback task failed: {e}")),
            state.config_lock.clone().lock_owned().await,
        ),
    }
}

async fn update_proxy_url_in_dir<FReload, Fut>(
    state: &GuiState,
    mut cfg_guard: tokio::sync::OwnedMutexGuard<()>,
    cfg_dir: &Path,
    data_dir: &Path,
    proxy_url: Option<String>,
    mut reload_fn: FReload,
) -> Result<(), String>
where
    // The reload's Trakt reconcile may wait on UAC, so the
    // config guard rides through it and comes back.
    FReload: FnMut(tokio::sync::OwnedMutexGuard<()>) -> Fut,
    Fut: std::future::Future<
            Output = (Result<(), String>, tokio::sync::OwnedMutexGuard<()>),
        >,
{
    // Validate/normalize first: an illegal address must not
    // materialize a config, patch the file, or trigger a reload
    // (previously it persisted and clients silently went direct,
    // so the rollback below never fired).
    let normalized = normalize_proxy_input(proxy_url.as_deref())?;

    let path = etlp_config::existing_config_path(cfg_dir)
        .unwrap_or_else(|| cfg_dir.join("config.toml"));
    let config_existed = path.exists();
    if !config_existed {
        // Materializing may wait on UAC: guard-holding
        // blocking segment inside the helper.
        let (load_result, guard) = load_or_create_config_with_state_at(
            state, cfg_guard, cfg_dir, data_dir,
        )
        .await;
        cfg_guard = guard;
        let (_config, cleanup) = load_result?;
        if let Some(e) = cleanup {
            return Err(e.to_string());
        }
    }

    // Refuse to patch an unparseable config file. Read-only
    // load on the blocking pool; a dropped future detaching it
    // is harmless because it writes nothing.
    let pre_config = load_config_blocking(cfg_dir).await?;

    // Pre-validate the candidate config (proxy legality under
    // the saved switch, client construction, listen port)
    // before writing, so the reload after the patch has no
    // foreseeable failure left to roll back from.
    let mut candidate = pre_config;
    candidate.dev.proxy_http.clone_from(&normalized);
    candidate.dev.proxy_https.clone_from(&normalized);
    validate_enabled_proxy_config(&candidate)?;
    build_server_clients(&candidate)?;
    config_listen_port(&candidate)?;

    let val = match &normalized {
        Some(url) => serde_json::Value::String(url.clone()),
        None => serde_json::Value::Null,
    };

    // Snapshot + patch as one blocking segment holding the
    // guard inside the closure: the patch may wait on UAC for
    // an elevated copy, which must neither stall an executor
    // worker nor outlive the lock if this future is dropped.
    let patch_path = path.clone();
    let (patch_result, guard) = match spawn_blocking_holding(
        cfg_guard,
        move || -> Result<Vec<u8>, String> {
            let snapshot =
                etlp_core::read_regular_file(&patch_path).map_err(|e| {
                    format!(
                        "read config snapshot {}: {e}",
                        patch_path.display()
                    )
                })?;
            patch_fields(
                &patch_path,
                &[("dev", "proxy_http", &val), ("dev", "proxy_https", &val)],
            )?;
            Ok(snapshot)
        },
    )
    .await
    {
        Ok(pair) => pair,
        Err(e) => (
            Err(format!("unified proxy patch task failed: {e}")),
            // Closure died with the guard; re-acquire so the
            // error path below stays serialized.
            state.config_lock.clone().lock_owned().await,
        ),
    };
    cfg_guard = guard;
    let pre_write_snapshot = patch_result?;

    let new_config = match load_config_blocking(cfg_dir).await {
        Ok(cfg) => cfg,
        Err(e) => {
            warn!(
                path = %path.display(),
                "config parse failed after unified proxy patch; rolling back: {e}"
            );
            let (rollback, _cfg_guard) = rollback_proxy_patch(
                state,
                cfg_guard,
                &path,
                &pre_write_snapshot,
            )
            .await;
            return Err(match rollback {
                Ok(()) => format!("load config after proxy patch: {e}"),
                Err(rb) => {
                    format!(
                        "load config after proxy patch: {e}; rollback failed: {rb}"
                    )
                }
            });
        }
    };

    // Validate the actually-patched config before reload: a
    // hand edit that landed between the snapshot and the patch
    // is preserved by `patch_fields` and would otherwise be
    // adopted (log/port/token/client side effects) by reload
    // before any failure could roll it back. The rollback
    // preserves that hand edit and restores only the proxy
    // fields (see `rollback_fields_preserving_concurrent_edits`).
    if let Err(e) = validate_enabled_proxy_config(&new_config)
        .and_then(|()| build_server_clients(&new_config).map(|_| ()))
        .and_then(|()| config_listen_port(&new_config).map(|_| ()))
    {
        warn!(
            path = %path.display(),
            "patched config failed validation before reload; rolling back: {e}"
        );
        let (rollback, _cfg_guard) =
            rollback_proxy_patch(state, cfg_guard, &path, &pre_write_snapshot)
                .await;
        return Err(match rollback {
            Ok(()) => e,
            Err(rb) => format!("{e}; rollback failed: {rb}"),
        });
    }

    let (reload_result, guard) = reload_fn(cfg_guard).await;
    cfg_guard = guard;
    if let Err(e) = reload_result {
        warn!(
            path = %path.display(),
            "config reload failed after unified proxy patch; rolling back: {e}"
        );
        // Reload may already have applied side effects (live log
        // settings, port store/switch, client/config swap, Trakt
        // reconcile) from the patched file — including any hand
        // edit it piggybacked. Restoring only the file would
        // leave runtime and disk diverged, so reapply the
        // rolled-back config through the same reload path. A
        // preserved hand edit is reapplied with it; if that
        // edit is itself what reload rejects, the reapply error
        // below surfaces instead of the edit being discarded.
        // (Trakt token cleanup from reconcile is not reversible;
        // it is gated on a Client ID change in the file itself,
        // which the rollback also reverts for the next
        // reconcile.)
        let (rollback, guard) =
            rollback_proxy_patch(state, cfg_guard, &path, &pre_write_snapshot)
                .await;
        cfg_guard = guard;
        if let Err(rb) = rollback {
            return Err(format!(
                "{e}; rollback failed: {rb}; runtime may have adopted the patched config"
            ));
        }
        let (reapply_result, _cfg_guard) = reload_fn(cfg_guard).await;
        return Err(match reapply_result {
            Ok(()) => e,
            Err(reapply) => format!(
                "{e}; restoring previous runtime config failed: {reapply}"
            ),
        });
    }

    let mut cleanup_errors: Vec<String> = Vec::new();
    match trakt_post_save_action(
        None,
        &new_config.trakt.client_id,
        config_existed,
    ) {
        TraktPostSaveAction::ExplicitChange => {}
        TraktPostSaveAction::Reconcile => {
            let token_path =
                data_dir.join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
            let (reconcile_result, guard) =
                reconcile_trakt_token_at_with_baseline(
                    state,
                    cfg_guard,
                    &new_config,
                    &token_path,
                    Some(cfg_dir),
                )
                .await;
            cfg_guard = guard;
            if let Err(e) = reconcile_result {
                warn!("trakt credential reconciliation failed: {e}");
                cleanup_errors.push(e.to_string());
            }
        }
        TraktPostSaveAction::RecordUnknownBaseline => {
            let next = effective_trakt_client_id(&new_config);
            // The marker write may wait on UAC for an elevated
            // copy: blocking pool, guard inside the closure.
            let record_dir = cfg_dir.to_path_buf();
            let record_next = next.clone();
            let (record_result, guard) =
                match spawn_blocking_holding(cfg_guard, move || {
                    record_trakt_unknown_baseline(&record_dir, &record_next)
                })
                .await
                {
                    Ok(pair) => pair,
                    Err(e) => (
                        Err(format!(
                            "record unknown Trakt baseline task failed: {e}"
                        )),
                        state.config_lock.clone().lock_owned().await,
                    ),
                };
            cfg_guard = guard;
            if let Err(e) = record_result {
                warn!("{e}");
                cleanup_errors.push(e);
            }
            let _ = sync_trakt_effective_client_id(state, &next);
            debug!("config was missing; preserving cached Trakt token");
        }
    }
    let _cfg_guard = cfg_guard;

    if cleanup_errors.is_empty() {
        Ok(())
    } else {
        Err(cleanup_errors.join("; "))
    }
}

/// Run blocking work while holding `guard` *inside* the
/// blocking closure, returning the guard with the result.
///
/// A `spawn_blocking` task is detached: dropping the awaiting
/// future (window reload, command cancellation) does not stop
/// it. Holding the lock only in the async caller therefore
/// released it while the detached work — an elevated config
/// copy waiting on UAC, an elevated cache delete — was still
/// running, so a reopened save/clear interleaved with it
/// (double UAC, last-writer-wins on the config file). Moving
/// the owned guard into the closure keeps the lock held until
/// the work actually finishes; returning it lets the caller
/// keep holding it for its post-work steps.
async fn spawn_blocking_holding<G, T>(
    guard: G,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<(T, G), tokio::task::JoinError>
where
    G: Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let result = work();
        (result, guard)
    })
    .await
}

/// A config-serializing guard that can ride into a blocking
/// closure and be re-acquired if that closure panics.
///
/// The config materialize/reconcile helpers below take the
/// caller's guard by value and return it with their result:
/// their sync segments (default-config publish, baseline
/// marker record/clear, credential patch, legacy-token gate)
/// may wait on UAC for an elevated copy, so they run on the
/// blocking pool with the guard *inside* the closure
/// ([`spawn_blocking_holding`]) — holding it only in the async
/// caller would release `config_lock` under the detached write
/// if the command future were dropped. Re-acquisition exists
/// for the panic path only: the closure died with the guard,
/// nothing is detached anymore, and the caller still needs
/// its serialization for the steps that follow.
trait ConfigGuard: Send + 'static {
    fn reacquire(
        state: &GuiState,
    ) -> impl std::future::Future<Output = Self> + Send;
}

impl ConfigGuard for tokio::sync::OwnedMutexGuard<()> {
    async fn reacquire(state: &GuiState) -> Self {
        state.config_lock.clone().lock_owned().await
    }
}

impl ConfigGuard for ConfigLifecycleGuards {
    async fn reacquire(state: &GuiState) -> Self {
        // Original config-then-lifecycle order.
        lock_config_then_lifecycle(state).await
    }
}

/// Test cores hold no lock; the unit guard lets them drive the
/// same guard-threading helpers without a platform config dir.
#[cfg(test)]
impl ConfigGuard for () {
    async fn reacquire(_state: &GuiState) -> Self {}
}

/// [`spawn_blocking_holding`] that always returns the guard:
/// on a panicked task the guard is re-acquired (see
/// [`ConfigGuard`]) so the caller's error path stays
/// serialized.
async fn spawn_blocking_holding_or_reacquire<G, T>(
    state: &GuiState,
    guard: G,
    work: impl FnOnce() -> T + Send + 'static,
) -> (Result<T, tokio::task::JoinError>, G)
where
    G: ConfigGuard,
    T: Send + 'static,
{
    match spawn_blocking_holding(guard, work).await {
        Ok((result, guard)) => (Ok(result), guard),
        Err(e) => (Err(e), G::reacquire(state).await),
    }
}

/// Load the config on the blocking pool so file IO and TOML parsing never stall
/// the async runtime.
async fn load_config_blocking(cfg_dir: &Path) -> Result<Config, String> {
    let dir = cfg_dir.to_path_buf();
    match tokio::task::spawn_blocking(move || load_or_default_config(&dir))
        .await
    {
        Ok(result) => result,
        Err(e) => Err(format!("config load task failed: {e}")),
    }
}

/// Validate the candidate config an `update_config_field` patch
/// would produce — for *every* field, not just the proxy trio.
/// Patching one proxy side while the other stored side is
/// illegal (proxy enabled), switching the proxy on over a stored
/// illegal address, and unrelated patches (which adopt the whole
/// persisted config into the running server) must all be
/// rejected before the patch lands, not after it is on disk and
/// the reload fails. Fixing both sides (unified save), switching
/// off, or clearing still validates. A non-bool `proxy_enabled`
/// value is left to the patch layer's full-Config type
/// validation, which also rejects pre-write. The patch layer
/// re-validates the actual patched document, closing the
/// hand-edit race between the caller's pre-load and the patch
/// snapshot. `value` is the already-normalized patch value.
fn validate_config_field_candidate(
    pre_config: &Config,
    section: &str,
    key: &str,
    value: &serde_json::Value,
) -> Result<(), String> {
    let proxy_enabled_type_invalid = section == "dev"
        && key == "proxy_enabled"
        && !matches!(
            *value,
            serde_json::Value::Bool(_) | serde_json::Value::Null
        );
    if !proxy_enabled_type_invalid {
        let mut candidate = pre_config.clone();
        if section == "dev" {
            match key {
                "proxy_http" => {
                    candidate.dev.proxy_http =
                        value.as_str().map(str::to_owned);
                }
                "proxy_https" => {
                    candidate.dev.proxy_https =
                        value.as_str().map(str::to_owned);
                }
                "proxy_enabled" => match value {
                    serde_json::Value::Bool(enabled) => {
                        candidate.dev.proxy_enabled = *enabled;
                    }
                    // Null removes the key: the default is disabled.
                    serde_json::Value::Null => {
                        candidate.dev.proxy_enabled = false;
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        validate_enabled_proxy_config(&candidate)?;
    }

    Ok(())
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
    mut value: serde_json::Value,
) -> Result<(), String> {
    // Owned: the patch below moves this guard into its
    // blocking closure and gets it back, so dropping this
    // future while the patch waits on UAC cannot release the
    // lock under the detached patch (see
    // `spawn_blocking_holding`).
    let mut cfg_guard = state.config_lock.clone().lock_owned().await;
    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    // The app reads and writes the same single `config.toml`, so the path we
    // patch always matches the one that was loaded.
    let path = etlp_config::existing_config_path(&cfg_dir)
        .unwrap_or_else(|| cfg_dir.join("config.toml"));

    let config_existed = path.exists();
    // One pre-patch load covers both validation and the previous-value reads
    // (`listen_port`, `trakt.client_id`) instead of re-reading the file for
    // each. If the file does not exist yet, write the default template so
    // toml_edit has a valid document to patch into. Going through the
    // state-aware helper records the unknown-baseline sentinel before
    // publishing, cancels any active device-auth poll for the new effective
    // Client ID, and reconciles cached credentials even if a later validation
    // returns early.
    let pre_config = if !config_existed {
        // Materializing may wait on UAC: the guard rides into
        // the helper's blocking segment and comes back.
        let (load_result, guard) =
            load_or_create_config_with_state(&state, cfg_guard, &cfg_dir).await;
        cfg_guard = guard;
        let (config, cleanup) = load_result?;
        if let Some(e) = cleanup {
            return Err(e.to_string());
        }
        config
    } else {
        // Refuse to patch a config file that cannot be parsed: a typo
        // elsewhere in the file must be reported to the user rather than
        // silently rewritten.
        load_config_blocking(&cfg_dir).await?
    };

    // Proxy fields get the same backend validation as the
    // unified proxy save: a direct patch must not persist an
    // illegal address (clients would silently go direct).
    if section == "dev" && (key == "proxy_http" || key == "proxy_https") {
        value = match &value {
            serde_json::Value::Null => serde_json::Value::Null,
            serde_json::Value::String(raw) => {
                match normalize_proxy_input(Some(raw))? {
                    Some(url) => serde_json::Value::String(url),
                    None => serde_json::Value::Null,
                }
            }
            _ => return Err("invalid proxy URL format".to_owned()),
        };
    }
    // Reject before the patch lands if the resulting config
    // would carry an illegal enabled proxy (see
    // `validate_config_field_candidate`).
    validate_config_field_candidate(&pre_config, &section, &key, &value)?;

    let is_port_field = is_listen_port_field(&section, &key);
    let next_listen_port = if is_port_field {
        Some(requested_listen_port(&value)?)
    } else {
        None
    };

    let previous_listen_port = if is_port_field {
        Some(config_listen_port(&pre_config)?)
    } else {
        None
    };

    // A live port change is applied atomically: bind the new port first, only
    // then stop the old server, swap to the pre-bound listener, and persist the
    // config only after the new server is serving. A failed bind leaves the old
    // server running; a failure after the old listener stopped restores the
    // previous server, and the old port stays on disk.
    if let (Some(previous), Some(next)) =
        (previous_listen_port, next_listen_port)
        && listen_port_changed(previous, next)
    {
        let lifecycle_guard = state.lifecycle_lock.clone().lock_owned().await;
        if state.running.load(Ordering::Acquire)
            && state.port.load(Ordering::Acquire) == previous
        {
            return apply_running_port_change_locked(
                &state,
                &path,
                &value,
                previous,
                next,
                pre_config,
                (cfg_guard, lifecycle_guard),
            )
            .await;
        }
        drop(lifecycle_guard);
    }

    // Capture the outgoing Trakt custom/effective Client ID before
    // patching so an explicit edit/clear can cancel the active poll,
    // gate a surviving legacy token under the outgoing ID, and drop
    // the old token.
    let (previous_custom_trakt_client_id, previous_effective_trakt_client_id) =
        if section == "trakt" && key == "client_id" {
            (
                Some(pre_config.trakt.client_id.trim().to_owned()),
                effective_trakt_client_id(&pre_config),
            )
        } else {
            (None, String::new())
        };
    // Gate before the patch lands, not just before deletion: a
    // settlement snapshotting the new config in between must
    // already find the unbound token gated to the outgoing ID.
    // Fail closed: if the gate cannot be recorded and the token
    // (whose deletion an explicit change already intends) cannot
    // be deleted either, the new Client ID is not written at
    // all, so the surviving token can never replay under it.
    // `Null` removes the key (custom ID becomes empty), so it is
    // an explicit change too; non-string scalars are rejected by
    // config validation in `patch_field` before anything lands.
    if let Some(previous_custom) = &previous_custom_trakt_client_id
        && trakt_client_id_patch_next_custom(&value)
            .is_some_and(|next| trakt_client_id_changed(previous_custom, next))
    {
        let token_path = platform::data_dir()
            .map(|dir| dir.join(etlp_sync::TraktApi::TOKEN_FILE_NAME));
        let (gate_result, guard) =
            ensure_legacy_token_gated_before_client_id_change(
                &state,
                cfg_guard,
                &previous_effective_trakt_client_id,
                token_path.as_deref(),
                LegacyTokenGateFailure::DeleteToken,
            )
            .await;
        cfg_guard = guard;
        gate_result.map_err(|e| e.to_string())?;
    }

    let patch_path = path.clone();
    let patch_section = section.clone();
    let patch_key = key.clone();
    let patch_value = value.clone();
    let (patch_result, mut cfg_guard) =
        match spawn_blocking_holding(cfg_guard, move || {
            patch_fields_prevalidated(
                &patch_path,
                &[(&patch_section, &patch_key, &patch_value)],
            )
        })
        .await
        {
            Ok(pair) => pair,
            Err(e) => (
                Err(format!("config patch task failed: {e}")),
                // Closure died with the task; re-acquire so the
                // error path below stays serialized.
                state.config_lock.clone().lock_owned().await,
            ),
        };
    match patch_result {
        Ok(()) => {
            debug!(
                path = %path.display(),
                section = %section,
                key = %key,
                "config field saved"
            );
            // Re-read the persisted config once after the successful patch and
            // reuse it for every live-apply / post-save path below.
            let post_config = load_config_blocking(&cfg_dir).await;
            // The patch layer validated the document it wrote, so
            // an illegal enabled proxy here means a hand edit
            // landed after the patch: reject before any live
            // apply, Trakt reconciliation, reload, or in-memory
            // adoption of `post_config` (the memory path below
            // would otherwise adopt it into sync/mpv proxy
            // consumers that silently connect directly). The
            // persisted patch itself stays; fixing the proxy and
            // saving again retries adoption.
            if let Ok(new_config) = &post_config {
                validate_enabled_proxy_config(new_config)?;
            }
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
            // from a shared handle, so push both fields down from the config
            // already reloaded above.
            if section == "dev"
                && (key == "log_max_size_mb" || key == "log_max_files")
                && let Ok(config) = &post_config
            {
                apply_log_rotation(&state, config);
            }
            if ((section == "dev" && key == "mix_log")
                || (section == "bangumi" && key == "username")
                || (section == "trakt" && key == "user_name"))
                && let Ok(new_config) = &post_config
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
            // The reloaded config above is authoritative for every
            // post-save step (Trakt reconciliation, live reload
            // decisions, app-state refresh), so the file is parsed
            // only once per side of the write. It also covers an
            // external hand edit (e.g. changing `trakt.client_id`)
            // followed by saving an unrelated UI field.
            let mut cleanup_errors: Vec<String> = Vec::new();
            // Set when an ungated legacy token survives a known
            // Client ID change: the persisted config must not be
            // adopted into the running server (reload or in-memory
            // sync) until a retry gates or removes the token.
            let mut blocks_adoption = false;
            match &post_config {
                Ok(new_config) => {
                    match trakt_post_save_action(
                        previous_custom_trakt_client_id.as_deref(),
                        &new_config.trakt.client_id,
                        config_existed,
                    ) {
                        TraktPostSaveAction::ExplicitChange => {
                            // Explicitly editing/clearing client_id always stops
                            // the old poll, whether or not a token binding exists,
                            // and drops the token minted under the old app.
                            let token_path = platform::data_dir().map(|dir| {
                                dir.join(etlp_sync::TraktApi::TOKEN_FILE_NAME)
                            });
                            let (outcome, guard) =
                                apply_explicit_trakt_client_id_change(
                                    &state,
                                    cfg_guard,
                                    &cfg_dir,
                                    &path,
                                    &previous_effective_trakt_client_id,
                                    new_config,
                                    token_path.as_deref(),
                                )
                                .await;
                            cfg_guard = guard;
                            blocks_adoption = outcome.blocks_adoption;
                            cleanup_errors.extend(outcome.errors);
                        }
                        TraktPostSaveAction::Reconcile => {
                            let (reconcile_result, guard) =
                                reconcile_trakt_client_id(
                                    &state, cfg_guard, new_config,
                                )
                                .await;
                            cfg_guard = guard;
                            if let Err(e) = reconcile_result {
                                warn!(
                                    "trakt credential reconciliation failed: {e}"
                                );
                                blocks_adoption = e.blocks_adoption;
                                cleanup_errors.push(e.to_string());
                            }
                        }
                        TraktPostSaveAction::RecordUnknownBaseline => {
                            // The default config was just materialized: remember
                            // its effective ID so unrelated saves/restarts keep
                            // preserving the pre-existing token until the ID
                            // actually changes.
                            let next = effective_trakt_client_id(new_config);
                            // Marker write may wait on UAC
                            // (elevated copy): guard-holding
                            // blocking segment.
                            let record_dir = cfg_dir.clone();
                            let record_next = next.clone();
                            let (record_result, guard) =
                                match spawn_blocking_holding(
                                    cfg_guard,
                                    move || {
                                        record_trakt_unknown_baseline(
                                            &record_dir,
                                            &record_next,
                                        )
                                    },
                                )
                                .await
                                {
                                    Ok(pair) => pair,
                                    Err(e) => (
                                        Err(format!(
                                            "record unknown Trakt baseline task failed: {e}"
                                        )),
                                        state
                                            .config_lock
                                            .clone()
                                            .lock_owned()
                                            .await,
                                    ),
                                };
                            cfg_guard = guard;
                            if let Err(e) = record_result {
                                warn!("{e}");
                                cleanup_errors.push(e);
                            }
                            let _ =
                                sync_trakt_effective_client_id(&state, &next);
                            debug!(
                                "config was missing; preserving cached Trakt token"
                            );
                        }
                    }
                }
                Err(e) => {
                    warn!("load config after patch failed: {e}");
                    cleanup_errors
                        .push(format!("load config after patch: {e}"));
                }
            }
            if blocks_adoption {
                // Keep the running server on the previous config:
                // adopting the new Client ID now would replay the
                // ungated legacy token. The tracker was not
                // advanced, so the next save/reload retries the
                // gate. The unrelated field patch itself is already
                // persisted and applies once adoption succeeds.
                return Err(cleanup_errors.join("; "));
            }
            let should_reload = if let Some(previous) = previous_listen_port {
                let next = match &post_config {
                    Ok(cfg) => config_listen_port(cfg)?,
                    Err(e) => return Err(e.clone()),
                };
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
                let (reload_result, guard) =
                    reload_config_locked(&state, cfg_guard).await;
                cfg_guard = guard;
                reload_result?;
            } else {
                // Keep the running server's in-memory config in sync for fields
                // that don't require rebuilding HTTP/download clients.
                let app_state = state
                    .app_state
                    .lock()
                    .ok()
                    .and_then(|guard| guard.as_ref().cloned());
                if let Some(app_state) = app_state {
                    let new_config = match &post_config {
                        Ok(cfg) => cfg.clone(),
                        Err(_) => match Config::load_file(&path) {
                            Ok(cfg) => {
                                // Same adoption guard as the
                                // `post_config` check above, for
                                // the fallback re-read.
                                validate_enabled_proxy_config(&cfg)?;
                                cfg
                            }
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
                        },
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
            let _cfg_guard = cfg_guard;
            if cleanup_errors.is_empty() {
                Ok(())
            } else {
                Err(cleanup_errors.join("; "))
            }
        }
        Err(e) => {
            let _cfg_guard = cfg_guard;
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
    // (with optional group prefix) and its parsed key for comparison. Existing
    // lines that fail to parse are preserved verbatim (key `None`) so an
    // import can never silently drop hand-edited or legacy entries.
    let mut slots: Vec<(String, Option<SubjectMapping>)> = existing
        .iter()
        .map(|raw| {
            let stripped = strip_group_prefix(raw);
            (raw.clone(), parse_mapping(stripped).ok())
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
            m.as_ref().is_some_and(|m| {
                m.provider == imp.provider
                    && m.provider_id == imp.provider_id
                    && m.is_movie == imp.is_movie
                    && m.season == imp.season
                    && m.ep_range == imp.ep_range
            })
        });
        match pos {
            Some(idx) => {
                if prefer_imported {
                    slots[idx] = (raw_import.clone(), Some(imp));
                    replaced += 1;
                }
                // else: local wins; do nothing
            }
            None => {
                slots.push((raw_import.clone(), Some(imp)));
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
    // Blocking save dialog + file write: off the executor.
    tokio::task::spawn_blocking(move || export_bangumi_map_blocking(app))
        .await
        .map_err(|e| format!("export bangumi map task failed: {e}"))?
}

fn export_bangumi_map_blocking(app: tauri::AppHandle) -> Result<bool, String> {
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

    etlp_core::write_regular_file(&path, json.as_bytes())
        .map_err(|e| format!("write error: {e}"))?;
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
    // Blocking pick dialog + file read: off the executor.
    tokio::task::spawn_blocking(move || {
        import_bangumi_map_blocking(app, prefer_imported)
    })
    .await
    .map_err(|e| format!("import bangumi map task failed: {e}"))?
}

fn import_bangumi_map_blocking(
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
    let content =
        etlp_core::read_regular_file_to_string(std::path::Path::new(&path_str))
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
///
/// Async + blocking pool: reading and PNG-validating up to
/// [`MAX_CUSTOM_ICON_BYTES`] must not run on the main thread
/// (sync command) or an executor worker.
#[tauri::command]
pub async fn get_custom_app_icon() -> Result<Option<CustomIconInfo>, String> {
    tokio::task::spawn_blocking(get_custom_app_icon_blocking)
        .await
        .map_err(|e| format!("custom app icon task failed: {e}"))?
}

fn get_custom_app_icon_blocking() -> Result<Option<CustomIconInfo>, String> {
    let path = custom_icon_path()?;
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = etlp_core::read_regular_file(&path)
        .map_err(|e| format!("ICON_READ:{e}"))?;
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
    // Blocking pick dialog, PNG validation, and the possibly
    // elevated (UAC) icon write: off the executor.
    tokio::task::spawn_blocking(move || pick_custom_app_icon_blocking(app))
        .await
        .map_err(|e| format!("pick custom app icon task failed: {e}"))?
}

fn pick_custom_app_icon_blocking(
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
    let bytes = etlp_core::read_regular_file(&src_path)
        .map_err(|e| format!("ICON_READ:{e}"))?;
    validate_custom_icon(&bytes)?;
    let dest = custom_icon_path()?;
    crate::elevated_fs::write_file(&dest, &bytes)
        .map_err(|e| format!("ICON_WRITE:{e}"))?;
    Ok(Some(custom_icon_info_from_bytes(&bytes)))
}

/// Remove the custom brand icon. The tray/menu-bar icon is always fixed.
///
/// Async + blocking pool: the remove may wait on UAC, which a
/// sync command would do on the main thread.
#[tauri::command]
pub async fn reset_custom_app_icon() -> Result<(), String> {
    tokio::task::spawn_blocking(|| {
        let path = custom_icon_path()?;
        crate::elevated_fs::remove_file_if_exists(&path)
            .map_err(|e| format!("ICON_REMOVE:{e}"))?;
        Ok(())
    })
    .await
    .map_err(|e| format!("reset custom app icon task failed: {e}"))?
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
    // Owned: the reload's Trakt reconcile may wait on UAC, so
    // the guard rides into its blocking segments.
    let cfg_guard = state.config_lock.clone().lock_owned().await;
    reload_config_locked(&state, cfg_guard).await.0
}

/// Load the on-disk config for a reload, presence-check first.
///
/// Local deviation (non-regular-file closure): resolving through
/// `existing_config_path` conflates `Missing` with `Invalid`
/// (directory, symlink loop, FIFO) and the fallback bare
/// `load_file` then opened whatever occupied the path — a FIFO
/// blocked forever under `config_lock`, deadlocking every config
/// operation. `Missing` and `Invalid` now error without any read;
/// only a present regular file is loaded (and `load_file` itself
/// re-checks the opened handle, so a swap to a FIFO after the
/// presence check still cannot block).
fn load_config_for_reload(cfg_dir: &std::path::Path) -> Result<Config, String> {
    match etlp_config::config_presence(cfg_dir) {
        etlp_config::ConfigPresence::Present(path) => Config::load_file(&path)
            .map_err(|e| format!("reload config {}: {e}", path.display())),
        etlp_config::ConfigPresence::Missing => Err(format!(
            "reload config {}: no config file found",
            cfg_dir.join("config.toml").display()
        )),
        etlp_config::ConfigPresence::Invalid { path, source } => {
            Err(format!("reload config {}: {source}", path.display()))
        }
    }
}

async fn reload_config_locked<G: ConfigGuard>(
    state: &GuiState,
    guard: G,
) -> (Result<(), String>, G) {
    let working_dir = match platform::config_dir() {
        Some(dir) => dir,
        None => return (Err(err_no_config_dir()), guard),
    };
    reload_config_in_dir_locked(state, guard, &working_dir).await
}

/// Reload with the caller's config guard threaded through:
/// the Trakt reconcile below may wait on UAC (baseline marker
/// record/clear, legacy-token gate), so those segments run on
/// the blocking pool with the guard inside the closure and
/// return it here. Lock order is unchanged — `lifecycle_lock`
/// is still taken after (and while holding) the config guard.
async fn reload_config_in_dir_locked<G: ConfigGuard>(
    state: &GuiState,
    mut guard: G,
    working_dir: &Path,
) -> (Result<(), String>, G) {
    // Presence-checked load (local deviation): a missing/invalid
    // config errors without any read, and a FIFO at the config path
    // cannot block the reload under the config lock.
    let new_config = match load_config_for_reload(working_dir) {
        Ok(cfg) => cfg,
        Err(e) => {
            warn!(
                "config reload failed; keeping existing in-memory config: {e}"
            );
            return (Err(e), guard);
        }
    };
    let new_port = match config_listen_port(&new_config) {
        Ok(port) => port,
        Err(e) => return (Err(e), guard),
    };
    // Validate before any reload side effect (Trakt reconcile,
    // live log settings, port store/switch): an illegal enabled
    // proxy keeps the previous in-memory config untouched.
    if let Err(e) = validate_enabled_proxy_config(&new_config) {
        return (Err(e), guard);
    }

    // External config edits can change the effective Trakt Client ID; a token
    // minted under the old application must not be reused for the new one.
    // A cleanup failure that leaves an ungated legacy token
    // replayable under the new ID blocks the reload (the running
    // server keeps the previous config and the tracker is not
    // advanced, so a later reload retries the gate); other
    // cleanup failures are logged without blocking the reload.
    let (reconcile_result, returned_guard) =
        reconcile_trakt_client_id(state, guard, &new_config).await;
    guard = returned_guard;
    if let Err(e) = reconcile_result {
        if e.blocks_adoption {
            return (
                Err(format!(
                    "trakt credential reconciliation failed during reload: {e}; \
                     keeping existing in-memory config"
                )),
                guard,
            );
        }
        warn!("trakt credential reconciliation failed during reload: {e}");
    }

    // Apply log level before writing the new config so the level change is
    // visible in the logs that follow.
    if let Err(e) = apply_live_log_settings(state, &new_config) {
        return (Err(e), guard);
    }

    if state.running.load(Ordering::Acquire)
        && state.port.load(Ordering::Acquire) != new_port
    {
        let _guard = state.lifecycle_lock.lock().await;
        if state.running.load(Ordering::Acquire)
            && state.port.load(Ordering::Acquire) != new_port
        {
            // Bind the new port before stopping the old server; a bind failure
            // leaves the running server untouched on its previous port.
            let result =
                switch_running_server_port_locked(state, new_config, new_port)
                    .await;
            return (result, guard);
        }
        // Recheck failed (stopped, or port already matches):
        // fall through to the plain apply below instead of
        // returning half-applied (log/Trakt done, config and
        // clients not). Start/restart cannot interleave here
        // — they take config_lock before lifecycle_lock.
    }
    state.port.store(new_port, Ordering::Release);

    // Rebuild the upstream and download clients from the new proxy/cert config
    // so toggling the proxy switch applies without restarting the server.
    let app_state = match state.app_state.lock() {
        Ok(slot) => slot.clone(),
        Err(e) => return (Err(format!("lock app_state: {e}")), guard),
    };
    if let Some(app_state) = app_state {
        let clients = match build_server_clients(&new_config) {
            Ok(clients) => clients,
            Err(e) => return (Err(e), guard),
        };
        if let Err(e) =
            apply_config_to_app_state(&app_state, new_config, clients).await
        {
            return (Err(e), guard);
        }
    }

    (Ok(()), guard)
}

/// Move a running server to `new_port` while keeping its existing `AppState`
/// (and therefore its active player sessions) intact.
///
/// Caller holds `lifecycle_lock`. The new listener is bound before the old
/// server is stopped, so a failed bind leaves the old server running; a
/// failure after the swap begins restores the previous server and port.
async fn switch_running_server_port_locked(
    state: &GuiState,
    new_config: Config,
    new_port: u16,
) -> Result<(), String> {
    let clients = build_server_clients(&new_config)?;
    let addr = SocketAddr::from(([127, 0, 0, 1], new_port));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| format!("bind {addr}: {e}"))?;
    let app_state = state
        .app_state
        .lock()
        .map_err(|e| format!("lock app_state: {e}"))?
        .clone()
        .ok_or_else(|| "server state unavailable".to_owned())?;
    let previous_port = state.port.load(Ordering::Acquire);
    let old_config = app_state
        .config
        .read()
        .map_err(|e| format!("lock config: {e}"))?
        .clone();

    stop_server_locked(state).await?;
    if let Err(e) =
        apply_config_to_app_state(&app_state, new_config, clients).await
    {
        return Err(recover_failed_port_switch(
            state,
            &app_state,
            old_config,
            previous_port,
            format!("apply config: {e}"),
        )
        .await);
    }
    if let Err(e) = install_and_spawn_server(
        state,
        Arc::clone(&app_state),
        new_port,
        listener,
    ) {
        return Err(recover_failed_port_switch(
            state,
            &app_state,
            old_config,
            previous_port,
            format!("start server on port {new_port}: {e}"),
        )
        .await);
    }
    Ok(())
}

/// Stop, wait briefly, then restart the server to pick up config changes.
#[tauri::command]
pub async fn restart_server(
    app: tauri::AppHandle,
    state: State<'_, GuiState>,
) -> Result<u16, String> {
    let guards = lock_config_then_lifecycle(&state).await;
    if state.running.load(Ordering::Acquire) {
        stop_server_locked(&state).await?;
        tokio::time::sleep(tokio::time::Duration::from_millis(300)).await;
    }
    let (port, _guards) = start_server_locked(&state, Some(guards)).await?;
    crate::write_server_state(&app, true);
    Ok(port)
}

/// Open the configuration directory in the system file manager.
#[tauri::command]
pub async fn open_config_folder(app: tauri::AppHandle) -> Result<(), String> {
    // Directory creation + shell launch are sync IO: off the
    // executor.
    tokio::task::spawn_blocking(move || {
        use tauri_plugin_opener::OpenerExt as _;
        let dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
        std::fs::create_dir_all(&dir).map_err(err_create_config_dir)?;
        app.opener()
            .open_path(dir.to_string_lossy(), None::<&str>)
            .map_err(|e| format!("open folder: {e}"))
    })
    .await
    .map_err(|e| format!("open config folder task failed: {e}"))?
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
    // Owned: seeding may wait on UAC, so the guard rides into
    // the materialize blocking segment and comes back.
    let mut cfg_guard = state.config_lock.clone().lock_owned().await;
    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    let path = config_file_path()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(err_create_config_dir)?;
    }
    if !path.exists() {
        let (load_result, guard) =
            load_or_create_config_with_state(&state, cfg_guard, &cfg_dir).await;
        cfg_guard = guard;
        let (_config, cleanup) = load_result?;
        if let Some(e) = cleanup {
            // Opening the config is a repair path: never block the editor on
            // a non-fatal credential cleanup failure.
            warn!(
                "trakt credential cleanup failed (opening config anyway): {e}"
            );
        }
    }
    let _cfg_guard = cfg_guard;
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

/// Refresh-result sentinel: existing credentials are already valid.
pub const AUTH_VALID: &str = "AUTH_VALID";

/// Refresh-result sentinel: an authorization page was opened for the user to
/// complete the flow in a browser.
pub const AUTH_OPENED: &str = "AUTH_OPENED";

/// Build a [`TraktApi`] from the saved config, pointing at the data-dir token.
///
/// Returns `Ok(None)` when no effective `Client ID` is available (neither a
/// user-configured one nor the compile-time built-in one).
fn build_trakt_api() -> Result<Option<etlp_sync::TraktApi>, String> {
    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    let config = load_config_for_network_client(&cfg_dir)?;
    let Some(client_id) = config.trakt.effective_client_id() else {
        return Ok(None);
    };
    let token_dir = platform::data_dir().ok_or_else(err_no_data_dir)?;
    let _ = std::fs::create_dir_all(&token_dir);
    let token_path = token_dir.join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
    let api = etlp_sync::TraktApi::new(
        client_id,
        config.trakt.effective_client_secret(),
        &config.trakt.user_name,
        &token_path,
        etlp_sync::TraktApi::DEFAULT_BASE_URL,
        sync_proxy(&config)?,
    )
    .map_err(|e| format!("init trakt client: {e}"))?
    // Provenance decides legacy-token usability: an unbound
    // pre-binding token works only under the user's custom app,
    // never the built-in ID.
    .with_custom_client_id(config.trakt.using_custom_client_id())
    .with_redirect_uri(config.trakt.redirect_uri.clone());
    Ok(Some(api))
}

/// [`build_trakt_api`] after reconciling the persisted config's
/// effective Client ID, for probe commands that load/refresh the
/// cached token directly from disk. Without this, a hand-edited
/// Client ID followed by a status refresh would replay an
/// ungated legacy token under the new ID even though server
/// adoption was blocked; a blocking reconciliation failure
/// therefore refuses the probe. Local file operations only —
/// reconciliation issues no Trakt requests.
async fn build_trakt_api_reconciled(
    state: &GuiState,
) -> Result<Option<etlp_sync::TraktApi>, String> {
    // Owned: reconcile's marker/gate writes may wait on UAC,
    // so the guard rides into its blocking segments.
    let cfg_guard = state.config_lock.clone().lock_owned().await;
    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    let config = load_config_for_network_client(&cfg_dir)?;
    let (reconcile_result, _cfg_guard) =
        reconcile_trakt_client_id(state, cfg_guard, &config).await;
    if let Err(e) = reconcile_result {
        if e.blocks_adoption {
            return Err(e.to_string());
        }
        warn!("trakt credential reconciliation failed before probe: {e}");
    }
    build_trakt_api()
}

/// Build a [`BangumiApi`] from the saved config.
///
/// Returns `Ok(None)` when Bangumi is not configured (empty `access_token`).
fn build_bangumi_api() -> Result<Option<etlp_sync::BangumiApi>, String> {
    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    let config = load_config_for_network_client(&cfg_dir)?;
    build_bangumi_api_with_credentials(
        &config,
        &config.bangumi.username,
        &config.bangumi.access_token,
    )
}

/// Build a [`BangumiApi`] for explicit form credentials using the proxy/network
/// settings from `config`.
fn build_bangumi_api_with_credentials(
    config: &Config,
    username: &str,
    access_token: &str,
) -> Result<Option<etlp_sync::BangumiApi>, String> {
    let token = access_token.trim();
    if token.is_empty() {
        return Ok(None);
    }
    let api = etlp_sync::BangumiApi::new(
        username.trim(),
        token,
        config.bangumi.private,
        etlp_sync::BangumiApi::DEFAULT_BASE_URL,
        etlp_sync::new_bgm_read_cache(),
        sync_proxy(config)?,
    )
    .map_err(|e| format!("init bangumi client: {e}"))?;
    Ok(Some(api))
}

// ── Trakt device-code authorization (GUI) ─────────────────────────────────────

/// Tauri event carrying the outcome of the background device-code poll.
pub const TRAKT_DEVICE_AUTH_STATUS_EVENT: &str = "trakt-device-auth-status";

/// Descriptor returned by [`start_trakt_device_auth`].
#[derive(Debug, Clone, serde::Serialize)]
pub struct TraktDeviceAuthStart {
    /// Device-auth generation this flow belongs to; terminal
    /// events carry the same epoch so the UI can tell a stale
    /// flow's late event from the live flow's.
    pub epoch: u64,
    pub user_code: String,
    pub verification_url: String,
    pub activation_url: String,
    pub expires_in: u64,
    pub interval: u64,
}

/// Payload emitted on [`TRAKT_DEVICE_AUTH_STATUS_EVENT`].
#[derive(Debug, Clone, serde::Serialize)]
pub struct TraktDeviceAuthStatusEvent {
    /// Device-auth generation that produced this event.
    pub epoch: u64,
    pub status: String,
    pub username: Option<String>,
    pub error: Option<String>,
    pub invalid_client: bool,
}

/// Active Trakt device-code authorization details cached until completion,
/// cancellation, superseding, or expiration.
#[derive(Debug, Clone, serde::Serialize)]
pub struct TraktPendingAuth {
    /// Device-auth generation this pending flow belongs to.
    pub epoch: u64,
    pub user_code: String,
    pub verification_url: String,
    pub activation_url: String,
    pub expires_at_ms: u64,
}

/// Aggregate Trakt connection state rendered by Settings.
#[derive(Debug, Clone, serde::Serialize)]
pub struct TraktAccountStatus {
    pub has_builtin_client_id: bool,
    pub using_custom_client_id: bool,
    pub has_effective_client_id: bool,
    pub authorized: bool,
    pub username: Option<String>,
    pub pending_auth: Option<TraktPendingAuth>,
}

fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u128::from(u64::MAX)) as u64
}

fn set_trakt_pending_auth(
    state: &GuiState,
    epoch: u64,
    pending: TraktPendingAuth,
) {
    let mut slot = state
        .trakt_pending_auth
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *slot = Some((epoch, pending));
}

fn clear_trakt_pending_auth_if_epoch(state: &GuiState, epoch: u64) -> bool {
    let mut slot = state
        .trakt_pending_auth
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot
        .as_ref()
        .is_some_and(|(stored_epoch, _)| *stored_epoch == epoch)
    {
        *slot = None;
        true
    } else {
        false
    }
}

fn clear_trakt_pending_auth(state: &GuiState) {
    let mut slot = state
        .trakt_pending_auth
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *slot = None;
}

fn active_trakt_pending_auth_at(
    state: &GuiState,
    now_ms: u64,
) -> Option<TraktPendingAuth> {
    let mut slot = state
        .trakt_pending_auth
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match slot.as_ref() {
        Some((_, info)) if now_ms < info.expires_at_ms => Some(info.clone()),
        Some(_) => {
            *slot = None;
            None
        }
        None => None,
    }
}

/// Whether `message` reports a Trakt `invalid_client` rejection (custom
/// `Client ID` no longer accepted).
fn trakt_error_is_invalid_client(message: &str) -> bool {
    message.to_ascii_lowercase().contains("invalid_client")
}

/// Terminal-status string for a failed device-code poll.
fn trakt_device_failure_status(error: &etlp_sync::SyncError) -> &'static str {
    match error {
        etlp_sync::SyncError::DeviceFlowTimeout => "expired",
        etlp_sync::SyncError::Api { body, .. } => {
            let lower = body.to_ascii_lowercase();
            if lower.contains("access_denied") || lower.contains("denied") {
                "denied"
            } else if lower.contains("expired") {
                "expired"
            } else {
                "error"
            }
        }
        _ => "error",
    }
}

/// Bump the device-auth generation and signal any in-flight poll to abort.
///
/// Returns the new generation so the caller's poll can tell whether it was
/// superseded before emitting its result.
pub(crate) fn cancel_trakt_device_auth_task(state: &GuiState) -> u64 {
    let mut session = state
        .trakt_auth_session
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cancel_trakt_device_auth_locked(state, &mut session)
}

/// Cancel the session in `session` (generation bump + poll signal +
/// forget its Client ID); the caller holds the session lock.
fn cancel_trakt_device_auth_locked(
    state: &GuiState,
    session: &mut TraktDeviceAuthSession,
) -> u64 {
    let epoch = state
        .trakt_auth_epoch
        .fetch_add(1, Ordering::AcqRel)
        .wrapping_add(1);
    session.client_id = None;
    if let Some(tx) = session.cancel.take() {
        let _ = tx.send(());
    }
    clear_trakt_pending_auth(state);
    epoch
}

/// Cancel the active generation only when it is still `epoch`.
///
/// A failed device-code request has no poll to abort, but it must not leave
/// its `client_id` behind; checking the generation first also avoids
/// cancelling a newer session started concurrently while the request was in
/// flight.
fn cancel_trakt_device_auth_generation(state: &GuiState, epoch: u64) -> bool {
    let mut session = state
        .trakt_auth_session
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if state.trakt_auth_epoch.load(Ordering::Acquire) != epoch {
        return false;
    }
    let _ = cancel_trakt_device_auth_locked(state, &mut session);
    true
}

/// Claim a new device-auth generation under `client_id`, aborting any
/// previous session (Trakt P2-7).
///
/// The Client ID is recorded atomically with the generation claim,
/// before the device-code request: a Client ID change reconciled at
/// any later point — during the code request, while polling, or
/// while saving — cancels this generation instead of letting a
/// token minted under the old ID land. Returns the new generation.
pub(crate) fn begin_trakt_device_auth_task(
    state: &GuiState,
    client_id: &str,
) -> u64 {
    let mut session = state
        .trakt_auth_session
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let epoch = cancel_trakt_device_auth_locked(state, &mut session);
    session.client_id = Some(client_id.trim().to_owned());
    epoch
}

/// Cancel the in-flight device-auth session when it was started
/// under a Client ID different from `next` (Trakt P2-7).
///
/// This is independent of the token file: with no token, or only a
/// legacy unbound token, token reconciliation alone sees nothing to
/// invalidate, yet the old poll would still complete and save a
/// token minted under the previous Client ID. Returns whether a
/// session was cancelled.
pub(crate) fn cancel_trakt_device_auth_if_client_id_changed(
    state: &GuiState,
    next: &str,
) -> bool {
    let mut session = state
        .trakt_auth_session
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let changed = session
        .client_id
        .as_deref()
        .is_some_and(|started| trakt_client_id_changed(started, next));
    if changed {
        debug!(
            "trakt device auth started under a different client_id;              cancelling it"
        );
        let _ = cancel_trakt_device_auth_locked(state, &mut session);
    }
    changed
}

/// Effective trimmed Trakt `Client ID` for the current config (`""` when
/// neither a custom nor a compile-time built-in ID is available).
fn effective_trakt_client_id(config: &Config) -> String {
    config
        .trakt
        .effective_client_id()
        .unwrap_or("")
        .trim()
        .to_owned()
}

/// Trakt credential cleanup failure.
///
/// `blocks_adoption` is the fail-closed half of the legacy-token
/// gate: it is set exactly when an unbound legacy token survives a
/// known Client ID change without a recorded gate, i.e. adopting
/// the new ID (writing it, reloading it into the running server,
/// or starting the server with it) would let the token replay
/// under an app it was not known under. Callers on an adoption
/// path must then keep the previous config/ID; the effective-ID
/// tracker is likewise not advanced, so the next reconcile
/// retries the gate. Other cleanup failures (a bound token that
/// cannot be deleted yet — its binding already keeps it unusable
/// under the new ID — or a marker that cannot be cleared) do not
/// block adoption and are only surfaced/logged.
#[derive(Debug)]
struct TraktCleanupError {
    message: String,
    blocks_adoption: bool,
}

impl TraktCleanupError {
    fn non_blocking(message: String) -> Self {
        Self {
            message,
            blocks_adoption: false,
        }
    }

    fn blocking(message: String) -> Self {
        Self {
            message,
            blocks_adoption: true,
        }
    }
}

impl std::fmt::Display for TraktCleanupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<String> for TraktCleanupError {
    fn from(message: String) -> Self {
        Self::non_blocking(message)
    }
}

/// What to do when recording the legacy-token gate fails before a
/// known Client ID change is written/adopted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LegacyTokenGateFailure {
    /// Token deletion is already intended (explicit edit, switch
    /// to built-in): delete the token as the fallback, and only
    /// fail closed when deletion also fails.
    DeleteToken,
    /// Token preservation is intended (restore/reset, where the
    /// token may revive under the restored ID): fail closed
    /// without deleting, so the credential survives for a retry.
    PreserveToken,
}

/// Ensure a legacy token known under `previous_effective_client_id`
/// cannot replay under a new Client ID, before that new ID is
/// written or adopted.
///
/// Recording the gate is the normal path (the token stays usable
/// only under the previous ID, and revives if it is restored).
/// When the gate cannot be recorded, `policy` decides the
/// fallback; either way an `Err` is always
/// [`TraktCleanupError::blocking`]: the caller must not write or
/// adopt the new ID. A missing token path is blocking too —
/// without it there is no proof the token is gated or gone.
async fn ensure_legacy_token_gated_before_client_id_change<G: ConfigGuard>(
    state: &GuiState,
    guard: G,
    previous_effective_client_id: &str,
    token_path: Option<&Path>,
    policy: LegacyTokenGateFailure,
) -> (Result<(), TraktCleanupError>, G) {
    let Some(token_path) = token_path else {
        return (
            Err(TraktCleanupError::blocking(
                "cannot resolve data directory for trakt token cleanup; \
                 refusing to change Trakt Client ID while a legacy token \
                 may survive ungated"
                    .to_owned(),
            )),
            guard,
        );
    };
    // The gate record is a sync file write: blocking pool,
    // guard inside the closure, like every other credential
    // write in these paths.
    let gate_token_path = token_path.to_path_buf();
    let gate_previous = previous_effective_client_id.to_owned();
    let (gate_result, guard) =
        spawn_blocking_holding_or_reacquire(state, guard, move || {
            etlp_sync::trakt::record_legacy_token_gate(
                &gate_token_path,
                &gate_previous,
            )
        })
        .await;
    let gate_error = match gate_result {
        Ok(Ok(_)) => return (Ok(()), guard),
        Ok(Err(e)) => format!("record legacy trakt token gate: {e}"),
        Err(e) => {
            format!("record legacy trakt token gate task failed: {e}")
        }
    };
    let result = match policy {
        LegacyTokenGateFailure::PreserveToken => {
            Err(TraktCleanupError::blocking(format!(
                "{gate_error}; refusing to write the new Trakt Client \
                 ID while the legacy token survives ungated"
            )))
        }
        LegacyTokenGateFailure::DeleteToken => {
            match delete_trakt_token_file_at(token_path).await {
                Ok(_) => {
                    info!(
                        "trakt token file removed after legacy gate \
                         recording failed"
                    );
                    Ok(())
                }
                Err(delete_error) => Err(TraktCleanupError::blocking(format!(
                    "{gate_error}; remove cached trakt token: \
                         {delete_error}; refusing to change Trakt \
                         Client ID while the legacy token survives \
                         ungated"
                ))),
            }
        }
    };
    (result, guard)
}

/// Whether the Trakt baseline is known: no unknown-baseline
/// marker on disk. A present or unreadable marker means the
/// effective ID was materialized as a guess, so a change away
/// from it must not gate a legacy token to that guess (restoring
/// the minting ID has to revive it for refresh proof).
fn trakt_baseline_is_known(cfg_dir: &Path) -> bool {
    // Regular-file read: this runs under the config lock, so a
    // FIFO at the marker path must error fast (marker present
    // or unreadable => baseline unknown), never block.
    matches!(
        etlp_core::read_regular_file(&trakt_unknown_baseline_path(cfg_dir)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound
    )
}

/// Gate a legacy token before `next_config` is written over the
/// current config (restore/reset), mirroring the reconcile gate
/// condition exactly: known baseline, this process observed the
/// previous effective ID, and it actually changes. Recording the
/// gate *before* the write closes the crash window where the new
/// config is on disk but no gate exists yet — a restart would
/// seed the tracker from the new ID and the token would replay
/// under it. Only an unbound token can replay, so a bound token
/// (whose binding already enforces usability, and which
/// reconciliation deletes on mismatch) never blocks the write;
/// its gate is still recorded best-effort as strip protection.
/// The token is preserved on gate failure: restore/reset do not
/// intend its deletion, and it may be the restored ID's token.
async fn ensure_trakt_gate_before_config_write<G: ConfigGuard>(
    state: &GuiState,
    guard: G,
    cfg_dir: &Path,
    token_path: Option<&Path>,
    next_config: &Config,
) -> (Result<(), TraktCleanupError>, G) {
    let next = effective_trakt_client_id(next_config);
    let previous_known = state
        .trakt_effective_client_id
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let Some(previous) = previous_known else {
        return (Ok(()), guard);
    };
    if !trakt_client_id_changed(&previous, &next)
        || !trakt_baseline_is_known(cfg_dir)
    {
        return (Ok(()), guard);
    }
    let Some(token_path) = token_path else {
        return (
            Err(TraktCleanupError::blocking(
                "cannot resolve data directory for trakt token cleanup; \
                 refusing to write the new Trakt Client ID while a \
                 legacy token may survive ungated"
                    .to_owned(),
            )),
            guard,
        );
    };
    if !token_path.is_file() {
        return (Ok(()), guard);
    }
    if etlp_sync::trakt::token_client_id_at(token_path).is_some() {
        // Best-effort strip protection, still a sync write:
        // blocking pool with the guard inside the closure.
        let gate_token_path = token_path.to_path_buf();
        let gate_previous = previous.clone();
        let (_gate_result, guard) =
            spawn_blocking_holding_or_reacquire(state, guard, move || {
                etlp_sync::trakt::record_legacy_token_gate(
                    &gate_token_path,
                    &gate_previous,
                )
            })
            .await;
        return (Ok(()), guard);
    }
    ensure_legacy_token_gated_before_client_id_change(
        state,
        guard,
        &previous,
        Some(token_path),
        LegacyTokenGateFailure::PreserveToken,
    )
    .await
}

/// Run a config write (restore/reset) only after the legacy-token
/// gate for the ID it carries is recorded; see
/// [`ensure_trakt_gate_before_config_write`]. On gate failure the
/// write never runs and the current config stays in place.
///
/// The config about to land is also validated here — before the
/// gate's own side effects and before the write — so a backup (or
/// template) carrying an illegal enabled proxy is rejected with
/// the current config untouched, instead of landing on disk and
/// only failing the subsequent reload. Both restore and reset
/// funnel through this helper with the exact config they publish.
async fn write_config_after_trakt_gate<G, F, Fut>(
    state: &GuiState,
    cfg_dir: &Path,
    token_path: Option<&Path>,
    next_config: &Config,
    guard: G,
    write: F,
) -> Result<G, String>
where
    G: ConfigGuard,
    F: FnOnce(G) -> Fut,
    Fut: std::future::Future<Output = Result<G, String>>,
{
    validate_enabled_proxy_config(next_config)?;
    let (gate_result, guard) = ensure_trakt_gate_before_config_write(
        state,
        guard,
        cfg_dir,
        token_path,
        next_config,
    )
    .await;
    gate_result.map_err(|e| e.to_string())?;
    // The guard is threaded through the write so a detached
    // blocking write (restore/reset, possibly waiting on
    // UAC) holds config_lock inside its closure; see
    // `spawn_blocking_holding`.
    write(guard).await
}

/// The custom Client ID a `trakt.client_id` patch would land:
/// a string verbatim, `Null` as empty (key removal). Any other
/// JSON type fails full-Config validation in `patch_field`
/// before anything is written, so it needs no gate.
fn trakt_client_id_patch_next_custom(
    value: &serde_json::Value,
) -> Option<&str> {
    match value {
        serde_json::Value::String(s) => Some(s),
        serde_json::Value::Null => Some(""),
        _ => None,
    }
}

/// Observe an effective Client ID without adopting it: cancel a
/// device-auth poll started under a different ID, and seed the
/// tracker only when it is unset. Advancing the tracker over a
/// known different ID is reconciliation's job, after the
/// legacy-token gate succeeds — advancing it here (device-auth
/// start, in-memory-defaults fallbacks) would erase the known
/// change a later reconcile needs to retry the gate.
fn observe_trakt_effective_client_id_without_adoption(
    state: &GuiState,
    next: &str,
) {
    let _ = cancel_trakt_device_auth_if_client_id_changed(state, next);
    let mut slot = state
        .trakt_effective_client_id
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot.is_none() {
        *slot = Some(next.to_owned());
    }
}

/// Check the persisted token's recorded `Client ID` against the currently
/// effective one and drop mismatched credentials.
///
/// Binding is stored inside the token file by `TraktApi::save_token`, so this
/// works after offline config edits and restarts without trusting a mutable
/// in-memory baseline. An in-flight device-auth poll started under a
/// different Client ID is cancelled first, token file or not.
/// Local deviation (legacy-binding closure): a legacy token without
/// a binding is never bound here, on any baseline. Even a
/// known-source config may have been edited offline (or restored
/// from a backup) since the token was minted, so binding it to the
/// effective ID without refresh proof could misattribute it, and
/// restoring the original config would then delete a still-valid
/// token as "bound to a different ID". It binds instead on its
/// first successful refresh rotation, which only succeeds under
/// the minting app (see `TraktApi::ensure_auth`). Bound tokens are
/// always validated against the effective ID, unknown baseline or
/// not, so a mismatched bound token cannot wedge reconciliation
/// forever — except with no effective ID at all (custom-first
/// builds ship an empty built-in), where there is no authoritative
/// app to validate against and the token is preserved for a
/// restored custom ID. Cleanup failure is returned so explicit
/// callers can surface it to the user; a failure that leaves an
/// ungated legacy token replayable under the new ID is marked
/// `blocks_adoption` (see [`TraktCleanupError`]) and adoption
/// paths must keep the previous config instead of applying the
/// new one.
async fn reconcile_trakt_client_id<G: ConfigGuard>(
    state: &GuiState,
    guard: G,
    config: &Config,
) -> (Result<(), TraktCleanupError>, G) {
    // Without the config/data dirs there is no proof a legacy
    // token is gated or gone, so adoption fails closed.
    let cfg_dir = match platform::config_dir() {
        Some(dir) => dir,
        None => {
            return (
                Err(TraktCleanupError::blocking(err_no_config_dir())),
                guard,
            );
        }
    };
    let data_dir = match platform::data_dir() {
        Some(dir) => dir,
        None => {
            return (
                Err(TraktCleanupError::blocking(err_no_data_dir())),
                guard,
            );
        }
    };
    let token_path = data_dir.join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
    reconcile_trakt_client_id_at(state, guard, config, &cfg_dir, &token_path)
        .await
}

/// Testable core of [`reconcile_trakt_client_id`] with explicit
/// config and token paths.
///
/// A genuinely missing config must not enter reconciliation at
/// all: `config` is then in-memory defaults whose effective ID is
/// a guess (the built-in), no unknown-baseline sentinel has been
/// recorded yet, and the absent marker would read as a known
/// baseline — so a status probe running before materialization
/// would delete a token bound to the custom ID of a config that
/// was merely moved or deleted, and restoring that config could
/// not recover it. Preserving everything (token, marker, poll,
/// and the effective-ID tracker) keeps the restore path intact;
/// the token's own binding already prevents replay under the
/// guessed ID. Materialization records the sentinel first and
/// only then reconciles, as before.
async fn reconcile_trakt_client_id_at<G: ConfigGuard>(
    state: &GuiState,
    guard: G,
    config: &Config,
    cfg_dir: &Path,
    token_path: &Path,
) -> (Result<(), TraktCleanupError>, G) {
    if etlp_config::config_genuinely_missing(cfg_dir) {
        debug!(
            "trakt config missing; preserving cached token until a \
             config is materialized or restored"
        );
        return (Ok(()), guard);
    }
    let next = effective_trakt_client_id(config);
    // A device-auth poll started under a different Client ID is
    // cancelled even when the token file gives reconciliation
    // nothing to invalidate (no token, or a legacy unbound one):
    // otherwise the old poll completes and its token lands under
    // the new configuration (Trakt P2-7).
    let _ = cancel_trakt_device_auth_if_client_id_changed(state, &next);
    reconcile_trakt_token_at_with_baseline(
        state,
        guard,
        config,
        token_path,
        Some(cfg_dir),
    )
    .await
}

/// Outcome of [`apply_explicit_trakt_client_id_change`].
struct ExplicitTraktChangeOutcome {
    errors: Vec<String>,
    /// An ungated legacy token survives: the new Client ID (already
    /// persisted by the explicit edit) must not be adopted into
    /// the running server, and the tracker was not advanced, so a
    /// later reconcile retries the gate.
    blocks_adoption: bool,
}

/// Cancel any old poll, clear a now-meaningless `client_secret`,
/// remove the old token, and only then clear the unknown baseline
/// marker and record the new effective ID after an explicit
/// `client_id` edit. The caller gates (or deletes) the token
/// before the edit is written, so this is the retry/cleanup half;
/// if gate recording and token deletion both fail here anyway
/// (e.g. the token was replaced between the two), the outcome
/// blocks adoption and the tracker stays on the previous ID so
/// reconciliation retries instead of the token replaying under
/// the new ID. The marker is retained when token removal fails
/// so a later reconcile cannot adopt an unbound legacy token for
/// the new Client ID — and, as enforcement rather than
/// accounting, a legacy-token gate recorded under
/// `previous_effective_client_id` before deletion keeps a
/// surviving unbound token unusable under any other ID until it
/// is deleted, re-authorized, or the previous ID is restored.
async fn apply_explicit_trakt_client_id_change<G: ConfigGuard>(
    state: &GuiState,
    mut guard: G,
    cfg_dir: &Path,
    config_path: &Path,
    previous_effective_client_id: &str,
    new_config: &Config,
    token_path: Option<&Path>,
) -> (ExplicitTraktChangeOutcome, G) {
    let mut errors: Vec<String> = Vec::new();
    let _ = cancel_trakt_device_auth_task(state);
    // The `client_secret` patch and the legacy-token gate
    // record are both sync writes that may wait on UAC (the
    // patch's elevated copy): one guard-holding blocking
    // segment, patch first then gate, as before. Clearing a
    // personal Client ID while this build ships the built-in
    // public one makes leftover `client_secret` meaningless:
    // drop it, but keep going with token removal if this
    // patch fails. Gate first, delete second: if deletion
    // fails, the gate is already the enforcement that keeps
    // the surviving unbound token from being replayed under
    // the new Client ID. A gate failure only matters when
    // deletion also fails (a deleted token needs no gate), so
    // it is reported in that case.
    let clear_secret = should_clear_trakt_client_secret(
        &new_config.trakt.client_id,
        etlp_config::TraktSection::has_builtin_client_id(),
    );
    let patch_path = config_path.to_path_buf();
    let gate_token_path = token_path.map(Path::to_path_buf);
    let gate_previous = previous_effective_client_id.to_owned();
    let (segment_result, returned_guard) =
        spawn_blocking_holding_or_reacquire(state, guard, move || {
            let patch_error = if clear_secret {
                let empty = serde_json::Value::String(String::new());
                patch_field(&patch_path, "trakt", "client_secret", &empty).err()
            } else {
                None
            };
            let gate_error = match &gate_token_path {
                Some(path) => etlp_sync::trakt::record_legacy_token_gate(
                    path,
                    &gate_previous,
                )
                .err()
                .map(|e| format!("record legacy trakt token gate: {e}")),
                None => Some(
                    "record legacy trakt token gate: data directory \
                     unavailable"
                        .to_owned(),
                ),
            };
            (patch_error, gate_error)
        })
        .await;
    guard = returned_guard;
    let (patch_error, gate_error) = match segment_result {
        Ok(pair) => pair,
        // The segment panicked: whether the patch/gate landed
        // is unknown, so report both as failed and let the
        // delete/marker logic below decide adoption, exactly
        // as for ordinary failures.
        Err(e) => (
            clear_secret
                .then(|| format!("clear trakt.client_secret task failed: {e}")),
            Some(format!("record legacy trakt token gate task failed: {e}")),
        ),
    };
    if let Some(e) = patch_error {
        warn!("clear trakt.client_secret failed: {e}");
        errors.push(format!("clear trakt.client_secret: {e}"));
    }
    let token_error = match token_path {
        Some(path) => match delete_trakt_token_file_at(path).await {
            Ok(true) => {
                info!("trakt token file removed after client_id edit");
                None
            }
            Ok(false) => None,
            Err(e) => {
                warn!("cannot remove trakt token file: {e}");
                Some(format!("remove cached trakt token: {e}"))
            }
        },
        None => {
            warn!("cannot resolve data directory for trakt token cleanup");
            Some(
                "remove cached trakt token: data directory unavailable"
                    .to_owned(),
            )
        }
    };
    let mut blocks_adoption = false;
    if let Some(e) = token_error {
        errors.push(e);
        if let Some(gate_error) = gate_error {
            // Ungated survivor: do not advance the tracker and do
            // not let the caller adopt the new ID into the running
            // server; the next reconcile still sees the known
            // change and retries the gate.
            warn!("{gate_error}");
            errors.push(gate_error);
            blocks_adoption = true;
        }
    } else {
        // Marker removal may wait on UAC (elevated fallback):
        // guard-holding blocking segment.
        let clear_dir = cfg_dir.to_path_buf();
        let (clear_result, returned_guard) =
            spawn_blocking_holding_or_reacquire(state, guard, move || {
                clear_trakt_unknown_baseline(&clear_dir)
            })
            .await;
        guard = returned_guard;
        match clear_result {
            Ok(Ok(())) => {
                debug!(
                    "unknown Trakt baseline marker cleared after client_id edit"
                );
            }
            Ok(Err(e)) => {
                warn!("{e}");
                errors.push(e);
            }
            Err(e) => {
                let e =
                    format!("clear unknown Trakt baseline task failed: {e}");
                warn!("{e}");
                errors.push(e);
            }
        }
    }
    if !blocks_adoption {
        let _ = note_trakt_effective_client_id(
            state,
            &effective_trakt_client_id(new_config),
        );
    }
    (
        ExplicitTraktChangeOutcome {
            errors,
            blocks_adoption,
        },
        guard,
    )
}

const TRAKT_UNKNOWN_BASELINE_FILE: &str = ".trakt-baseline-unknown";
const TRAKT_UNKNOWN_BASELINE_SENTINEL: &str = "?";
const TRAKT_UNKNOWN_BASELINE_PREFIX: &str = "id:";

pub(crate) fn trakt_unknown_baseline_path(cfg_dir: &Path) -> PathBuf {
    cfg_dir.join(TRAKT_UNKNOWN_BASELINE_FILE)
}

fn write_trakt_baseline_marker(
    cfg_dir: &Path,
    content: &str,
) -> Result<(), String> {
    let path = trakt_unknown_baseline_path(cfg_dir);
    match etlp_config::write_config_str(&path, content) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            // Unpredictable O_EXCL staging file: the old
            // pid+counter name was guessable, so a pre-placed
            // symlink there would redirect the marker write
            // (write_config_str follows symlinks) onto its target.
            let tmp = crate::elevated_fs::stage_temp_config(
                "etlp-trakt-baseline-",
                content,
            )
            .map_err(|e| {
                format!("write temporary Trakt baseline marker: {e}")
            })?;
            crate::elevated_fs::copy_file(&tmp, &path).map_err(|e| {
                format!(
                    "record unknown Trakt credential baseline with elevation: {e}"
                )
            })
        }
        Err(e) => Err(format!(
            "record unknown Trakt credential baseline {}: {e}",
            path.display()
        )),
    }
}

/// Mark the baseline as unknown before the default config file is published.
fn record_trakt_unknown_baseline_sentinel(
    cfg_dir: &Path,
) -> Result<(), String> {
    write_trakt_baseline_marker(cfg_dir, TRAKT_UNKNOWN_BASELINE_SENTINEL)
}

fn record_trakt_unknown_baseline(
    cfg_dir: &Path,
    effective_id: &str,
) -> Result<(), String> {
    let encoded = format!("{TRAKT_UNKNOWN_BASELINE_PREFIX}{effective_id}");
    write_trakt_baseline_marker(cfg_dir, &encoded)
}

fn clear_trakt_unknown_baseline(cfg_dir: &Path) -> Result<(), String> {
    let path = trakt_unknown_baseline_path(cfg_dir);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            crate::elevated_fs::remove_file_if_exists(&path).map_err(|e| {
                format!(
                    "clear unknown Trakt credential baseline {} with elevation: {e}",
                    path.display()
                )
            })
        }
        Err(e) => Err(format!(
            "clear unknown Trakt credential baseline {}: {e}",
            path.display()
        )),
    }
}

/// Outcome of checking the unknown-baseline marker against the effective
/// `Client ID`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TraktBaselineOutcome {
    /// No unknown-baseline marker. Bound tokens are validated
    /// against the effective ID; an unbound legacy token is still
    /// preserved unbound (the config may have been edited offline
    /// since the token was minted).
    Known,
    /// Unknown baseline, effective ID still at (or not provably past)
    /// the recorded baseline: preserve an unbound legacy token
    /// *unbound* — never bind it to the materialized ID without
    /// refresh proof. Bound tokens are still validated.
    Preserve,
    /// The unknown baseline was superseded by a different effective
    /// Client ID (e.g. the original config was restored). Bound
    /// tokens are validated against the new ID; an unbound legacy
    /// token is preserved unbound for refresh proof under the new
    /// ID instead of being deleted as unknown-provenance. The
    /// marker stays on disk until a bound token matching the new
    /// ID (or a successful invalidation) settles provenance, so a
    /// failed cleanup retry still rejects a conflicting token.
    ChangedFromUnknown,
}

/// Inspect the unknown-baseline marker. Missing marker means known baseline.
/// Any readable-but-unrecognized marker, read error, or failure to promote the
/// sentinel to a concrete baseline fails safe by preserving the token and
/// reporting the marker error.
fn trakt_unknown_baseline_state(
    cfg_dir: &Path,
    next: &str,
) -> Result<TraktBaselineOutcome, String> {
    let path = trakt_unknown_baseline_path(cfg_dir);
    // Regular-file read (config lock held by callers): a FIFO
    // marker is a read error and fails safe to `Preserve`
    // below instead of blocking.
    match etlp_core::read_regular_file_to_string(&path) {
        Ok(raw) => {
            let content = raw.strip_prefix('\u{feff}').unwrap_or(&raw).trim();
            if content.is_empty() || content == TRAKT_UNKNOWN_BASELINE_SENTINEL
            {
                record_trakt_unknown_baseline(cfg_dir, next)?;
                return Ok(TraktBaselineOutcome::Preserve);
            }
            let Some(baseline) =
                content.strip_prefix(TRAKT_UNKNOWN_BASELINE_PREFIX)
            else {
                warn!(
                    path = %path.display(),
                    "unrecognized unknown Trakt baseline marker; preserving token"
                );
                return Ok(TraktBaselineOutcome::Preserve);
            };
            let baseline = baseline.trim();
            if !trakt_client_id_changed(baseline, next) {
                return Ok(TraktBaselineOutcome::Preserve);
            }
            Ok(TraktBaselineOutcome::ChangedFromUnknown)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok(TraktBaselineOutcome::Known)
        }
        Err(e) => {
            warn!(
                path = %path.display(),
                "cannot read unknown Trakt credential baseline; preserving token: {e}"
            );
            Ok(TraktBaselineOutcome::Preserve)
        }
    }
}

/// Update the in-memory effective Trakt `Client ID` tracker and return whether
/// it actually changed from a previously known value.
fn note_trakt_effective_client_id(state: &GuiState, next: &str) -> bool {
    let mut slot = state
        .trakt_effective_client_id
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let changed = slot
        .as_deref()
        .is_none_or(|previous| trakt_client_id_changed(previous, next));
    *slot = Some(next.to_owned());
    changed
}

/// Note the new effective Client ID and cancel any active device-auth poll
/// when it changed, regardless of whether a token file exists yet.
fn sync_trakt_effective_client_id(state: &GuiState, next: &str) -> bool {
    let changed = note_trakt_effective_client_id(state, next);
    if changed {
        let _ = cancel_trakt_device_auth_task(state);
    }
    changed
}

/// Testable core of [`reconcile_trakt_client_id`] operating on an explicit
/// token path (without an unknown-baseline marker directory).
#[cfg(test)]
async fn reconcile_trakt_token_at<G: ConfigGuard>(
    state: &GuiState,
    guard: G,
    config: &Config,
    token_path: &Path,
) -> (Result<(), TraktCleanupError>, G) {
    reconcile_trakt_token_at_with_baseline(
        state, guard, config, token_path, None,
    )
    .await
}

/// Testable core of [`reconcile_trakt_client_id`] operating on explicit token
/// and optional unknown-baseline marker paths.
///
/// One decision table for every baseline (see
/// [`reconcile_trakt_client_id`] for the policy):
///
/// | baseline | bound == next | bound != next | unbound legacy |
/// |----------|---------------|---------------|----------------|
/// | Known    | keep          | invalidate    | keep unbound, gate to previous ID on a known in-process change |
/// | Preserve | keep          | invalidate*   | keep unbound   |
/// | Changed  | keep, clear marker | invalidate, clear marker | keep unbound, keep marker |
///
/// `*` except when there is no effective ID at all: with nothing to
/// validate against, a bound token is preserved for a restored
/// custom ID instead of being deleted by a materialized default
/// config. An unbound token under `Changed` keeps the marker until
/// refresh rotation binds it (proof of the minting app) or a bound
/// token settles provenance; deleting it would destroy the very
/// credential a config restore just made usable again.
async fn reconcile_trakt_token_at_with_baseline<G: ConfigGuard>(
    state: &GuiState,
    mut guard: G,
    config: &Config,
    token_path: &Path,
    baseline_dir: Option<&Path>,
) -> (Result<(), TraktCleanupError>, G) {
    let next = effective_trakt_client_id(config);
    // Capture the previously reconciled ID first: it is the
    // "known" side of a known in-process change (hand edit +
    // unrelated save, restore, reset) for gating an unbound
    // legacy token below. `None` (no config at process start)
    // and an unknown baseline are not known provenance. The
    // tracker is only advanced once reconciliation succeeds:
    // advancing it before the gate is recorded would erase the
    // known change, so a gate failure would never be retried
    // and the token would replay under the new ID.
    let previous_known = state
        .trakt_effective_client_id
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    // Cancel a poll started under a different ID (or, with no
    // recorded session ID, any poll when the tracker changed)
    // without advancing the tracker. A poll already running
    // under `next` — e.g. re-auth after a failed cleanup — is
    // left alone.
    let session_client_id = state
        .trakt_auth_session
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .client_id
        .clone();
    let tracker_changed = previous_known
        .as_deref()
        .is_none_or(|previous| trakt_client_id_changed(previous, &next));
    match &session_client_id {
        Some(started) if trakt_client_id_changed(started, &next) => {
            let _ = cancel_trakt_device_auth_task(state);
        }
        None if tracker_changed => {
            let _ = cancel_trakt_device_auth_task(state);
        }
        _ => {}
    }
    // Inspecting the marker can promote the sentinel to a
    // concrete baseline — a sync write that may wait on UAC —
    // so it runs on the blocking pool with the guard inside
    // the closure, like the gate/marker segments below.
    let outcome = match baseline_dir {
        Some(dir) => {
            let baseline_dir_owned = dir.to_path_buf();
            let baseline_next = next.clone();
            let (state_result, returned_guard) =
                spawn_blocking_holding_or_reacquire(state, guard, move || {
                    trakt_unknown_baseline_state(
                        &baseline_dir_owned,
                        &baseline_next,
                    )
                })
                .await;
            guard = returned_guard;
            match state_result {
                Ok(Ok(outcome)) => outcome,
                Ok(Err(e)) => {
                    warn!("{e}");
                    return (Err(TraktCleanupError::non_blocking(e)), guard);
                }
                Err(e) => {
                    let e = format!("trakt baseline check task failed: {e}");
                    warn!("{e}");
                    return (Err(TraktCleanupError::non_blocking(e)), guard);
                }
            }
        }
        // No marker directory (test core): known-source baseline.
        None => TraktBaselineOutcome::Known,
    };
    if !token_path.is_file() {
        let _ = note_trakt_effective_client_id(state, &next);
        return (Ok(()), guard);
    }
    // `None` conflates unbound legacy and malformed files; both are
    // preserved unbound below, so neither can be misbound.
    let bound = etlp_sync::trakt::token_client_id_at(token_path);
    let mut clear_marker = false;
    let result = match bound {
        Some(bound) if !trakt_client_id_changed(&bound, &next) => {
            // Provenance settled: a bound token for the effective ID
            // retires an unknown-baseline marker that a restore or
            // re-auth has overtaken.
            clear_marker = outcome == TraktBaselineOutcome::ChangedFromUnknown;
            Ok(())
        }
        Some(bound)
            if outcome == TraktBaselineOutcome::Preserve && next.is_empty() =>
        {
            debug!(
                bound = %bound,
                "trakt baseline unknown with no effective client_id; preserving bound token for a restored config"
            );
            Ok(())
        }
        Some(bound) => {
            // Validate bound tokens under every baseline: returning
            // early on `Preserve` left a mismatched bound token in
            // place forever, permanently wedging the account as
            // disconnected with no reconcile path to clean it up.
            debug!(
                bound = %bound,
                next = %next,
                "trakt token bound to different client_id; invalidating credentials"
            );
            clear_marker = outcome == TraktBaselineOutcome::ChangedFromUnknown;
            // A bound token that cannot be deleted yet is still
            // unusable under the new ID (its binding enforces
            // that), so this failure does not block adoption;
            // the un-advanced tracker keeps the retry alive.
            invalidate_trakt_credentials(state, token_path)
                .await
                .map_err(TraktCleanupError::non_blocking)
        }
        None => {
            // Any baseline: never bind without refresh proof, and
            // never delete for unknown provenance. The token
            // binds on refresh rotation under its minting app;
            // restoring the original config therefore revives it
            // instead of deleting it. But on a known baseline
            // where this process observed the effective ID
            // change, gate the token to the previous ID:
            // otherwise the next settlement replays the unbound
            // grant under the new custom ID, which is exactly
            // what an explicit change + failed deletion did.
            // Unknown baselines (Preserve/Changed) never gate:
            // the previous ID there is a materialized guess, and
            // gating to it would block the restored minting ID.
            if outcome == TraktBaselineOutcome::Known
                && let Some(previous) = &previous_known
                && trakt_client_id_changed(previous, &next)
            {
                // Gate failure leaves the unbound token
                // replayable under the new ID: blocking, and the
                // tracker stays on the previous ID so the next
                // reconcile retries instead of adopting `next`.
                // The gate record is a sync write: blocking
                // pool, guard inside the closure.
                let gate_token_path = token_path.to_path_buf();
                let gate_previous = previous.clone();
                let (gate_result, returned_guard) =
                    spawn_blocking_holding_or_reacquire(
                        state,
                        guard,
                        move || {
                            etlp_sync::trakt::record_legacy_token_gate(
                                &gate_token_path,
                                &gate_previous,
                            )
                        },
                    )
                    .await;
                guard = returned_guard;
                match gate_result {
                    Ok(Ok(_)) => {
                        debug!(
                            "trakt legacy token gated to previous client_id after known change"
                        );
                        Ok(())
                    }
                    Ok(Err(e)) => Err(TraktCleanupError::blocking(format!(
                        "record legacy trakt token gate: {e}"
                    ))),
                    Err(e) => Err(TraktCleanupError::blocking(format!(
                        "record legacy trakt token gate task failed: {e}"
                    ))),
                }
            } else {
                debug!(
                    "trakt token has no client_id binding; leaving untouched until refresh"
                );
                Ok(())
            }
        }
    };
    let result = if clear_marker
        && result.is_ok()
        && let Some(dir) = baseline_dir
    {
        // Marker removal may wait on UAC (elevated fallback):
        // guard-holding blocking segment.
        let clear_dir = dir.to_path_buf();
        let (clear_result, returned_guard) =
            spawn_blocking_holding_or_reacquire(state, guard, move || {
                clear_trakt_unknown_baseline(&clear_dir)
            })
            .await;
        guard = returned_guard;
        let marker_error = match clear_result {
            Ok(result) => result.err(),
            Err(e) => {
                Some(format!("clear unknown Trakt baseline task failed: {e}"))
            }
        };
        combine_cleanup_error(marker_error, result)
    } else {
        result
    };
    if result.is_ok() {
        let _ = note_trakt_effective_client_id(state, &next);
    }
    (result, guard)
}

/// Whether the effective Trakt `Client ID` changed between two values.
fn trakt_client_id_changed(previous: &str, next: &str) -> bool {
    previous.trim() != next.trim()
}

/// Combine an optional marker-clear error with a reconciliation result,
/// preserving both messages when both fail.
fn combine_cleanup_error(
    marker_error: Option<String>,
    reconcile: Result<(), TraktCleanupError>,
) -> Result<(), TraktCleanupError> {
    match (marker_error, reconcile) {
        (None, result) => result,
        (Some(marker), Ok(())) => Err(TraktCleanupError::non_blocking(marker)),
        (Some(marker), Err(reconcile)) => Err(TraktCleanupError {
            message: format!("{marker}; {reconcile}"),
            blocks_adoption: reconcile.blocks_adoption,
        }),
    }
}

/// Whether clearing a personal Client ID should also blank the persisted
/// `client_secret` (only when this build can fall back to the built-in ID).
fn should_clear_trakt_client_secret(
    new_custom_id: &str,
    has_builtin_client_id: bool,
) -> bool {
    new_custom_id.trim().is_empty() && has_builtin_client_id
}

/// Decision for credential reconciliation after a config patch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TraktPostSaveAction {
    ExplicitChange,
    Reconcile,
    RecordUnknownBaseline,
}

fn trakt_post_save_action(
    previous_custom_client_id: Option<&str>,
    new_custom_client_id: &str,
    config_existed: bool,
) -> TraktPostSaveAction {
    if previous_custom_client_id.is_some_and(|previous| {
        trakt_client_id_changed(previous, new_custom_client_id)
    }) {
        return TraktPostSaveAction::ExplicitChange;
    }
    if config_existed {
        TraktPostSaveAction::Reconcile
    } else {
        TraktPostSaveAction::RecordUnknownBaseline
    }
}

/// Delete a token file, treating an absent file as success (test helper).
#[cfg(test)]
fn delete_token_file_at(path: &Path) -> Result<bool, String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("remove {}: {e}", path.display())),
    }
}

/// Whether a cached Trakt token usable with the config's effective
/// `Client ID` exists on disk.
///
/// Local file probe only: no network round-trip, so the UI can render
/// Trakt readiness from `get_config` without triggering a token
/// refresh. Binding-aware: a token bound to a different `Client ID`,
/// or a legacy unbound token while the built-in ID is in use, counts
/// as not authorized (needs re-auth), matching `TraktApi::load_token`.
fn trakt_token_file_present(config: &Config) -> bool {
    platform::data_dir()
        .map(|dir| {
            trakt_token_usable_at(
                &dir.join(etlp_sync::TraktApi::TOKEN_FILE_NAME),
                config,
            )
        })
        .unwrap_or(false)
}

/// [`trakt_token_file_present`] against an explicit token path.
fn trakt_token_usable_at(path: &Path, config: &Config) -> bool {
    let Some(client_id) = config.trakt.effective_client_id() else {
        return false;
    };
    etlp_sync::trakt::token_file_usable_with(
        path,
        client_id,
        config.trakt.using_custom_client_id(),
    )
}

/// Delete the cached Trakt token at `path`.
///
/// Uses the sync crate's token lock so an in-flight refresh/authorization
/// cannot rewrite a stale token after invalidation.
async fn delete_trakt_token_file_at(path: &Path) -> Result<bool, String> {
    etlp_sync::trakt::remove_token_file(path)
        .await
        .map_err(|e| format!("remove {}: {e}", path.display()))
}

/// Delete the cached Trakt token.
async fn delete_trakt_token_file() -> Result<bool, String> {
    let data_dir = platform::data_dir().ok_or_else(err_no_data_dir)?;
    let path = data_dir.join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
    delete_trakt_token_file_at(&path).await
}

/// Abort any in-flight device-auth poll and drop the cached token so it can
/// never be refreshed against a different `Client ID`.
async fn invalidate_trakt_credentials(
    state: &GuiState,
    token_path: &Path,
) -> Result<(), String> {
    let _ = cancel_trakt_device_auth_task(state);
    match delete_trakt_token_file_at(token_path).await {
        Ok(true) => {
            info!("trakt token file removed after client_id change");
            Ok(())
        }
        Ok(false) => Ok(()),
        Err(e) => {
            warn!("cannot remove trakt token file: {e}");
            Err(format!("remove cached trakt token: {e}"))
        }
    }
}

/// Start the Trakt Device Code flow: request a code, open the pre-filled
/// activation page, and poll in the background until authorized, cancelled or
/// expired.
///
/// Progress is reported on [`TRAKT_DEVICE_AUTH_STATUS_EVENT`] so the UI can
/// react without polling the command again.
#[tauri::command]
pub async fn start_trakt_device_auth(
    app: tauri::AppHandle,
    state: State<'_, GuiState>,
) -> Result<TraktDeviceAuthStart, String> {
    use tauri::Emitter as _;
    use tauri_plugin_opener::OpenerExt as _;

    // Hold config_lock across reading the config and claiming
    // the device-auth generation: a Client ID change (which
    // reconciles under the same lock) then either lands before
    // the read — and this session starts under the new ID — or
    // after the claim, where reconcile cancels this generation.
    // Without it, a change reconciled between read and claim
    // would be missed and the old-ID poll could save its token.
    let cfg_guard = state.config_lock.lock().await;
    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    let config = load_config_for_network_client(&cfg_dir)?;
    let Some(client_id) = config.trakt.effective_client_id() else {
        return Err("trakt_not_configured".to_owned());
    };
    let client_id = client_id.to_owned();
    let token_dir = platform::data_dir().ok_or_else(err_no_data_dir)?;
    let _ = std::fs::create_dir_all(&token_dir);
    let token_path = token_dir.join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
    let mut api = etlp_sync::TraktApi::new(
        &client_id,
        config.trakt.effective_client_secret(),
        &config.trakt.user_name,
        &token_path,
        etlp_sync::TraktApi::DEFAULT_BASE_URL,
        sync_proxy(&config)?,
    )
    .map_err(|e| format!("init trakt client: {e}"))?
    .with_custom_client_id(config.trakt.using_custom_client_id())
    .with_redirect_uri(config.trakt.redirect_uri.clone());

    // Remember which effective Client ID this poll belongs to so any
    // later config reconciliation can cancel it even without a token.
    // Observe only: advancing the tracker over a known different ID
    // here would erase the change a pending legacy-token gate
    // still has to be retried for.
    observe_trakt_effective_client_id_without_adoption(
        &state,
        &effective_trakt_client_id(&config),
    );

    // Only one poll may be live at a time: abort any previous session
    // first, and record the Client ID this generation runs under so a
    // later Client ID change cancels it (Trakt P2-7). Still under
    // config_lock (see above); released before the network request.
    let epoch = begin_trakt_device_auth_task(&state, &client_id);
    drop(cfg_guard);

    let code_resp = match api.request_device_code().await {
        Ok(resp) => resp,
        Err(e) => {
            let _ = cancel_trakt_device_auth_generation(&state, epoch);
            // The Trakt response body rides along in the message, so an
            // `invalid_client` rejection stays detectable by the UI.
            let message = format!("request trakt device code: {e}");
            warn!(%message, "start_trakt_device_auth failed");
            return Err(message);
        }
    };

    // Server-supplied URL: only Trakt's own https hosts may be
    // opened (or handed to the UI); anything else falls back to
    // the default activation page. See
    // `TraktApi::validated_verification_url`.
    let verification_url = etlp_sync::TraktApi::validated_verification_url(
        &code_resp.verification_url,
    );
    let activation_url = etlp_sync::TraktApi::device_activation_url(
        &code_resp.verification_url,
        &code_resp.user_code,
    );

    let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();
    let expires_at_ms = now_epoch_ms()
        .saturating_add(code_resp.expires_in.saturating_mul(1000));
    {
        // Re-acquire config_lock so a concurrent client_id save cannot land
        // between the epoch check and cancel/pending registration.
        let _cfg_guard = state.config_lock.lock().await;
        let mut session = state
            .trakt_auth_session
            .lock()
            .map_err(|e| format!("lock trakt_auth_session: {e}"))?;
        if state.trakt_auth_epoch.load(Ordering::Acquire) != epoch {
            info!(
                "start_trakt_device_auth: superseded or cancelled while requesting device code"
            );
            return Err("trakt_auth_cancelled".to_owned());
        }
        session.cancel = Some(cancel_tx);
        set_trakt_pending_auth(
            &state,
            epoch,
            TraktPendingAuth {
                epoch,
                user_code: code_resp.user_code.clone(),
                verification_url: verification_url.clone(),
                activation_url: activation_url.clone(),
                expires_at_ms,
            },
        );
    }

    info!(
        user_code = %code_resp.user_code,
        activation_url = %activation_url,
        "start_trakt_device_auth: opening activation page"
    );
    if let Err(e) = app.opener().open_url(&activation_url, None::<&str>) {
        // A missing browser must not kill the flow: the user code is still
        // returned so the UI can offer it as a copyable fallback.
        warn!("start_trakt_device_auth: cannot open browser: {e}");
    }

    let device_code = code_resp.device_code.clone();
    let interval = code_resp.interval;
    let expires_in = code_resp.expires_in;
    let app_handle = app.clone();
    let token_path_for_task = token_path.clone();
    tauri::async_runtime::spawn(async move {
        use tauri::Manager as _;

        struct PendingAuthGuard {
            app: tauri::AppHandle,
            epoch: u64,
        }
        impl Drop for PendingAuthGuard {
            fn drop(&mut self) {
                clear_trakt_pending_auth_if_epoch(
                    &self.app.state::<GuiState>(),
                    self.epoch,
                );
            }
        }
        let pending_guard = PendingAuthGuard {
            app: app_handle.clone(),
            epoch,
        };

        let epoch_now = |app: &tauri::AppHandle| {
            app.state::<GuiState>()
                .trakt_auth_epoch
                .load(Ordering::Acquire)
        };

        let poll = tokio::select! {
            biased;
            _ = cancel_rx => None,
            outcome = api.poll_device_token(
                &device_code,
                interval,
                expires_in,
            ) => Some(outcome),
        };
        // A newer session (or an explicit cancel) bumped the epoch: stay quiet.
        if epoch_now(&app_handle) != epoch {
            info!("start_trakt_device_auth: poll cancelled");
            return;
        }
        let payload = match poll {
            None => return,
            Some(Ok(token)) => {
                // Fetch the display profile before persisting: a cancel or a
                // newer login during this round-trip must not leave a token
                // from the abandoned session on disk.
                let username =
                    api.get_user_settings().await.ok().map(|p| p.username);
                if epoch_now(&app_handle) != epoch {
                    info!(
                        "start_trakt_device_auth: poll superseded before save"
                    );
                    return;
                }
                match api.save_token(&token).await {
                    Ok(()) => {
                        // Cancellation can land between the epoch check and
                        // the write; remove only the token this session wrote
                        // so a newer session's token is never clobbered.
                        if epoch_now(&app_handle) != epoch {
                            match etlp_sync::trakt::remove_token_if_matches(
                                &token_path_for_task,
                                &token.access_token,
                            )
                            .await
                            {
                                Ok(true) => info!(
                                    "start_trakt_device_auth: removed token written by cancelled session"
                                ),
                                Ok(false) => {}
                                // `remove_token_if_matches` already
                                // retried once. If cleanup still fails,
                                // surface it: emit `cancelled` with an
                                // error so the frontend toasts and
                                // re-reads the account status from disk
                                // instead of showing a clean cancel.
                                // There is no reconciliation fallback
                                // when the Client ID is unchanged (a
                                // manual cancel): reconcile only deletes
                                // a token whose binding mismatches the
                                // current ID, so this residual token
                                // stays and the refreshed UI truthfully
                                // shows authorized until the user
                                // disconnects or re-authenticates. Known
                                // tiny-window residual (cancel landing
                                // inside the save, then removal failing
                                // twice); a Client ID change / switch to
                                // built-in does get reconciled away.
                                Err(e) => {
                                    let message = format!(
                                        "remove cancelled trakt token: {e}"
                                    );
                                    warn!(
                                        %message,
                                        "start_trakt_device_auth: cannot remove cancelled token"
                                    );
                                    let payload = TraktDeviceAuthStatusEvent {
                                        epoch,
                                        status: "cancelled".to_owned(),
                                        username: None,
                                        error: Some(message),
                                        invalid_client: false,
                                    };
                                    // Recorded residual: if this emit
                                    // itself fails, only the log remains;
                                    // accepted because the next visit to
                                    // the settings page re-reads the
                                    // on-disk state via
                                    // get_trakt_account_status.
                                    if let Err(e) = app_handle.emit(
                                        TRAKT_DEVICE_AUTH_STATUS_EVENT,
                                        payload,
                                    ) {
                                        warn!(
                                            "cannot emit trakt device auth status: {e}"
                                        );
                                    }
                                }
                            }
                            info!(
                                "start_trakt_device_auth: cancelled during token save"
                            );
                            return;
                        }
                        info!(
                            connected = username.is_some(),
                            "trakt device authorization completed"
                        );
                        TraktDeviceAuthStatusEvent {
                            epoch,
                            status: "authorized".to_owned(),
                            username,
                            error: None,
                            invalid_client: false,
                        }
                    }
                    Err(e) => {
                        let message = format!("save trakt token: {e}");
                        warn!(%message, "trakt device authorization failed");
                        TraktDeviceAuthStatusEvent {
                            epoch,
                            status: "error".to_owned(),
                            username: None,
                            error: Some(message),
                            invalid_client: false,
                        }
                    }
                }
            }
            Some(Err(e)) => {
                let message = e.to_string();
                let invalid_client = trakt_error_is_invalid_client(&message);
                let status = trakt_device_failure_status(&e);
                warn!(
                    %status,
                    %message,
                    invalid_client,
                    "trakt device authorization failed"
                );
                TraktDeviceAuthStatusEvent {
                    epoch,
                    status: status.to_owned(),
                    username: None,
                    error: Some(message),
                    invalid_client,
                }
            }
        };
        drop(pending_guard);
        if let Err(e) = app_handle.emit(TRAKT_DEVICE_AUTH_STATUS_EVENT, payload)
        {
            warn!("cannot emit trakt device auth status: {e}");
        }
    });

    Ok(TraktDeviceAuthStart {
        epoch,
        user_code: code_resp.user_code,
        verification_url,
        activation_url,
        expires_in: code_resp.expires_in,
        interval: code_resp.interval,
    })
}

/// Abort an in-flight Trakt device-code poll immediately.
#[tauri::command]
pub fn cancel_trakt_device_auth(
    state: State<'_, GuiState>,
) -> Result<(), String> {
    let _ = cancel_trakt_device_auth_task(&state);
    Ok(())
}

/// Whether a stored Trakt token still counts as connected after an explicit
/// network refresh (`ensure_auth`) produced `outcome`.
///
/// Only a definitive rejection disconnects: no token (`Ok(false)`) or a
/// rejected refresh grant (`InvalidRefreshToken`). A transient failure —
/// offline, timeout, 5xx — keeps the stored connection, so opening Settings
/// or testing while offline never misjudges the account as disconnected.
fn trakt_connected_after_refresh(
    stored: bool,
    outcome: &Result<bool, etlp_sync::SyncError>,
) -> bool {
    match outcome {
        Ok(usable) => *usable,
        Err(etlp_sync::SyncError::InvalidRefreshToken) => false,
        Err(_) => stored,
    }
}

/// Report the Trakt connection state: built-in vs. custom `Client ID` and
/// whether a token for the effective `Client ID` is stored.
///
/// Local deviation: with `refresh` absent/`false` (the Settings-page
/// mount path, which also reads any active device-code authorization
/// from `pending_auth`)
/// this is local-only — config plus the stored-token file, no network — so
/// merely opening the Trakt tab issues no Trakt requests (and cannot consume
/// a single-use refresh token or flip to "disconnected" while offline);
/// `username` is then `None` and the UI shows its cached name. Only an
/// explicit user action passes `refresh = true`, which additionally
/// validates/refreshes the token and fetches the account name; a transient
/// failure there still reports the stored connection (see
/// [`trakt_connected_after_refresh`]).
#[tauri::command]
pub async fn get_trakt_account_status(
    state: State<'_, GuiState>,
    refresh: Option<bool>,
) -> Result<TraktAccountStatus, String> {
    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    let config = load_or_default_config(&cfg_dir)?;
    let has_builtin_client_id =
        etlp_config::TraktSection::has_builtin_client_id();
    let using_custom_client_id = config.trakt.using_custom_client_id();
    let has_effective_client_id = config.trakt.effective_client_id().is_some();

    let mut authorized = false;
    let mut username = None;
    // Reconcile unconditionally, like the test/fetch probes:
    // with no effective Client ID (hand-cleared config) a pending
    // device-auth poll must still be cancelled by the
    // reconciliation, or it can complete and store a token under
    // the old ID. `build_trakt_api_reconciled` returns `None`
    // when no effective ID exists, after reconciling.
    if let Some(mut api) = build_trakt_api_reconciled(&state).await? {
        // `load_token` is a local parse + Client-ID binding check; an
        // expired access token still counts as connected here because its
        // refresh token is only exercised on explicit refresh / sync.
        authorized = api.load_token().unwrap_or(false);
        if authorized && refresh.unwrap_or(false) {
            let outcome = api.ensure_auth().await;
            authorized = trakt_connected_after_refresh(authorized, &outcome);
            if matches!(outcome, Ok(true)) {
                username =
                    api.get_user_settings().await.ok().map(|p| p.username);
            }
        }
    }

    let pending_auth = active_trakt_pending_auth_at(&state, now_epoch_ms());

    Ok(TraktAccountStatus {
        has_builtin_client_id,
        using_custom_client_id,
        has_effective_client_id,
        authorized,
        username,
        pending_auth,
    })
}

/// Fetch the connected Trakt account name without blocking the initial local
/// status probe. Returns `None` when unauthorized or offline.
///
/// Recorded residual: no frontend caller today (Settings mount uses
/// the local-only status probe instead). Retained as upstream shape
/// so future ports stay a clean three-way merge; deleting it (and
/// its command registration) is a deliberate upstream-deviation
/// decision, not an oversight.
#[tauri::command]
pub async fn fetch_trakt_username(
    state: State<'_, GuiState>,
) -> Result<Option<String>, String> {
    let Some(mut api) = build_trakt_api_reconciled(&state).await? else {
        return Ok(None);
    };
    let has_token = match api.load_token() {
        Ok(has_token) => has_token,
        Err(e) => return Err(format!("{e}")),
    };
    if !has_token {
        return Ok(None);
    }
    match api.ensure_auth().await {
        Ok(true) => Ok(api.get_user_settings().await.ok().map(|p| p.username)),
        Ok(false) => Ok(None),
        Err(e) => {
            debug!("fetch_trakt_username: auth probe failed: {e}");
            Ok(None)
        }
    }
}

/// Whether switching to the built-in Trakt `Client ID` would change
/// anything: only a non-empty custom `client_id` is an actual
/// switch. Already-built-in (empty/whitespace custom ID) must be a
/// credential no-op — deleting the token there destroys a valid
/// built-in authorization for a switch that never happened.
fn trakt_switch_to_builtin_changes_client_id(custom_client_id: &str) -> bool {
    !custom_client_id.trim().is_empty()
}

/// Default-config write the Trakt switch owes before it can read
/// the persisted custom ID, if any.
///
/// Unlike reset, the switch never overwrites an existing config:
/// it only needs one to read and patch. A single
/// [`etlp_config::config_presence`] measurement therefore decides.
/// Only `Missing` (absent, or a dangling symlink/chain whose
/// target materializing seeds) is
/// [`DefaultConfigIntent::MaterializeMissing`], with its
/// unknown-baseline sentinel and create-new adoption. `Present`
/// is read as-is, and `Invalid` (a directory, a symlink loop, a
/// config this process cannot see through an ACL, any other
/// non-regular shape) also gets no write, so the load below
/// fails closed on it. Mixing `exists()` with a second missing
/// check and overwriting the remainder could clobber a real
/// config that appeared between the two measurements — or one
/// merely invisible to this process, via the elevated copy —
/// with no sentinel recorded.
fn trakt_switch_default_config_intent(
    cfg_dir: &std::path::Path,
) -> Option<DefaultConfigIntent> {
    match etlp_config::config_presence(cfg_dir) {
        etlp_config::ConfigPresence::Missing => {
            Some(DefaultConfigIntent::MaterializeMissing)
        }
        etlp_config::ConfigPresence::Present(_)
        | etlp_config::ConfigPresence::Invalid { .. } => None,
    }
}

/// Clear the persisted Trakt custom credentials for the switch to
/// the built-in `Client ID`, returning whether `client_id` was
/// actually cleared plus any patch errors to surface.
///
/// Ordering is load-bearing when `switching`: `client_id` is
/// patched first and a failure there aborts before
/// `client_secret` is touched. Clearing the secret while the
/// custom ID survives would strand the custom app — its token
/// could no longer refresh — for a switch that never happened.
/// Once the ID is cleared, a `client_secret` failure is only
/// collected: the caller must still drop the old token and
/// reload. Already-built-in (`switching == false`) clears only a
/// leftover `client_secret`, as before.
fn clear_trakt_custom_credentials(
    switching: bool,
    mut patch: impl FnMut(&str) -> Result<(), String>,
) -> (bool, Vec<String>) {
    let mut errors: Vec<String> = Vec::new();
    let mut client_id_cleared = false;
    if switching {
        match patch("client_id") {
            Ok(()) => client_id_cleared = true,
            Err(e) => {
                errors.push(format!("clear trakt.client_id: {e}"));
                return (false, errors);
            }
        }
    }
    if let Err(e) = patch("client_secret") {
        errors.push(format!("clear trakt.client_secret: {e}"));
    }
    (client_id_cleared, errors)
}

/// Switch Trakt to the built-in Kiseki `Client ID`: cancel any active device
/// auth, clear the custom credentials, drop the token minted under the old
/// custom `Client ID`, and reload the running server config. When the
/// built-in ID is already in use this is idempotent: the token, any
/// active device-auth poll, and the unknown-baseline marker are all
/// left untouched (only a leftover `client_secret` is cleared).
#[tauri::command]
pub async fn switch_trakt_to_builtin(
    state: State<'_, GuiState>,
) -> Result<(), String> {
    if !etlp_config::TraktSection::has_builtin_client_id() {
        return Err("trakt_no_builtin_client_id".to_owned());
    }
    // Owned: the materialize/patch/marker segments below move
    // this guard into their blocking closures (elevated copies
    // may wait on UAC) and get it back.
    let mut cfg_guard = state.config_lock.clone().lock_owned().await;
    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    let path = etlp_config::existing_config_path(&cfg_dir)
        .unwrap_or_else(|| cfg_dir.join("config.toml"));
    if let Some(intent) = trakt_switch_default_config_intent(&cfg_dir) {
        // Intent is fixed here, at the missing check: the template
        // read inside `write_default_config` must not re-measure
        // existence, or a config appearing during that read would
        // be overwritten by defaults with no unknown-baseline
        // sentinel instead of adopted.
        let write_path = path.clone();
        let (result, guard) =
            match spawn_blocking_holding(cfg_guard, move || {
                write_default_config(&write_path, intent)
            })
            .await
            {
                Ok(pair) => pair,
                Err(e) => (
                    Err(format!("materialize config task failed: {e}")),
                    state.config_lock.clone().lock_owned().await,
                ),
            };
        cfg_guard = guard;
        result?;
    }
    // Read the persisted custom ID before touching anything: an
    // unreadable config must fail here rather than read as
    // already-built-in and skip (or perform) credential cleanup
    // based on a guessed baseline.
    let config = load_config_blocking(&cfg_dir).await?;
    // The credential-clearing patches below land through the
    // patch layer (which re-validates the resulting document),
    // but reject an illegal enabled proxy up front so the switch
    // fails before the legacy-token gate, poll cancellation, or
    // any patch side effect.
    validate_enabled_proxy_config(&config)?;
    let switching =
        trakt_switch_to_builtin_changes_client_id(&config.trakt.client_id);

    if switching {
        // Gate a surviving legacy token to the outgoing custom
        // ID before clearing it: under the built-in ID it is
        // already unusable, but the gate also blocks replay
        // under a different custom ID entered later if token
        // deletion below fails. Fail closed: if the gate cannot
        // be recorded and the token (whose deletion the switch
        // already intends) cannot be deleted either, nothing is
        // patched and the custom ID stays in place.
        let token_path = platform::data_dir()
            .map(|dir| dir.join(etlp_sync::TraktApi::TOKEN_FILE_NAME));
        let (gate_result, guard) =
            ensure_legacy_token_gated_before_client_id_change(
                &state,
                cfg_guard,
                &effective_trakt_client_id(&config),
                token_path.as_deref(),
                LegacyTokenGateFailure::DeleteToken,
            )
            .await;
        cfg_guard = guard;
        gate_result.map_err(|e| e.to_string())?;
        let _ = cancel_trakt_device_auth_task(&state);
    }
    // A client_id patch failure aborts inside the helper before
    // client_secret is cleared, so the surviving custom app keeps
    // a refreshable credential pair; the error is still surfaced
    // after the reload below. Both patches may wait on UAC, so
    // they run as one guard-holding blocking segment.
    let patch_path = path.clone();
    let (clear_result, guard) =
        match spawn_blocking_holding(cfg_guard, move || {
            let empty = serde_json::Value::String(String::new());
            clear_trakt_custom_credentials(switching, |key| {
                patch_field(&patch_path, "trakt", key, &empty)
            })
        })
        .await
        {
            Ok(pair) => pair,
            Err(e) => (
                (
                    false,
                    vec![format!("clear trakt credentials task failed: {e}")],
                ),
                state.config_lock.clone().lock_owned().await,
            ),
        };
    cfg_guard = guard;
    let (client_id_cleared, mut errors) = clear_result;
    // The effective Client ID changed only when a custom client_id
    // was actually cleared: drop the old token even if clearing
    // client_secret failed and surface any cleanup failure to the
    // caller. Keep the unknown-baseline marker until the token is
    // actually gone, otherwise a later reconcile could adopt an
    // unbound legacy token for the new Client ID. Already-built-in
    // never reaches here, so its valid token survives.
    if client_id_cleared {
        let token_removed = match delete_trakt_token_file().await {
            Ok(true) => {
                info!("trakt token file removed after switch to built-in");
                true
            }
            Ok(false) => true,
            Err(e) => {
                warn!("cannot remove trakt token file: {e}");
                errors.push(format!("remove cached trakt token: {e}"));
                false
            }
        };
        if token_removed {
            // Marker removal may wait on UAC (elevated
            // fallback): guard-holding blocking segment.
            let clear_dir = cfg_dir.clone();
            let (result, guard) =
                match spawn_blocking_holding(cfg_guard, move || {
                    clear_trakt_unknown_baseline(&clear_dir)
                })
                .await
                {
                    Ok(pair) => pair,
                    Err(e) => (
                        Err(format!(
                            "clear unknown Trakt baseline task failed: {e}"
                        )),
                        state.config_lock.clone().lock_owned().await,
                    ),
                };
            cfg_guard = guard;
            if let Err(e) = result {
                warn!("{e}");
                errors.push(e);
            }
        } else {
            debug!(
                "unknown Trakt baseline marker retained until old token is removed"
            );
        }
    }
    // Even if one field patch failed, reload the persisted config so the
    // running server, disk config, and cached token stay consistent.
    // Reload reconciliation still validates a bound token against
    // the built-in ID, so a stale custom-bound token is cleaned up
    // there rather than by an unconditional delete here.
    let (reload_result, _cfg_guard) =
        reload_config_locked(&state, cfg_guard).await;
    if let Err(e) = reload_result {
        errors.push(format!("reload config: {e}"));
    }
    if !errors.is_empty() {
        return Err(errors.join("; "));
    }
    Ok(())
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
pub async fn test_trakt_auth(
    state: State<'_, GuiState>,
) -> Result<bool, String> {
    let Some(mut api) = build_trakt_api_reconciled(&state).await? else {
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

// ── Sync diagnostics ──────────────────────────────────────────────────────────

/// Maximum number of `bangumi:` log lines embedded in a diagnostic report.
const DIAGNOSTIC_LOG_MAX_LINES: usize = 40;

/// Fallback number of `bangumi:` lines used when the log carries no parseable
/// timestamps at all (so no time window can be applied).
const DIAGNOSTIC_LOG_FALLBACK_LINES: usize = 20;

/// Tail of the app log scanned when assembling a diagnostic report.
const DIAGNOSTIC_LOG_TAIL_LINES: usize = 2_000;

/// Milliseconds before the diagnostic timestamp kept in the log excerpt.
const DIAGNOSTIC_LOG_WINDOW_BEFORE_MS: i64 = 30_000;

/// Milliseconds after the diagnostic timestamp kept in the log excerpt.
const DIAGNOSTIC_LOG_WINDOW_AFTER_MS: i64 = 15_000;

/// Placeholder rendered when the media server reported no TMDB id.
const DIAGNOSTIC_MISSING_TMDB_ID: &str = "缺失";

/// Extract the Unix-millisecond timestamp from the leading timestamp of a
/// `kiseki.log` line, or `None` when the line has no parseable timestamp.
fn parse_log_timestamp_ms(line: &str) -> Option<i64> {
    const FORMATS: &[&str] = &[
        "%Y-%m-%d %H:%M:%S%.f%:z",
        "%Y-%m-%d %H:%M:%S%:z",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
    ];
    let trimmed = line.trim_start();
    // A timestamp spans at most the first two whitespace-delimited tokens
    // (date + time); probe every prefix boundary, longest first.
    let mut boundaries: Vec<usize> = trimmed
        .char_indices()
        .filter(|(_, ch)| ch.is_whitespace())
        .map(|(idx, _)| idx)
        .take(3)
        .collect();
    boundaries.push(trimmed.len());
    for end in boundaries.into_iter().rev() {
        let Some(prefix) = trimmed.get(..end) else {
            continue;
        };
        for format in FORMATS {
            if let Ok(parsed) = chrono::DateTime::parse_from_str(prefix, format)
            {
                return Some(parsed.timestamp_millis());
            }
        }
    }
    None
}

/// Extract `host[:port]` from the configured proxy URLs so the masker can
/// redact it wherever it appears.
fn proxy_netloc(config: &Config) -> String {
    for candidate in [
        config.dev.proxy_http.as_deref(),
        config.dev.proxy_https.as_deref(),
    ] {
        let Some(raw) = candidate else {
            continue;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let without_scheme = trimmed
            .split_once("://")
            .map(|(_, rest)| rest)
            .unwrap_or(trimmed);
        let authority = without_scheme
            .split(['/', '?', '#'])
            .next()
            .unwrap_or(without_scheme);
        let host_port = authority
            .rsplit_once('@')
            .map(|(_, host)| host)
            .unwrap_or(authority);
        if !host_port.is_empty() {
            return host_port.to_owned();
        }
    }
    String::new()
}

/// Extract a complete host literal from an `enable_host` keyword (stripping a
/// numeric port or IPv6 brackets). Partial keywords (`emby`, `192.168.1`) and
/// arbitrary single labels return `None` so they are applied only after the
/// structured host/IP rules.
fn complete_host_keyword(token: &str) -> Option<&str> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let (host, tail) = rest.split_once(']')?;
        if !tail.is_empty() && !tail.starts_with(':') {
            return None;
        }
        return host.parse::<std::net::Ipv6Addr>().ok().map(|_| host);
    }
    let host = if trimmed.matches(':').count() == 1 {
        if let Some((h, p)) = trimmed.split_once(':')
            && !h.is_empty()
            && !p.is_empty()
            && p.chars().all(|c| c.is_ascii_digit())
        {
            h
        } else {
            trimmed
        }
    } else {
        trimmed
    };
    if host.parse::<std::net::Ipv4Addr>().is_ok()
        || host.parse::<std::net::Ipv6Addr>().is_ok()
    {
        return Some(host);
    }
    let labels: Vec<&str> = host.split('.').collect();
    let hostname_like = labels.len() >= 2
        && labels.iter().all(|label| {
            !label.is_empty()
                && label
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        })
        && labels
            .iter()
            .any(|label| label.chars().any(|c| !c.is_ascii_digit()));
    if hostname_like { Some(host) } else { None }
}

/// Build the masking pipeline applied to every diagnostic excerpt.
///
/// Masking is **forced on**: the report is meant to be pasted into a public
/// issue, so `dev.mix_log = false` must never weaken the redaction.
fn diagnostic_masker(config: &Config) -> etlp_logging::Masker {
    let tmdb_key = config.tmdb.api_key.as_deref().unwrap_or("").trim();
    let masker = etlp_logging::Masker::new(true);
    masker.set_request(tmdb_key, &proxy_netloc(config));
    masker.set_users(&[
        config.bangumi.username.trim(),
        config.trakt.user_name.trim(),
    ]);
    for secret in [
        config.bangumi.access_token.trim(),
        config.trakt.client_id.trim(),
        config.trakt.client_secret.trim(),
        config.trakt.effective_client_id().unwrap_or("").trim(),
        tmdb_key,
        config.dev.proxy_http.as_deref().unwrap_or("").trim(),
        config.dev.proxy_https.as_deref().unwrap_or("").trim(),
    ] {
        masker.add_user(secret);
    }
    // `enable_host` keywords name the user's private media-server hosts. `.`
    // is the "every host" wildcard and must stay readable, and 1-2 character
    // fragments would redact harmless text, so only real host tokens register.
    for raw in [
        config.bangumi.enable_host.as_str(),
        config.trakt.enable_host.as_str(),
    ] {
        for token in raw.split([',', ' ', '\t', '\n', '\r']) {
            let token = token.trim();
            if token.is_empty() || token == "." {
                continue;
            }
            if token.len() < 3 && !token.contains('.') && !token.contains(':') {
                continue;
            }
            // Loopback keywords identify no private host and stay readable.
            let lowered = token.to_ascii_lowercase();
            if matches!(
                lowered.as_str(),
                "localhost" | "127.0.0.1" | "::1" | "[::1]"
            ) {
                continue;
            }
            if let Some(host) = complete_host_keyword(token) {
                // Full hosts are replaced before structured rules so the host
                // is hidden entirely (no half-masked prefix left behind).
                masker.add_host(host);
            } else {
                // Partial keywords and single labels run after structured
                // rules so they cannot mask a prefix of a longer host/IP.
                masker.add_user(token);
            }
        }
    }
    masker
}

/// Select the `bangumi:` log lines around `diag.timestamp_ms`.
///
/// Returns `(lines, used_fallback)`. When the record has a timestamp and the
/// available logs carry parseable timestamps but none fall inside the record's
/// time window, the excerpt stays empty instead of pasting the newest
/// `bangumi:` lines — those would describe an unrelated anime and mislead the
/// bug report. A missing record timestamp (`timestamp_ms == 0`) or logs with
/// no parseable timestamps at all falls back to the most recent `bangumi:`
/// lines, and the caller labels that case explicitly.
#[cfg(test)]
fn select_diagnostic_log_lines(
    diag: &etlp_server::BangumiSyncDiagnostic,
    lines: &[String],
) -> (Vec<String>, bool) {
    let bangumi_lines: Vec<&String> = lines
        .iter()
        .filter(|line| line.to_ascii_lowercase().contains("bangumi:"))
        .collect();
    if bangumi_lines.is_empty() {
        return (Vec::new(), false);
    }

    let windowed: Vec<&String> = if diag.timestamp_ms == 0 {
        Vec::new()
    } else {
        let anchor = i64::try_from(diag.timestamp_ms).unwrap_or(i64::MAX);
        let low = anchor.saturating_sub(DIAGNOSTIC_LOG_WINDOW_BEFORE_MS);
        let high = anchor.saturating_add(DIAGNOSTIC_LOG_WINDOW_AFTER_MS);
        bangumi_lines
            .iter()
            .copied()
            .filter(|line| {
                parse_log_timestamp_ms(line)
                    .is_some_and(|ts| ts >= low && ts <= high)
            })
            .collect()
    };

    if !windowed.is_empty() {
        let start = windowed.len().saturating_sub(DIAGNOSTIC_LOG_MAX_LINES);
        let selected = windowed.get(start..).unwrap_or(&[]);
        return (selected.iter().map(|line| (*line).clone()).collect(), false);
    }

    // No line matched the window. With a real record timestamp and timestamped
    // logs the record simply has no matching excerpt, so return nothing.
    let has_timestamps = bangumi_lines
        .iter()
        .any(|line| parse_log_timestamp_ms(line).is_some());
    if diag.timestamp_ms != 0 && has_timestamps {
        return (Vec::new(), false);
    }

    let start = bangumi_lines
        .len()
        .saturating_sub(DIAGNOSTIC_LOG_FALLBACK_LINES);
    let selected = bangumi_lines.get(start..).unwrap_or(&[]);
    (selected.iter().map(|line| (*line).clone()).collect(), true)
}

/// Path of the `index`-th rotated log file (same naming scheme as
/// `etlp_logging`'s rotating writer: `.1`, `.2`, …; index 0 is the base file).
fn rotated_log_path(base: &Path, index: usize) -> PathBuf {
    if index == 0 {
        return base.to_path_buf();
    }
    let mut name = base.as_os_str().to_owned();
    name.push(format!(".{index}"));
    PathBuf::from(name)
}

/// Existing log files newest-first (`kiseki.log`, `kiseki.log.1`, …), capped
/// by the configured rotation count.
fn diagnostic_log_files(base: &Path, max_files: usize) -> Vec<PathBuf> {
    let max_files = etlp_logging::LogRotation::from_mb(
        etlp_logging::DEFAULT_MAX_SIZE_MB,
        max_files,
    )
    .max_files;
    (0..max_files)
        .map(|index| rotated_log_path(base, index))
        .filter(|path| path.is_file())
        .collect()
}

/// Best-effort first/last timestamp of a log file for skipping files whose
/// entire range lies outside the diagnostic window.
fn log_file_timestamp_bounds(path: &Path) -> (Option<i64>, Option<i64>) {
    let Ok(file) = etlp_core::open_regular_file(path) else {
        return (None, None);
    };
    let mut reader = std::io::BufReader::new(file);
    let mut first_line = String::new();
    let first =
        if std::io::BufRead::read_line(&mut reader, &mut first_line).is_ok() {
            parse_log_timestamp_ms(first_line.trim_end())
        } else {
            None
        };
    let last = std::fs::metadata(path)
        .ok()
        .and_then(|m| read_lines_before(path, m.len(), 1).ok())
        .and_then(|(_, lines, _)| lines.last().cloned())
        .and_then(|line| parse_log_timestamp_ms(&line));
    (first, last)
}

/// Collect the newest `max_lines` `bangumi:` lines across rotated files
/// (newest-first input), returned in chronological order.
fn collect_recent_bangumi_lines(
    files_newest_first: &[PathBuf],
    max_lines: usize,
) -> Vec<String> {
    let mut picked_newest_first: Vec<String> = Vec::new();
    for path in files_newest_first {
        let Ok(len) = std::fs::metadata(path).map(|m| m.len()) else {
            continue;
        };
        let Ok((_, lines, _)) =
            read_lines_before(path, len, DIAGNOSTIC_LOG_TAIL_LINES)
        else {
            continue;
        };
        for line in lines.iter().rev() {
            if line.to_ascii_lowercase().contains("bangumi:") {
                picked_newest_first.push(line.clone());
                if picked_newest_first.len() >= max_lines {
                    break;
                }
            }
        }
        if picked_newest_first.len() >= max_lines {
            break;
        }
    }
    picked_newest_first.reverse();
    picked_newest_first
}

/// Streaming twin of [`select_diagnostic_log_lines`] over the active log plus
/// its rotated siblings. Files are scanned oldest→newest so the time window
/// can span a rotation boundary; timestamp-less logs fall back to the newest
/// `bangumi:` lines with the fallback flag set.
fn select_diagnostic_log_files(
    diag: &etlp_server::BangumiSyncDiagnostic,
    files_newest_first: &[PathBuf],
) -> (Vec<String>, bool) {
    if files_newest_first.is_empty() {
        return (Vec::new(), false);
    }
    if diag.timestamp_ms == 0 {
        let picked = collect_recent_bangumi_lines(
            files_newest_first,
            DIAGNOSTIC_LOG_FALLBACK_LINES,
        );
        let used_fallback = !picked.is_empty();
        return (picked, used_fallback);
    }

    let anchor = i64::try_from(diag.timestamp_ms).unwrap_or(i64::MAX);
    let low = anchor.saturating_sub(DIAGNOSTIC_LOG_WINDOW_BEFORE_MS);
    let high = anchor.saturating_add(DIAGNOSTIC_LOG_WINDOW_AFTER_MS);
    let mut windowed: VecDeque<String> = VecDeque::new();
    let mut has_timestamped_log = false;

    // Scan newest→oldest from each file's tail so a recent record only touches
    // the last few chunks instead of linear-scanning a 50–200 MB active log.
    for path in files_newest_first {
        let (first_ts, last_ts) = log_file_timestamp_bounds(path);
        if first_ts.is_some() || last_ts.is_some() {
            has_timestamped_log = true;
        }
        if first_ts.is_some_and(|ts| ts > high) {
            continue;
        }
        if last_ts.is_some_and(|ts| ts < low) {
            break;
        }
        if scan_log_file_window_backwards(
            path,
            low,
            high,
            &mut windowed,
            &mut has_timestamped_log,
        ) {
            break;
        }
    }

    if !windowed.is_empty() {
        return (windowed.into_iter().collect(), false);
    }
    if has_timestamped_log {
        return (Vec::new(), false);
    }
    let picked = collect_recent_bangumi_lines(
        files_newest_first,
        DIAGNOSTIC_LOG_FALLBACK_LINES,
    );
    let used_fallback = !picked.is_empty();
    (picked, used_fallback)
}

/// Scan one log file backwards in `read_lines_before` chunks, pushing matched
/// `bangumi:` lines in the window to the front of `windowed` (chronological
/// order, capped to the newest `DIAGNOSTIC_LOG_MAX_LINES`). Returns `true`
/// once a timestamp older than `low` is observed so callers can stop scanning
/// even older files.
fn scan_log_file_window_backwards(
    path: &Path,
    low: i64,
    high: i64,
    windowed: &mut VecDeque<String>,
    has_timestamped_log: &mut bool,
) -> bool {
    if windowed.len() >= DIAGNOSTIC_LOG_MAX_LINES {
        return true;
    }
    let Ok(mut end) = std::fs::metadata(path).map(|m| m.len()) else {
        return false;
    };
    let mut reached_before_window = false;
    while end > 0 {
        let Ok((start, lines, _)) =
            read_lines_before(path, end, DIAGNOSTIC_LOG_TAIL_LINES)
        else {
            break;
        };
        if lines.is_empty() {
            break;
        }
        for line in lines.iter().rev() {
            let Some(ts) = parse_log_timestamp_ms(line) else {
                continue;
            };
            *has_timestamped_log = true;
            if ts > high {
                continue;
            }
            if ts < low {
                reached_before_window = true;
                break;
            }
            if line.to_ascii_lowercase().contains("bangumi:")
                && windowed.len() < DIAGNOSTIC_LOG_MAX_LINES
            {
                windowed.push_front(line.clone());
                // Early stop: scanning newest→oldest, the first
                // DIAGNOSTIC_LOG_MAX_LINES matches are exactly the
                // newest ones the report keeps; older lines in
                // the window would be discarded, so scanning on
                // (potentially the whole window of a huge log)
                // buys nothing. The scan runs on the blocking
                // pool (see `build_sync_diagnostic_markdown`) and
                // each page read is byte/line bounded.
                if windowed.len() >= DIAGNOSTIC_LOG_MAX_LINES {
                    return true;
                }
            }
        }
        if reached_before_window || start == 0 {
            break;
        }
        end = start;
    }
    reached_before_window
}

/// Normalize an optional diagnostic value to a trimmed, non-empty string.
fn diagnostic_value(value: Option<&str>) -> &str {
    value.map(str::trim).unwrap_or("")
}

/// Escape Markdown inline punctuation in diagnostic values so user-controlled
/// media titles cannot inject links, emphasis, or raw HTML into a report
/// pasted into a public issue. Newlines collapse to spaces for single-line
/// fields.
fn escape_markdown_inline(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 8);
    for ch in value.chars() {
        match ch {
            '\r' | '\n' => out.push(' '),
            '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '|' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

/// Escape free-form multi-line diagnostic text while preventing lines from
/// becoming blockquotes, headings, or list markers.
fn escape_markdown_block(value: &str) -> String {
    value
        .split('\n')
        .map(|raw_line| {
            let line = raw_line.trim_end_matches('\r');
            let leading = line.len() - line.trim_start().len();
            let trimmed = line.trim_start();
            let ordered_marker = {
                let digits =
                    trimmed.chars().take_while(|c| c.is_ascii_digit()).count();
                digits > 0
                    && matches!(
                        trimmed.chars().nth(digits),
                        Some('.') | Some(')')
                    )
            };
            // CommonMark setext headings / thematic breaks (`---`, `===`) and
            // plain rule lines must not inject block structure into the report.
            let setext_or_rule = !trimmed.is_empty()
                && (trimmed.chars().all(|c| c == '-')
                    || trimmed.chars().all(|c| c == '='));
            let mut escaped = escape_markdown_inline(line);
            if trimmed.starts_with('#')
                || trimmed.starts_with("- ")
                || trimmed.starts_with("+ ")
                || ordered_marker
                || setext_or_rule
            {
                escaped.insert(leading, '\\');
            }
            escaped
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Choose a backtick fence longer than any backtick run in `content`, so a
/// log line containing triple backticks cannot close the code block early.
fn markdown_fence(content: &str) -> String {
    let mut max_run = 0usize;
    let mut current = 0usize;
    for ch in content.chars() {
        if ch == '`' {
            current += 1;
            max_run = max_run.max(current);
        } else {
            current = 0;
        }
    }
    "`".repeat(max_run.saturating_add(1).max(3))
}

/// Source of `bangumi:` log lines for
/// [`build_diagnostic_markdown_with_source`].
enum DiagnosticLogSource<'a> {
    #[cfg(test)]
    Lines(&'a [String]),
    Files(&'a [PathBuf]),
}

/// Render the diagnostic Markdown for the record selected by `record_id`, or
/// the newest record carrying a diagnostic when `None`.
///
/// Every log line and free-form reason passes through the forced masking
/// pipeline, independent of `dev.mix_log`.
fn build_diagnostic_markdown_with_source(
    config: &Config,
    records: &[etlp_server::SyncRecord],
    record_id: Option<u64>,
    log_source: DiagnosticLogSource<'_>,
) -> Result<String, String> {
    let record = match record_id {
        Some(id) => {
            let Some(found) = records.iter().find(|r| r.id == id) else {
                return Err(format!("record_not_found:{id}"));
            };
            if found.bangumi_diagnostic.is_none() {
                return Err("record_has_no_diagnostic".to_owned());
            }
            found
        }
        None => records
            .iter()
            .find(|r| r.bangumi_diagnostic.is_some())
            .ok_or_else(|| "no_diagnostic_record".to_owned())?,
    };
    let Some(diag) = record.bangumi_diagnostic.as_ref() else {
        return Err("no_diagnostic_record".to_owned());
    };

    let masker = diagnostic_masker(config);
    let media_type = if diag.media_type.trim().is_empty() {
        if record.is_movie { "movie" } else { "episode" }
    } else {
        diag.media_type.trim()
    };
    let media_type = escape_markdown_inline(media_type);
    let episodes = if diag.episodes.is_empty() {
        "-".to_owned()
    } else {
        diag.episodes
            .iter()
            .map(|ep| format!("E{ep}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let season = diag
        .season_number
        .map(|s| s.to_string())
        .unwrap_or_else(|| "-".to_owned());
    let tmdb_id =
        escape_markdown_inline(diagnostic_value(diag.tmdb_id.as_deref()));
    let series_name = escape_markdown_inline(diag.series_name.trim());
    let original_title = diag
        .original_title
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(escape_markdown_inline);

    let mut lines: Vec<String> = Vec::new();
    lines.push("### Kiseki 同步诊断 / Sync Diagnostic".to_owned());
    lines.push(String::new());
    lines.push(format!("- 媒体名称 / Series: {series_name}"));
    if let Some(original) = original_title {
        lines.push(format!("- 原始标题 / Original title: {original}"));
    }
    lines.push(format!("- 媒体类型 / Media type: {media_type}"));
    lines.push(format!("- 季 / Season: {season}"));
    lines.push(format!("- 集 / Episodes: {episodes}"));
    if tmdb_id.is_empty() {
        lines.push(format!("- Emby TMDB ID: {DIAGNOSTIC_MISSING_TMDB_ID}"));
    } else {
        lines.push(format!("- Emby TMDB ID: {tmdb_id}"));
    }
    lines.push(format!(
        "- Emby 剧集首播日 / Series premiere: {}",
        escape_markdown_inline(or_placeholder(diagnostic_value(
            diag.emby_series_premiere.as_deref()
        )))
    ));
    lines.push(format!(
        "- Emby 本集播出日 / Episode air date: {}",
        escape_markdown_inline(or_placeholder(diagnostic_value(
            diag.emby_episode_air_date.as_deref()
        )))
    ));
    if let Some(value) = diag
        .tmdb_series_premiere
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        lines.push(format!(
            "- TMDB 剧集首播日 / Series premiere: {}",
            escape_markdown_inline(value)
        ));
    }
    if let Some(value) = diag
        .tmdb_episode_air_date
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        lines.push(format!(
            "- TMDB 本集播出日 / Episode air date: {}",
            escape_markdown_inline(value)
        ));
    }
    if diag.timestamp_ms > 0
        && let Ok(ms) = i64::try_from(diag.timestamp_ms)
        && let Some(dt) = chrono::DateTime::from_timestamp_millis(ms)
    {
        lines.push(format!(
            "- 记录时间 / Recorded at: {}",
            dt.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M:%S")
        ));
    }

    lines.push(String::new());
    lines.push("#### [bangumi] 配置上下文".to_owned());
    lines.push(format!(
        "- date_preference: {}",
        escape_markdown_inline(or_placeholder(diag.date_preference.trim()))
    ));
    lines.push(format!(
        "- genres: {}",
        escape_markdown_inline(or_placeholder(diag.genres.trim()))
    ));
    lines.push(format!(
        "- title_search_fallback: {}",
        diag.title_search_fallback
    ));
    lines.push(format!(
        "- history_follow_media_server: {}",
        diag.history_follow_media_server
    ));
    lines.push(format!("- subject_map_hit: {}", diag.subject_map_hit));

    lines.push(String::new());
    lines.push("#### 失败 / 未命中原因".to_owned());
    let reason = masker.mask(diag.reason.trim());
    if reason.is_empty() {
        lines.push("- (未记录原因 / no reason recorded)".to_owned());
    } else {
        lines.push(escape_markdown_block(reason.trim()));
    }

    lines.push(String::new());
    lines.push("#### kiseki.log 日志片段 (`bangumi:`)".to_owned());
    let (excerpt, used_fallback) = match log_source {
        #[cfg(test)]
        DiagnosticLogSource::Lines(lines) => {
            select_diagnostic_log_lines(diag, lines)
        }
        DiagnosticLogSource::Files(files) => {
            select_diagnostic_log_files(diag, files)
        }
    };
    let mut log_body: Vec<String> = Vec::new();
    if excerpt.is_empty() {
        log_body.push(
            "(未找到匹配时间窗的 bangumi: 日志 / no bangumi: log lines in the record window)"
                .to_owned(),
        );
    } else {
        if used_fallback {
            log_body.push(
                "(记录或日志缺少可用时间戳，以下为最近的 bangumi: 日志，可能包含与本次同步无关的内容 / record or log timestamps unavailable: showing the most recent bangumi: lines, which may be unrelated to this record)"
                    .to_owned(),
            );
        }
        for line in excerpt {
            log_body.push(masker.mask(&line));
        }
    }
    let log_content = log_body.join("\n");
    let fence = markdown_fence(&log_content);
    lines.push(format!("{fence}text"));
    lines.push(log_content);
    lines.push(fence);

    Ok(lines.join("\n"))
}

/// Test-facing wrapper that feeds in-memory log lines through the same Markdown
/// renderer used by the Tauri command's streaming rotated-file source.
#[cfg(test)]
fn build_diagnostic_markdown(
    config: &Config,
    records: &[etlp_server::SyncRecord],
    record_id: Option<u64>,
    log_lines: &[String],
) -> Result<String, String> {
    build_diagnostic_markdown_with_source(
        config,
        records,
        record_id,
        DiagnosticLogSource::Lines(log_lines),
    )
}

/// Render `value` or an em dash placeholder when it is empty.
fn or_placeholder(value: &str) -> &str {
    if value.is_empty() { "-" } else { value }
}

/// Build a sanitized Markdown diagnostic report for one recent sync record.
///
/// With `record_id = None` the newest record carrying a Bangumi diagnostic is
/// used (the Logs-page "copy latest failure" entry point).
#[tauri::command]
pub async fn build_sync_diagnostic_markdown(
    state: State<'_, GuiState>,
    record_id: Option<u64>,
) -> Result<String, String> {
    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    let records: Vec<etlp_server::SyncRecord> = state
        .sync_history
        .lock()
        .map(|buf| buf.iter().cloned().collect())
        .unwrap_or_default();
    let log_base = resolve_log_path(&state, None).ok();
    // Config load plus the backwards log scan are synchronous
    // file IO; keep them off the async runtime.
    tokio::task::spawn_blocking(move || {
        let config = load_or_default_config(&cfg_dir)?;
        let log_files = log_base
            .map(|base| diagnostic_log_files(&base, config.dev.log_max_files))
            .unwrap_or_default();
        build_diagnostic_markdown_with_source(
            &config,
            &records,
            record_id,
            DiagnosticLogSource::Files(&log_files),
        )
    })
    .await
    .map_err(|e| format!("diagnostic task failed: {e}"))?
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

/// Hard caps for one log page read (`tail_log` /
/// `read_log_before` and the diagnostic scan): the frontend asks
/// for 200 lines and the diagnostic scan for 2,000, so anything
/// beyond that is clamped instead of letting a caller pull an
/// unbounded page over IPC. The byte cap bounds a page of
/// pathologically long lines (or one huge line) the same way.
const LOG_PAGE_MAX_LINES: usize = 2_000;
const LOG_PAGE_MAX_BYTES: u64 = 4 * 1024 * 1024;

/// Read up to `max_lines` whole lines ending at byte offset `end`, scanning the
/// file backwards in fixed chunks so a multi-hundred-MB log is never fully
/// loaded. Returns `(start_offset, lines, offsets)` where bytes
/// `[start_offset, end)` exactly cover the returned lines (each line excludes
/// its trailing `\n`) and `offsets[i]` is the absolute byte offset in the file
/// where `lines[i]` starts. `start_offset == 0` means the file head was reached
/// (no older lines remain). Opened through the regular-file primitive (local
/// deviation), so a FIFO/device at the log path fails fast instead of blocking.
///
/// Bounds: `max_lines` is clamped to [`LOG_PAGE_MAX_LINES`] and
/// the scanned window to [`LOG_PAGE_MAX_BYTES`]; the backward
/// scan is linear (chunks are collected and joined once, newline
/// counting is incremental) instead of re-copying and
/// re-counting the whole buffer per chunk. A stale `end` past
/// the current file length (rotation/truncation between pages)
/// is clamped to the length instead of erroring. When the byte
/// cap truncates the window, a partial first line is dropped
/// (paging from the returned `start_offset` reaches it); a
/// window containing no complete line at all returns its tail
/// segment as one bounded line so paging can continue through
/// a single huge line.
fn read_lines_before(
    path: &std::path::Path,
    end: u64,
    max_lines: usize,
) -> std::io::Result<(u64, Vec<String>, Vec<u64>)> {
    use std::io::{Read as _, Seek as _, SeekFrom};

    const CHUNK: u64 = 64 * 1024;
    let max_lines = max_lines.min(LOG_PAGE_MAX_LINES);
    let mut file = etlp_core::open_regular_file(path)?;
    let end = end.min(file.metadata()?.len());
    if max_lines == 0 || end == 0 {
        return Ok((end, Vec::new(), Vec::new()));
    }

    let window_floor = end.saturating_sub(LOG_PAGE_MAX_BYTES);
    let mut start = end;
    let mut chunks: Vec<Vec<u8>> = Vec::new();
    let mut newline_count = 0usize;
    while start > window_floor {
        let read = CHUNK.min(start - window_floor);
        start -= read;
        file.seek(SeekFrom::Start(start))?;
        let mut chunk = vec![0u8; read as usize];
        file.read_exact(&mut chunk)?;
        newline_count += chunk.iter().filter(|&&b| b == b'\n').count();
        chunks.push(chunk);
        if newline_count > max_lines {
            break;
        }
    }
    // Join once, oldest chunk first: total work is linear in the
    // bounded window.
    let mut buf: Vec<u8> = Vec::with_capacity((end - start) as usize);
    for chunk in chunks.iter().rev() {
        buf.extend_from_slice(chunk);
    }

    // Whether `buf` begins mid-line: only possible when the scan
    // stopped before the file head. The byte before the window
    // decides; a read failure there is treated as mid-line (the
    // partial segment is dropped, never presented as whole).
    let starts_mid_line = if start == 0 {
        false
    } else {
        let mut prev = [0u8; 1];
        !(file.seek(SeekFrom::Start(start - 1)).is_ok()
            && file.read_exact(&mut prev).is_ok()
            && prev[0] == b'\n')
    };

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
    if starts_mid_line && lines.len() > 1 {
        lines.remove(0);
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
    let offsets: Vec<u64> = kept.iter().map(|&(o, _)| o).collect();
    Ok((start_offset, out, offsets))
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
    // File IO on the blocking pool: a bounded but still
    // multi-megabyte backward scan must not stall the async
    // runtime (and every other command) behind it.
    tokio::task::spawn_blocking(move || {
        let len = match std::fs::metadata(&log_path) {
            Ok(meta) => meta.len(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(serde_json::json!({
                    "lines": [],
                    "offsets": [],
                    "start_bytes": 0u64,
                    "next_bytes": 0u64,
                }));
            }
            Err(e) => return Err(format!("stat log file: {e}")),
        };
        let (start_bytes, lines, offsets) =
            read_lines_before(&log_path, len, max_lines)
                .map_err(|e| format!("read log file: {e}"))?;
        Ok(serde_json::json!({
            "lines": lines,
            "offsets": offsets,
            "start_bytes": start_bytes,
            "next_bytes": len,
        }))
    })
    .await
    .map_err(|e| format!("log tail task failed: {e}"))?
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
    if before_bytes == 0 {
        return Ok(serde_json::json!({
            "lines": [],
            "offsets": [],
            "start_bytes": 0u64,
        }));
    }
    tokio::task::spawn_blocking(move || {
        // A stale `before_bytes` past the (rotated/truncated)
        // file length is clamped inside `read_lines_before`;
        // a vanished file is an empty page, not an error.
        let (start_bytes, lines, offsets) =
            match read_lines_before(&log_path, before_bytes, max_lines) {
                Ok(page) => page,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    (0, Vec::new(), Vec::new())
                }
                Err(e) => return Err(format!("read log file: {e}")),
            };
        Ok(serde_json::json!({
            "lines": lines,
            "offsets": offsets,
            "start_bytes": start_bytes,
        }))
    })
    .await
    .map_err(|e| format!("log page task failed: {e}"))?
}

/// Upper bound (bytes) for one incremental log read. A single poll, a large
/// backlog after the window was hidden, or a rotation wrap must never pull an
/// entire large log file into memory and ship it over IPC.
const LOG_INCREMENTAL_READ_CAP_BYTES: u64 = 256 * 1024;

/// Read newly appended lines starting at `since_bytes` using a single
/// metadata call on the idle / missing-file fast paths (zero file opens
/// when the file does not exist or has not grown). The open goes through
/// the regular-file primitive (local deviation), so a FIFO/device swapped
/// in after the metadata check fails fast instead of blocking.
fn read_log_lines_since(
    log_path: &Path,
    since_bytes: u64,
) -> Result<(Vec<String>, Vec<u64>, u64), String> {
    use std::io::{Read as _, Seek as _, SeekFrom};

    let len = match std::fs::metadata(log_path) {
        Ok(meta) => meta.len(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok((Vec::new(), Vec::new(), 0));
        }
        Err(e) => return Err(format!("stat log file: {e}")),
    };

    // Truncation/rotation guard: if the file shrank below our cursor, restart.
    let from = if since_bytes > len { 0 } else { since_bytes };
    if from >= len {
        return Ok((Vec::new(), Vec::new(), len));
    }

    let mut file = match etlp_core::open_regular_file(log_path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok((Vec::new(), Vec::new(), 0));
        }
        Err(e) => return Err(format!("open log file: {e}")),
    };
    let actual_len = file
        .metadata()
        .map_err(|e| format!("stat log file: {e}"))?
        .len();
    let cursor = if since_bytes > actual_len {
        0
    } else {
        since_bytes
    };
    if cursor >= actual_len {
        return Ok((Vec::new(), Vec::new(), actual_len));
    }
    // Bound the read window: on rotation wrap (cursor restarted at 0) or a
    // large backlog while hidden, only read the newest LOG_INCREMENTAL_READ_CAP_BYTES.
    let start =
        if actual_len.saturating_sub(cursor) > LOG_INCREMENTAL_READ_CAP_BYTES {
            actual_len - LOG_INCREMENTAL_READ_CAP_BYTES
        } else {
            cursor
        };

    let read_limit = actual_len - start;
    file.seek(SeekFrom::Start(start))
        .map_err(|e| format!("seek log file: {e}"))?;
    let mut buf = Vec::with_capacity(read_limit as usize);
    (&file)
        .take(read_limit)
        .read_to_end(&mut buf)
        .map_err(|e| format!("read log file: {e}"))?;
    let read_len = buf.len() as u64;
    let next_bytes = if read_len == 0 {
        // The file shrank to or below `start` between metadata and read;
        // reset to 0 so the next poll detects the new file from its head.
        0
    } else {
        start + read_len
    };

    // When the window was advanced past the cursor the first chunk may be a
    // partial line; drop through the first newline so every returned line is
    // whole and its offset is exact.
    let mut base = start;
    if start > cursor {
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            buf.drain(..=pos);
            base = start + pos as u64 + 1;
        } else {
            return Ok((Vec::new(), Vec::new(), next_bytes));
        }
    }

    // Split raw bytes (not the lossy-decoded string) so offsets stay exact even
    // with CRLF endings or multi-byte UTF-8 sequences.
    let mut lines = Vec::new();
    let mut offsets = Vec::new();
    let mut line_start = 0usize;
    for (i, &b) in buf.iter().enumerate() {
        if b == b'\n' {
            let seg = &buf[line_start..i];
            let seg = seg.strip_suffix(b"\r").unwrap_or(seg);
            lines.push(String::from_utf8_lossy(seg).into_owned());
            offsets.push(base + line_start as u64);
            line_start = i + 1;
        }
    }
    if line_start < buf.len() {
        let seg = &buf[line_start..];
        let seg = seg.strip_suffix(b"\r").unwrap_or(seg);
        lines.push(String::from_utf8_lossy(seg).into_owned());
        offsets.push(base + line_start as u64);
    }
    Ok((lines, offsets, next_bytes))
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
    let log_path = resolve_log_path(&state, path)?;
    let (lines, offsets, next_bytes) = tokio::task::spawn_blocking(move || {
        read_log_lines_since(&log_path, since_bytes)
    })
    .await
    .map_err(|e| format!("log tail task failed: {e}"))??;

    Ok(serde_json::json!({
        "lines": lines,
        "offsets": offsets,
        "next_bytes": next_bytes,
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
    let handle = state
        .log_handle
        .lock()
        .map_err(|e| format!("lock log_handle: {e}"))?
        .clone();
    // Truncation may wait on UAC for an elevated truncate:
    // blocking pool, never an executor worker. No lock guards
    // this command (concurrent clears are idempotent), so
    // there is no guard to ride into the closure.
    tokio::task::spawn_blocking(move || {
        clear_log_target(&target, &app_log, handle.as_deref())
    })
    .await
    .map_err(|e| format!("clear log file task failed: {e}"))?
}

/// Synchronous core of [`clear_log_file`], also used by
/// [`clear_cache`] inside its guard-holding blocking segment.
/// Must only run on the blocking pool: the elevated truncate
/// fallback waits on UAC.
fn clear_log_target(
    target: &Path,
    app_log: &Path,
    handle: Option<&etlp_logging::LogHandle>,
) -> Result<(), String> {
    // The app log: clear it through the logger so the in-process write cursor is
    // reset in lock-step with the truncation.
    if target == app_log
        && let Some(handle) = handle
    {
        match handle.clear_log_file() {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                crate::elevated_fs::truncate_file(target).map_err(
                    |elevated| {
                        log_clear_elevation_error(
                            target,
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
                    target,
                    "clear_app_log_handle",
                    &e,
                ));
            }
        }
    }

    // Any other file (or a missing logger handle): a plain truncate is enough,
    // since no in-process handle holds a stale cursor into it.
    truncate_log_file_with_diagnostics(
        target,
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
    let log_path = state
        .log_file
        .lock()
        .map_err(|e| format!("lock log_file: {e}"))?
        .clone();
    // The directory creation may wait on UAC (elevated
    // fallback) and the opener launches a shell process: both
    // belong on the blocking pool.
    tokio::task::spawn_blocking(move || {
        use tauri_plugin_opener::OpenerExt as _;
        let dir = log_path
            .parent()
            .ok_or_else(|| "log file has no parent directory".to_owned())?;
        crate::elevated_fs::create_dir_all(dir)
            .map_err(|e| format!("create log dir: {e}"))?;
        app.opener()
            .open_path(dir.to_string_lossy(), None::<&str>)
            .map_err(|e| format!("open folder: {e}"))
    })
    .await
    .map_err(|e| format!("open log folder task failed: {e}"))?
}

// ── File picker ────────────────────────────────────────────────────────────────

/// Open a native file-picker and return the selected path as a string.
///
/// Returns `None` when the user cancels.
#[tauri::command]
pub async fn pick_player_path(
    app: tauri::AppHandle,
) -> Result<Option<String>, String> {
    // Blocking dialog: waits for the user, so it belongs on
    // the blocking pool, not an executor worker.
    tokio::task::spawn_blocking(move || {
        use tauri_plugin_dialog::DialogExt as _;
        let path = app
            .dialog()
            .file()
            .set_title("选择播放器可执行文件")
            .blocking_pick_file();
        path.map(|p| p.to_string())
    })
    .await
    .map_err(|e| format!("pick player path task failed: {e}"))
}

/// Open a native folder-picker dialog and return the chosen directory path.
#[tauri::command]
pub async fn pick_folder(
    app: tauri::AppHandle,
) -> Result<Option<String>, String> {
    // Blocking dialog: waits for the user, so it belongs on
    // the blocking pool, not an executor worker.
    tokio::task::spawn_blocking(move || {
        use tauri_plugin_dialog::DialogExt as _;
        let path = app
            .dialog()
            .file()
            .set_title("选择下载目录")
            .blocking_pick_folder();
        path.map(|p| p.to_string())
    })
    .await
    .map_err(|e| format!("pick folder task failed: {e}"))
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

/// What occupies a cache-tree path, from a single
/// `symlink_metadata` (never following the final component).
/// Classification errors are propagated by callers that delete:
/// the previous shape check treated a failed Windows reparse
/// stat as "not a reparse point" and recursed through junctions
/// whose metadata could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CacheEntry {
    /// Symlink/junction/reparse point: remove the link itself,
    /// never recurse into its target. `dir` selects `remove_dir`
    /// vs `remove_file` on Windows.
    Reparse {
        dir: bool,
    },
    Dir,
    File {
        len: u64,
    },
    /// FIFO/socket/device/etc.: unlink only, never open.
    Other,
}

fn classify_cache_entry(path: &Path) -> std::io::Result<Option<CacheEntry>> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0010;
        let attrs = meta.file_attributes();
        if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Ok(Some(CacheEntry::Reparse {
                dir: attrs & FILE_ATTRIBUTE_DIRECTORY != 0,
            }));
        }
    }
    let file_type = meta.file_type();
    Ok(Some(if file_type.is_symlink() {
        CacheEntry::Reparse { dir: false }
    } else if file_type.is_dir() {
        CacheEntry::Dir
    } else if file_type.is_file() {
        CacheEntry::File { len: meta.len() }
    } else {
        CacheEntry::Other
    }))
}

/// Recursively sum the byte size of every regular file under `dir`, skipping
/// `exclude` (and anything beneath it) and never following
/// symlinks/junctions.
///
/// Missing directories contribute zero so a fresh install reports no cache.
/// `exclude` keeps config backups out of the cache total even if they were ever
/// nested inside the cache tree. Sizing is best-effort: entries
/// that cannot be classified contribute zero rather than being
/// followed.
fn dir_size(dir: &std::path::Path, exclude: Option<&std::path::Path>) -> u64 {
    if !matches!(classify_cache_entry(dir), Ok(Some(CacheEntry::Dir))) {
        return 0;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        if exclude.is_some_and(|ex| path == ex) {
            continue;
        }
        match classify_cache_entry(&path) {
            Ok(Some(CacheEntry::Dir)) => total += dir_size(&path, exclude),
            Ok(Some(CacheEntry::File { len })) => total += len,
            _ => {}
        }
    }
    total
}

/// Total clearable cache size: the log files plus everything under `cache/`.
#[tauri::command]
pub async fn get_cache_size(state: State<'_, GuiState>) -> Result<u64, String> {
    let logs = cache_log_paths(&state)?;
    let cache = platform::cache_dir();
    let backup = platform::backup_dir();
    tokio::task::spawn_blocking(move || {
        let mut total: u64 = logs
            .iter()
            .filter_map(|p| std::fs::metadata(p).ok())
            .map(|m| m.len())
            .sum();
        if let Some(cache) = cache {
            // Config backups are not cache — never count them.
            total += dir_size(&cache, backup.as_deref());
        }
        total
    })
    .await
    .map_err(|e| format!("cache size task failed: {e}"))
}

fn remove_reparse_entry(path: &Path, dir: bool) -> std::io::Result<()> {
    // Directory symlinks and NTFS junctions require `remove_dir`
    // on Windows; `remove_file` returns ERROR_ACCESS_DENIED.
    // Either call removes only the link, never its target.
    #[cfg(target_os = "windows")]
    {
        if dir {
            std::fs::remove_dir(path)
        } else {
            std::fs::remove_file(path)
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = dir;
        std::fs::remove_file(path)
    }
}

/// Returns `true` when `dir` contains any reparse point/symlink
/// or `backup`, or when that cannot be proven. Used to refuse
/// `elevated_fs::remove_dir_all` before prompting for UAC: the
/// elevated script revalidates reparse points itself (this
/// pre-check cannot cover a junction swap during the prompt),
/// but it knows nothing about `backup`, and prompting for a
/// delete that is already known to abort helps no one. Every
/// uncertainty — unreadable directory, failed entry, failed
/// classification — fails closed as "protected".
fn dir_has_protected_entry(dir: &Path, backup: Option<&Path>) -> bool {
    if backup.is_some_and(|ex| ex.starts_with(dir)) {
        return true;
    }
    if !matches!(classify_cache_entry(dir), Ok(Some(CacheEntry::Dir))) {
        return true;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return true;
    };
    for entry in entries {
        let Ok(entry) = entry else {
            return true;
        };
        let path = entry.path();
        if backup.is_some_and(|ex| path == ex) {
            return true;
        }
        match classify_cache_entry(&path) {
            Ok(Some(CacheEntry::Dir)) => {
                if dir_has_protected_entry(&path, backup) {
                    return true;
                }
            }
            Ok(Some(CacheEntry::File { .. } | CacheEntry::Other)) => {}
            // Reparse point, vanished mid-scan (shape unknown),
            // or classification failure: protected.
            _ => return true,
        }
    }
    false
}

/// Whether the elevated delete may be requested for `path`:
/// still a plain directory right now, with no protected entry
/// anywhere beneath it. This only gates the UAC prompt; the
/// elevated script rechecks the root and every descendant
/// immediately before deleting, since the tree can change
/// while the prompt is up.
fn elevated_dir_delete_allowed(path: &Path, backup: Option<&Path>) -> bool {
    matches!(classify_cache_entry(path), Ok(Some(CacheEntry::Dir)))
        && !dir_has_protected_entry(path, backup)
}

/// Delete every entry under `cache` (preserving `backup`) while summing the
/// bytes freed in the same pass. Returns `(freed, errors)`.
///
/// A missing cache directory is success (nothing to clear);
/// any other failure to enumerate or classify is reported, not
/// swallowed as an empty cache. Symlinks/junctions are removed
/// as links and never recursed into, including a reparse point
/// at the cache root itself, which is refused outright.
fn clear_cache_tree(cache: &Path, backup: Option<&Path>) -> (u64, Vec<String>) {
    let mut freed = 0u64;
    let mut errors = Vec::new();
    match classify_cache_entry(cache) {
        Ok(None) => return (0, errors),
        Ok(Some(CacheEntry::Dir)) => {}
        Ok(Some(_)) => {
            errors.push(format!(
                "{}: cache path is not a directory; refusing to clear through it",
                cache.display()
            ));
            return (0, errors);
        }
        Err(e) => {
            errors.push(format!("{}: {e}", cache.display()));
            return (0, errors);
        }
    }
    let entries = match std::fs::read_dir(cache) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return (0, errors);
        }
        Err(e) => {
            errors.push(format!("{}: {e}", cache.display()));
            return (0, errors);
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                errors.push(format!("{}: {e}", cache.display()));
                continue;
            }
        };
        let path = entry.path();
        if backup.is_some_and(|ex| path == ex) {
            continue;
        }
        match classify_cache_entry(&path) {
            Ok(None) => {}
            Err(e) => errors.push(format!("{}: {e}", path.display())),
            Ok(Some(CacheEntry::Reparse { dir })) => {
                if let Err(e) = remove_reparse_entry(&path, dir) {
                    errors.push(format!("{}: {e}", path.display()));
                }
            }
            Ok(Some(CacheEntry::Dir)) => {
                let mut dir_freed = 0u64;
                match remove_dir_tree(&path, backup, &mut dir_freed) {
                    Ok(true) => {
                        // A nested backup directory was preserved inside `path`.
                        freed += dir_freed;
                    }
                    Ok(false) => {
                        freed += dir_freed;
                        // Re-classify before removing the now-empty
                        // directory: if it was swapped for a link
                        // mid-clear, remove only the link.
                        match classify_cache_entry(&path) {
                            Ok(None) => {}
                            Ok(Some(CacheEntry::Reparse { dir })) => {
                                if let Err(e) = remove_reparse_entry(&path, dir)
                                {
                                    errors.push(format!(
                                        "{}: {e}",
                                        path.display()
                                    ));
                                }
                            }
                            Ok(Some(CacheEntry::Dir)) => {
                                if let Err(e) = std::fs::remove_dir(&path) {
                                    if e.kind()
                                        == std::io::ErrorKind::PermissionDenied
                                        && elevated_dir_delete_allowed(
                                            &path, backup,
                                        )
                                    {
                                        if let Err(elevated_err) =
                                            crate::elevated_fs::remove_dir_all(
                                                &path,
                                            )
                                        {
                                            errors.push(format!(
                                                "{}: {e}; elevated: {elevated_err}",
                                                path.display()
                                            ));
                                        }
                                    } else {
                                        errors.push(format!(
                                            "{}: {e}",
                                            path.display()
                                        ));
                                    }
                                }
                            }
                            Ok(Some(_)) => errors.push(format!(
                                "{}: changed shape during cache clear",
                                path.display()
                            )),
                            Err(e) => {
                                errors.push(format!("{}: {e}", path.display()))
                            }
                        }
                    }
                    Err(e) => {
                        if e.kind() == std::io::ErrorKind::PermissionDenied
                            && elevated_dir_delete_allowed(&path, backup)
                        {
                            let remaining = dir_size(&path, backup);
                            match crate::elevated_fs::remove_dir_all(&path) {
                                Ok(()) => freed += dir_freed + remaining,
                                Err(elevated_err) => {
                                    freed += dir_freed;
                                    errors.push(format!(
                                        "{}: {e}; elevated: {elevated_err}",
                                        path.display()
                                    ));
                                }
                            }
                        } else {
                            freed += dir_freed;
                            errors.push(format!("{}: {e}", path.display()));
                        }
                    }
                }
            }
            Ok(Some(entry_kind)) => {
                let size = match entry_kind {
                    CacheEntry::File { len } => len,
                    _ => 0,
                };
                match std::fs::remove_file(&path) {
                    Ok(()) => freed += size,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::PermissionDenied =>
                    {
                        match crate::elevated_fs::remove_file(&path) {
                            Ok(()) => freed += size,
                            Err(elevated_err) => errors.push(format!(
                                "{}: {e}; elevated: {elevated_err}",
                                path.display()
                            )),
                        }
                    }
                    Err(e) => errors.push(format!("{}: {e}", path.display())),
                }
            }
        }
    }
    (freed, errors)
}

/// Recursively delete the contents of `dir`, summing deleted file bytes as it
/// goes. Returns `Ok(true)` when a nested `backup` directory was preserved so
/// callers leave its ancestor directories intact.
///
/// No-follow: `dir` itself and every child are classified from
/// `symlink_metadata` immediately before use, and a directory
/// swapped for a symlink/junction since enumeration is removed
/// as a link instead of being recursed into. (A swap landing
/// between the final classification and `read_dir` remains
/// theoretically possible with path-based std APIs; the
/// classification error path no longer treats an unreadable
/// reparse point as a plain directory.)
fn remove_dir_tree(
    dir: &Path,
    backup: Option<&Path>,
    freed: &mut u64,
) -> std::io::Result<bool> {
    match classify_cache_entry(dir)? {
        None => return Ok(false),
        Some(CacheEntry::Dir) => {}
        Some(CacheEntry::Reparse { dir: link_dir }) => {
            remove_reparse_entry(dir, link_dir)?;
            return Ok(false);
        }
        Some(_) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{} is not a directory", dir.display()),
            ));
        }
    }
    let mut preserved_backup = false;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if backup.is_some_and(|ex| path == ex) {
            preserved_backup = true;
            continue;
        }
        match classify_cache_entry(&path)? {
            None => {}
            Some(CacheEntry::Reparse { dir: link_dir }) => {
                remove_reparse_entry(&path, link_dir)?;
            }
            Some(CacheEntry::Dir) => {
                let child_preserved = remove_dir_tree(&path, backup, freed)?;
                if child_preserved {
                    preserved_backup = true;
                } else {
                    // Re-classify before `remove_dir` for the
                    // same swap reason as in `clear_cache_tree`.
                    match classify_cache_entry(&path)? {
                        None => {}
                        Some(CacheEntry::Dir) => {
                            std::fs::remove_dir(&path)?;
                        }
                        Some(CacheEntry::Reparse { dir: link_dir }) => {
                            remove_reparse_entry(&path, link_dir)?;
                        }
                        Some(_) => {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                format!(
                                    "{} changed shape during cache clear",
                                    path.display()
                                ),
                            ));
                        }
                    }
                }
            }
            Some(entry_kind) => {
                let size = match entry_kind {
                    CacheEntry::File { len } => len,
                    _ => 0,
                };
                std::fs::remove_file(&path)?;
                *freed += size;
            }
        }
    }
    Ok(preserved_backup)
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
    // Lifecycle before clear_cache_lock (lock order), held
    // for the whole clear: the stopped-service check below
    // is only sound if start/stop/restart/ensure/port-switch
    // (all lifecycle holders) cannot interleave with the
    // log truncation + tree delete. Both owned guards ride
    // into each blocking closure (log truncation, then tree
    // delete), so a dropped clear future cannot release them
    // while a detached elevated truncate/delete still waits
    // on UAC. Concurrent clears still serialize on
    // clear_cache_lock (no double UAC).
    let lifecycle_guard = state.lifecycle_lock.clone().lock_owned().await;
    let clear_guard = state.clear_cache_lock.clone().lock_owned().await;
    let mut guards = (lifecycle_guard, clear_guard);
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
    let log_handle = state
        .log_handle
        .lock()
        .map_err(|e| format!("lock log_handle: {e}"))?
        .clone();
    let log_paths = cache_log_paths(&state)?;
    // Log truncation as a guard-holding blocking segment: an
    // elevated truncate waits on UAC, which must neither stall
    // an executor worker nor outlive the locks above if this
    // future is dropped.
    let (log_result, held) = match spawn_blocking_holding(guards, move || {
        let mut freed = 0u64;
        let mut errors: Vec<String> = Vec::new();
        for path in &log_paths {
            let size = match std::fs::metadata(path) {
                Ok(meta) => meta.len(),
                Err(_) => continue, // missing file → nothing to clear
            };
            let result = if *path == app_log {
                clear_log_target(path, &app_log, log_handle.as_deref())
            } else {
                truncate_log_file_with_diagnostics(
                    path,
                    "open_cache_log_file",
                    "truncate_cache_log_file",
                )
            };
            match result {
                Ok(()) => freed += size,
                Err(e) => errors.push(format!("{}: {e}", path.display())),
            }
        }
        (freed, errors)
    })
    .await
    {
        Ok(pair) => pair,
        Err(e) => (
            (0, vec![format!("clear cache log task failed: {e}")]),
            // Closure died with the guards; re-acquire in lock
            // order so the tree delete below stays serialized
            // against start/clear.
            (
                state.lifecycle_lock.clone().lock_owned().await,
                state.clear_cache_lock.clone().lock_owned().await,
            ),
        ),
    };
    guards = held;
    let (log_freed, log_errors) = log_result;
    freed += log_freed;
    errors.extend(log_errors);
    if let Some(cache) = platform::cache_dir() {
        // `clear_cache_tree` classifies the root without
        // following it: missing is success, a symlink/junction
        // or file at the cache path is reported instead of
        // being cleared through (or silently skipped).
        // Clear the cache tree entry-by-entry, preserving config backups: they
        // are not cache and must survive a cache clear (they live under
        // `backup/`, but skip the dir explicitly so the guarantee holds even if
        // that ever moves under `cache/`). Size is accumulated during the
        // single removal pass instead of a separate pre-delete scan.
        let backup = platform::backup_dir();
        let (tree_result, _guards) =
            match spawn_blocking_holding(guards, move || {
                clear_cache_tree(&cache, backup.as_deref())
            })
            .await
            {
                Ok(pair) => pair,
                Err(e) => (
                    (0, vec![format!("clear cache task failed: {e}")]),
                    // Closure died with the guards; re-acquire
                    // in lock order so the error path below
                    // stays serialized against start/clear.
                    (
                        state.lifecycle_lock.clone().lock_owned().await,
                        state.clear_cache_lock.clone().lock_owned().await,
                    ),
                ),
            };
        let (delta, tree_errors) = tree_result;
        freed += delta;
        errors.extend(tree_errors);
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
    // Directory scan is sync IO: off the executor, like the
    // other backup commands.
    tokio::task::spawn_blocking(crate::backup::list_backups)
        .await
        .map_err(|e| format!("list config backups task failed: {e}"))?
}

/// Create a timestamped backup of the current config; returns the new entry.
///
/// The underlying I/O is synchronous (zip + write); `spawn_blocking` keeps
/// it off the async executor thread so the Tokio runtime stays responsive.
#[tauri::command]
pub async fn backup_config(
    state: State<'_, GuiState>,
) -> Result<crate::backup::BackupEntry, String> {
    // Local deviation (config-writer closure): a missing config is
    // materialized below, and the backup must snapshot a config that
    // no concurrent writer is mid-way through replacing.
    let mut cfg_guard = state.config_lock.clone().lock_owned().await;
    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    // Never parse the existing config here: backup is a recovery path for
    // corrupt files and must archive the raw bytes. Only a missing config is
    // materialized statefully so its sentinel/poll reconciliation still runs.
    if etlp_config::config_genuinely_missing(&cfg_dir) {
        let (load_result, guard) =
            load_or_create_config_with_state(&state, cfg_guard, &cfg_dir).await;
        cfg_guard = guard;
        match load_result {
            Ok((_config, cleanup)) => {
                if let Some(e) = cleanup {
                    warn!(
                        "trakt credential cleanup failed (continuing with backup): {e}"
                    );
                }
            }
            Err(e) => {
                warn!(
                    "stateful config materialization before backup failed: {e}"
                );
                // The stateful helper can fail before publishing defaults
                // (e.g. data dir unavailable). Materialize the default here
                // while still observing the effective Client ID so any
                // active device-auth poll for the previous ID is
                // cancelled, without advancing the tracker past a
                // known change whose legacy-token gate is still owed.
                if etlp_config::config_genuinely_missing(&cfg_dir) {
                    // Same intent capture as every materializing
                    // caller: fixed at this missing check, before
                    // the template read inside the write. The
                    // write may wait on UAC (elevated copy), so
                    // it runs on the blocking pool with the
                    // guard inside the closure.
                    let write_dir = cfg_dir.clone();
                    let (next_result, guard) = match spawn_blocking_holding(
                        cfg_guard,
                        move || -> Result<String, String> {
                            let path = write_dir.join("config.toml");
                            write_default_config(
                                &path,
                                DefaultConfigIntent::MaterializeMissing,
                            )?;
                            // Read the file that was actually
                            // published instead of assuming
                            // built-in defaults; fall back only
                            // if that read/parse fails.
                            let defaults = load_or_default_config(&write_dir)
                                .unwrap_or_else(|_| {
                                    Config::with_defaults(path)
                                });
                            Ok(effective_trakt_client_id(&defaults))
                        },
                    )
                    .await
                    {
                        Ok(pair) => pair,
                        Err(e) => (
                            Err(format!(
                                "materialize config before backup task failed: {e}"
                            )),
                            state.config_lock.clone().lock_owned().await,
                        ),
                    };
                    cfg_guard = guard;
                    let next = next_result?;
                    observe_trakt_effective_client_id_without_adoption(
                        &state, &next,
                    );
                }
            }
        }
    }
    // Guard rides into the blocking closure: a dropped
    // backup future must not release config_lock while the
    // detached zip snapshot still reads the config, or a
    // concurrent writer could land mid-snapshot.
    let (entry, _cfg_guard) =
        spawn_blocking_holding(cfg_guard, crate::backup::create_backup)
            .await
            .map_err(|e| format!("backup task panicked: {e}"))?;
    let entry = entry?;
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
    // Serialize the backup restore + marker/token reconciliation + reload with
    // every other config writer and Trakt device-auth entry point.
    let cfg_guard = state.config_lock.clone().lock_owned().await;
    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    // Read and validate the backup before writing anything: the
    // legacy-token gate for a known Client ID change must be
    // recorded before the restored config lands, or a crash in
    // between would leave the new ID on disk with no gate and a
    // restart would seed the tracker from it. Gate failure
    // aborts the restore with the current config untouched.
    let path_clone = path.clone();
    let (read_result, cfg_guard) =
        spawn_blocking_holding(cfg_guard, move || {
            crate::backup::read_validated_backup(&path_clone)
        })
        .await
        .map_err(|e| format!("restore task panicked: {e}"))?;
    let (body, restored) = read_result?;
    let token_path = platform::data_dir()
        .map(|dir| dir.join(etlp_sync::TraktApi::TOKEN_FILE_NAME));
    let mut cfg_guard = write_config_after_trakt_gate(
        &state,
        &cfg_dir,
        token_path.as_deref(),
        &restored,
        cfg_guard,
        move |guard| async move {
            // Guard inside the blocking closure: dropping
            // this future while the elevated copy waits on
            // UAC must not release config_lock under the
            // detached write (a concurrent update/restore/
            // reset would otherwise land first and then be
            // overwritten by this restore).
            let (result, guard) = spawn_blocking_holding(guard, move || {
                crate::backup::write_restored_config(&body)
            })
            .await
            .map_err(|e| format!("restore task panicked: {e}"))?;
            result.map(|()| guard)
        },
    )
    .await?;
    debug!(path = %path, "config restored from backup");
    // A restored config may carry a different Trakt Client ID, which makes
    // the cached token unusable. Reconcile before reloading the server, and
    // surface a cleanup failure instead of leaving a stale token behind. The
    // unknown-baseline marker is intentionally left to reconciliation: it is
    // only cleared after token invalidation succeeds, and only when the
    // effective Client ID actually differs from the recorded baseline.
    let mut errors = Vec::new();
    let (reconcile_result, guard) =
        reconcile_trakt_client_id(&state, cfg_guard, &restored).await;
    cfg_guard = guard;
    if let Err(e) = reconcile_result {
        warn!("trakt credential reconciliation failed after restore: {e}");
        errors.push(format!("reconcile trakt credentials: {e}"));
    }
    // Push the restored config into a running server, if any. The backup
    // was validated as a Config and for proxy legality before
    // overwriting, so this reload can only fail operationally (e.g.
    // port rebind) or on a hand edit that landed after the write.
    // Local deviation: config_lock is already held above, so use the
    // locked reload instead of re-acquiring it.
    let (reload_result, _cfg_guard) =
        reload_config_locked(&state, cfg_guard).await;
    if let Err(e) = reload_result {
        errors.push(format!("apply restored config: {e}"));
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

/// Delete a backup archive at `path`.
#[tauri::command]
pub async fn delete_config_backup(
    state: State<'_, GuiState>,
    path: String,
) -> Result<(), String> {
    // Serialize with backup/restore/reset under config_lock:
    // deleting the archive a restore is reading (or one a
    // backup just created) must not interleave with them. The
    // delete may wait on UAC (elevated fallback), so it runs
    // on the blocking pool with the owned guard inside the
    // closure.
    let cfg_guard = state.config_lock.clone().lock_owned().await;
    let delete_path = path.clone();
    let (result, _cfg_guard) = spawn_blocking_holding(cfg_guard, move || {
        crate::backup::delete_backup(&delete_path)
    })
    .await
    .map_err(|e| format!("delete config backup task failed: {e}"))?;
    result?;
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
    // Serialize the default-config write + marker/token reconciliation +
    // reload with every other config writer and Trakt device-auth entry point.
    let cfg_guard = state.config_lock.clone().lock_owned().await;
    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    let config_path = etlp_config::existing_config_path(&cfg_dir)
        .unwrap_or_else(|| cfg_dir.join("config.toml"));
    // Fix the write intent at this existence check, before the
    // template read and the legacy-token gate below: resetting a
    // config that existed overwrites it, while resetting with no
    // config materializes one — and a config that appears during
    // the template read/gate is adopted with the unknown-baseline
    // sentinel, never overwritten by defaults. A present but
    // invalid shape is not genuinely missing, so it takes the
    // overwrite path and surfaces its write error instead of
    // being sentinel-marked as a fresh install.
    let intent = if etlp_config::config_genuinely_missing(&cfg_dir) {
        DefaultConfigIntent::MaterializeMissing
    } else {
        DefaultConfigIntent::OverwriteExisting
    };
    // Resolve and parse the exact template that will be written
    // first: the legacy-token gate for a known Client ID change
    // must be recorded before the reset config lands (same crash
    // window as restore), and gate failure aborts the reset with
    // the current config untouched.
    let template = default_config_template();
    let fresh = parse_default_template_config(&config_path, &template)?;
    let token_path = platform::data_dir()
        .map(|dir| dir.join(etlp_sync::TraktApi::TOKEN_FILE_NAME));
    let mut cfg_guard = write_config_after_trakt_gate(
        &state,
        &cfg_dir,
        token_path.as_deref(),
        &fresh,
        cfg_guard,
        move |guard| async move {
            // Same detached-write closure as restore: the
            // reset write may wait on UAC, so config_lock
            // rides inside the blocking closure.
            let (result, guard) = spawn_blocking_holding(guard, move || {
                crate::backup::reset_config(&template, intent)
            })
            .await
            .map_err(|e| format!("reset task panicked: {e}"))?;
            result.map(|()| guard)
        },
    )
    .await?;
    debug!("config reset to default");
    // Resetting drops any personal Trakt Client ID; drop its cached token too
    // and surface cleanup failures before refreshing the running server. The
    // unknown-baseline marker is cleared by reconciliation only after token
    // invalidation succeeds. Re-read the published config for
    // reconciliation: materializing a missing config can adopt a
    // file that appeared in the meantime instead of the template.
    let fresh = load_or_default_config(&cfg_dir)?;
    // Materializing a missing config can adopt a file that
    // appeared in the meantime (see above); if that file carries
    // an illegal enabled proxy, surface it without reconciling
    // credentials or reloading it into the running server. The
    // template itself was validated before the write.
    if let Err(e) = validate_enabled_proxy_config(&fresh) {
        return Err(format!("apply reset config: {e}"));
    }
    let mut errors = Vec::new();
    let (reconcile_result, guard) =
        reconcile_trakt_client_id(&state, cfg_guard, &fresh).await;
    cfg_guard = guard;
    if let Err(e) = reconcile_result {
        warn!("trakt credential reconciliation failed after reset: {e}");
        errors.push(format!("reconcile trakt credentials: {e}"));
    }
    // Local deviation: config_lock is already held above.
    let (reload_result, _cfg_guard) =
        reload_config_locked(&state, cfg_guard).await;
    if let Err(e) = reload_result {
        errors.push(format!("apply reset config: {e}"));
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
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

/// Minimum gap between progress event frames for the download and extract
/// phases, so a fast transfer/archive cannot flood the event channel.
const UPDATE_PROGRESS_INTERVAL: std::time::Duration =
    std::time::Duration::from_millis(120);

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
/// proxy settings and certificate-verification flag.
///
/// The config is read on every call, so toggling the proxy switch takes effect
/// immediately without restarting the app. The standard [`etlp_core::UA_KISEKI`]
/// user agent is always used — callers must not hand-craft one.
fn build_proxied_http_client() -> Result<HttpClient, String> {
    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    let config = load_config_for_network_client(&cfg_dir)?;
    build_gui_http_client(&config, !config.dev.skip_certificate_verify)
}

fn build_gui_http_client(
    config: &Config,
    cert_verify: bool,
) -> Result<HttpClient, String> {
    validate_enabled_proxy_config(config)?;
    HttpClientBuilder::new()
        .proxy_http(config.dev.proxy_http.clone())
        .proxy_https(config.dev.proxy_https.clone())
        .proxy_enabled(config.dev.proxy_enabled)
        .cert_verify(cert_verify)
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| format!("build http client: {e}"))
}

/// HTTP client for update metadata/checks/install resolution.
///
/// Always enforces TLS certificate verification, regardless of
/// `dev.skip_certificate_verify` (which exists for self-signed media servers
/// only and must never weaken update downloads).
fn build_updater_http_client() -> Result<HttpClient, String> {
    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    let config = load_config_for_network_client(&cfg_dir)?;
    build_gui_http_client(&config, true)
}

/// Download client for update assets; always enforces TLS verification.
fn build_updater_download_client() -> Result<reqwest::Client, String> {
    let cfg_dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    let config = load_config_for_network_client(&cfg_dir)?;
    validate_enabled_proxy_config(&config)?;
    build_media_download_client(
        config.dev.proxy_http.clone(),
        config.dev.proxy_https.clone(),
        config.dev.proxy_enabled,
        true,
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

/// Absolute ceiling on a downloaded update asset (2 GiB). Real
/// assets are tens of MiB; the cap is generous headroom, not a
/// sizing estimate. It exists because the meta's SHA-256 vouches
/// for content, not size: a compromised or mirrored release
/// could otherwise pair a valid digest with an asset large
/// enough to fill the disk. Meta declaring a larger `size` is
/// rejected, and the download itself aborts past the declared
/// size (or this cap when the meta declares none).
const MAX_UPDATE_DOWNLOAD_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Ceiling on the total expanded size of the portable update zip
/// (4 GiB, twice the download cap to leave room for compression)
/// and on its entry count. Bounds zip-bomb expansion — in memory
/// and on disk — from an archive whose compressed size and
/// digest both passed.
#[cfg(any(target_os = "windows", test))]
const MAX_UPDATE_EXTRACTED_BYTES: u64 = 4 * 1024 * 1024 * 1024;
#[cfg(any(target_os = "windows", test))]
const MAX_UPDATE_ZIP_ENTRIES: usize = 10_000;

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
/// mismatch, a filename for another platform/version, a zero or
/// over-cap size, or a missing/malformed `sha256` all reject —
/// never downgrade to an unverified download.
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
    match meta.size {
        Some(0) => return Err("update-meta size is zero".to_owned()),
        Some(size) if size > MAX_UPDATE_DOWNLOAD_BYTES => {
            return Err(format!(
                "update-meta size {size} exceeds limit {MAX_UPDATE_DOWNLOAD_BYTES}"
            ));
        }
        _ => {}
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

#[derive(Debug)]
struct DownloadTarget {
    filename: String,
    url: String,
    /// Always present: downloads are only resolved from validated
    /// update metadata carrying a SHA-256 (fail-closed, no unverified
    /// direct-asset or API fallback).
    expected_sha256: String,
    /// Meta-declared asset size, already validated against
    /// [`MAX_UPDATE_DOWNLOAD_BYTES`]. The download aborts past
    /// this many bytes and must land on it exactly; `None`
    /// (meta without a size) leaves only the absolute cap.
    expected_size: Option<u64>,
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
        expected_size: meta.size,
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

/// Create a fresh, unpredictable update staging directory under
/// `base`, creating `base` itself when missing.
///
/// The staging tree holds a SHA-verified asset that is then
/// executed (installer, or the portable updater via `runas`), so
/// its path must not be guessable in advance: a fixed
/// `kiseki-update/` tree let a local attacker pre-plant symlinks
/// inside it and swap files between verification and launch,
/// and resetting it with `remove_dir_all` would delete through
/// a planted symlink to an unrelated tree. Here nothing
/// pre-existing is ever removed, and a `base` that is itself a
/// symlink (or not a directory) is refused rather than followed
/// into the link target. The random suffix comes from
/// [`tempfile::Builder`], which creates the directory
/// exclusively; the returned [`tempfile::TempDir`] cleans up on
/// drop, so error paths need no explicit removal.
fn create_update_staging_dir_in(
    base: &std::path::Path,
) -> Result<tempfile::TempDir, String> {
    match std::fs::symlink_metadata(base) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
        Ok(_) => {
            return Err(format!(
                "update staging base {} is not a plain directory; refusing to follow it",
                base.display()
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(base).map_err(|e| {
                format!("create update staging base {}: {e}", base.display())
            })?;
            // Re-check after creation: if a symlink raced into
            // place, refuse it instead of staging through it.
            let meta = std::fs::symlink_metadata(base).map_err(|e| {
                format!("stat update staging base {}: {e}", base.display())
            })?;
            if !meta.is_dir() || meta.file_type().is_symlink() {
                return Err(format!(
                    "update staging base {} is not a plain directory; refusing to follow it",
                    base.display()
                ));
            }
        }
        Err(e) => {
            return Err(format!(
                "stat update staging base {}: {e}",
                base.display()
            ));
        }
    }
    tempfile::Builder::new()
        .prefix("kiseki-update-")
        .tempdir_in(base)
        .map_err(|e| format!("create update staging directory: {e}"))
}

/// Create the update staging directory for this install mode:
/// inside the exe directory's `update/` for Windows Portable
/// (the updater swap expects staging there), otherwise an
/// unpredictable directory in the system temp dir. Either way
/// the leaf directory name is random — see
/// [`create_update_staging_dir_in`].
fn create_update_staging_dir() -> Result<tempfile::TempDir, String> {
    match etlp_server::platform::portable_update_dir() {
        Some(base) => create_update_staging_dir_in(&base),
        None => tempfile::Builder::new()
            .prefix("kiseki-update-")
            .tempdir()
            .map_err(|e| format!("create update staging directory: {e}")),
    }
}

/// Check GitHub for the latest release and compare it to the running version.
///
/// Prefers `github.com` redirect probes and per-platform static metadata assets
/// so routine checks consume zero unauthenticated `api.github.com` quota, only
/// falling back to the REST API for legacy releases without static metadata.
#[tauri::command]
pub async fn check_update() -> Result<UpdateInfo, String> {
    fetch_update_info().await
}

async fn fetch_update_info() -> Result<UpdateInfo, String> {
    let pkg_ver = env!("CARGO_PKG_VERSION");
    let channel = configured_update_channel();
    let client = build_updater_http_client()?;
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

// ── Background startup update check ───────────────────────────────────────────

/// Delay before the background startup update check runs (matches the original
/// frontend 120s quiet period after launch).
const STARTUP_UPDATE_CHECK_DELAY_SECS: u64 = 120;
/// Minimum interval between successful automatic update checks (6 hours).
const STARTUP_UPDATE_COOLDOWN_MS: u64 = 6 * 60 * 60 * 1000;
/// File under the data directory storing the last automatic check timestamp.
const STARTUP_UPDATE_STAMP_FILE: &str = "update-last-auto-check";

fn startup_update_cooldown_path() -> Option<PathBuf> {
    platform::data_dir().map(|dir| dir.join(STARTUP_UPDATE_STAMP_FILE))
}

/// Whether a previous automatic check recorded at `last_ms` still suppresses a
/// new one at `now_ms`.
fn auto_update_cooldown_active(last_ms: u64, now_ms: u64) -> bool {
    last_ms > 0
        && now_ms >= last_ms
        && now_ms.saturating_sub(last_ms) < STARTUP_UPDATE_COOLDOWN_MS
}

fn read_auto_update_stamp(path: &Path) -> Option<u64> {
    etlp_core::read_regular_file_to_string(path)
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
}

fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Return the latest background startup update-check result, if one has
/// completed in this app process. Non-consuming so a recreated window can show
/// the banner again (frontend dismiss/version filtering still applies).
#[tauri::command]
pub fn get_startup_update(state: State<'_, GuiState>) -> Option<UpdateInfo> {
    state
        .startup_update
        .lock()
        .ok()
        .and_then(|slot| slot.clone())
}

/// Background startup update check, independent of WebView lifetime.
///
/// Runs once 120s after app start (including silent tray starts and after the
/// window has been destroyed), respects `gui.check_update`, the configured
/// update channel, and the 6-hour cooldown persisted in the data directory.
/// The result is stored in [`GuiState`] and broadcast as `update-available`
/// when it finds a newer release.
pub(crate) async fn run_startup_update_check(app: tauri::AppHandle) {
    tokio::time::sleep(std::time::Duration::from_secs(
        STARTUP_UPDATE_CHECK_DELAY_SECS,
    ))
    .await;

    let Some(cfg_dir) = platform::config_dir() else {
        return;
    };
    let config = match load_config_for_network_client(&cfg_dir) {
        Ok(c) => c,
        Err(e) => {
            debug!(error = %e, "startup update check skipped: unreadable config");
            return;
        }
    };
    if !config.gui.check_update {
        debug!("startup update check disabled by config");
        return;
    }

    let stamp_path = startup_update_cooldown_path();
    let now = now_unix_ms();
    if let Some(last) = stamp_path.as_deref().and_then(read_auto_update_stamp)
        && auto_update_cooldown_active(last, now)
    {
        debug!(last, "startup update check skipped: cooldown active");
        return;
    }

    match fetch_update_info().await {
        Ok(info) => {
            if let Some(path) = stamp_path.as_deref()
                && let Err(e) =
                    write_file_atomic(path, &now_unix_ms().to_string())
            {
                warn!(
                    path = %path.display(),
                    "cannot persist update check timestamp: {e}"
                );
            }
            {
                use tauri::Manager as _;
                let state = app.state::<GuiState>();
                if let Ok(mut slot) = state.startup_update.lock() {
                    *slot = Some(info.clone());
                }
            }
            if info.has_update {
                use tauri::Emitter as _;
                if let Err(e) = app.emit("update-available", &info) {
                    debug!(error = %e, "emit update-available failed");
                }
            }
        }
        Err(e) => {
            debug!(error = %e, "startup update check failed");
        }
    }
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
/// Size is bounded independently of the digest: the hard cap is
/// `expected_size` (the meta-declared size) when present, else
/// [`MAX_UPDATE_DOWNLOAD_BYTES`]. A `Content-Length` over the
/// cap is refused before `dest` is created; a body that grows
/// past the cap mid-stream (chunked, or a lying header) aborts
/// before the excess is written. When `expected_size` is
/// present the final byte count must match it exactly. Every
/// failure after `dest` is created removes it, so a partial,
/// oversized, or corrupt archive never reaches
/// extraction/installation.
async fn download_to_path_with_sha256<F>(
    client: &reqwest::Client,
    url: &str,
    dest: &std::path::Path,
    expected_sha256: Option<&str>,
    expected_size: Option<u64>,
    mut on_progress: F,
) -> Result<(), String>
where
    F: FnMut(u64, u64),
{
    use sha2::{Digest as _, Sha256};
    use tokio::io::AsyncWriteExt as _;

    // Meta validation already rejects a declared size over the
    // absolute cap; the `min` keeps direct callers bounded too.
    let cap = expected_size
        .unwrap_or(MAX_UPDATE_DOWNLOAD_BYTES)
        .min(MAX_UPDATE_DOWNLOAD_BYTES);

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

    // Refuse an over-cap body up front, before creating `dest`.
    // `Content-Length` is absent for chunked responses; the
    // streaming check below is the authoritative bound either
    // way.
    if let Some(content_length) = resp.content_length()
        && content_length > cap
    {
        warn!(
            content_length,
            cap, url, "update download exceeds size limit; refusing"
        );
        return Err(format!(
            "update download size {content_length} exceeds limit {cap}"
        ));
    }
    // Progress total: the header when present, else the
    // meta-declared size, else `0` (indeterminate bar).
    let total = resp
        .content_length()
        .unwrap_or_else(|| expected_size.unwrap_or(0));

    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("create download dir: {e}"))?;
    }
    // Regular-file create_new: the staging dir is freshly
    // created for this attempt, so `dest` must not exist yet.
    // create_new makes any pre-placed entry — FIFO, device,
    // or a symlink to a regular file planted while the GET was
    // in flight — fail with AlreadyExists instead of blocking
    // or being truncated through the link.
    let mut file = tokio::fs::File::from_std(
        etlp_core::open_regular_file_with_options(
            dest,
            std::fs::OpenOptions::new().create_new(true).write(true),
        )
        .map_err(|e| format!("create downloaded file: {e}"))?,
    );

    let mut hasher = Sha256::new();
    let mut received: u64 = 0;
    let mut last_emit = std::time::Instant::now();
    on_progress(0, total);

    let stream_result: Result<(), String> = async {
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("read response chunk: {e}"))?
        {
            // Check before writing so the file on disk never
            // grows past the cap, however the body is framed.
            let next = received.saturating_add(chunk.len() as u64);
            if next > cap {
                return Err(format!(
                    "update download size exceeds limit {cap}"
                ));
            }
            file.write_all(&chunk)
                .await
                .map_err(|e| format!("write downloaded file: {e}"))?;
            hasher.update(&chunk);
            received = next;
            if last_emit.elapsed() >= UPDATE_PROGRESS_INTERVAL {
                on_progress(received, total);
                last_emit = std::time::Instant::now();
            }
        }
        file.flush()
            .await
            .map_err(|e| format!("flush downloaded file: {e}"))
    }
    .await;
    // Close the file handle before any potential Windows `remove_file`.
    drop(file);
    if let Err(e) = stream_result {
        let _ = tokio::fs::remove_file(dest).await;
        warn!(
            received,
            cap,
            dest = %dest.display(),
            "update download failed; removed partial file: {e}"
        );
        return Err(e);
    }

    if let Some(expected) = expected_size
        && received != expected
    {
        let _ = tokio::fs::remove_file(dest).await;
        warn!(
            expected,
            received,
            dest = %dest.display(),
            "downloaded update size mismatch; removed file"
        );
        return Err(format!(
            "update download size mismatch: expected {expected}, got {received}"
        ));
    }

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
/// throttled to at most one per `UPDATE_PROGRESS_INTERVAL` to avoid flooding the
/// event channel on fast connections; the final 100% frame is always sent.
async fn download_file(
    app: &tauri::AppHandle,
    url: &str,
    dest: &std::path::Path,
    expected_sha256: Option<&str>,
    expected_size: Option<u64>,
) -> Result<(), String> {
    let client = build_updater_download_client()?;
    download_to_path_with_sha256(
        &client,
        url,
        dest,
        expected_sha256,
        expected_size,
        |received, total| {
            emit_update_progress(app, "download", received, total)
        },
    )
    .await
}

/// Stream one zip entry to `out`, charging the bytes written
/// against the shared expanded-size `budget`.
///
/// Reads through `take(budget + 1)` so an entry that expands
/// past the remaining budget is detected after at most one
/// excess byte and never buffered whole in memory; the caller
/// aborts extraction on the error, so the partial file left in
/// the staging dir is discarded with it.
#[cfg(any(target_os = "windows", test))]
fn copy_zip_entry_capped(
    entry: &mut impl std::io::Read,
    out: &mut impl std::io::Write,
    budget: &mut u64,
) -> std::io::Result<u64> {
    let mut limited = std::io::Read::take(entry, budget.saturating_add(1));
    let copied = std::io::copy(&mut limited, out)?;
    if copied > *budget {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "extracted update exceeds size limit",
        ));
    }
    *budget -= copied;
    Ok(copied)
}

/// Extract a zip archive to `output_dir`, bounding the entry
/// count and the total expanded size.
///
/// Path components containing `..` are dropped to prevent
/// zip-slip attacks. Entries are streamed to disk (never
/// buffered whole) under a shared expanded-size budget, so a
/// zip bomb is stopped by [`MAX_UPDATE_EXTRACTED_BYTES`] /
/// [`MAX_UPDATE_ZIP_ENTRIES`] rather than by filling memory or
/// the disk; the declared entry size is checked first as a
/// cheap pre-filter, but the streamed byte count is
/// authoritative if a header understates it.
#[cfg(any(target_os = "windows", test))]
fn extract_zip_with_limits(
    zip_path: &std::path::Path,
    output_dir: &std::path::Path,
    max_entries: usize,
    max_expanded_bytes: u64,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<(), String> {
    let file = etlp_core::open_regular_file(zip_path)
        .map_err(|e| format!("open zip archive: {e}"))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| format!("parse zip archive: {e}"))?;

    let entry_count = archive.len();
    if entry_count > max_entries {
        return Err(format!(
            "update zip has {entry_count} entries, exceeding limit {max_entries}"
        ));
    }

    std::fs::create_dir_all(output_dir)
        .map_err(|e| format!("create extraction dir: {e}"))?;

    let mut budget = max_expanded_bytes;
    on_progress(0, entry_count as u64);
    let mut last_emit = std::time::Instant::now();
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
            if entry.size() > budget {
                return Err(format!(
                    "extracted update exceeds size limit {max_expanded_bytes}"
                ));
            }
            if let Some(parent) = entry_path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("mkdir parent: {e}"))?;
            }
            let out = etlp_core::open_regular_file_with_options(
                &entry_path,
                std::fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true),
            )
            .map_err(|e| format!("create {}: {e}", entry_path.display()))?;
            let mut out = std::io::BufWriter::with_capacity(64 * 1024, out);
            copy_zip_entry_capped(&mut entry, &mut out, &mut budget).map_err(
                |e| format!("extract {}: {e}", entry_path.display()),
            )?;
            std::io::Write::flush(&mut out)
                .map_err(|e| format!("write {}: {e}", entry_path.display()))?;
        }
        // Throttle per-entry progress like the download phase, while always
        // emitting the final frame so the bar settles at 100%.
        let done = (i + 1) as u64;
        if i + 1 == entry_count
            || last_emit.elapsed() >= UPDATE_PROGRESS_INTERVAL
        {
            on_progress(done, entry_count as u64);
            last_emit = std::time::Instant::now();
        }
    }
    Ok(())
}

/// Extract the portable update zip, reporting progress to the
/// frontend. See [`extract_zip_with_limits`] for the bounds.
#[cfg(target_os = "windows")]
fn extract_zip(
    app: &tauri::AppHandle,
    zip_path: &std::path::Path,
    output_dir: &std::path::Path,
) -> Result<(), String> {
    extract_zip_with_limits(
        zip_path,
        output_dir,
        MAX_UPDATE_ZIP_ENTRIES,
        MAX_UPDATE_EXTRACTED_BYTES,
        |done, total| emit_update_progress(app, "extract", done, total),
    )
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

/// Write an update helper script to an unpredictable O_EXCL temp
/// file and return its path, kept (not deleted on drop): the
/// detached `/bin/sh` must still find it after this process
/// exits, and every helper script removes itself (`rm -f "$0"`)
/// on exit. The old `kiseki-update-{pid}.sh` name was guessable,
/// so a pre-placed symlink there would redirect the write and
/// the shell would then run the link target's content with the
/// update arguments. Callers remove the file if spawning fails.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn write_update_script(prefix: &str, script: &str) -> Result<PathBuf, String> {
    use std::io::Write as _;
    let mut file = tempfile::Builder::new()
        .prefix(prefix)
        .suffix(".sh")
        .tempfile()
        .map_err(|e| format!("create install script: {e}"))?;
    file.write_all(script.as_bytes())
        .and_then(|()| file.flush())
        .map_err(|e| format!("write install script: {e}"))?;
    file.into_temp_path()
        .keep()
        .map_err(|e| format!("keep install script: {e}"))
}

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
        write_update_script("kiseki-update-", MACOS_UPDATE_SCRIPT)?;

    // Spawn detached via `/bin/sh` with positional arguments so arbitrary paths
    // (including `$`, backticks, quotes, or spaces) are never shell-expanded.
    if let Err(e) = std::process::Command::new("/bin/sh")
        .arg(&script_path)
        .arg(pid.to_string())
        .arg(dest)
        .arg(bundle)
        .spawn()
    {
        let _ = std::fs::remove_file(&script_path);
        return Err(format!("launch install script: {e}"));
    }
    info!("macOS update helper launched; exiting to allow bundle swap");
    crate::request_app_exit(app);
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

    crate::request_app_exit(app);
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
        let script_path = write_update_script("kiseki-update-launch-", script)?;
        if let Err(e) = std::process::Command::new("/bin/sh")
            .arg(&script_path)
            .arg(pid.to_string())
            .arg(dest)
            .spawn()
        {
            let _ = std::fs::remove_file(&script_path);
            return Err(format!("launch AppImage helper: {e}"));
        }
        crate::request_app_exit(app);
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

    let script_path = write_update_script("kiseki-update-", script)?;
    if let Err(e) = std::process::Command::new("/bin/sh")
        .arg(&script_path)
        .arg(pid.to_string())
        .arg(dest)
        .arg(&target)
        .spawn()
    {
        let _ = std::fs::remove_file(&script_path);
        return Err(format!("launch install script: {e}"));
    }
    info!("Linux update helper launched; exiting to allow AppImage swap");
    crate::request_app_exit(app);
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
/// **Windows Portable**: downloads the portable zip into a fresh
/// unpredictable staging directory under `update/`, extracts it
/// to that staging directory's `tmp/`, launches a staged copy of
/// `updater.exe` to perform the in-place swap while the app
/// exits, then quits.
///
/// **Installer builds** (NSIS / DMG / AppImage): downloads into
/// an unpredictable system-temp staging directory and launches
/// the platform installer. On Windows the app exits immediately
/// so NSIS can replace the locked executable.
///
/// Staging lifetime: the [`tempfile::TempDir`] is held across
/// download/extract/launch, so every error path cleans the
/// whole tree up on drop. Only once the installer/updater (or
/// the manual DMG fallback) has been launched is the directory
/// deliberately kept — those consumers need the files after
/// this process exits or returns. The portable updater removes
/// the extracted `tmp/` itself; the kept staging directory then
/// holds only the running `updater-runner.exe` copy, which
/// cannot delete itself on Windows.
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

    let client = build_updater_http_client()?;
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

    // Fresh unpredictable staging per attempt; nothing
    // pre-existing is reset or removed (see
    // `create_update_staging_dir_in`). Held until the install
    // handoff below succeeds.
    let staging = create_update_staging_dir()?;
    let dl_dir = staging.path().to_owned();

    let dest = dl_dir.join(&target.filename);
    info!(
        url = %target.url,
        dest = %dest.display(),
        has_sha256 = true,
        "downloading update asset"
    );
    download_file(
        &app,
        &target.url,
        &dest,
        Some(&target.expected_sha256),
        target.expected_size,
    )
    .await?;
    info!(dest = %dest.display(), "update asset downloaded");

    // Windows Portable: extract zip and delegate file-swap to updater.exe.
    #[cfg(target_os = "windows")]
    if etlp_server::platform::is_portable() {
        let tmp_dir = dl_dir.join("tmp");
        let dest_c = dest.clone();
        let tmp_c = tmp_dir.clone();
        let app_c = app.clone();
        // Fresh staging: `tmp/` cannot pre-exist, so extraction
        // needs no cleanup of a previous attempt's tree.
        tauri::async_runtime::spawn_blocking(move || {
            extract_zip(&app_c, &dest_c, &tmp_c)
        })
        .await
        .map_err(|e| format!("extract task panicked: {e}"))?
        .map_err(|e| format!("extract update zip: {e}"))?;

        // The updater swaps from the extracted `tmp/`; the zip
        // itself is dead weight in the kept staging directory.
        // Best-effort: a failed removal only leaves the archive
        // behind, it must not fail the update.
        let _ = std::fs::remove_file(&dest);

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

        // Run a staged copy of updater.exe from the staging
        // directory so the installed `<install_dir>/updater.exe`
        // is unlocked and can be overwritten by the new release
        // package without hitting a Windows sharing violation.
        let runner_exe = dl_dir.join("updater-runner.exe");
        copy_regular_file(&updater_exe, &runner_exe)
            .map_err(|e| format!("stage updater runner: {e}"))?;

        let pid = std::process::id();
        launch_portable_updater(
            &runner_exe,
            pid,
            &tmp_dir,
            install_dir,
            &current_exe,
        )?;

        // Keep the staging directory: the runner is executing
        // from it and swaps from its `tmp/` after we exit.
        let _ = staging.keep();
        info!("updater-runner.exe launched; exiting to allow file swap");
        crate::request_app_exit(&app);
        return Ok(true);
    }

    // Installer builds (DMG / NSIS / AppImage): announce the install stage, then
    // hand off to the platform installer (which relaunches the new version).
    emit_update_progress(&app, "install", 0, 0);
    let result = apply_update_installer(&app, &dest);
    if result.is_ok() {
        // Keep the staging directory: the installer/helper (or
        // the manual DMG fallback) reads the asset after this
        // process exits or returns. The system temp dir is
        // reaped by the OS. On error the TempDir drop at
        // return cleans up instead.
        let _ = staging.keep();
    }
    result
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
    let Ok(data) = etlp_core::read_regular_file(path) else {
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
    if enabled {
        crate::enable_autostart(&app)?;
    } else {
        crate::disable_autostart(&app)?;
    }
    // The OS registration is the single source of truth — nothing to persist.
    Ok(())
}

#[tauri::command]
pub async fn get_autostart(app: tauri::AppHandle) -> Result<bool, String> {
    // Query the OS directly so the reported state always matches the real
    // registration (including the quoted Windows Run value).
    crate::is_autostart_enabled(&app)
}

// ── Helpers ────────────────────────────────────────────────────────────────────

fn config_file_path() -> Result<PathBuf, String> {
    let dir = platform::config_dir().ok_or_else(err_no_config_dir)?;
    // Resolve to the config the app loaded so "edit config" opens the file the
    // user is actually using, not an empty shadow `config.toml`.
    Ok(etlp_config::existing_config_path(&dir)
        .unwrap_or_else(|| dir.join("config.toml")))
}

/// Load config, falling back to in-memory defaults (Trakt
/// `enable_host = "."`) only when the config is genuinely
/// missing. A present but unreadable/invalid-shape config
/// (directory, symlink loop, permission error) is an IO error,
/// never defaults: running fresh defaults would silently open
/// Trakt sync over a config the user actually has.
///
/// This function never creates or writes config files. Materializing a missing
/// config must go through [`load_or_create_config_with_state`] so the
/// unknown-baseline sentinel is recorded, active Trakt device-auth polls are
/// cancelled when the effective Client ID changes, and cached tokens are
/// reconciled through [`reconcile_trakt_client_id`].
///
/// IO and parse errors are returned to the caller with the file path and the
/// underlying reason, and the existing file on disk is left untouched so a
/// later save can never overwrite a recoverable hand-edited config with
/// defaults.
pub(crate) fn load_or_default_config(
    cfg_dir: &std::path::Path,
) -> Result<Config, String> {
    load_or_default_config_inner(cfg_dir, false)
}

/// [`load_or_default_config`] for builders of outbound network
/// clients (Trakt/Bangumi APIs, proxied/updater HTTP): defaults
/// may only stand in for a config proven genuinely absent. A
/// dangling `config.toml` symlink — or a dangling config
/// directory/ancestor link — classifies as missing for
/// fresh-install materialisation, but here it means a config
/// the user had, possibly with an enabled proxy, whose target
/// was deleted; building a client from defaults would connect
/// directly, bypassing that proxy, so fail closed instead,
/// mirroring `EarlyConfig` and the CLI subcommands. The check
/// runs only on the `NotFound` arm: a present config loads (or
/// errors) exactly as before, and a config created in the race
/// window between the load and the re-check reads as
/// uncheckable and errors once, fail-closed — a retry loads it.
fn load_config_for_network_client(
    cfg_dir: &std::path::Path,
) -> Result<Config, String> {
    load_or_default_config_inner(cfg_dir, true)
}

fn load_or_default_config_inner(
    cfg_dir: &std::path::Path,
    require_absent_proof: bool,
) -> Result<Config, String> {
    use etlp_config::ConfigError;
    match Config::load_from_dir(cfg_dir) {
        Ok(c) => Ok(c),
        Err(ConfigError::NotFound(_)) => {
            if require_absent_proof
                && let Err(path) =
                    etlp_config::config_absent_without_dangling_link(cfg_dir)
            {
                error!(
                    path = %path.display(),
                    "config path is a dangling symlink or cannot be \
                     checked; refusing default direct connection"
                );
                return Err(format!(
                    "config path {} is a dangling symlink or cannot be \
                     checked; refusing to connect directly with default \
                     settings",
                    path.display()
                ));
            }
            let path = cfg_dir.join("config.toml");
            debug!(
                path = %path.display(),
                "config missing; using in-memory defaults"
            );
            Ok(Config::with_defaults(path))
        }
        Err(ConfigError::Io { path, source }) => {
            error!(
                path = %path.display(),
                "config IO error: {source}"
            );
            Err(format!("read config {}: {source}", path.display()))
        }
        Err(ConfigError::Parse { path, source }) => {
            error!(
                path = %path.display(),
                "config parse error: {source}"
            );
            Err(format!("parse config {}: {source}", path.display()))
        }
    }
}

/// Materialize a missing config (with the unknown-baseline sentinel written
/// first), then reconcile the effective Trakt Client ID: cancel any active
/// device-auth poll on change and invalidate tokens bound to a different app.
///
/// Returns an error when the config cannot be published (including a failure to
/// record the unknown-baseline sentinel); the default config is never published
/// without the sentinel. Token-cleanup errors are returned as `Some(error)` so
/// callers can decide whether they are fatal; adoption paths must
/// treat a `blocks_adoption` error as fatal for adoption.
async fn load_or_create_config_with_state<G: ConfigGuard>(
    state: &GuiState,
    guard: G,
    cfg_dir: &std::path::Path,
) -> (Result<(Config, Option<TraktCleanupError>), String>, G) {
    let data_dir = match platform::data_dir() {
        Some(dir) => dir,
        None => return (Err(err_no_data_dir()), guard),
    };
    load_or_create_config_with_state_at(state, guard, cfg_dir, &data_dir).await
}

/// Testable core of [`load_or_create_config_with_state`] with explicit config
/// and data directories.
///
/// The materialize+load segment is sync IO whose publish may
/// wait on UAC for an elevated copy, so it runs on the
/// blocking pool with the caller's guard inside the closure
/// (see [`ConfigGuard`]); the reconcile that follows threads
/// the same guard through its own marker/gate segments. The
/// missing check stays inside the segment, immediately before
/// the publish it gates, exactly as it ran on the executor.
async fn load_or_create_config_with_state_at<G: ConfigGuard>(
    state: &GuiState,
    guard: G,
    cfg_dir: &std::path::Path,
    data_dir: &std::path::Path,
) -> (Result<(Config, Option<TraktCleanupError>), String>, G) {
    let materialize_dir = cfg_dir.to_path_buf();
    let (load_result, guard) =
        spawn_blocking_holding_or_reacquire(state, guard, move || {
            if etlp_config::config_genuinely_missing(&materialize_dir) {
                let path = materialize_dir.join("config.toml");
                write_default_config(
                    &path,
                    DefaultConfigIntent::MaterializeMissing,
                )?;
            }
            load_or_default_config(&materialize_dir)
        })
        .await;
    let config = match load_result {
        Ok(Ok(config)) => config,
        Ok(Err(e)) => return (Err(e), guard),
        Err(e) => {
            return (
                Err(format!("materialize/load config task failed: {e}")),
                guard,
            );
        }
    };
    // No pre-sync of the effective-ID tracker here: reconcile
    // syncs it, and it needs the previous value to gate a legacy
    // token on a known in-process change.
    let token_path = data_dir.join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
    let (reconcile_result, guard) = reconcile_trakt_token_at_with_baseline(
        state,
        guard,
        &config,
        &token_path,
        Some(cfg_dir),
    )
    .await;
    let cleanup = match reconcile_result {
        Ok(()) => None,
        Err(e) => {
            warn!("trakt credential reconciliation failed: {e}");
            Some(e)
        }
    };
    (Ok((config, cleanup)), guard)
}

/// Read wrapper used by UI startup: log and continue after non-fatal
/// credential cleanup errors, and when a genuinely missing config cannot be
/// published, run with in-memory defaults while still cancelling any active
/// poll for the resulting effective Client ID. No token is deleted because
/// no unknown-baseline marker exists on this fallback path. A present but
/// invalid-shape config fails closed with the error surfaced instead of
/// running defaults with Trakt sync open.
async fn load_config_for_read<G: ConfigGuard>(
    state: &GuiState,
    guard: G,
    cfg_dir: &std::path::Path,
) -> (Result<Config, String>, G) {
    let (load_result, guard) =
        load_or_create_config_with_state(state, guard, cfg_dir).await;
    let result = match load_result {
        Ok((config, None)) => Ok(config),
        Ok((config, Some(e))) => {
            warn!(
                "trakt credential cleanup failed (continuing with loaded config): {e}"
            );
            Ok(config)
        }
        Err(e) if etlp_config::config_genuinely_missing(cfg_dir) => {
            warn!(
                "cannot persist default config ({e}); running with in-memory defaults"
            );
            let defaults = Config::with_defaults(cfg_dir.join("config.toml"));
            let next = effective_trakt_client_id(&defaults);
            observe_trakt_effective_client_id_without_adoption(state, &next);
            Ok(defaults)
        }
        Err(e) => Err(e),
    };
    (result, guard)
}

/// Publish the default template at `path` (reset / materialize path).
/// The template — which may be a user-provided `~/Downloads/config.toml`
/// adopted verbatim apart from the fresh Trakt default below — is
/// validated as a full [`Config`] before persisting, so an invalid
/// template can never replace a live config and only fail the
/// subsequent reload (Local deviation: config-writer closure).
///
/// Materializing a missing config keeps create-new protection: the
/// unknown-baseline sentinel is established first (if it cannot be
/// written, nothing is published), then the file is created with
/// `create_new`, so a config that appeared in the meantime — a
/// restore, a hand-placed file, another process seeding first — is
/// adopted byte-identical instead of being overwritten by defaults.
/// Only [`DefaultConfigIntent::OverwriteExisting`] (resetting a
/// config that existed at the caller's check) overwrites.
pub(crate) fn write_default_config(
    path: &std::path::Path,
    intent: DefaultConfigIntent,
) -> Result<(), String> {
    // `intent` was fixed by the caller at its missing/existing
    // check, so seeding cannot flip a materialization into an
    // overwrite of a config that appeared in the meantime.
    write_default_config_with_template(path, &default_config_template(), intent)
}

/// Whether publishing the default template materializes a config
/// the caller found missing, or overwrites one the caller found
/// present (reset).
///
/// The caller decides this at its own existence check and passes
/// it in; the write functions never re-measure existence to
/// decide. Re-measuring after the template read (or, on the reset
/// path, after the legacy-token gate) flipped a materialization
/// into an ordinary overwrite when a config appeared in between:
/// the appeared file was clobbered by defaults and no
/// unknown-baseline sentinel was recorded, so Trakt reconciliation
/// could bind a pre-existing token to a guessed baseline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DefaultConfigIntent {
    /// No config at the caller's check: record the
    /// unknown-baseline sentinel first, then publish with
    /// create-new protection, adopting a config that appeared in
    /// the meantime byte-identical. A dangling config symlink is
    /// materializing: create-new seeds its target without
    /// replacing the link.
    MaterializeMissing,
    /// A config existed at the caller's check (reset): overwrite
    /// it with the template; no sentinel is recorded, because the
    /// previous baseline was known.
    OverwriteExisting,
}

/// Parse the config a default-template write would publish
/// (including the fresh-install Trakt `enable_host` stamp),
/// without writing anything. Reset uses it to gate a legacy
/// Trakt token for the template's Client ID before the write.
fn parse_default_template_config(
    path: &std::path::Path,
    template: &str,
) -> Result<Config, String> {
    let stamped = fresh_template_with_trakt_enable_host(template)?;
    let config = Config::parse_toml(&stamped, path).map_err(|e| {
        format!("default config template is invalid, not written: {e}")
    })?;
    validate_enabled_proxy_config(&config).map_err(|e| {
        format!("default config template is invalid, not written: {e}")
    })?;
    Ok(config)
}

fn validate_default_template(
    path: &std::path::Path,
    template: &str,
) -> Result<(), String> {
    // Parse *and* proxy legality, before any sentinel/write side
    // effect in `write_default_config_with_template`: a template
    // carrying an illegal enabled proxy must never be published.
    let config = Config::parse_toml(template, path).map_err(|e| {
        format!("default config template is invalid, not written: {e}")
    })?;
    validate_enabled_proxy_config(&config).map_err(|e| {
        format!("default config template is invalid, not written: {e}")
    })
}

/// Stamp the fresh-install Trakt default (`enable_host = "."`) into
/// a template that does not specify it.
///
/// Local deviation (existing-config closure): a missing
/// `enable_host` in an *existing* config deserializes to disabled,
/// so a fresh template must carry the wildcard explicitly or the
/// materialized file would load as disabled on the next read. An
/// explicit template value — including `""` (disabled) — is
/// respected verbatim. Formatting/comments are preserved via
/// `toml_edit`.
fn fresh_template_with_trakt_enable_host(
    template: &str,
) -> Result<String, String> {
    let body = template.strip_prefix('\u{feff}').unwrap_or(template);
    let mut doc = body
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| format!("default config template is invalid: {e}"))?;
    match doc.get_mut("trakt") {
        Some(item) => {
            let Some(table) = item.as_table_like_mut() else {
                return Err(
                    "default config template is invalid: [trakt] is not a table"
                        .to_owned(),
                );
            };
            if table.contains_key("enable_host") {
                return Ok(template.to_owned());
            }
            table.insert("enable_host", toml_edit::value("."));
        }
        None => {
            let mut table = toml_edit::Table::new();
            table.insert("enable_host", toml_edit::value("."));
            doc.insert("trakt", toml_edit::Item::Table(table));
        }
    }
    Ok(doc.to_string())
}

pub(crate) fn write_default_config_with_template(
    path: &std::path::Path,
    template: &str,
    intent: DefaultConfigIntent,
) -> Result<(), String> {
    let materializing = intent == DefaultConfigIntent::MaterializeMissing;
    validate_default_template(path, template)?;
    let template = fresh_template_with_trakt_enable_host(template)?;
    validate_default_template(path, &template)?;
    if materializing {
        let cfg_dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        record_trakt_unknown_baseline_sentinel(cfg_dir)?;
    }
    let written = if materializing {
        etlp_config::write_config_str_if_absent(path, &template)
    } else {
        etlp_config::write_config_str(path, &template).map(|()| true)
    };
    match written {
        Ok(true) => {
            debug!(path = %path.display(), "default config written");
            Ok(())
        }
        Ok(false) => {
            // Create-new lost the race: a config appeared after the
            // existence check. Adopt it untouched; callers load it
            // next, and the sentinel just recorded makes Trakt
            // reconciliation preserve an unbound token until refresh
            // proof instead of binding it to a guessed baseline.
            debug!(
                path = %path.display(),
                "config appeared during materialization; adopting it instead of overwriting with defaults"
            );
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            // A config that appeared while the direct write was
            // denied is adopted, never elevated-overwritten. The
            // recheck-to-copy window cannot be closed with the
            // elevated copy primitive; it is the same narrow race
            // the pre-existing elevated overwrite already had, now
            // confined to permission-denied materialization.
            if materializing && path.exists() {
                debug!(
                    path = %path.display(),
                    "config appeared during materialization; adopting it instead of overwriting with defaults"
                );
                return Ok(());
            }
            // Recorded residual (2026-12-31): `path.exists()`
            // above is false for a dangling symlink, so a link
            // pre-planted at the config path would be written
            // through by the elevated `Copy-Item -Force` below.
            // Exploiting it needs write access to the config
            // directory plus the user's UAC consent; the backup
            // path already refuses this shape. Accepted, not
            // fixed, to avoid reworking the elevated primitive.
            // Unpredictable O_EXCL staging file: a symlink
            // pre-placed at the old pid-derived name would have
            // redirected the template write onto its target.
            let tmp = crate::elevated_fs::stage_temp_config(
                "etlp-default-config-",
                &template,
            )
            .map_err(|e| format!("write temp default config: {e}"))?;
            let result = if materializing && path.exists() {
                Ok(())
            } else {
                crate::elevated_fs::copy_file(&tmp, path)
            };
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

/// Template used to seed a brand-new config; always the embedded default so a
/// fresh install is deterministic and never adopts unrelated files (upstream;
/// the old `~/Downloads/config.toml` adoption is dropped). The embedded
/// template itself carries the local defaults (debug log level,
/// `skip_certificate_verify`, resume rewind, silent start, no update check).
fn default_config_template() -> String {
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
        spawn_blocking_holding, version_gt, write_file_atomic,
    };
    use std::io::Write as _;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    #[tokio::test]
    async fn spawn_blocking_holding_keeps_lock_after_future_dropped() {
        // Regression pin: the guard must live inside the
        // blocking closure. Holding it only in the async caller
        // released the config/clear lock when the command
        // future was dropped (window reload) while the detached
        // elevated work still waited on UAC, letting a reopened
        // save/clear interleave with it.
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        let guard = lock.clone().lock_owned().await;
        let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let fut = spawn_blocking_holding(guard, move || {
            let _ = started_tx.send(());
            let _ = release_rx.recv();
            42
        });
        let handle = tokio::spawn(fut);
        // Wait until the blocking work is actually running,
        // then drop the awaiting future like a cancelled
        // command would.
        tokio::task::spawn_blocking(move || started_rx.recv())
            .await
            .expect("join")
            .expect("work started");
        handle.abort();
        let _ = handle.await;
        assert!(
            lock.try_lock().is_err(),
            "lock must stay held by the detached blocking work"
        );
        release_tx.send(()).expect("release work");
        // Once the work finishes, the guard drops with the
        // discarded result and the lock frees.
        let _guard = tokio::time::timeout(Duration::from_secs(5), lock.lock())
            .await
            .expect("lock frees after detached work finishes");
    }

    #[test]
    fn lock_order_and_detached_write_guards_are_pinned() {
        // Wiring pins for entry points bound to platform dirs:
        // lock order config -> lifecycle -> clear_cache, and
        // every detached blocking write holds its guard inside
        // the closure (spawn_blocking_holding), never borrowed
        // in the async caller.
        let src = include_str!("commands.rs");
        let prod = src.split("#[cfg(test)]\nmod tests").next().unwrap();
        let slice = |start: &str, end: &str| -> &str {
            let a = prod.find(start).expect(start);
            let b = prod[a..].find(end).expect(end) + a;
            &prod[a..b]
        };
        let before = |body: &str, first: &str, second: &str| {
            let a = body.find(first).expect(first);
            let b = body.find(second).expect(second);
            assert!(a < b, "{first} must precede {second}");
        };
        // Start/ensure/restart: config before lifecycle.
        for (start, end) in [
            (
                "pub async fn start_server(",
                "pub(crate) async fn ensure_server_running",
            ),
            (
                "pub async fn restart_server(",
                "pub async fn open_config_folder",
            ),
        ] {
            let body = slice(start, end);
            assert!(
                body.contains("lock_config_then_lifecycle"),
                "{start} must take config before lifecycle"
            );
        }
        let body = slice(
            "async fn lock_config_then_lifecycle",
            "async fn start_server_locked(",
        );
        before(
            body,
            "config_lock.clone().lock_owned()",
            "lifecycle_lock.clone().lock_owned()",
        );
        // Kill-players detached write holds both guards.
        let body = slice(
            "async fn start_server_locked_inner",
            "pub async fn stop_server(",
        );
        assert!(body.contains("spawn_blocking_holding("));
        assert!(!body.contains("async_runtime::spawn_blocking("));
        // Clear: lifecycle before clear_cache_lock, both ride
        // into the tree-delete closure; running check after.
        let body = slice(
            "pub async fn clear_cache(",
            "pub async fn list_config_backups",
        );
        before(
            body,
            "lifecycle_lock.clone().lock_owned()",
            "clear_cache_lock.clone().lock_owned()",
        );
        before(
            body,
            "clear_cache_lock.clone().lock_owned()",
            "state.running.load",
        );
        // Both the log-truncation and tree-delete segments
        // hold the guards inside their closures; the log
        // segment must not go through the clear_log_file
        // command (which would run its elevated truncate on
        // the executor / without these guards).
        assert_eq!(body.matches("spawn_blocking_holding(guards,").count(), 2);
        assert!(!body.contains("clear_log_file(state"));
        // Backup/restore/reset detached writes hold config.
        for (start, end) in [
            (
                "pub async fn backup_config(",
                "pub async fn restore_config(",
            ),
            (
                "pub async fn restore_config(",
                "pub async fn delete_config_backup(",
            ),
            ("pub async fn reset_config(", "pub fn get_app_version"),
        ] {
            let body = slice(start, end);
            assert!(
                body.contains("spawn_blocking_holding"),
                "{start} detached write must hold its guard"
            );
            assert!(
                !body.contains("async_runtime::spawn_blocking("),
                "{start} must not spawn a detached write borrowed"
            );
        }
        // Unified proxy: owned config guard, patch + rollback
        // + baseline marker as guard-holding blocking segments
        // (elevated copies wait on UAC off the executor), and
        // the rollback preserves concurrent hand edits instead
        // of restoring the whole snapshot.
        let body = slice(
            "pub async fn update_proxy_url(",
            "async fn spawn_blocking_holding",
        );
        assert!(body.contains("config_lock.clone().lock_owned()"));
        assert!(
            body.matches("spawn_blocking_holding(").count() >= 3,
            "proxy patch/rollback/record segments must hold the guard"
        );
        assert!(body.contains("rollback_fields_preserving_concurrent_edits"));
        assert!(!body.contains("restore_raw_bytes"));
        // Delete-backup and switch-to-builtin elevated writes
        // hold config inside their closures.
        for (start, end) in [
            (
                "pub async fn delete_config_backup(",
                "pub async fn reveal_config_backup(",
            ),
            (
                "pub async fn switch_trakt_to_builtin(",
                "pub async fn refresh_bangumi_auth(",
            ),
        ] {
            let body = slice(start, end);
            assert!(
                body.contains("spawn_blocking_holding"),
                "{start} elevated write must hold its guard"
            );
            assert!(
                !body.contains("config_lock.lock()"),
                "{start} must not hold a borrowed guard across blocking IO"
            );
        }
        // Blocking dialogs, elevated icon/log writes, and the
        // backup listing run on the blocking pool, never an
        // executor worker (or, for the formerly sync icon /
        // recent-syncs commands, the main thread).
        for (start, end) in [
            (
                "pub async fn export_bangumi_map(",
                "pub async fn import_bangumi_map(",
            ),
            (
                "pub async fn import_bangumi_map(",
                "pub async fn import_bangumi_map_url(",
            ),
            (
                "pub async fn get_custom_app_icon(",
                "pub async fn pick_custom_app_icon(",
            ),
            (
                "pub async fn pick_custom_app_icon(",
                "pub async fn reset_custom_app_icon(",
            ),
            (
                "pub async fn reset_custom_app_icon(",
                "pub fn validate_regex(",
            ),
            (
                "pub async fn clear_recent_syncs(",
                "pub fn take_pending_about(",
            ),
            (
                "pub async fn clear_log_file(",
                "pub async fn open_log_folder(",
            ),
            (
                "pub async fn open_log_folder(",
                "pub async fn pick_player_path(",
            ),
            (
                "pub async fn pick_player_path(",
                "pub async fn pick_folder(",
            ),
            ("pub async fn pick_folder(", "pub fn default_download_dir("),
            (
                "pub async fn list_config_backups(",
                "pub async fn backup_config(",
            ),
        ] {
            let body = slice(start, end);
            assert!(
                body.contains("spawn_blocking"),
                "{start} blocking IO must leave the executor"
            );
        }
    }

    #[test]
    fn materialize_and_trakt_writes_hold_guard_on_blocking_pool() {
        // Wiring pins (P2-2/P2-3): every sync write that may
        // wait on UAC in the config-materialize and Trakt
        // explicit-change/reconcile paths runs on the blocking
        // pool with the caller's config guard inside the
        // closure (spawn_blocking_holding_or_reacquire), never
        // on the async executor with a borrowed guard. Entry
        // points bound to platform dirs cannot be driven
        // directly here; the helpers' behaviour is covered by
        // the reconcile/gate/materialize tests.
        let src = include_str!("commands.rs");
        let prod = src.split("#[cfg(test)]\nmod tests").next().unwrap();
        let slice = |start: &str, end: &str| -> &str {
            let a = prod.find(start).expect(start);
            let b = prod[a..].find(end).expect(end) + a;
            &prod[a..b]
        };
        let before = |body: &str, first: &str, second: &str| {
            let a = body.find(first).expect(first);
            let b = body.find(second).expect(second);
            assert!(a < b, "{first} must precede {second}");
        };

        // Materialize+load is one guard-holding blocking
        // segment; reconcile then threads the same guard.
        let body = slice(
            "async fn load_or_create_config_with_state_at",
            "async fn load_config_for_read",
        );
        before(
            body,
            "spawn_blocking_holding_or_reacquire",
            "write_default_config(",
        );
        assert!(body.contains("reconcile_trakt_token_at_with_baseline("));
        assert!(body.contains("guard,"));

        // Reconcile internals: baseline-state promotion, gate
        // record, and marker clear are three blocking
        // segments, none on the executor.
        let body = slice(
            "async fn reconcile_trakt_token_at_with_baseline",
            "fn trakt_client_id_changed",
        );
        assert!(
            body.matches("spawn_blocking_holding_or_reacquire(").count() >= 3,
            "baseline/gate/marker segments must hold the guard"
        );
        for write in [
            "trakt_unknown_baseline_state(",
            "record_legacy_token_gate(",
            "clear_trakt_unknown_baseline(",
        ] {
            before(body, "spawn_blocking_holding_or_reacquire", write);
        }

        // Explicit Client ID change: patch+gate segment and
        // marker-clear segment.
        let body = slice(
            "async fn apply_explicit_trakt_client_id_change",
            "const TRAKT_UNKNOWN_BASELINE_FILE",
        );
        assert!(
            body.matches("spawn_blocking_holding_or_reacquire(").count() >= 2,
            "patch+gate and marker-clear segments must hold the guard"
        );
        before(body, "spawn_blocking_holding_or_reacquire", "patch_field(");
        assert!(body.contains("clear_trakt_unknown_baseline("));

        // Gate helpers: record runs blocking in both.
        for (start, end) in [
            (
                "async fn ensure_legacy_token_gated_before_client_id_change",
                "fn trakt_baseline_is_known",
            ),
            (
                "async fn ensure_trakt_gate_before_config_write",
                "async fn write_config_after_trakt_gate",
            ),
        ] {
            let body = slice(start, end);
            before(
                body,
                "spawn_blocking_holding_or_reacquire",
                "record_legacy_token_gate(",
            );
        }

        // Callers thread an owned guard into the helpers
        // instead of holding a borrowed one across the write.
        for (start, end) in [
            ("pub async fn get_config(", "fn apply_log_rotation"),
            (
                "pub async fn edit_config(",
                "// ── Third-party authorization",
            ),
            (
                "async fn build_trakt_api_reconciled(",
                "fn build_bangumi_api()",
            ),
            ("pub async fn reload_config(", "fn load_config_for_reload"),
        ] {
            let body = slice(start, end);
            assert!(
                body.contains("config_lock.clone().lock_owned()"),
                "{start} must hold an owned config guard"
            );
            assert!(
                !body.contains("config_lock.lock()"),
                "{start} must not hold a borrowed guard across blocking IO"
            );
        }
        let body = slice(
            "async fn start_server_locked_inner",
            "pub async fn stop_server(",
        );
        assert!(
            body.contains("load_or_create_config_with_state(state, held,"),
            "start must thread its guards through materialize"
        );
        let body = slice(
            "pub async fn update_config_field",
            "pub fn validate_bangumi_mapping",
        );
        for threaded in [
            "load_or_create_config_with_state(&state, cfg_guard,",
            "apply_explicit_trakt_client_id_change(",
            "reconcile_trakt_client_id(",
        ] {
            assert!(
                body.contains(threaded),
                "update_config_field must thread the guard: {threaded}"
            );
        }
        assert!(!body.contains("config_lock.lock()"));
        for (start, end) in [
            (
                "pub async fn backup_config(",
                "pub async fn restore_config(",
            ),
            (
                "pub async fn restore_config(",
                "pub async fn delete_config_backup(",
            ),
            ("pub async fn reset_config(", "pub fn get_app_version"),
            (
                "pub async fn switch_trakt_to_builtin(",
                "pub async fn refresh_bangumi_auth(",
            ),
        ] {
            let body = slice(start, end);
            assert!(
                body.contains("cfg_guard"),
                "{start} must thread its owned guard"
            );
            assert!(
                !body.contains("config_lock.lock()"),
                "{start} must not hold a borrowed guard across blocking IO"
            );
        }
    }

    #[test]
    fn clear_pending_overview_drops_queue_but_keeps_ready() {
        let state = GuiState::new_for_test();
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
    fn embedded_default_config_template_parses() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        etlp_config::write_config_str(&path, &super::default_config_template())
            .expect("write default template");
        let cfg = etlp_config::Config::load_file(&path).expect("load template");
        // Local defaults carried by the embedded template.
        assert_eq!(cfg.dev.log_level, "debug");
        assert!(!cfg.dev.kill_process_at_start);
        assert!(cfg.dev.log_file.is_none());
        assert!(cfg.dev.skip_certificate_verify);
        assert_eq!(cfg.dev.resume_rewind_sec, 2);
        assert_eq!(cfg.server.listen_port, 58_000);
        assert!(cfg.gui.silent_start);
        assert!(!cfg.gui.check_update);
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
        let state = Arc::new(GuiState::new_for_test());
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
        let (start, lines, offsets) =
            read_lines_before(f.path(), len, 2).unwrap();
        assert_eq!(lines, vec!["d".to_owned(), "e".to_owned()]);
        // "d\n" begins at byte 6 ("a\nb\nc\n" == 6 bytes).
        assert_eq!(start, 6);
        assert_eq!(offsets, vec![6, 8]);
    }

    #[test]
    fn tail_clamps_to_available_lines() {
        let f = write_tmp("only\ntwo\n");
        let len = f.path().metadata().unwrap().len();
        let (start, lines, offsets) =
            read_lines_before(f.path(), len, 10).unwrap();
        assert_eq!(lines, vec!["only".to_owned(), "two".to_owned()]);
        assert_eq!(start, 0); // file head reached
        assert_eq!(offsets, vec![0, 5]);
    }

    #[test]
    fn paging_before_offset_returns_older_lines() {
        let f = write_tmp("a\nb\nc\nd\ne\n");
        let len = f.path().metadata().unwrap().len();
        // First page: last 2 lines, starting at byte 6.
        let (start, _, _) = read_lines_before(f.path(), len, 2).unwrap();
        // Older page ending just before byte 6.
        let (older_start, older, older_offsets) =
            read_lines_before(f.path(), start, 2).unwrap();
        assert_eq!(older, vec!["b".to_owned(), "c".to_owned()]);
        assert_eq!(older_start, 2); // "b\n" begins at byte 2
        assert_eq!(older_offsets, vec![2, 4]);
    }

    #[test]
    fn crlf_endings_are_trimmed() {
        let f = write_tmp("x\r\ny\r\n");
        let len = f.path().metadata().unwrap().len();
        let (_, lines, offsets) = read_lines_before(f.path(), len, 5).unwrap();
        assert_eq!(lines, vec!["x".to_owned(), "y".to_owned()]);
        assert_eq!(offsets, vec![0, 3]);
    }

    #[test]
    fn multibyte_utf8_offsets_are_exact() {
        let f = write_tmp("中文\n日本語\n");
        let len = f.path().metadata().unwrap().len();
        let (start, lines, offsets) =
            read_lines_before(f.path(), len, 5).unwrap();
        assert_eq!(lines, vec!["中文".to_owned(), "日本語".to_owned()]);
        assert_eq!(start, 0);
        // "中文" = 6 bytes + '\n' = 7; "日本語" = 9 bytes.
        assert_eq!(offsets, vec![0, 7]);
    }

    #[test]
    fn read_log_lines_since_handles_missing_idle_append_and_truncate() {
        use crate::commands::read_log_lines_since;
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.log");
        assert_eq!(
            read_log_lines_since(&missing, 42).unwrap(),
            (vec![], vec![], 0)
        );

        let path = dir.path().join("app.log");
        std::fs::write(&path, "line1\nline2\n").unwrap();
        let len1 = std::fs::metadata(&path).unwrap().len();
        // Idle: same offset returns empty and preserves offset.
        assert_eq!(
            read_log_lines_since(&path, len1).unwrap(),
            (vec![], vec![], len1)
        );

        // Append: reads only the newly appended bytes.
        std::fs::write(&path, "line1\nline2\nline3\n").unwrap();
        let len2 = std::fs::metadata(&path).unwrap().len();
        assert_eq!(
            read_log_lines_since(&path, len1).unwrap(),
            (vec!["line3".to_owned()], vec![len1], len2)
        );

        // Truncated to zero: wraps cursor back to 0.
        std::fs::write(&path, "").unwrap();
        assert_eq!(
            read_log_lines_since(&path, len2).unwrap(),
            (vec![], vec![], 0)
        );

        // Rotated / shrunk to smaller non-empty file: reads from head.
        std::fs::write(&path, "new\n").unwrap();
        let len3 = std::fs::metadata(&path).unwrap().len();
        assert_eq!(
            read_log_lines_since(&path, len2).unwrap(),
            (vec!["new".to_owned()], vec![0], len3)
        );
    }

    #[test]
    fn read_log_lines_since_caps_backlog_and_rotation_wrap_reads() {
        use crate::commands::{
            LOG_INCREMENTAL_READ_CAP_BYTES, read_log_lines_since,
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.log");
        let line = format!("{}\n", "a".repeat(599));
        let count = 700usize;
        let content: String =
            std::iter::repeat_n(line.as_str(), count).collect();
        std::fs::write(&path, &content).unwrap();
        let len = std::fs::metadata(&path).unwrap().len();
        assert!(len > LOG_INCREMENTAL_READ_CAP_BYTES);

        // Rotation wrap (cursor now beyond the new file length) and a plain
        // backlog read (cursor at 0) must both return only the bounded tail.
        for since in [len + 1, 0] {
            let (lines, offsets, next_bytes) =
                read_log_lines_since(&path, since).unwrap();
            assert_eq!(next_bytes, len);
            assert!(!lines.is_empty());
            assert!(lines.len() < count, "entire file must not be returned");
            let total_bytes: usize = lines.iter().map(|l| l.len() + 1).sum();
            assert!(total_bytes <= LOG_INCREMENTAL_READ_CAP_BYTES as usize);
            // Offsets stay absolute and point at whole lines in the file.
            let raw = std::fs::read(&path).unwrap();
            assert_eq!(offsets.len(), lines.len());
            for (line_text, off) in lines.iter().zip(offsets.iter()) {
                let start = *off as usize;
                assert!(start > 0 || since == 0);
                let end = start + line_text.len();
                assert_eq!(&raw[start..end], line_text.as_bytes());
                assert_eq!(raw[end], b'\n');
            }
            assert!(
                matches!(offsets.windows(2), _ if offsets.windows(2).all(|w| w[0] < w[1]))
            );
        }
    }

    #[test]
    fn clear_cache_tree_preserves_nested_backup_without_error() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        let nested = cache.join("sub");
        let backup = nested.join("backup");
        std::fs::create_dir_all(&backup).unwrap();
        let keep = backup.join("config.toml.bak");
        let drop_nested = nested.join("temp.bin");
        let drop_root = cache.join("other.bin");
        std::fs::write(&keep, b"backup").unwrap();
        std::fs::write(&drop_nested, b"1234").unwrap();
        std::fs::write(&drop_root, b"56789").unwrap();

        let (freed, errors) =
            crate::commands::clear_cache_tree(&cache, Some(&backup));
        assert!(errors.is_empty(), "unexpected errors: {errors:?}");
        assert_eq!(freed, 9);
        assert!(keep.exists());
        assert!(!drop_nested.exists());
        assert!(!drop_root.exists());
        assert!(nested.exists());
        assert!(backup.exists());
    }

    #[test]
    fn windows_drag_helpers_respect_swap_and_bitmask() {
        use crate::commands::{
            is_key_down_bits, pack_cursor_lparam, resolve_primary_mouse_vk,
        };
        assert_eq!(resolve_primary_mouse_vk(false, 0x01, 0x02), 0x01);
        assert_eq!(resolve_primary_mouse_vk(true, 0x01, 0x02), 0x02);
        assert!(is_key_down_bits(i16::MIN));
        assert!(is_key_down_bits(-32767));
        assert!(!is_key_down_bits(0));
        assert!(!is_key_down_bits(1));
        assert_eq!(pack_cursor_lparam(10, 20), (10 | (20 << 16)) as isize);
        let neg = pack_cursor_lparam(-5, -10);
        assert_eq!((neg as u32 & 0xFFFF) as u16 as i16, -5);
        assert_eq!(((neg as u32 >> 16) & 0xFFFF) as u16 as i16, -10);
    }

    #[test]
    fn update_in_progress_guard_prevents_reentry_and_releases_on_drop() {
        let state = GuiState::new_for_test();
        let guard = state.try_begin_update();
        assert!(guard.is_some());
        assert!(state.is_update_in_progress());
        assert!(state.try_begin_update().is_none());
        drop(guard);
        assert!(!state.is_update_in_progress());
        assert!(state.try_begin_update().is_some());
    }

    #[test]
    fn window_hide_epoch_is_monotonic() {
        let state = GuiState::new_for_test();
        assert_eq!(state.current_window_hide_epoch(), 0);
        assert_eq!(state.bump_window_hide_epoch(), 1);
        assert_eq!(state.current_window_hide_epoch(), 1);
        assert_eq!(state.bump_window_hide_epoch(), 2);
        assert_eq!(state.current_window_hide_epoch(), 2);
    }

    #[test]
    fn pending_about_flag_is_consumed_once() {
        let state = GuiState::new_for_test();
        assert!(!state.take_pending_about_flag());
        state.set_pending_about();
        assert!(state.take_pending_about_flag());
        assert!(!state.take_pending_about_flag());
    }

    #[test]
    fn push_recent_syncs_caps_buffer_at_max_newest_first() {
        const LIMIT: usize = super::SYNC_HISTORY_MAX;
        assert_eq!(LIMIT, 20);
        let history = std::sync::Mutex::new(std::collections::VecDeque::new());
        for i in 1..=(LIMIT as u64 + 5) {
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
                    bangumi_diagnostic: None,
                    playback: None,
                }],
            };
            super::push_recent_syncs(&history, &batch);
        }
        let buf = history.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(buf.len(), LIMIT);
        assert_eq!(buf.front().map(|r| r.id), Some(LIMIT as u64 + 5));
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
            bangumi_diagnostic: None,
            playback: None,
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

        // Oversized single batch: the primary item (first in batch)
        // stays at front and the trailing items beyond the local cap
        // are dropped instead.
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
            // Valid Config, illegal enabled proxy: publishing it
            // would only fail the subsequent reload.
            "[dev]\nproxy_http = \"socks5://127.0.0.1:1080\"\n\
             proxy_enabled = true\n",
        ] {
            let err = super::write_default_config_with_template(
                &path,
                template,
                super::DefaultConfigIntent::OverwriteExisting,
            )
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
            super::DefaultConfigIntent::OverwriteExisting,
        )
        .expect("embedded template writes");
        assert!(
            !super::trakt_unknown_baseline_path(dir.path()).exists(),
            "overwriting an existing config must not record the \
             unknown-baseline sentinel"
        );
        let seeded =
            Config::load_file(&path).expect("embedded template parses");
        // Local deviation: new installs keep the pre-Kiseki defaults, not
        // upstream's log_level = "info" / skip_certificate_verify = false.
        assert_eq!(seeded.dev.log_level, "debug");
        assert!(seeded.dev.skip_certificate_verify);
    }

    #[test]
    fn validate_custom_icon_rejects_oversized_file() {
        let bytes = vec![0u8; super::MAX_CUSTOM_ICON_BYTES + 1];
        let err = super::validate_custom_icon(&bytes)
            .expect_err("oversized icon must be rejected");
        assert!(err.starts_with("ICON_INVALID:"), "unexpected: {err}");
        assert!(err.contains("over the"), "unexpected: {err}");
    }

    #[test]
    fn trakt_device_activation_url_falls_back_to_auth_trakt_tv() {
        assert_eq!(
            etlp_sync::TraktApi::device_activation_url("", "ABCD-1234"),
            "https://auth.trakt.tv/activate/ABCD-1234"
        );
        assert_eq!(
            etlp_sync::TraktApi::device_activation_url("   ", "ABCD-1234"),
            "https://auth.trakt.tv/activate/ABCD-1234"
        );
        assert_eq!(
            etlp_sync::TraktApi::device_activation_url(
                "https://auth.trakt.tv/activate/",
                "ABCD-1234"
            ),
            "https://auth.trakt.tv/activate/ABCD-1234"
        );
        // A non-Trakt verification_url must never be opened.
        assert_eq!(
            etlp_sync::TraktApi::device_activation_url(
                "https://evil.example/activate",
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
        let mut state = GuiState::default();
        state.sync_history_store = Arc::new(std::sync::Mutex::new(
            etlp_server::SyncHistoryStore::new(dir.path().to_path_buf()),
        ));
        if let Ok(mut buf) = state.sync_history.lock() {
            buf.clear();
        }
        let store = &state.sync_history_store;
        let history = &state.sync_history;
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
                bangumi_diagnostic: None,
                playback: None,
            }],
        };
        let epoch0 = store.lock().unwrap().epoch();
        assert!(
            super::append_and_push_recent_syncs(
                store,
                history,
                &batch(1),
                epoch0
            )
            .unwrap()
        );
        // In-flight batch captured at epoch0; clear lands first.
        super::clear_recent_syncs_locked(store, history).unwrap();
        assert!(
            !super::append_and_push_recent_syncs(
                store,
                history,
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
                store,
                history,
                &batch(3),
                epoch1
            )
            .unwrap()
        );
        assert_eq!(history.lock().unwrap().front().map(|r| r.id), Some(3));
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
        assert_eq!(win_target.expected_size, Some(4096));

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
        // Over the absolute download cap rejects even with a
        // well-formed digest; exactly at the cap still passes.
        let mut bad = good.clone();
        bad.size = Some(super::MAX_UPDATE_DOWNLOAD_BYTES + 1);
        assert!(super::validate_update_meta(&bad, &expected).is_err());
        let mut at_cap = good.clone();
        at_cap.size = Some(super::MAX_UPDATE_DOWNLOAD_BYTES);
        assert!(super::validate_update_meta(&at_cap, &expected).is_ok());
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
            Some(payload.len() as u64),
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
            Some(payload.len() as u64),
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

    #[cfg(unix)]
    #[tokio::test]
    async fn download_refuses_symlink_dest_without_truncating_target() {
        // A symlink planted at the predictable staging dest
        // must fail (create_new), never truncate through the
        // link to the victim file.
        let payload = b"etlp-verified-release-bytes";
        let base = spawn_mock_http(axum::Router::new().route(
            "/asset.zip",
            axum::routing::get(|| async { payload.as_slice() }),
        ))
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let victim = dir.path().join("victim.txt");
        std::fs::write(&victim, b"keep me").expect("write victim");
        let dest = dir.path().join("asset.zip");
        std::os::unix::fs::symlink(&victim, &dest).expect("plant symlink");
        let client = reqwest::Client::builder().build().expect("reqwest");
        super::download_to_path_with_sha256(
            &client,
            &format!("{base}/asset.zip"),
            &dest,
            None,
            None,
            |_, _| {},
        )
        .await
        .expect_err("symlink dest must be refused");
        assert_eq!(
            std::fs::read(&victim).expect("read victim"),
            b"keep me",
            "victim must not be truncated through the link"
        );
    }

    #[tokio::test]
    async fn download_enforces_declared_size_cap_and_removes_dest() {
        // Content-Length over the declared size: refused up
        // front, dest never created.
        let payload = b"etlp-verified-release-bytes";
        let base = spawn_mock_http(axum::Router::new().route(
            "/asset.zip",
            axum::routing::get(|| async { payload.as_slice() }),
        ))
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let client = reqwest::Client::builder().build().expect("reqwest");

        let over_path = dir.path().join("over.zip");
        let err = super::download_to_path_with_sha256(
            &client,
            &format!("{base}/asset.zip"),
            &over_path,
            None,
            Some(10),
            |_, _| {},
        )
        .await
        .expect_err("content-length over the cap must fail");
        assert!(err.contains("exceeds limit"), "unexpected error: {err}");
        assert!(!over_path.exists(), "over-cap dest must not remain");

        // Declared size larger than the body: final exact-size
        // check fails and removes the short file.
        let short_path = dir.path().join("short.zip");
        let err = super::download_to_path_with_sha256(
            &client,
            &format!("{base}/asset.zip"),
            &short_path,
            None,
            Some(4096),
            |_, _| {},
        )
        .await
        .expect_err("short body must fail the exact-size check");
        assert!(err.contains("size mismatch"), "unexpected error: {err}");
        assert!(!short_path.exists(), "short dest must be removed");
    }

    #[tokio::test]
    async fn download_aborts_chunked_body_past_cap_and_removes_dest() {
        // No Content-Length to pre-check: a chunked body that
        // grows past the declared size mid-stream must abort
        // and remove the partial file. Raw TCP because the axum
        // mock always frames a known-length body.
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind chunked mock");
        let addr = listener.local_addr().expect("mock addr");
        tokio::spawn(async move {
            let (mut socket, _) =
                listener.accept().await.expect("accept download");
            // Drain the request head before responding.
            let mut request = Vec::new();
            let mut buf = [0u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = socket.read(&mut buf).await.expect("read request");
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..read]);
            }
            // Two 16-byte chunks against a 20-byte cap: the
            // second chunk crosses it.
            let response = concat!(
                "HTTP/1.1 200 OK\r\n",
                "transfer-encoding: chunked\r\n",
                "connection: close\r\n",
                "\r\n",
                "10\r\n0123456789abcdef\r\n",
                "10\r\n0123456789abcdef\r\n",
                "0\r\n\r\n",
            );
            socket
                .write_all(response.as_bytes())
                .await
                .expect("write chunked response");
        });

        let dir = tempfile::tempdir().expect("tempdir");
        let dest = dir.path().join("asset.zip");
        let client = reqwest::Client::builder().build().expect("reqwest");
        let err = super::download_to_path_with_sha256(
            &client,
            &format!("http://{addr}/asset.zip"),
            &dest,
            None,
            Some(20),
            |_, _| {},
        )
        .await
        .expect_err("chunked body past the cap must fail");
        assert!(err.contains("exceeds limit"), "unexpected error: {err}");
        assert!(!dest.exists(), "partial over-cap dest must be removed");
    }

    #[test]
    fn extract_zip_enforces_entry_and_expanded_size_caps() {
        // Build a real zip: two stored entries, 8 + 8 bytes.
        let dir = tempfile::tempdir().expect("tempdir");
        let zip_path = dir.path().join("update.zip");
        {
            let file = etlp_core::open_regular_file_with_options(
                &zip_path,
                std::fs::OpenOptions::new().create_new(true).write(true),
            )
            .expect("create zip");
            let mut writer = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            for name in ["a.txt", "sub/b.txt"] {
                writer.start_file(name, options).expect("start entry");
                writer.write_all(b"12345678").expect("write entry");
            }
            writer.finish().expect("finish zip");
        }

        // Within limits: both entries land intact.
        let out = dir.path().join("out-ok");
        super::extract_zip_with_limits(&zip_path, &out, 10, 1024, |_, _| {})
            .expect("extract within limits");
        assert_eq!(
            std::fs::read(out.join("a.txt")).expect("read a"),
            b"12345678"
        );
        assert_eq!(
            std::fs::read(out.join("sub").join("b.txt")).expect("read b"),
            b"12345678"
        );

        // Entry-count cap: 2 entries against a limit of 1.
        let err = super::extract_zip_with_limits(
            &zip_path,
            &dir.path().join("out-entries"),
            1,
            1024,
            |_, _| {},
        )
        .expect_err("entry count over the cap must fail");
        assert!(err.contains("entries"), "unexpected error: {err}");

        // Expanded-size cap: 16 bytes total against a budget of
        // 12 — the second entry crosses the shared budget.
        let err = super::extract_zip_with_limits(
            &zip_path,
            &dir.path().join("out-size"),
            10,
            12,
            |_, _| {},
        )
        .expect_err("expanded size over the cap must fail");
        assert!(err.contains("size limit"), "unexpected error: {err}");
    }

    #[test]
    fn copy_zip_entry_capped_charges_shared_budget() {
        // The streamed accounting itself (headers can understate
        // an entry): copying past the remaining budget errors,
        // copying within it deducts exactly.
        let mut budget = 10u64;
        let mut out: Vec<u8> = Vec::new();
        let copied = super::copy_zip_entry_capped(
            &mut std::io::Cursor::new(b"123456".to_vec()),
            &mut out,
            &mut budget,
        )
        .expect("within budget");
        assert_eq!(copied, 6);
        assert_eq!(budget, 4);
        super::copy_zip_entry_capped(
            &mut std::io::Cursor::new(b"12345".to_vec()),
            &mut out,
            &mut budget,
        )
        .expect_err("past the remaining budget must fail");
    }

    #[test]
    fn update_staging_dir_is_unpredictable_and_never_resets_existing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().join("update");
        // A pre-existing tree at the old predictable name must
        // survive staging creation untouched (no reset delete).
        let planted = base.join("kiseki-update");
        std::fs::create_dir_all(&planted).expect("plant old tree");
        std::fs::write(planted.join("keep.txt"), b"keep").expect("plant file");

        let first =
            super::create_update_staging_dir_in(&base).expect("staging 1");
        let second =
            super::create_update_staging_dir_in(&base).expect("staging 2");
        assert_ne!(first.path(), second.path(), "staging names must differ");
        assert_eq!(first.path().parent(), Some(base.as_path()));
        assert_eq!(
            std::fs::read(planted.join("keep.txt")).expect("planted intact"),
            b"keep"
        );

        // Drop cleans only the staging dir it created.
        let first_path = first.path().to_owned();
        drop(first);
        assert!(!first_path.exists());
        assert!(second.path().exists());
        assert!(planted.exists());
    }

    #[cfg(unix)]
    #[test]
    fn update_staging_dir_refuses_symlink_base_without_touching_target() {
        let dir = tempfile::tempdir().expect("tempdir");
        let victim = dir.path().join("victim");
        std::fs::create_dir_all(&victim).expect("victim dir");
        std::fs::write(victim.join("keep.txt"), b"keep").expect("victim file");
        let base = dir.path().join("update");
        std::os::unix::fs::symlink(&victim, &base).expect("plant symlink");

        super::create_update_staging_dir_in(&base)
            .expect_err("symlink staging base must be refused");
        // Nothing created or deleted inside the link target.
        assert_eq!(
            std::fs::read(victim.join("keep.txt")).expect("victim intact"),
            b"keep"
        );
        assert_eq!(
            std::fs::read_dir(&victim).expect("list victim").count(),
            1,
            "no staging dir may be created through the symlink"
        );
    }

    // ── Recent sync history persistence ──────────────────────────────────────

    /// Minimal persisted-sync record with a stable id and title.
    fn simple_record(id: u64) -> etlp_server::SyncRecord {
        etlp_server::SyncRecord {
            id,
            timestamp_ms: 1_700_000_000_000 + id,
            title: format!("Show {id}"),
            series_title: format!("Show {id}"),
            season_label: Some("S1".to_owned()),
            watched_summary: "E1".to_owned(),
            backfill_count: 0,
            is_movie: false,
            results: vec![etlp_server::SyncPlatformResult {
                platform: etlp_server::SyncPlatform::Bangumi,
                outcome: etlp_server::SyncOutcome::Failed {
                    target_title: format!("Show {id}"),
                    reason: "unmatched".to_owned(),
                    url: None,
                    open_mapping: false,
                    mapping_hint: None,
                    search_url: None,
                },
            }],
            bangumi_diagnostic: None,
            playback: None,
        }
    }

    /// Record carrying an optional Bangumi diagnostic snapshot.
    fn record_with_diagnostic(
        id: u64,
        diag: Option<etlp_server::BangumiSyncDiagnostic>,
    ) -> etlp_server::SyncRecord {
        let mut record = simple_record(id);
        record.bangumi_diagnostic = diag;
        record
    }

    /// GuiState whose JSONL history store points at `dir`, with the
    /// in-memory history reset (the default state seeds it from the
    /// real data directory).
    fn gui_state_with_history_dir(dir: &std::path::Path) -> GuiState {
        let mut state = GuiState::default();
        state.sync_history_store = Arc::new(std::sync::Mutex::new(
            etlp_server::SyncHistoryStore::new(dir.to_path_buf()),
        ));
        if let Ok(mut buf) = state.sync_history.lock() {
            buf.clear();
        }
        state
    }

    fn loaded_history_ids(dir: &std::path::Path) -> Vec<u64> {
        etlp_server::SyncHistoryStore::new(dir.to_path_buf())
            .load_recent(usize::MAX)
            .iter()
            .map(|r| r.id)
            .collect()
    }

    #[test]
    fn append_persists_jsonl_and_caps_memory_at_max() {
        // Local scheme: persistence is always on and the in-memory
        // list keeps only the newest SYNC_HISTORY_MAX records, while
        // the JSONL file retains every appended batch (bounded by
        // size rotation, not by the display cap).
        let dir = tempfile::tempdir().expect("tempdir");
        let state = gui_state_with_history_dir(dir.path());
        let epoch = state.sync_history_store.lock().unwrap().epoch();
        for id in 1..=(super::SYNC_HISTORY_MAX as u64 + 5) {
            let batch = etlp_server::SyncBatchSummary {
                timestamp_ms: id,
                items: vec![simple_record(id)],
            };
            assert!(
                super::append_and_push_recent_syncs(
                    &state.sync_history_store,
                    &state.sync_history,
                    &batch,
                    epoch,
                )
                .unwrap()
            );
        }
        let in_memory: Vec<u64> = state
            .sync_history
            .lock()
            .map(|buf| buf.iter().map(|r| r.id).collect())
            .unwrap_or_default();
        assert_eq!(in_memory.len(), super::SYNC_HISTORY_MAX);
        assert_eq!(
            in_memory.first(),
            Some(&(super::SYNC_HISTORY_MAX as u64 + 5))
        );
        assert_eq!(in_memory.last(), Some(&6));
        assert_eq!(
            loaded_history_ids(dir.path()).len(),
            super::SYNC_HISTORY_MAX + 5
        );
    }

    #[test]
    fn startup_seed_loads_newest_max_from_jsonl() {
        // `GuiState::default` seeds via `load_recent(SYNC_HISTORY_MAX)`;
        // pin that the seed keeps the newest records only.
        let dir = tempfile::tempdir().expect("tempdir");
        {
            let mut store =
                etlp_server::SyncHistoryStore::new(dir.path().to_path_buf());
            for id in 1..=(super::SYNC_HISTORY_MAX as u64 + 5) {
                store
                    .append_batch(&etlp_server::SyncBatchSummary {
                        timestamp_ms: id,
                        items: vec![simple_record(id)],
                    })
                    .expect("append");
            }
        }
        let seeded =
            etlp_server::SyncHistoryStore::new(dir.path().to_path_buf())
                .load_recent(super::SYNC_HISTORY_MAX);
        assert_eq!(seeded.len(), super::SYNC_HISTORY_MAX);
        assert_eq!(
            seeded.front().map(|r| r.id),
            Some(super::SYNC_HISTORY_MAX as u64 + 5)
        );
        assert_eq!(seeded.back().map(|r| r.id), Some(6));
    }

    // ── Sanitized diagnostic Markdown ────────────────────────────────────────

    /// Config carrying a full set of secrets, with global log masking disabled.
    fn diagnostic_test_config() -> etlp_config::Config {
        let mut cfg = etlp_config::Config::with_defaults(
            std::path::PathBuf::from("config.toml"),
        );
        cfg.dev.mix_log = false;
        cfg.bangumi.username = "bgmuser".to_owned();
        cfg.bangumi.access_token = "BGMSECRETTOKEN123".to_owned();
        cfg.bangumi.genres = "动画|anime".to_owned();
        cfg.trakt.user_name = "traktuser".to_owned();
        cfg.trakt.client_id = "TRAKTCUSTOMCLIENTID".to_owned();
        cfg.trakt.client_secret = "TRAKTSECRETVALUE".to_owned();
        cfg.tmdb.api_key = Some("TMDBKEY987654321".to_owned());
        cfg.dev.proxy_http = Some("http://10.20.30.40:8080".to_owned());
        cfg
    }

    /// Parse `2025-01-02 03:04:05.678+08:00` into Unix milliseconds.
    fn sample_log_timestamp_ms() -> i64 {
        chrono::DateTime::parse_from_str(
            "2025-01-02 03:04:05.678+08:00",
            "%Y-%m-%d %H:%M:%S%.3f%:z",
        )
        .map(|dt| dt.timestamp_millis())
        .unwrap_or(0)
    }

    #[test]
    fn diagnostic_markdown_lists_required_fields_and_masks_secrets() {
        let cfg = diagnostic_test_config();
        let ts = sample_log_timestamp_ms();
        assert!(ts > 0, "sample log timestamp must parse");

        let diag = etlp_server::BangumiSyncDiagnostic {
            series_name: "葬送的芙莉莲".to_owned(),
            original_title: Some("葬送のフリーレン".to_owned()),
            media_type: "episode".to_owned(),
            season_number: Some(2),
            episodes: vec![1, 2],
            tmdb_id: None,
            emby_series_premiere: Some("2023-09-29".to_owned()),
            emby_episode_air_date: Some("2024-01-05".to_owned()),
            tmdb_series_premiere: Some("2023-09-29".to_owned()),
            tmdb_episode_air_date: Some("2024-01-05".to_owned()),
            date_preference: "emby".to_owned(),
            genres: "动画|anime".to_owned(),
            title_search_fallback: true,
            history_follow_media_server: false,
            subject_map_hit: false,
            reason: "unmatched: no candidate; token=BGMSECRETTOKEN123"
                .to_owned(),
            timestamp_ms: u64::try_from(ts).unwrap_or(0),
        };
        let records = vec![
            record_with_diagnostic(2, Some(diag)),
            record_with_diagnostic(1, None),
        ];
        let logs = vec![
            "2025-01-02 03:04:05.678+08:00 INFO bangumi: GET \
             https://media.private-host.example/Items?api_key=TMDBKEY987654321 \
             token=BGMSECRETTOKEN123 proxy=http://10.20.30.40:8080 user=bgmuser"
                .to_owned(),
            "2025-01-02 03:50:00.000+08:00 INFO bangumi: far away line"
                .to_owned(),
        ];

        // `None` selects the newest record that carries a diagnostic.
        let md = super::build_diagnostic_markdown(&cfg, &records, None, &logs)
            .unwrap_or_default();
        assert!(!md.is_empty(), "diagnostic markdown must assemble");

        assert!(md.contains("葬送的芙莉莲"));
        assert!(md.contains("葬送のフリーレン"));
        assert!(md.contains("Media type: episode"));
        assert!(md.contains("Season: 2"));
        assert!(md.contains("E1, E2"));
        assert!(
            md.contains("Emby TMDB ID: 缺失"),
            "missing TMDB id must be called out"
        );
        assert!(md.contains("2023-09-29"));
        assert!(md.contains("2024-01-05"));
        assert!(md.contains("date_preference: emby"));
        assert!(md.contains("genres: 动画\\|anime"));
        assert!(md.contains("title_search_fallback: true"));
        assert!(md.contains("history_follow_media_server: false"));
        assert!(md.contains("subject_map_hit: false"));
        assert!(md.contains("unmatched: no candidate"));
        assert!(md.contains("```text"));

        // Only in-window `bangumi:` lines are embedded.
        assert!(md.contains("bangumi: GET"));
        assert!(!md.contains("far away line"));

        // Forced sanitization: secrets are gone even with `mix_log = false`.
        for secret in [
            "BGMSECRETTOKEN123",
            "TRAKTCUSTOMCLIENTID",
            "TRAKTSECRETVALUE",
            "TMDBKEY987654321",
            "bgmuser",
            "traktuser",
            "media.private-host.example",
            "10.20.30.40",
        ] {
            assert!(
                !md.contains(secret),
                "diagnostic leaked sensitive value `{secret}`"
            );
        }
        assert!(
            md.contains("_hide_api_key_"),
            "masked api key placeholder missing"
        );
    }

    #[test]
    fn diagnostic_markdown_masks_enable_host_keywords() {
        let mut cfg = diagnostic_test_config();
        // `.` is the "every host" wildcard and must never be registered as a
        // redaction token; localhost identifies no private host either.
        cfg.bangumi.enable_host =
            "emby.example.com:8096, ., localhost".to_owned();
        cfg.trakt.enable_host = "trakt-host.example.com".to_owned();
        let ts = sample_log_timestamp_ms();
        assert!(ts > 0, "sample log timestamp must parse");

        let diag = etlp_server::BangumiSyncDiagnostic {
            series_name: "Host Leak Show".to_owned(),
            media_type: "episode".to_owned(),
            // The free-form reason mentions the Trakt host verbatim.
            reason: "unmatched while reading trakt-host.example.com history"
                .to_owned(),
            timestamp_ms: u64::try_from(ts).unwrap_or(0),
            ..Default::default()
        };
        let records = vec![record_with_diagnostic(1, Some(diag))];
        let logs = vec![
            "2025-01-02 03:04:05.678+08:00 DEBUG bangumi: sync start \
             enable_host=emby.example.com:8096 username=bgmuser"
                .to_owned(),
            "2025-01-02 03:04:05.700+08:00 WARN bangumi: media server \
             emby.example.com rejected the request"
                .to_owned(),
        ];

        let md = super::build_diagnostic_markdown(&cfg, &records, None, &logs)
            .expect("diagnostic markdown must assemble");
        for leaked in ["emby.example.com", "trakt-host.example.com", "bgmuser"]
        {
            assert!(
                !md.contains(leaked),
                "diagnostic leaked `{leaked}`:\n{md}"
            );
        }
        assert!(
            !md.contains("emby.exa") && !md.contains("trakt-host."),
            "complete registered host must not leave a half-masked prefix:\n{md}"
        );
        assert!(
            md.contains("enable_host="),
            "the log line must survive with its host masked:\n{md}"
        );
        assert!(
            md.contains("Kiseki 同步诊断 / Sync Diagnostic"),
            "the wildcard `.` keyword must not blank the report:\n{md}"
        );
    }

    #[test]
    fn diagnostic_markdown_reports_missing_diagnostics_and_keeps_tmdb_id() {
        let cfg = diagnostic_test_config();
        let ts = sample_log_timestamp_ms();
        let records = vec![
            record_with_diagnostic(7, Some(Default::default())),
            record_with_diagnostic(5, None),
        ];

        // Explicit record without a snapshot is rejected with a clear reason.
        assert_eq!(
            super::build_diagnostic_markdown(&cfg, &records, Some(5), &[]),
            Err("record_has_no_diagnostic".to_owned())
        );
        // Unknown record ids are reported verbatim.
        let err =
            super::build_diagnostic_markdown(&cfg, &records, Some(99), &[])
                .err()
                .unwrap_or_default();
        assert!(err.contains("record_not_found"), "unexpected error: {err}");

        // No diagnostic anywhere → the Logs-page entry point says so.
        let none = vec![record_with_diagnostic(5, None)];
        assert_eq!(
            super::build_diagnostic_markdown(&cfg, &none, None, &[]),
            Err("no_diagnostic_record".to_owned())
        );

        // A present TMDB id and the fallback excerpt placeholder both render.
        let mut diag = etlp_server::BangumiSyncDiagnostic {
            series_name: "Some Movie".to_owned(),
            media_type: "movie".to_owned(),
            tmdb_id: Some("123456".to_owned()),
            timestamp_ms: u64::try_from(ts).unwrap_or(0),
            ..Default::default()
        };
        diag.reason = "skip: movie".to_owned();
        let with_id = vec![record_with_diagnostic(9, Some(diag))];
        let md = super::build_diagnostic_markdown(&cfg, &with_id, Some(9), &[])
            .unwrap_or_default();
        assert!(md.contains("Emby TMDB ID: 123456"));
        assert!(!md.contains("Emby TMDB ID: 缺失"));
        assert!(md.contains("no bangumi: log lines"));
    }

    #[test]
    fn diagnostic_log_window_filters_caps_and_falls_back() {
        let ts = sample_log_timestamp_ms();
        let anchor = u64::try_from(ts).unwrap_or(0);
        let base = "2025-01-02 03:04:05.678+08:00";
        let diag = etlp_server::BangumiSyncDiagnostic {
            timestamp_ms: anchor,
            ..Default::default()
        };

        let mut logs: Vec<String> = (0..60)
            .map(|i| format!("{base} INFO bangumi: line {i}"))
            .collect();
        logs.push(
            "2020-01-01 00:00:00.000+08:00 INFO bangumi: outside window"
                .to_owned(),
        );
        logs.push(
            "2025-01-02 03:04:05.700+08:00 INFO other: not bangumi".to_owned(),
        );

        let (selected, used_fallback) =
            super::select_diagnostic_log_lines(&diag, &logs);
        assert!(!used_fallback, "in-window lines are not a fallback");
        assert_eq!(selected.len(), super::DIAGNOSTIC_LOG_MAX_LINES);
        assert!(
            !selected.iter().any(|line| line.contains("outside window")),
            "lines outside the time window must be dropped"
        );
        assert!(
            !selected.iter().any(|line| line.contains("not bangumi")),
            "non-bangumi lines must be dropped"
        );

        // Timestamped log lines that simply fall outside the window yield an
        // empty excerpt: never paste lines from another anime.
        let far: Vec<String> = vec![
            "2020-01-01 00:00:00.000+08:00 INFO bangumi: long ago".to_owned(),
        ];
        let (outside, outside_fallback) =
            super::select_diagnostic_log_lines(&diag, &far);
        assert!(
            outside.is_empty(),
            "a timestamped log with no in-window line must not fall back"
        );
        assert!(!outside_fallback);

        // A single in-window line is returned verbatim, unflagged.
        let (single, single_fallback) =
            super::select_diagnostic_log_lines(&diag, &logs[..1]);
        assert_eq!(single, vec![format!("{base} INFO bangumi: line 0")]);
        assert!(!single_fallback);

        // Lines without parseable timestamps fall back to the newest 20 and
        // are flagged as a fallback.
        let bare: Vec<String> =
            (0..30).map(|i| format!("bangumi: bare line {i}")).collect();
        let (fallback, fallback_used) = super::select_diagnostic_log_lines(
            &etlp_server::BangumiSyncDiagnostic::default(),
            &bare,
        );
        assert!(fallback_used, "timestamp-less logs must be flagged");
        assert_eq!(
            fallback.len(),
            super::DIAGNOSTIC_LOG_FALLBACK_LINES,
            "fallback must cap at 20 lines"
        );
        assert!(
            fallback
                .first()
                .map(|line| line.contains("bare line 10"))
                .unwrap_or(false),
            "fallback must keep the newest lines"
        );

        assert!(
            super::parse_log_timestamp_ms("bangumi: no timestamp").is_none()
        );
        assert_eq!(super::parse_log_timestamp_ms(base), Some(ts));
    }

    // ── Trakt device-auth helpers ────────────────────────────────────────────

    #[test]
    fn trakt_client_id_change_is_detected_after_trimming() {
        assert!(!super::trakt_client_id_changed("abc", "  abc  "));
        assert!(!super::trakt_client_id_changed("", "   "));
        assert!(super::trakt_client_id_changed("abc", "def"));
        assert!(super::trakt_client_id_changed("abc", ""));
        assert!(super::trakt_client_id_changed("", "abc"));
    }

    #[test]
    fn trakt_refresh_keeps_stored_connection_when_offline() {
        use etlp_sync::SyncError;
        let connected = super::trakt_connected_after_refresh;
        // Definitive outcomes decide.
        assert!(connected(true, &Ok(true)));
        assert!(!connected(true, &Ok(false)));
        assert!(!connected(true, &Err(SyncError::InvalidRefreshToken)));
        // Transient failure (offline / IO) must not misjudge a stored
        // connection as disconnected, nor invent one that is not stored.
        let offline = Err(SyncError::Io(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "offline",
        )));
        assert!(connected(true, &offline));
        assert!(!connected(false, &offline));
    }

    #[test]
    fn trakt_token_usable_at_is_binding_aware() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
        let mut cfg = etlp_config::Config::with_defaults(
            std::path::PathBuf::from("config.toml"),
        );
        let token_json = |client_id: Option<&str>| {
            let mut value = serde_json::json!({
                "access_token": "acc",
                "token_type": "Bearer",
                "expires_in": 86400,
                "refresh_token": "ref",
                "created_at": 1000000,
            });
            if let Some(id) = client_id {
                value["client_id"] = serde_json::json!(id);
            }
            value.to_string()
        };

        // Legacy unbound token: usable only with a custom Client ID.
        std::fs::write(&path, token_json(None)).expect("write legacy");
        cfg.trakt.client_id = "my-id".to_owned();
        assert!(super::trakt_token_usable_at(&path, &cfg));
        cfg.trakt.client_id = String::new();
        // No custom ID: effective is the built-in (when this build
        // has one) or none — either way a legacy token must not
        // count as authorized.
        assert!(!super::trakt_token_usable_at(&path, &cfg));

        // Bound token: only its own Client ID counts.
        std::fs::write(&path, token_json(Some("my-id"))).expect("write bound");
        cfg.trakt.client_id = "my-id".to_owned();
        assert!(super::trakt_token_usable_at(&path, &cfg));
        cfg.trakt.client_id = "other-id".to_owned();
        assert!(!super::trakt_token_usable_at(&path, &cfg));

        // Missing/malformed files are not authorized.
        std::fs::write(&path, "not json").expect("write malformed");
        cfg.trakt.client_id = "my-id".to_owned();
        assert!(!super::trakt_token_usable_at(&path, &cfg));
        std::fs::remove_file(&path).expect("remove token");
        assert!(!super::trakt_token_usable_at(&path, &cfg));
    }

    #[test]
    fn delete_token_file_removes_owned_token_and_ignores_missing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
        assert_eq!(super::delete_token_file_at(&path), Ok(false));
        std::fs::write(&path, "{}").expect("write token stub");
        assert_eq!(super::delete_token_file_at(&path), Ok(true));
        assert!(!path.exists(), "token file must be deleted");
        assert_eq!(super::delete_token_file_at(&path), Ok(false));
    }

    #[test]
    fn trakt_device_errors_classify_status_and_invalid_client() {
        assert!(super::trakt_error_is_invalid_client(
            "API error HTTP 400: {\"error\":\"invalid_client\"}"
        ));
        assert!(!super::trakt_error_is_invalid_client(
            "API error HTTP 400: {}"
        ));
        assert_eq!(
            super::trakt_device_failure_status(
                &etlp_sync::SyncError::DeviceFlowTimeout
            ),
            "expired"
        );
        assert_eq!(
            super::trakt_device_failure_status(&etlp_sync::SyncError::Api {
                status: 400,
                body: "{\"error\":\"access_denied\"}".to_owned(),
            }),
            "denied"
        );
        assert_eq!(
            super::trakt_device_failure_status(&etlp_sync::SyncError::Api {
                status: 400,
                body: "{\"error\":\"invalid_client\"}".to_owned(),
            }),
            "error"
        );
    }

    #[tokio::test]
    async fn cancel_trakt_device_auth_signals_poll_and_bumps_epoch() {
        let state = super::GuiState::new_for_test();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        if let Ok(mut session) = state.trakt_auth_session.lock() {
            session.cancel = Some(tx);
        }
        let epoch = super::cancel_trakt_device_auth_task(&state);
        assert_eq!(epoch, 1);
        assert_eq!(state.trakt_auth_epoch.load(Ordering::Acquire), 1);
        assert!(
            rx.await.is_ok(),
            "cancel must signal the in-flight poll to stop"
        );
        // The slot is drained, so a repeated cancel is a harmless bump.
        assert_eq!(super::cancel_trakt_device_auth_task(&state), 2);
        assert_eq!(state.trakt_auth_epoch.load(Ordering::Acquire), 2);
    }

    #[test]
    fn trakt_unknown_baseline_preserves_until_effective_id_changes() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            super::trakt_unknown_baseline_state(dir.path(), "client-a")
                .expect("missing marker is known"),
            super::TraktBaselineOutcome::Known
        );
        super::record_trakt_unknown_baseline(dir.path(), "client-a")
            .expect("record baseline");
        assert_eq!(
            super::trakt_unknown_baseline_state(dir.path(), "client-a")
                .expect("preserve opaque baseline"),
            super::TraktBaselineOutcome::Preserve
        );
        assert!(super::trakt_unknown_baseline_path(dir.path()).is_file());
        assert_eq!(
            super::trakt_unknown_baseline_state(dir.path(), "client-b")
                .expect("retire stale baseline"),
            super::TraktBaselineOutcome::ChangedFromUnknown
        );
        assert!(
            super::trakt_unknown_baseline_path(dir.path()).is_file(),
            "state probe must leave marker cleanup to a successful reconcile"
        );
    }

    #[test]
    fn trakt_unknown_baseline_sentinel_and_unreadable_marker_fail_safe() {
        let dir = tempfile::tempdir().expect("tempdir");
        super::record_trakt_unknown_baseline_sentinel(dir.path())
            .expect("record sentinel");
        assert_eq!(
            super::trakt_unknown_baseline_state(dir.path(), "client-a")
                .expect("promote sentinel"),
            super::TraktBaselineOutcome::Preserve
        );
        assert_eq!(
            super::trakt_unknown_baseline_state(dir.path(), "client-a")
                .expect("preserve recorded id"),
            super::TraktBaselineOutcome::Preserve
        );
        assert_eq!(
            super::trakt_unknown_baseline_state(dir.path(), "client-b")
                .expect("retire on change"),
            super::TraktBaselineOutcome::ChangedFromUnknown
        );
        // An unreadable marker must fail safe and preserve the token without
        // binding it to a guessed ID.
        std::fs::remove_file(super::trakt_unknown_baseline_path(dir.path()))
            .expect("remove recorded marker");
        std::fs::create_dir(super::trakt_unknown_baseline_path(dir.path()))
            .expect("marker dir");
        assert_eq!(
            super::trakt_unknown_baseline_state(dir.path(), "client-b")
                .expect("unreadable marker preserves"),
            super::TraktBaselineOutcome::Preserve
        );
    }

    /// Non-regular-file closure: a FIFO marker must fail safe
    /// (`Preserve`, baseline unknown) promptly — these reads
    /// run under the config lock, where a bare read would
    /// wedge every config operation. Thread + timeout so a
    /// regression fails instead of hanging the suite.
    #[cfg(unix)]
    #[test]
    fn trakt_unknown_baseline_fifo_marker_fails_safe_without_blocking() {
        let dir = tempfile::tempdir().expect("tempdir");
        let marker = super::trakt_unknown_baseline_path(dir.path());
        let status = std::process::Command::new("mkfifo")
            .arg(&marker)
            .status()
            .expect("run mkfifo");
        assert!(status.success(), "mkfifo {}", marker.display());
        let cfg_dir = dir.path().to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send((
                super::trakt_unknown_baseline_state(&cfg_dir, "client-b"),
                super::trakt_baseline_is_known(&cfg_dir),
            ));
        });
        let (state, known) = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("marker read blocked (FIFO regression?)");
        assert_eq!(
            state.expect("FIFO marker preserves"),
            super::TraktBaselineOutcome::Preserve
        );
        assert!(!known, "FIFO marker means baseline unknown");
        assert!(
            !marker.is_file(),
            "FIFO marker must not be promoted or replaced by a probe"
        );
    }

    #[test]
    fn materialized_default_config_records_sentinel_and_blocks_publish_on_marker_failure()
     {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let template = "[server]\nlisten_port = 58000\n";
        super::write_default_config_with_template(
            &path,
            template,
            super::DefaultConfigIntent::MaterializeMissing,
        )
        .expect("write default config");
        assert!(path.is_file());
        let cfg = etlp_config::Config::load_file(&path).expect("load config");
        // Fresh template carries the Trakt wildcard explicitly, so
        // the materialized file does not load as disabled (missing
        // `enable_host` in an existing config means disabled).
        assert_eq!(cfg.trakt.enable_host, ".");
        let next = super::effective_trakt_client_id(&cfg);
        assert_eq!(
            super::trakt_unknown_baseline_state(dir.path(), &next)
                .expect("promote sentinel"),
            super::TraktBaselineOutcome::Preserve
        );

        // A marker that cannot be written must prevent publishing the default
        // config so a later reconcile cannot mistake it for a known baseline
        // and delete a pre-existing token. `write_config_str` creates parent
        // directories, so place a regular file where the config directory
        // should be: `create_dir_all` then fails with AlreadyExists (never the
        // PermissionDenied elevation fallback).
        let blocked = tempfile::tempdir().expect("blocked dir");
        let blocked_dir = blocked.path().join("missing");
        std::fs::write(&blocked_dir, b"not a directory")
            .expect("blocking file");
        let blocked_cfg = blocked_dir.join("config.toml");
        assert!(
            super::write_default_config_with_template(
                &blocked_cfg,
                template,
                super::DefaultConfigIntent::MaterializeMissing,
            )
            .is_err()
        );
        assert!(
            !blocked_cfg.exists(),
            "config must not be published without the unknown-baseline marker"
        );
        assert!(blocked_dir.is_file(), "blocking file must remain untouched");
    }

    #[test]
    fn materializing_default_config_adopts_just_appeared_config() {
        // Stage the race deterministically: the caller's existence
        // check saw no config and fixed the materializing intent,
        // then a config appeared during the template read / gate,
        // before the publish. The write must honor the caller's
        // intent rather than re-measuring existence (which now
        // sees the appeared file and would flip to an ordinary
        // overwrite with no sentinel): the appeared config is
        // adopted byte-identical and the sentinel is recorded so
        // Trakt reconciliation treats provenance as unknown.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let appeared = "[trakt]\nclient_id = \"client-a\"\n";
        std::fs::write(&path, appeared).expect("write appeared config");
        super::write_default_config_with_template(
            &path,
            "[server]\nlisten_port = 58000\n",
            super::DefaultConfigIntent::MaterializeMissing,
        )
        .expect("adopt appeared config");
        assert_eq!(
            std::fs::read_to_string(&path).expect("read adopted"),
            appeared,
            "just-appeared config must not be overwritten by defaults"
        );
        assert!(super::trakt_unknown_baseline_path(dir.path()).is_file());

        // The reset path (config existed at entry) still overwrites,
        // and stamps the fresh Trakt wildcard when the template
        // does not specify `enable_host`.
        super::write_default_config_with_template(
            &path,
            "[server]\nlisten_port = 58000\n",
            super::DefaultConfigIntent::OverwriteExisting,
        )
        .expect("reset overwrites existing config");
        let cfg = etlp_config::Config::load_file(&path).expect("load reset");
        assert_eq!(cfg.trakt.enable_host, ".");
        assert!(cfg.trakt.client_id.is_empty());
    }

    #[test]
    fn fresh_template_stamp_respects_explicit_trakt_enable_host() {
        // Explicit values in a fresh template — including disabled
        // ("") — are respected; only a missing field/section gets
        // the fresh "." wildcard.
        for (template, expected) in [
            ("[trakt]\nenable_host = \"\"\n", ""),
            ("[trakt]\nenable_host = \"emby.example\"\n", "emby.example"),
            ("[trakt]\nclient_id = \"client-a\"\n", "."),
            ("[server]\nlisten_port = 58000\n", "."),
        ] {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("config.toml");
            super::write_default_config_with_template(
                &path,
                template,
                super::DefaultConfigIntent::MaterializeMissing,
            )
            .expect("write fresh template");
            let cfg =
                etlp_config::Config::load_file(&path).expect("load fresh");
            assert_eq!(cfg.trakt.enable_host, expected, "{template:?}");
        }
    }

    #[test]
    fn switch_trakt_to_builtin_only_changes_a_custom_client_id() {
        // Already-built-in (empty/whitespace custom ID) is a
        // credential no-op: the valid built-in token must survive.
        assert!(!super::trakt_switch_to_builtin_changes_client_id(""));
        assert!(!super::trakt_switch_to_builtin_changes_client_id("   "));
        assert!(super::trakt_switch_to_builtin_changes_client_id("client-a"));
        assert!(super::trakt_switch_to_builtin_changes_client_id(
            " client-a "
        ));
    }

    #[test]
    fn clear_trakt_credentials_aborts_before_secret_on_client_id_failure() {
        use std::cell::RefCell;

        // client_id patch fails: client_secret must never be
        // attempted, or the surviving custom app loses the
        // secret its token refresh needs.
        let calls = RefCell::new(Vec::new());
        let (cleared, errors) =
            super::clear_trakt_custom_credentials(true, |key| {
                calls.borrow_mut().push(key.to_owned());
                Err("disk full".to_owned())
            });
        assert!(!cleared);
        assert_eq!(calls.borrow().as_slice(), ["client_id"]);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("trakt.client_id"));

        // Both succeed, in order.
        let calls = RefCell::new(Vec::new());
        let (cleared, errors) =
            super::clear_trakt_custom_credentials(true, |key| {
                calls.borrow_mut().push(key.to_owned());
                Ok(())
            });
        assert!(cleared);
        assert!(errors.is_empty());
        assert_eq!(calls.borrow().as_slice(), ["client_id", "client_secret"]);

        // client_secret fails after the ID cleared: still
        // reports cleared so the caller drops the old token.
        let (cleared, errors) =
            super::clear_trakt_custom_credentials(true, |key| {
                if key == "client_secret" {
                    Err("disk full".to_owned())
                } else {
                    Ok(())
                }
            });
        assert!(cleared);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("trakt.client_secret"));

        // Already-built-in: only the leftover secret is cleared.
        let calls = RefCell::new(Vec::new());
        let (cleared, errors) =
            super::clear_trakt_custom_credentials(false, |key| {
                calls.borrow_mut().push(key.to_owned());
                Ok(())
            });
        assert!(!cleared);
        assert!(errors.is_empty());
        assert_eq!(calls.borrow().as_slice(), ["client_secret"]);
    }

    #[test]
    fn trakt_switch_default_config_intent_only_materializes_missing() {
        // Missing: materialize (sentinel + create-new adoption).
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        assert_eq!(
            super::trakt_switch_default_config_intent(dir.path()),
            Some(super::DefaultConfigIntent::MaterializeMissing)
        );

        // Present regular file: no default write at all; the
        // switch reads and patches this config.
        std::fs::write(&path, "[trakt]\nclient_id = \"client-a\"\n")
            .expect("write config");
        assert_eq!(super::trakt_switch_default_config_intent(dir.path()), None);

        // Invalid shape (a directory): the switch never
        // overwrites, so still no default write; the subsequent
        // load fails closed on it, with no sentinel recorded.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::create_dir(&path).expect("config directory");
        assert_eq!(super::trakt_switch_default_config_intent(dir.path()), None);
        assert!(super::load_or_default_config(dir.path()).is_err());
        assert!(!super::trakt_unknown_baseline_path(dir.path()).exists());
    }

    #[cfg(unix)]
    #[test]
    fn trakt_switch_loop_never_overwrites_but_dangling_materializes() {
        use std::os::unix::fs::symlink;

        // A symlink loop is present but invalid, yet `exists()`
        // follows the link and reports it absent. The switch
        // must not write over it (nor sentinel-mark it as
        // fresh): no intent, the subsequent load fails closed,
        // and both links are left untouched.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let other = dir.path().join("other.toml");
        symlink(&other, &path).expect("loop link a");
        symlink(&path, &other).expect("loop link b");
        assert!(!path.exists(), "a symlink loop looks absent to exists()");
        assert_eq!(super::trakt_switch_default_config_intent(dir.path()), None);
        assert!(super::load_or_default_config(dir.path()).is_err());
        assert!(
            !super::trakt_unknown_baseline_path(dir.path()).exists(),
            "an invalid shape must not be sentinel-marked as fresh"
        );
        assert_eq!(
            std::fs::read_link(&path).expect("loop link a intact"),
            other,
            "the switch must not replace the link"
        );
        assert_eq!(
            std::fs::read_link(&other).expect("loop link b intact"),
            path,
            "the switch must not replace the link target"
        );

        // A dangling symlink is the opposite shape: also absent
        // to `exists()`, but `config_presence` classifies it
        // Missing, so it keeps the materializing intent that
        // seeds its target.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        symlink("sub/real.toml", &path).expect("dangling symlink");
        assert!(!path.exists());
        assert_eq!(
            super::trakt_switch_default_config_intent(dir.path()),
            Some(super::DefaultConfigIntent::MaterializeMissing)
        );

        // A dangling chain ending at a missing target is
        // likewise Missing: materializing seeds the end of the
        // chain, keeping every link.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        symlink("middle.toml", &path).expect("dangling chain link a");
        symlink("sub/real.toml", dir.path().join("middle.toml"))
            .expect("dangling chain link b");
        assert!(!path.exists());
        assert_eq!(
            super::trakt_switch_default_config_intent(dir.path()),
            Some(super::DefaultConfigIntent::MaterializeMissing)
        );
    }

    #[test]
    fn load_config_for_reload_presence_shapes() {
        // Missing: error (reload never falls back to defaults),
        // and nothing is materialized.
        let dir = tempfile::tempdir().expect("tempdir");
        let err = super::load_config_for_reload(dir.path())
            .expect_err("missing config must not reload");
        assert!(
            err.contains("no config file found"),
            "unexpected error: {err}"
        );
        assert!(!dir.path().join("config.toml").exists());

        // Present regular file: loads.
        std::fs::write(
            dir.path().join("config.toml"),
            "[emby]\nplayer = \"iina\"\n",
        )
        .expect("write config");
        assert_eq!(
            super::load_config_for_reload(dir.path())
                .expect("reload present config")
                .emby
                .player,
            "iina"
        );

        // Directory at the config path: Invalid errors without a
        // bare read, never defaults.
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join("config.toml"))
            .expect("config directory");
        let err = super::load_config_for_reload(dir.path())
            .expect_err("directory config must not reload");
        assert!(
            err.contains("not a regular file"),
            "unexpected error: {err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn load_config_for_reload_fifo_errors_without_blocking() {
        // Reload holds `config_lock`: a FIFO at the config path
        // previously blocked the bare `load_file` open forever,
        // deadlocking every config operation. It must error
        // promptly via the presence check. Run on a thread with
        // a timeout so a regression fails instead of hanging.
        let dir = tempfile::tempdir().expect("tempdir");
        let fifo = dir.path().join("config.toml");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("run mkfifo");
        assert!(status.success(), "mkfifo {}", fifo.display());

        let dir_path = dir.path().to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(super::load_config_for_reload(&dir_path));
        });
        let err = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("reload blocked (FIFO read regression?)")
            .expect_err("FIFO config must not reload");
        assert!(
            err.contains("not a regular file"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn load_or_default_config_does_not_materialize_missing_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        super::load_or_default_config(dir.path()).expect("defaults");
        assert!(!dir.path().join("config.toml").exists());
        assert!(!super::trakt_unknown_baseline_path(dir.path()).exists());
    }

    #[cfg(unix)]
    #[test]
    fn network_client_config_rejects_dangling_links() {
        // Dangling config.toml link: defaults would connect
        // directly, bypassing the proxy the deleted target may
        // have enabled. The plain loader keeps its materialise
        // semantics (defaults), the network loader fails closed.
        let dir = tempfile::tempdir().expect("tempdir");
        std::os::unix::fs::symlink(
            dir.path().join("gone.toml"),
            dir.path().join("config.toml"),
        )
        .expect("dangling config link");
        super::load_or_default_config(dir.path())
            .expect("plain loader still yields defaults");
        let err = super::load_config_for_network_client(dir.path())
            .expect_err("dangling config link must fail closed");
        assert!(err.contains("dangling symlink"), "error: {err}");

        // Dangling config-directory link: the joined path simply
        // does not exist, same refusal.
        let parent = tempfile::tempdir().expect("parent");
        let link = parent.path().join("cfg");
        std::os::unix::fs::symlink(parent.path().join("gone"), &link)
            .expect("dangling dir link");
        let err = super::load_config_for_network_client(&link)
            .expect_err("dangling dir link must fail closed");
        assert!(err.contains("dangling symlink"), "error: {err}");

        // Genuinely missing still gets defaults, and a present
        // config loads its values.
        let fresh = tempfile::tempdir().expect("fresh");
        super::load_config_for_network_client(fresh.path())
            .expect("genuinely missing loads defaults");
        std::fs::write(
            fresh.path().join("config.toml"),
            "[dev]\nproxy_enabled = true\n",
        )
        .expect("write config");
        let config = super::load_config_for_network_client(fresh.path())
            .expect("present config loads");
        assert!(config.dev.proxy_enabled);
    }

    #[tokio::test]
    async fn config_materialization_helper_keeps_legacy_token_unbound_without_host_dirs()
     {
        let cfg_dir = tempfile::tempdir().expect("cfg dir");
        let data_dir = tempfile::tempdir().expect("data dir");
        std::fs::write(
            cfg_dir.path().join("config.toml"),
            "[trakt]\nclient_id = \"client-a\"\n",
        )
        .expect("write config");
        let token_path =
            data_dir.path().join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
        let legacy = serde_json::json!({
            "access_token": "acc",
            "token_type": "Bearer",
            "expires_in": 3600,
            "refresh_token": "ref",
            "created_at": 1
        });
        std::fs::write(
            &token_path,
            serde_json::to_string(&legacy).expect("json"),
        )
        .expect("write token");
        let state = super::GuiState::new_for_test();
        let (config, cleanup) = super::load_or_create_config_with_state_at(
            &state,
            (),
            cfg_dir.path(),
            data_dir.path(),
        )
        .await
        .0
        .expect("materialize + reconcile");
        assert!(cleanup.is_none());
        assert_eq!(config.trakt.client_id, "client-a");
        // Never bind without refresh proof (see
        // known_baseline_never_binds_legacy_token).
        assert_eq!(etlp_sync::trakt::token_client_id_at(&token_path), None);
    }

    #[test]
    fn sync_trakt_effective_client_id_cancels_active_poll_even_without_token() {
        let state = super::GuiState::new_for_test();
        {
            let mut slot = state
                .trakt_effective_client_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = Some("client-a".to_owned());
        }
        let pending = super::TraktPendingAuth {
            epoch: 0,
            user_code: "ABCD-1234".to_owned(),
            verification_url: "https://trakt.tv/activate".to_owned(),
            activation_url: "https://trakt.tv/activate?code=ABCD-1234"
                .to_owned(),
            expires_at_ms: 10_000,
        };
        super::set_trakt_pending_auth(&state, 7, pending);
        assert!(super::sync_trakt_effective_client_id(&state, "client-b"));
        assert!(super::active_trakt_pending_auth_at(&state, 9_999).is_none());
        let epoch = state.trakt_auth_epoch.load(Ordering::Acquire);
        assert!(epoch >= 1);
        // Repeating the same effective ID must not bump the epoch again.
        assert!(!super::sync_trakt_effective_client_id(&state, "client-b"));
        assert_eq!(state.trakt_auth_epoch.load(Ordering::Acquire), epoch);
    }

    #[tokio::test]
    async fn missing_config_probe_preserves_bound_token_until_config_present() {
        // Config moved/deleted, then a status probe runs before
        // materialization: `load_or_default_config` yields
        // in-memory defaults (effective ID guessed as the
        // built-in, simulated here by `builtin-guess`) and no
        // unknown-baseline sentinel exists, so reconciliation
        // must not delete the token bound to the missing
        // config's custom ID — restoring the config has to
        // recover it. Once a config file is present the same
        // mismatch is authoritative and invalidates as before.
        let cfg_dir = tempfile::tempdir().expect("cfg dir");
        let data_dir = tempfile::tempdir().expect("data dir");
        let token_path =
            data_dir.path().join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
        let token = serde_json::json!({
            "access_token": "acc",
            "token_type": "Bearer",
            "expires_in": 3600,
            "refresh_token": "ref",
            "created_at": 1,
            "client_id": "custom-id"
        });
        std::fs::write(
            &token_path,
            serde_json::to_string(&token).expect("json"),
        )
        .expect("write token");
        let state = super::GuiState::new_for_test();
        let mut config = super::load_or_default_config(cfg_dir.path())
            .expect("in-memory defaults for missing config");
        config.trakt.client_id = "builtin-guess".to_owned();

        super::reconcile_trakt_client_id_at(
            &state,
            (),
            &config,
            cfg_dir.path(),
            &token_path,
        )
        .await
        .0
        .expect("missing config preserves token");
        assert!(
            token_path.is_file(),
            "missing config must not enter the deletion branch"
        );
        assert_eq!(
            etlp_sync::trakt::token_client_id_at(&token_path).as_deref(),
            Some("custom-id")
        );
        assert!(
            !cfg_dir.path().join("config.toml").exists(),
            "probe must not materialize the config"
        );
        assert!(
            !super::trakt_unknown_baseline_path(cfg_dir.path()).exists(),
            "probe must not record a sentinel"
        );
        // The guessed ID must not seed the tracker either:
        // restoring the custom config then sees no known change
        // away from the guess.
        assert!(
            state
                .trakt_effective_client_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_none(),
            "missing config must not advance the effective-ID tracker"
        );

        // Discriminating half: with a config file present, the
        // identical bound mismatch invalidates the token.
        std::fs::write(
            cfg_dir.path().join("config.toml"),
            "[trakt]\nclient_id = \"builtin-guess\"\n",
        )
        .expect("write config");
        super::reconcile_trakt_client_id_at(
            &state,
            (),
            &config,
            cfg_dir.path(),
            &token_path,
        )
        .await
        .0
        .expect("present config reconciles");
        assert!(
            !token_path.exists(),
            "present config with a mismatched bound token invalidates it"
        );
    }

    #[tokio::test]
    async fn preserve_baseline_validates_bound_token_instead_of_wedging() {
        // A bound token whose ID differs from the materialized
        // baseline must be invalidated under `Preserve` too:
        // returning early left it in place forever, permanently
        // disconnected with no reconcile path to clean it up. The
        // one exception is no effective ID at all, where the bound
        // token is preserved for a restored custom config.
        let cfg_dir = tempfile::tempdir().expect("cfg dir");
        let data_dir = tempfile::tempdir().expect("data dir");
        let token_path =
            data_dir.path().join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
        let write_bound = |client_id: &str| {
            let token = serde_json::json!({
                "access_token": "acc",
                "token_type": "Bearer",
                "expires_in": 3600,
                "refresh_token": "ref",
                "created_at": 1,
                "client_id": client_id
            });
            std::fs::write(
                &token_path,
                serde_json::to_string(&token).expect("json"),
            )
            .expect("write token");
        };
        let state = super::GuiState::new_for_test();
        let mut config = etlp_config::Config::with_defaults(
            cfg_dir.path().join("config.toml"),
        );

        // No effective ID (empty baseline, no custom ID; a built-in
        // ID baked into a test build would make this a mismatch
        // invalidation instead, so only stage it when absent).
        if !etlp_config::TraktSection::has_builtin_client_id() {
            write_bound("client-old");
            super::record_trakt_unknown_baseline(cfg_dir.path(), "")
                .expect("record empty baseline");
            config.trakt.client_id = String::new();
            super::reconcile_trakt_token_at_with_baseline(
                &state,
                (),
                &config,
                &token_path,
                Some(cfg_dir.path()),
            )
            .await
            .0
            .expect("preserve bound token with no effective id");
            assert!(token_path.is_file());
            assert_eq!(
                etlp_sync::trakt::token_client_id_at(&token_path).as_deref(),
                Some("client-old")
            );
        }

        // Bound mismatch under a concrete baseline: invalidated,
        // marker retained (a later unbound token still gets
        // unknown-baseline protection).
        write_bound("client-old");
        super::record_trakt_unknown_baseline(cfg_dir.path(), "client-a")
            .expect("record baseline");
        config.trakt.client_id = "client-a".to_owned();
        super::reconcile_trakt_token_at_with_baseline(
            &state,
            (),
            &config,
            &token_path,
            Some(cfg_dir.path()),
        )
        .await
        .0
        .expect("validate bound token under preserve baseline");
        assert!(
            !token_path.exists(),
            "mismatched bound token must not wedge under Preserve"
        );
        assert!(super::trakt_unknown_baseline_path(cfg_dir.path()).is_file());

        // Bound match under the baseline: kept.
        write_bound("client-a");
        super::reconcile_trakt_token_at_with_baseline(
            &state,
            (),
            &config,
            &token_path,
            Some(cfg_dir.path()),
        )
        .await
        .0
        .expect("keep bound token matching baseline");
        assert!(token_path.is_file());
    }

    #[tokio::test]
    async fn unknown_baseline_never_binds_legacy_token_and_restore_revives_it()
    {
        // P1: binding a legacy token to the materialized baseline
        // without refresh proof misattributes it; restoring the
        // original config then deleted a still-valid token. The
        // token must stay unbound under the baseline, survive the
        // restore (ChangedFromUnknown), and only settle provenance
        // once a bound token for the restored ID exists (refresh
        // rotation / re-auth), which clears the marker.
        let cfg_dir = tempfile::tempdir().expect("cfg dir");
        let data_dir = tempfile::tempdir().expect("data dir");
        let token_path =
            data_dir.path().join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
        let legacy = serde_json::json!({
            "access_token": "acc",
            "token_type": "Bearer",
            "expires_in": 3600,
            "refresh_token": "ref",
            "created_at": 1
        });
        std::fs::write(
            &token_path,
            serde_json::to_string(&legacy).expect("json"),
        )
        .expect("write token");
        super::record_trakt_unknown_baseline(cfg_dir.path(), "client-a")
            .expect("record baseline");
        let state = super::GuiState::new_for_test();
        let mut config = etlp_config::Config::with_defaults(
            cfg_dir.path().join("config.toml"),
        );
        config.trakt.client_id = "client-a".to_owned();
        super::reconcile_trakt_token_at_with_baseline(
            &state,
            (),
            &config,
            &token_path,
            Some(cfg_dir.path()),
        )
        .await
        .0
        .expect("preserve legacy token unbound");
        assert!(token_path.is_file());
        assert_eq!(
            etlp_sync::trakt::token_client_id_at(&token_path),
            None,
            "unknown baseline must not bind without refresh proof"
        );

        // Restore the original config (client-b minted the token):
        // kept unbound, marker retained until provenance settles.
        config.trakt.client_id = "client-b".to_owned();
        super::reconcile_trakt_token_at_with_baseline(
            &state,
            (),
            &config,
            &token_path,
            Some(cfg_dir.path()),
        )
        .await
        .0
        .expect("restore must not delete the legacy token");
        assert!(token_path.is_file());
        assert_eq!(etlp_sync::trakt::token_client_id_at(&token_path), None);
        assert!(super::trakt_unknown_baseline_path(cfg_dir.path()).is_file());

        // Refresh rotation under client-b binds the token; the next
        // reconcile sees a bound match and clears the marker.
        let rotated = serde_json::json!({
            "access_token": "acc2",
            "token_type": "Bearer",
            "expires_in": 3600,
            "refresh_token": "ref2",
            "created_at": 2,
            "client_id": "client-b"
        });
        std::fs::write(
            &token_path,
            serde_json::to_string(&rotated).expect("json"),
        )
        .expect("write rotated token");
        super::reconcile_trakt_token_at_with_baseline(
            &state,
            (),
            &config,
            &token_path,
            Some(cfg_dir.path()),
        )
        .await
        .0
        .expect("bound match settles provenance");
        assert!(token_path.is_file());
        assert!(!super::trakt_unknown_baseline_path(cfg_dir.path()).exists());
    }

    #[tokio::test]
    async fn known_baseline_never_binds_legacy_token() {
        // Offline-edited / restored config with no unknown-baseline
        // marker: binding the legacy token to the effective ID
        // without refresh proof would misattribute it, and
        // restoring the minting ID would then delete it. It must
        // stay unbound under every ID until refresh rotation.
        let cfg_dir = tempfile::tempdir().expect("cfg dir");
        let data_dir = tempfile::tempdir().expect("data dir");
        let token_path =
            data_dir.path().join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
        let legacy = serde_json::json!({
            "access_token": "acc",
            "token_type": "Bearer",
            "expires_in": 3600,
            "refresh_token": "ref",
            "created_at": 1
        });
        std::fs::write(
            &token_path,
            serde_json::to_string(&legacy).expect("json"),
        )
        .expect("write token");
        let state = super::GuiState::new_for_test();
        let mut config = etlp_config::Config::with_defaults(
            cfg_dir.path().join("config.toml"),
        );
        for client_id in ["client-b", "client-a"] {
            config.trakt.client_id = client_id.to_owned();
            super::reconcile_trakt_token_at_with_baseline(
                &state,
                (),
                &config,
                &token_path,
                Some(cfg_dir.path()),
            )
            .await
            .0
            .expect("known baseline keeps legacy token unbound");
            assert!(token_path.is_file());
            assert_eq!(
                etlp_sync::trakt::token_client_id_at(&token_path),
                None,
                "known baseline must not bind without refresh proof"
            );
        }
    }

    #[tokio::test]
    async fn known_client_id_change_gates_legacy_token_to_previous_id() {
        // In-process known change (hand edit + unrelated save,
        // restore, reset): reconcile must gate the unbound
        // legacy token to the previous ID instead of leaving it
        // replayable under the new custom ID. It stays unbound
        // (no binding without refresh proof) and revives under
        // the previous ID; an explicit change back then deletes
        // it and clears the gate.
        let cfg_dir = tempfile::tempdir().expect("cfg dir");
        let data_dir = tempfile::tempdir().expect("data dir");
        let token_path =
            data_dir.path().join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
        let legacy = serde_json::json!({
            "access_token": "acc",
            "token_type": "Bearer",
            "expires_in": 3600,
            "refresh_token": "ref",
            "created_at": 1
        });
        let write_legacy = || {
            std::fs::write(
                &token_path,
                serde_json::to_string(&legacy).expect("json"),
            )
            .expect("write token");
        };
        write_legacy();
        let state = super::GuiState::new_for_test();
        {
            let mut slot = state
                .trakt_effective_client_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = Some("client-a".to_owned());
        }
        let mut config = etlp_config::Config::with_defaults(
            cfg_dir.path().join("config.toml"),
        );
        config.trakt.client_id = "client-b".to_owned();
        super::reconcile_trakt_token_at_with_baseline(
            &state,
            (),
            &config,
            &token_path,
            Some(cfg_dir.path()),
        )
        .await
        .0
        .expect("known change gates legacy token");
        assert!(token_path.is_file(), "gated token is kept, not deleted");
        assert_eq!(
            etlp_sync::trakt::token_client_id_at(&token_path),
            None,
            "gate must not bind without refresh proof"
        );
        assert!(
            !etlp_sync::trakt::token_file_usable_with(
                &token_path,
                "client-b",
                true
            ),
            "gated token must not replay under the new ID"
        );
        assert!(etlp_sync::trakt::token_file_usable_with(
            &token_path,
            "client-a",
            true
        ));

        // Reconciling back to the previous ID keeps the first
        // known provenance and the token usable there.
        config.trakt.client_id = "client-a".to_owned();
        super::reconcile_trakt_token_at_with_baseline(
            &state,
            (),
            &config,
            &token_path,
            Some(cfg_dir.path()),
        )
        .await
        .0
        .expect("restore previous ID");
        assert!(etlp_sync::trakt::token_file_usable_with(
            &token_path,
            "client-a",
            true
        ));
        assert!(!etlp_sync::trakt::token_file_usable_with(
            &token_path,
            "client-b",
            true
        ));

        // Explicit change with successful deletion clears the
        // gate: the same grant dropped back in is a fresh legacy
        // token again.
        let config_path = cfg_dir.path().join("config.toml");
        std::fs::write(&config_path, "[trakt]\nclient_id = \"client-b\"\n")
            .expect("write config");
        config.trakt.client_id = "client-b".to_owned();
        let outcome = super::apply_explicit_trakt_client_id_change(
            &state,
            (),
            cfg_dir.path(),
            &config_path,
            "client-a",
            &config,
            Some(&token_path),
        )
        .await
        .0;
        assert!(
            outcome.errors.is_empty(),
            "explicit cleanup failed: {:?}",
            outcome.errors
        );
        assert!(!token_path.exists());
        write_legacy();
        assert!(
            etlp_sync::trakt::token_file_usable_with(
                &token_path,
                "client-b",
                true
            ),
            "successful deletion must clear the gate"
        );
    }

    #[tokio::test]
    async fn unknown_baseline_change_does_not_gate_legacy_token() {
        // ChangedFromUnknown (materialized guess superseded by a
        // restored config): the previous ID is not known
        // provenance, so no gate — the restored minting ID must
        // revive the token for refresh proof.
        let cfg_dir = tempfile::tempdir().expect("cfg dir");
        let data_dir = tempfile::tempdir().expect("data dir");
        let token_path =
            data_dir.path().join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
        let legacy = serde_json::json!({
            "access_token": "acc",
            "token_type": "Bearer",
            "expires_in": 3600,
            "refresh_token": "ref",
            "created_at": 1
        });
        std::fs::write(
            &token_path,
            serde_json::to_string(&legacy).expect("json"),
        )
        .expect("write token");
        super::record_trakt_unknown_baseline(cfg_dir.path(), "client-a")
            .expect("record baseline");
        let state = super::GuiState::new_for_test();
        {
            let mut slot = state
                .trakt_effective_client_id
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = Some("client-a".to_owned());
        }
        let mut config = etlp_config::Config::with_defaults(
            cfg_dir.path().join("config.toml"),
        );
        config.trakt.client_id = "client-b".to_owned();
        super::reconcile_trakt_token_at_with_baseline(
            &state,
            (),
            &config,
            &token_path,
            Some(cfg_dir.path()),
        )
        .await
        .0
        .expect("unknown baseline restore preserves token");
        assert!(
            etlp_sync::trakt::token_file_usable_with(
                &token_path,
                "client-b",
                true
            ),
            "unknown baseline must not gate to the materialized guess"
        );
        assert!(super::trakt_unknown_baseline_path(cfg_dir.path()).is_file());
    }

    #[tokio::test]
    async fn changed_unknown_baseline_keeps_marker_when_token_invalidation_fails()
     {
        let cfg_dir = tempfile::tempdir().expect("cfg dir");
        let data_dir = tempfile::tempdir().expect("data dir");
        let token_path =
            data_dir.path().join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
        // Bound to a third ID: conflicting under the restored
        // client-b, so invalidation (and marker retention on its
        // failure) is what is under test. An unbound legacy token
        // would be preserved instead (see
        // `unknown_baseline_never_binds_legacy_token_and_restore_revives_it`).
        let bound_other = serde_json::json!({
            "access_token": "acc",
            "token_type": "Bearer",
            "expires_in": 3600,
            "refresh_token": "ref",
            "created_at": 1,
            "client_id": "client-old"
        });
        std::fs::write(
            &token_path,
            serde_json::to_string(&bound_other).expect("json"),
        )
        .expect("write token");
        super::record_trakt_unknown_baseline(cfg_dir.path(), "client-a")
            .expect("record baseline");
        let state = super::GuiState::new_for_test();
        let mut config = etlp_config::Config::with_defaults(
            cfg_dir.path().join("config.toml"),
        );
        config.trakt.client_id = "client-b".to_owned();

        {
            let Some(_lock_guard) = TokenFileLock::lock(&token_path) else {
                eprintln!(
                    "skipping changed_unknown_baseline test: directory permissions are not enforced (root/CAP_DAC_OVERRIDE)"
                );
                return;
            };
            let err = super::reconcile_trakt_token_at_with_baseline(
                &state,
                (),
                &config,
                &token_path,
                Some(cfg_dir.path()),
            )
            .await
            .0
            .expect_err("failed token removal must surface an error");
            assert!(!err.to_string().is_empty());
            assert!(
                !err.blocks_adoption,
                "bound token binding already blocks replay; adoption need not fail"
            );
            assert!(token_path.is_file(), "failed cleanup must keep the token");
            assert!(
                super::trakt_unknown_baseline_path(cfg_dir.path()).is_file(),
                "marker must remain until token invalidation succeeds"
            );
        }

        super::reconcile_trakt_token_at_with_baseline(
            &state,
            (),
            &config,
            &token_path,
            Some(cfg_dir.path()),
        )
        .await
        .0
        .expect("retry must invalidate the unbound token");
        assert!(
            !token_path.exists(),
            "retry must delete the conflicting bound token"
        );
        assert!(!super::trakt_unknown_baseline_path(cfg_dir.path()).exists());
    }

    /// Restores token deletion permissions/handles on drop so a failed
    /// assertion never leaves the tempdir locked or read-only.
    struct TokenFileLock {
        #[cfg(windows)]
        file: Option<std::fs::File>,
        #[cfg(unix)]
        dir: std::path::PathBuf,
        #[cfg(unix)]
        mode: u32,
    }

    impl TokenFileLock {
        #[cfg(windows)]
        fn lock(path: &std::path::Path) -> Option<Self> {
            use std::os::windows::fs::OpenOptionsExt as _;
            // Rust 1.86+ deletes read-only files on Windows via
            // FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE, so the readonly
            // attribute no longer blocks `remove_file`. Hold an exclusive
            // handle instead: `remove_file` fails with a sharing violation
            // until the guard drops and releases it.
            let file = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(path)
                .expect("open token file without sharing");
            Some(Self { file: Some(file) })
        }

        #[cfg(unix)]
        fn lock(path: &std::path::Path) -> Option<Self> {
            use std::os::unix::fs::PermissionsExt;
            let dir = path.parent().expect("token parent");
            let metadata = std::fs::metadata(dir).expect("dir metadata");
            let original_mode = metadata.permissions().mode() & 0o7777;
            let locked_mode = original_mode & !0o222;
            std::fs::set_permissions(
                dir,
                std::fs::Permissions::from_mode(locked_mode),
            )
            .expect("set dir permissions");
            let guard = Self {
                dir: dir.to_path_buf(),
                mode: original_mode,
            };
            // root / CAP_DAC_OVERRIDE (and some filesystems) ignore directory
            // write bits; probe first and skip instead of relying on a delete
            // failure that cannot happen there.
            let probe = dir.join(".kiseki-write-probe");
            if std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&probe)
                .is_ok()
            {
                let _ = std::fs::remove_file(&probe);
                drop(guard);
                return None;
            }
            Some(guard)
        }
    }

    impl Drop for TokenFileLock {
        fn drop(&mut self) {
            #[cfg(windows)]
            {
                drop(self.file.take());
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(
                    &self.dir,
                    std::fs::Permissions::from_mode(self.mode),
                );
            }
        }
    }

    #[tokio::test]
    async fn explicit_client_id_change_cleanup_cancels_poll_and_reports_failure()
     {
        let cfg_dir = tempfile::tempdir().expect("cfg dir");
        let data_dir = tempfile::tempdir().expect("data dir");
        let config_path = cfg_dir.path().join("config.toml");
        // Use a controlled fixture instead of the real Downloads template.
        std::fs::write(
            &config_path,
            "[trakt]\nclient_id = \"\"\nclient_secret = \"secret\"\n",
        )
        .expect("write config");
        let mut config =
            etlp_config::Config::load_file(&config_path).expect("load config");
        config.trakt.client_id = String::new();
        let token_path =
            data_dir.path().join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
        let token = serde_json::json!({
            "access_token": "acc",
            "token_type": "Bearer",
            "expires_in": 3600,
            "refresh_token": "ref",
            "created_at": 1,
            "client_id": "old"
        });
        std::fs::write(
            &token_path,
            serde_json::to_string(&token).expect("json"),
        )
        .expect("write token");
        super::record_trakt_unknown_baseline(cfg_dir.path(), "old")
            .expect("record baseline");
        let state = super::GuiState::new_for_test();
        let pending = super::TraktPendingAuth {
            epoch: 0,
            user_code: "ABCD-1234".to_owned(),
            verification_url: "https://trakt.tv/activate".to_owned(),
            activation_url: "https://trakt.tv/activate?code=ABCD-1234"
                .to_owned(),
            expires_at_ms: 10_000,
        };
        super::set_trakt_pending_auth(&state, 11, pending);
        let before_epoch = state.trakt_auth_epoch.load(Ordering::Acquire);
        let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();
        if let Ok(mut session) = state.trakt_auth_session.lock() {
            session.cancel = Some(cancel_tx);
        }

        let outcome = super::apply_explicit_trakt_client_id_change(
            &state,
            (),
            cfg_dir.path(),
            &config_path,
            "old",
            &config,
            Some(&token_path),
        )
        .await
        .0;
        assert!(
            outcome.errors.is_empty(),
            "cleanup failed: {:?}",
            outcome.errors
        );
        assert!(!token_path.exists());
        assert!(!super::trakt_unknown_baseline_path(cfg_dir.path()).exists());
        assert!(super::active_trakt_pending_auth_at(&state, 9_999).is_none());
        assert!(state.trakt_auth_epoch.load(Ordering::Acquire) > before_epoch);
        assert!(
            cancel_rx.await.is_ok(),
            "active poll must receive the cancel signal"
        );

        // A token path that cannot be removed must return an error, cancel the
        // poll, and retain the unknown-baseline marker until token removal
        // succeeds on a retry.
        let blocked_path = data_dir.path().join("blocked-token");
        std::fs::create_dir(&blocked_path).expect("blocked dir");
        super::record_trakt_unknown_baseline(cfg_dir.path(), "old")
            .expect("record baseline");
        let pending2 = super::TraktPendingAuth {
            epoch: 0,
            user_code: "EFGH-5678".to_owned(),
            verification_url: "https://trakt.tv/activate".to_owned(),
            activation_url: "https://trakt.tv/activate?code=EFGH-5678"
                .to_owned(),
            expires_at_ms: 10_000,
        };
        super::set_trakt_pending_auth(&state, 12, pending2);
        let before_second = state.trakt_auth_epoch.load(Ordering::Acquire);
        let (cancel_tx2, cancel_rx2) = tokio::sync::oneshot::channel::<()>();
        if let Ok(mut session) = state.trakt_auth_session.lock() {
            session.cancel = Some(cancel_tx2);
        }
        let outcome = super::apply_explicit_trakt_client_id_change(
            &state,
            (),
            cfg_dir.path(),
            &config_path,
            "old",
            &config,
            Some(&blocked_path),
        )
        .await
        .0;
        assert!(
            !outcome.errors.is_empty(),
            "remove failure must be surfaced to the caller"
        );
        assert!(
            outcome.blocks_adoption,
            "gate + delete both failing must block adopting the new ID"
        );
        assert!(
            super::trakt_unknown_baseline_path(cfg_dir.path()).is_file(),
            "failed token removal must retain the unknown-baseline marker"
        );
        assert!(super::active_trakt_pending_auth_at(&state, 9_999).is_none());
        assert!(state.trakt_auth_epoch.load(Ordering::Acquire) > before_second);
        assert!(
            cancel_rx2.await.is_ok(),
            "poll cancellation must still fire when token removal fails"
        );

        // Retrying once the token can be removed clears the marker.
        std::fs::remove_dir(&blocked_path).expect("remove blocked dir");
        let legacy = serde_json::json!({
            "access_token": "acc",
            "token_type": "Bearer",
            "expires_in": 3600,
            "refresh_token": "ref",
            "created_at": 1
        });
        std::fs::write(
            &token_path,
            serde_json::to_string(&legacy).expect("json"),
        )
        .expect("write legacy token");
        let outcome = super::apply_explicit_trakt_client_id_change(
            &state,
            (),
            cfg_dir.path(),
            &config_path,
            "old",
            &config,
            Some(&token_path),
        )
        .await
        .0;
        assert!(
            outcome.errors.is_empty(),
            "retry cleanup failed: {:?}",
            outcome.errors
        );
        assert!(!token_path.exists());
        assert!(!super::trakt_unknown_baseline_path(cfg_dir.path()).exists());
    }

    fn write_legacy_trakt_token(token_path: &std::path::Path) {
        let legacy = serde_json::json!({
            "access_token": "acc",
            "token_type": "Bearer",
            "expires_in": 3600,
            "refresh_token": "ref",
            "created_at": 1
        });
        std::fs::write(
            token_path,
            serde_json::to_string(&legacy).expect("json"),
        )
        .expect("write legacy token");
    }

    fn set_trakt_tracker(state: &super::GuiState, client_id: &str) {
        let mut slot = state
            .trakt_effective_client_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = Some(client_id.to_owned());
    }

    fn trakt_tracker(state: &super::GuiState) -> Option<String> {
        state
            .trakt_effective_client_id
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn config_with_trakt_id(
        cfg_dir: &std::path::Path,
        client_id: &str,
    ) -> etlp_config::Config {
        let mut config =
            etlp_config::Config::with_defaults(cfg_dir.join("config.toml"));
        config.trakt.client_id = client_id.to_owned();
        config
    }

    /// Force `record_legacy_token_gate` to fail: the gate path is
    /// a directory, so the atomic rename onto it cannot succeed.
    fn block_legacy_token_gate(
        token_path: &std::path::Path,
    ) -> std::path::PathBuf {
        let gate_path = token_path
            .parent()
            .expect("token parent")
            .join(".trakt-legacy-token-gate.json");
        std::fs::create_dir(&gate_path).expect("block gate path");
        gate_path
    }

    #[tokio::test]
    async fn reconcile_gate_failure_blocks_adoption_and_retries() {
        // Known change A -> B with the gate unwritable: reconcile
        // must fail closed (blocks_adoption) and must not advance
        // the tracker, or the next reconcile would see no change
        // and never retry the gate, leaving the token replayable
        // under B once B is adopted.
        let cfg_dir = tempfile::tempdir().expect("cfg dir");
        let data_dir = tempfile::tempdir().expect("data dir");
        let token_path =
            data_dir.path().join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
        write_legacy_trakt_token(&token_path);
        let gate_path = block_legacy_token_gate(&token_path);
        let state = super::GuiState::new_for_test();
        set_trakt_tracker(&state, "client-a");
        let config = config_with_trakt_id(cfg_dir.path(), "client-b");

        let err = super::reconcile_trakt_token_at_with_baseline(
            &state,
            (),
            &config,
            &token_path,
            Some(cfg_dir.path()),
        )
        .await
        .0
        .expect_err("unwritable gate must fail reconcile");
        assert!(err.blocks_adoption, "ungated survivor must block adoption");
        assert_eq!(
            trakt_tracker(&state).as_deref(),
            Some("client-a"),
            "tracker must not advance past a failed gate"
        );
        assert!(token_path.is_file(), "token is preserved for the retry");

        // Retry once the gate is writable: the still-known change
        // gates the token to A and only then advances the tracker.
        std::fs::remove_dir(&gate_path).expect("unblock gate path");
        super::reconcile_trakt_token_at_with_baseline(
            &state,
            (),
            &config,
            &token_path,
            Some(cfg_dir.path()),
        )
        .await
        .0
        .expect("retry gates the legacy token");
        assert!(gate_path.is_file());
        assert!(!etlp_sync::trakt::token_file_usable_with(
            &token_path,
            "client-b",
            true
        ));
        assert!(etlp_sync::trakt::token_file_usable_with(
            &token_path,
            "client-a",
            true
        ));
        assert_eq!(trakt_tracker(&state).as_deref(), Some("client-b"));
    }

    #[tokio::test]
    async fn gate_before_change_delete_fallback_and_both_fail() {
        // Explicit change / switch-to-built-in policy: gate
        // failure falls back to deleting the token (already
        // intended); only gate + delete both failing blocks.
        let data_dir = tempfile::tempdir().expect("data dir");
        let token_path =
            data_dir.path().join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
        write_legacy_trakt_token(&token_path);
        let _gate_path = block_legacy_token_gate(&token_path);
        let state = super::GuiState::new_for_test();
        super::ensure_legacy_token_gated_before_client_id_change(
            &state,
            (),
            "client-a",
            Some(&token_path),
            super::LegacyTokenGateFailure::DeleteToken,
        )
        .await
        .0
        .expect("delete fallback covers gate failure");
        assert!(!token_path.exists(), "fallback deletes the token");

        // Preserve policy (restore/reset): gate failure blocks
        // without deleting the possibly-revivable token.
        write_legacy_trakt_token(&token_path);
        let err = super::ensure_legacy_token_gated_before_client_id_change(
            &state,
            (),
            "client-a",
            Some(&token_path),
            super::LegacyTokenGateFailure::PreserveToken,
        )
        .await
        .0
        .expect_err("preserve policy must fail closed on gate failure");
        assert!(err.blocks_adoption);
        assert!(token_path.is_file(), "preserve policy keeps the token");

        // Both gate and delete failing blocks under DeleteToken too.
        let Some(lock) = TokenFileLock::lock(&token_path) else {
            eprintln!(
                "skipping both-fail gate test: directory permissions \
                 are not enforced (root/CAP_DAC_OVERRIDE)"
            );
            return;
        };
        let err = super::ensure_legacy_token_gated_before_client_id_change(
            &state,
            (),
            "client-a",
            Some(&token_path),
            super::LegacyTokenGateFailure::DeleteToken,
        )
        .await
        .0
        .expect_err("gate + delete both failing must block the change");
        assert!(err.blocks_adoption);
        drop(lock);
        assert!(token_path.is_file(), "surviving token is left in place");

        // No token path at all is blocking, never a silent pass.
        let err = super::ensure_legacy_token_gated_before_client_id_change(
            &state,
            (),
            "client-a",
            None,
            super::LegacyTokenGateFailure::DeleteToken,
        )
        .await
        .0
        .expect_err("missing token path must block");
        assert!(err.blocks_adoption);
    }

    #[tokio::test]
    async fn config_write_gates_legacy_token_before_writing() {
        // Restore/reset order: the gate must exist before the new
        // config lands (crash window), and a gate failure must
        // leave the current config untouched.
        let cfg_dir = tempfile::tempdir().expect("cfg dir");
        let data_dir = tempfile::tempdir().expect("data dir");
        let config_path = cfg_dir.path().join("config.toml");
        std::fs::write(&config_path, "[trakt]\nclient_id = \"client-a\"\n")
            .expect("write config A");
        let token_path =
            data_dir.path().join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
        write_legacy_trakt_token(&token_path);
        let state = super::GuiState::new_for_test();
        set_trakt_tracker(&state, "client-a");
        let next = config_with_trakt_id(cfg_dir.path(), "client-b");

        let gate_path = data_dir.path().join(".trakt-legacy-token-gate.json");
        let write_config_path = config_path.clone();
        let write_gate_path = gate_path.clone();
        super::write_config_after_trakt_gate(
            &state,
            cfg_dir.path(),
            Some(&token_path),
            &next,
            (),
            |()| async move {
                assert!(
                    write_gate_path.is_file(),
                    "gate must be recorded before the config write"
                );
                let current = std::fs::read_to_string(&write_config_path)
                    .expect("read config at write time");
                assert!(
                    current.contains("client-a"),
                    "new config must not land before the gate: {current}"
                );
                std::fs::write(
                    &write_config_path,
                    "[trakt]\nclient_id = \"client-b\"\n",
                )
                .map_err(|e| e.to_string())?;
                Ok(())
            },
        )
        .await
        .expect("gated write succeeds");
        assert!(
            std::fs::read_to_string(&config_path)
                .expect("read config")
                .contains("client-b")
        );
        assert!(!etlp_sync::trakt::token_file_usable_with(
            &token_path,
            "client-b",
            true
        ));

        // Gate failure: the write closure never runs.
        std::fs::remove_file(&gate_path).expect("remove gate");
        let blocked_gate = block_legacy_token_gate(&token_path);
        let wrote = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let wrote_flag = Arc::clone(&wrote);
        let err = super::write_config_after_trakt_gate(
            &state,
            cfg_dir.path(),
            Some(&token_path),
            &next,
            (),
            |()| async move {
                wrote_flag.store(true, Ordering::Release);
                Ok(())
            },
        )
        .await
        .expect_err("gate failure must abort the config write");
        assert!(!err.is_empty());
        assert!(
            !wrote.load(Ordering::Acquire),
            "config write must not run when the gate fails"
        );
        std::fs::remove_dir(&blocked_gate).expect("unblock gate");

        // Unknown baseline: the previous ID is a materialized
        // guess, so no gate is attempted and the restored ID
        // revives the token even with the gate path blocked.
        super::record_trakt_unknown_baseline(cfg_dir.path(), "client-a")
            .expect("record unknown baseline");
        let blocked_gate = block_legacy_token_gate(&token_path);
        let wrote = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let wrote_flag = Arc::clone(&wrote);
        super::write_config_after_trakt_gate(
            &state,
            cfg_dir.path(),
            Some(&token_path),
            &next,
            (),
            |()| async move {
                wrote_flag.store(true, Ordering::Release);
                Ok(())
            },
        )
        .await
        .expect("unknown baseline restore is not gated");
        assert!(wrote.load(Ordering::Acquire));
        std::fs::remove_dir(&blocked_gate).expect("unblock gate");
        assert!(
            etlp_sync::trakt::token_file_usable_with(
                &token_path,
                "client-b",
                true
            ),
            "restored minting ID must revive the legacy token"
        );
        // Illegal enabled proxy in the config about to land
        // (restore backup / reset template): rejected before the
        // gate and before the write, current config untouched.
        let mut illegal = config_with_trakt_id(cfg_dir.path(), "client-b");
        illegal.dev.proxy_http = Some("socks5://127.0.0.1:1080".to_owned());
        illegal.dev.proxy_enabled = true;
        let before =
            std::fs::read_to_string(&config_path).expect("read config");
        let wrote = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let wrote_flag = Arc::clone(&wrote);
        let err = super::write_config_after_trakt_gate(
            &state,
            cfg_dir.path(),
            Some(&token_path),
            &illegal,
            (),
            |()| async move {
                wrote_flag.store(true, Ordering::Release);
                Ok(())
            },
        )
        .await
        .expect_err("illegal enabled proxy must abort the config write");
        assert!(err.contains("dev.proxy_http"), "unexpected: {err}");
        assert!(
            !wrote.load(Ordering::Acquire),
            "config write must not run for an illegal enabled proxy"
        );
        assert_eq!(
            std::fs::read_to_string(&config_path).expect("read config"),
            before,
            "rejected restore/reset must leave the config untouched"
        );

        // The same address retained while disabled is inert and
        // must not block the write.
        illegal.dev.proxy_enabled = false;
        let wrote = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let wrote_flag = Arc::clone(&wrote);
        super::write_config_after_trakt_gate(
            &state,
            cfg_dir.path(),
            Some(&token_path),
            &illegal,
            (),
            |()| async move {
                wrote_flag.store(true, Ordering::Release);
                Ok(())
            },
        )
        .await
        .expect("disabled illegal proxy is inert");
        assert!(wrote.load(Ordering::Acquire));
    }

    #[test]
    fn trakt_client_id_patch_next_custom_covers_null_clear() {
        assert_eq!(
            super::trakt_client_id_patch_next_custom(
                &serde_json::Value::String("client-b".to_owned())
            ),
            Some("client-b")
        );
        assert_eq!(
            super::trakt_client_id_patch_next_custom(&serde_json::Value::Null),
            Some(""),
            "Null removes the key: custom ID becomes empty"
        );
        assert_eq!(
            super::trakt_client_id_patch_next_custom(&serde_json::json!(42)),
            None,
            "non-string scalars fail config validation before writing"
        );
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn update_script_temp_paths_are_unpredictable() {
        let first = super::write_update_script("kiseki-update-", "#!/bin/sh\n")
            .expect("write first script");
        let second =
            super::write_update_script("kiseki-update-", "#!/bin/sh\n")
                .expect("write second script");
        assert_ne!(first, second, "each script gets a random name");
        for path in [&first, &second] {
            assert!(path.is_file());
            assert_eq!(path.extension().and_then(|e| e.to_str()), Some("sh"));
            assert_ne!(
                path.file_name().and_then(|n| n.to_str()),
                Some(
                    format!("kiseki-update-{}.sh", std::process::id()).as_str()
                ),
                "script name must not be the predictable pid name"
            );
            assert_eq!(
                std::fs::read_to_string(path).expect("read script"),
                "#!/bin/sh\n"
            );
        }
        let _ = std::fs::remove_file(&first);
        let _ = std::fs::remove_file(&second);
    }

    #[test]
    fn trakt_post_save_action_selects_expected_branch() {
        use super::TraktPostSaveAction as Action;
        assert_eq!(
            super::trakt_post_save_action(Some("a"), "b", true),
            Action::ExplicitChange
        );
        assert_eq!(
            super::trakt_post_save_action(Some(""), "a", false),
            Action::ExplicitChange
        );
        assert_eq!(
            super::trakt_post_save_action(Some("a"), "a", true),
            Action::Reconcile
        );
        assert_eq!(
            super::trakt_post_save_action(None, "a", true),
            Action::Reconcile
        );
        assert_eq!(
            super::trakt_post_save_action(None, "a", false),
            Action::RecordUnknownBaseline
        );
    }

    #[test]
    fn clear_client_secret_only_with_builtin_and_empty_custom_id() {
        assert!(super::should_clear_trakt_client_secret("", true));
        assert!(super::should_clear_trakt_client_secret("   ", true));
        assert!(!super::should_clear_trakt_client_secret("abc", true));
        assert!(!super::should_clear_trakt_client_secret("", false));
    }

    #[test]
    fn bangumi_credentials_builder_requires_non_blank_token() {
        let cfg = etlp_config::Config::with_defaults(std::path::PathBuf::from(
            "config.toml",
        ));
        assert!(matches!(
            super::build_bangumi_api_with_credentials(&cfg, "user", "   "),
            Ok(None)
        ));
        assert!(matches!(
            super::build_bangumi_api_with_credentials(&cfg, "user", "token"),
            Ok(Some(_))
        ));
    }

    #[tokio::test]
    async fn reconcile_trakt_token_at_keeps_legacy_unbound_and_gates_changed_client_id()
     {
        let dir = tempfile::tempdir().expect("tempdir");
        let token_path = dir.path().join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
        let state = super::GuiState::new_for_test();
        let legacy = serde_json::json!({
            "access_token": "acc",
            "token_type": "Bearer",
            "expires_in": 3600,
            "refresh_token": "ref",
            "created_at": 1
        });
        std::fs::write(
            &token_path,
            serde_json::to_string(&legacy).expect("json"),
        )
        .expect("write token");

        let mut config =
            etlp_config::Config::with_defaults(dir.path().join("config.toml"));
        config.trakt.client_id = "client-a".to_owned();
        super::reconcile_trakt_token_at(&state, (), &config, &token_path)
            .await
            .0
            .expect("keep legacy token unbound");
        assert_eq!(
            etlp_sync::trakt::token_client_id_at(&token_path),
            None,
            "no binding without refresh proof"
        );
        assert!(token_path.is_file());

        let pending = super::TraktPendingAuth {
            epoch: 0,
            user_code: "ABCD-1234".to_owned(),
            verification_url: "https://trakt.tv/activate".to_owned(),
            activation_url: "https://trakt.tv/activate?code=ABCD-1234"
                .to_owned(),
            expires_at_ms: 10_000,
        };
        super::set_trakt_pending_auth(&state, 9, pending);
        config.trakt.client_id = "client-b".to_owned();
        super::reconcile_trakt_token_at(&state, (), &config, &token_path)
            .await
            .0
            .expect("gate token to previous client_id");
        // Known in-process change: token stays unbound on disk but
        // gated to client-a, so it cannot replay under client-b
        // and revives if client-a is restored.
        assert!(token_path.is_file());
        assert!(dir.path().join(".trakt-legacy-token-gate.json").is_file());
        assert!(super::active_trakt_pending_auth_at(&state, 9_999).is_none());
    }

    #[tokio::test]
    async fn known_baseline_never_binds_legacy_token_without_custom_client_id()
    {
        // The known-source exception binds only under a custom ID.
        // With no custom ID (built-in or none), a legacy token
        // predates that app and must stay unbound/unauthorized
        // rather than being adopted for it.
        let dir = tempfile::tempdir().expect("tempdir");
        let token_path = dir.path().join(etlp_sync::TraktApi::TOKEN_FILE_NAME);
        let legacy = serde_json::json!({
            "access_token": "acc",
            "token_type": "Bearer",
            "expires_in": 3600,
            "refresh_token": "ref",
            "created_at": 1
        });
        std::fs::write(
            &token_path,
            serde_json::to_string(&legacy).expect("json"),
        )
        .expect("write token");
        let state = super::GuiState::new_for_test();
        let config =
            etlp_config::Config::with_defaults(dir.path().join("config.toml"));
        assert!(!config.trakt.using_custom_client_id());
        super::reconcile_trakt_token_at(&state, (), &config, &token_path)
            .await
            .0
            .expect("preserve legacy token unbound");
        assert!(token_path.is_file());
        assert_eq!(etlp_sync::trakt::token_client_id_at(&token_path), None);
    }

    #[test]
    fn trakt_pending_auth_is_guarded_by_epoch_expiry_and_cancel() {
        let state = super::GuiState::new_for_test();
        let info = super::TraktPendingAuth {
            epoch: 0,
            user_code: "ABCD-1234".to_owned(),
            verification_url: "https://trakt.tv/activate".to_owned(),
            activation_url: "https://trakt.tv/activate?code=ABCD-1234"
                .to_owned(),
            expires_at_ms: 10_000,
        };

        super::set_trakt_pending_auth(&state, 3, info.clone());
        let active = super::active_trakt_pending_auth_at(&state, 9_999);
        assert_eq!(
            active.as_ref().map(|p| p.user_code.as_str()),
            Some("ABCD-1234")
        );

        // Clearing with a stale epoch must leave the current session intact.
        assert!(!super::clear_trakt_pending_auth_if_epoch(&state, 2));
        assert!(super::active_trakt_pending_auth_at(&state, 9_999).is_some());

        // Clearing with the matching epoch removes it.
        assert!(super::clear_trakt_pending_auth_if_epoch(&state, 3));
        assert!(super::active_trakt_pending_auth_at(&state, 9_999).is_none());

        // Cancel clears active pending auth immediately.
        super::set_trakt_pending_auth(&state, 4, info.clone());
        let _ = super::cancel_trakt_device_auth_task(&state);
        assert!(super::active_trakt_pending_auth_at(&state, 9_999).is_none());

        // Expired pending auth returns None and cleans up the stored entry.
        super::set_trakt_pending_auth(&state, 5, info);
        assert!(super::active_trakt_pending_auth_at(&state, 10_000).is_none());
        assert!(super::active_trakt_pending_auth_at(&state, 9_999).is_none());
    }

    #[tokio::test]
    async fn trakt_client_id_change_cancels_device_auth_without_token() {
        // Trakt P2-7: no token (or only a legacy unbound one) is on
        // disk, so token reconciliation has nothing to invalidate —
        // the in-flight poll started under the old Client ID must
        // still be cancelled, or its token lands under the new
        // configuration.
        let state = super::GuiState::default();
        let epoch = super::begin_trakt_device_auth_task(&state, "client-a");
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        if let Ok(mut session) = state.trakt_auth_session.lock() {
            session.cancel = Some(tx);
        }

        // Reconciling the same Client ID leaves the poll alone.
        assert!(!super::cancel_trakt_device_auth_if_client_id_changed(
            &state,
            " client-a "
        ));
        assert_eq!(state.trakt_auth_epoch.load(Ordering::Acquire), epoch);

        // Changing it cancels: generation bumped (the poll's epoch
        // check now fails before any save) and the poll signalled.
        assert!(super::cancel_trakt_device_auth_if_client_id_changed(
            &state, "client-b"
        ));
        assert_eq!(state.trakt_auth_epoch.load(Ordering::Acquire), epoch + 1);
        assert!(
            rx.await.is_ok(),
            "client_id change must signal the in-flight poll to stop"
        );

        // The session is forgotten: reconciling again is a no-op,
        // and a fresh session under the new ID is left alone by it.
        assert!(!super::cancel_trakt_device_auth_if_client_id_changed(
            &state, "client-b"
        ));
        let epoch = super::begin_trakt_device_auth_task(&state, "client-b");
        assert!(!super::cancel_trakt_device_auth_if_client_id_changed(
            &state, "client-b"
        ));
        assert_eq!(state.trakt_auth_epoch.load(Ordering::Acquire), epoch);
        // Clearing the ID (switch to built-in / unconfigured) also
        // cancels a session started under a custom ID.
        assert!(super::cancel_trakt_device_auth_if_client_id_changed(
            &state, ""
        ));
    }

    #[test]
    fn failed_device_code_request_clears_only_its_own_generation() {
        let state = super::GuiState::default();
        let epoch = super::begin_trakt_device_auth_task(&state, "client-a");
        assert!(super::cancel_trakt_device_auth_generation(&state, epoch));
        {
            let session = state
                .trakt_auth_session
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(
                session.client_id.is_none(),
                "failed request must forget its client_id"
            );
        }
        let after_cancel = state.trakt_auth_epoch.load(Ordering::Acquire);
        assert_ne!(after_cancel, epoch, "failed request must bump the epoch");

        // A newer session started concurrently survives the older request's
        // late failure cleanup.
        let newer = super::begin_trakt_device_auth_task(&state, "client-b");
        assert!(!super::cancel_trakt_device_auth_generation(&state, epoch));
        let session = state
            .trakt_auth_session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(session.client_id.as_deref(), Some("client-b"));
        assert_eq!(state.trakt_auth_epoch.load(Ordering::Acquire), newer);
    }

    #[test]
    fn config_dto_preserves_blank_bangumi_enable_host() {
        let mut cfg = etlp_config::Config::with_defaults(
            std::path::PathBuf::from("config.toml"),
        );
        cfg.bangumi.enable_host = String::new();
        assert_eq!(super::ConfigDto::from(&cfg).bangumi_enable_host, "");

        cfg.bangumi.enable_host = "localhost, 192.168.".to_owned();
        assert_eq!(
            super::ConfigDto::from(&cfg).bangumi_enable_host,
            "localhost, 192.168."
        );
    }

    #[test]
    fn load_or_default_config_rejects_parse_error_and_preserves_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let broken = "[server]\nlisten_port = = 123\n";
        std::fs::write(&path, broken).expect("write broken config");

        let err = super::load_or_default_config(dir.path())
            .expect_err("parse error must be returned to caller");
        assert!(
            err.contains("config.toml"),
            "error should name the file: {err}"
        );
        assert_eq!(
            std::fs::read_to_string(&path).expect("read config"),
            broken,
            "unparseable config file must be preserved verbatim"
        );
    }

    #[tokio::test]
    async fn bad_config_shape_fails_closed_instead_of_fresh_defaults() {
        // A directory at the config path is present-but-invalid:
        // neither the in-memory-defaults loader nor the
        // materializing loader may run fresh defaults (Trakt
        // enable_host = ".") over it, and nothing is published
        // or sentinel-marked as if it were a new install.
        let cfg_dir = tempfile::tempdir().expect("cfg dir");
        let data_dir = tempfile::tempdir().expect("data dir");
        std::fs::create_dir(cfg_dir.path().join("config.toml"))
            .expect("config directory");

        let err = super::load_or_default_config(cfg_dir.path())
            .expect_err("directory config must not load as defaults");
        assert!(err.contains("config.toml"), "error names file: {err}");

        let state = super::GuiState::new_for_test();
        let err = super::load_or_create_config_with_state_at(
            &state,
            (),
            cfg_dir.path(),
            data_dir.path(),
        )
        .await
        .0
        .expect_err("directory config must not materialize defaults");
        assert!(err.contains("config.toml"), "error names file: {err}");
        assert!(cfg_dir.path().join("config.toml").is_dir());
        assert!(
            !super::trakt_unknown_baseline_path(cfg_dir.path()).exists(),
            "invalid shape must not be sentinel-marked as a fresh install"
        );

        // Genuinely missing still gets fresh defaults: Trakt
        // open for all hosts, Bangumi disabled.
        let fresh_dir = tempfile::tempdir().expect("fresh dir");
        let defaults = super::load_or_default_config(fresh_dir.path())
            .expect("genuinely missing config loads defaults");
        assert_eq!(defaults.trakt.enable_host, ".");
        assert!(defaults.bangumi.enable_host.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn config_symlink_loop_fails_closed_instead_of_fresh_defaults() {
        let cfg_dir = tempfile::tempdir().expect("cfg dir");
        let other = cfg_dir.path().join("other.toml");
        std::os::unix::fs::symlink(&other, cfg_dir.path().join("config.toml"))
            .expect("loop link a");
        std::os::unix::fs::symlink(cfg_dir.path().join("config.toml"), &other)
            .expect("loop link b");
        let err = super::load_or_default_config(cfg_dir.path())
            .expect_err("symlink loop must not load as defaults");
        assert!(err.contains("config.toml"), "error names file: {err}");
        assert!(
            std::fs::symlink_metadata(cfg_dir.path().join("config.toml"))
                .expect("link meta")
                .file_type()
                .is_symlink(),
            "loop link must stay intact"
        );
    }

    #[test]
    fn merge_bangumi_maps_preserves_invalid_existing_lines() {
        let existing = vec![
            "garbage-not-a-mapping".to_owned(),
            "tmdb:100|type:tv|S1 -> bgm:500".to_owned(),
        ];
        let imported = vec![
            "tmdb:200|type:tv|S1 -> bgm:600".to_owned(),
            "also invalid".to_owned(),
        ];

        let (merged, added, replaced) =
            super::merge_bangumi_maps(&existing, &imported, false);

        assert_eq!(added, 1);
        assert_eq!(replaced, 0);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0], "garbage-not-a-mapping");
        assert_eq!(merged[1], "tmdb:100|type:tv|S1 -> bgm:500");
        assert_eq!(merged[2], "tmdb:200|type:tv|S1 -> bgm:600");
    }

    #[test]
    fn requested_listen_port_normalizes_and_rejects_invalid_values() {
        assert_eq!(
            super::requested_listen_port(&serde_json::json!(58_001))
                .expect("port"),
            58_001
        );
        assert_eq!(
            super::requested_listen_port(&serde_json::json!(70_000))
                .expect("clamped"),
            u16::MAX
        );
        assert_eq!(
            super::requested_listen_port(&serde_json::json!(0)).expect("min"),
            1
        );
        assert_eq!(
            super::requested_listen_port(&serde_json::Value::Null)
                .expect("default"),
            etlp_config::DEFAULT_LISTEN_PORT as u16
        );
        assert!(
            super::requested_listen_port(&serde_json::json!("58000")).is_err()
        );
        assert!(super::requested_listen_port(&serde_json::json!(-1)).is_err());
        assert!(
            super::requested_listen_port(&serde_json::json!(4_294_967_296_i64))
                .is_err()
        );
    }

    #[test]
    fn recovery_and_kill_cleanup_are_one_shot() {
        let state = super::GuiState::new_for_test();
        assert!(state.claim_session_recovery());
        assert!(!state.claim_session_recovery());
        assert!(state.claim_kill_players_once());
        assert!(!state.claim_kill_players_once());
    }

    #[tokio::test]
    async fn stop_server_locked_preserves_app_state_for_reuse() {
        let state = super::GuiState::new_for_test();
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
        *state.app_state.lock().expect("lock") = Some(app_state);
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        *state.shutdown_tx.lock().expect("lock") = Some(tx);
        state.running.store(true, Ordering::Release);
        state.port.store(58_123, Ordering::Release);

        super::stop_server_locked(&state).await.expect("stop");

        assert!(!state.running.load(Ordering::Acquire));
        assert!(
            state.app_state.lock().expect("lock").is_some(),
            "AppState must survive stop so the next start reuses session tracking"
        );
        assert!(state.shutdown_tx.lock().expect("lock").is_none());
        assert!(rx.await.is_ok());
    }

    #[test]
    fn startup_update_cooldown_respects_window() {
        assert!(!super::auto_update_cooldown_active(0, 1_000));
        assert!(super::auto_update_cooldown_active(1_000, 1_005));
        assert!(super::auto_update_cooldown_active(
            1_000,
            1_000 + super::STARTUP_UPDATE_COOLDOWN_MS - 1
        ));
        assert!(!super::auto_update_cooldown_active(
            1_000,
            1_000 + super::STARTUP_UPDATE_COOLDOWN_MS
        ));
        assert!(!super::auto_update_cooldown_active(1_000, 999));
    }

    #[test]
    fn diagnostic_markdown_escapes_metadata_reason_and_log_fence() {
        let cfg = diagnostic_test_config();
        let ts = sample_log_timestamp_ms();
        let diag = etlp_server::BangumiSyncDiagnostic {
            series_name: "Bad *Show* [x](https://evil.example) <b>".to_owned(),
            original_title: Some("Orig _Title_".to_owned()),
            media_type: "episode".to_owned(),
            reason: "- fake list\n1) ordered\n# heading\n---\n===\ntoken=BGMSECRETTOKEN123"
                .to_owned(),
            timestamp_ms: u64::try_from(ts).unwrap_or(0),
            ..Default::default()
        };
        let records = vec![record_with_diagnostic(1, Some(diag))];
        let logs = vec![
            "2025-01-02 03:04:05.678+08:00 INFO bangumi: ```injected```"
                .to_owned(),
        ];
        let md =
            super::build_diagnostic_markdown(&cfg, &records, Some(1), &logs)
                .expect("diagnostic markdown must assemble");

        assert!(md.contains(r"Bad \*Show\* \[x\](https://evil.example) \<b\>"));
        assert!(md.contains(r"Orig \_Title\_"));
        assert!(md.contains(r"\- fake list"));
        assert!(md.contains(r"\1) ordered"));
        assert!(md.contains(r"\# heading"));
        assert!(md.contains(r"\---"));
        assert!(md.contains(r"\==="));
        assert!(!md.contains("BGMSECRETTOKEN123"));
        assert!(
            md.contains("````text"),
            "fence must be longer than the backtick run:\n{md}"
        );
        assert!(md.trim_end().ends_with("````"));
    }

    #[test]
    fn diagnostic_log_files_scan_rotated_files_and_timestamp_zero_falls_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().join("kiseki.log");
        let rotated_1 = super::rotated_log_path(&base, 1);
        let rotated_2 = super::rotated_log_path(&base, 2);
        std::fs::write(
            &rotated_2,
            "2025-01-02 03:03:50.000+08:00 INFO bangumi: old rotated line\n",
        )
        .expect("write .2");
        std::fs::write(
            &rotated_1,
            "2025-01-02 03:04:10.000+08:00 INFO bangumi: newer rotated line\n",
        )
        .expect("write .1");
        std::fs::write(
            &base,
            "2025-01-02 03:50:00.000+08:00 INFO bangumi: far away line\n",
        )
        .expect("write base");

        let files = super::diagnostic_log_files(&base, 7);
        assert_eq!(files.len(), 3);
        let ts = u64::try_from(sample_log_timestamp_ms()).unwrap_or(0);
        let diag = etlp_server::BangumiSyncDiagnostic {
            timestamp_ms: ts,
            ..Default::default()
        };
        let (lines, used_fallback) =
            super::select_diagnostic_log_files(&diag, &files);
        assert!(!used_fallback);
        assert_eq!(lines.len(), 2, "both rotated matches must be kept");
        assert!(lines[0].contains("old rotated line"));
        assert!(lines[1].contains("newer rotated line"));
        assert!(
            !lines.iter().any(|line| line.contains("far away line")),
            "active file line outside the window must be skipped"
        );

        // Missing record timestamp (legacy records) falls back to the newest
        // bangumi lines across rotated files and is flagged.
        let legacy = etlp_server::BangumiSyncDiagnostic::default();
        let (fallback, flag) =
            super::select_diagnostic_log_files(&legacy, &files);
        assert!(flag);
        assert_eq!(fallback.len(), 3);
        assert!(fallback[0].contains("old rotated line"));
        assert!(fallback[1].contains("newer rotated line"));
        assert!(fallback[2].contains("far away line"));

        // A timestamped record whose window falls entirely outside the retained
        // logs must stay empty (never fall back to unrelated current lines).
        let future = etlp_server::BangumiSyncDiagnostic {
            // 3 hours later: all retained log lines fall before the window.
            timestamp_ms: ts + 10_800_000,
            ..Default::default()
        };
        let (outside, outside_fallback) =
            super::select_diagnostic_log_files(&future, &files);
        assert!(
            outside.is_empty(),
            "window outside rotated logs must not fall back: {outside:?}"
        );
        assert!(!outside_fallback);
    }

    #[test]
    fn complete_host_keyword_distinguishes_hosts_from_partial_globs() {
        assert_eq!(
            super::complete_host_keyword("emby.example.com:8096"),
            Some("emby.example.com")
        );
        assert_eq!(
            super::complete_host_keyword("[2001:db8::1]:8096"),
            Some("2001:db8::1")
        );
        assert_eq!(
            super::complete_host_keyword("192.168.1.50"),
            Some("192.168.1.50")
        );
        assert_eq!(super::complete_host_keyword("192.168.1"), None);
        assert_eq!(super::complete_host_keyword("emby"), None);
    }

    #[test]
    fn clear_keeps_memory_on_persisted_clear_failure() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = gui_state_with_history_dir(dir.path());
        if let Ok(mut buf) = state.sync_history.lock() {
            buf.push_back(simple_record(1));
        }
        // A directory at the JSONL path makes removal fail: memory must
        // stay intact so the UI and disk remain consistent.
        let blocking =
            dir.path().join(etlp_server::sync_notify::SYNC_HISTORY_FILE);
        std::fs::create_dir(&blocking).expect("create blocking dir");
        assert!(
            super::clear_recent_syncs_locked(
                &state.sync_history_store,
                &state.sync_history
            )
            .is_err()
        );
        assert_eq!(state.sync_history.lock().map(|b| b.len()).unwrap_or(0), 1);

        // Once removal can succeed, both disk and memory clear.
        std::fs::remove_dir(&blocking).expect("remove blocking dir");
        assert!(
            super::clear_recent_syncs_locked(
                &state.sync_history_store,
                &state.sync_history
            )
            .is_ok()
        );
        assert_eq!(state.sync_history.lock().map(|b| b.len()).unwrap_or(0), 0);
    }

    #[cfg(unix)]
    #[test]
    fn log_read_and_atomic_write_reject_fifo_and_planted_tmp_link() {
        let dir = tempfile::tempdir().expect("tempdir");
        let fifo = dir.path().join("kiseki.log");
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("run mkfifo");
        assert!(status.success());
        let (tx, rx) = std::sync::mpsc::channel();
        let fifo_read = fifo.clone();
        std::thread::spawn(move || {
            let _ = tx.send(read_lines_before(&fifo_read, 10, 2).is_err());
        });
        assert!(
            rx.recv_timeout(Duration::from_secs(5))
                .expect("log read blocked on FIFO"),
            "FIFO log read must error"
        );
        // The old predictable `<name>.tmp` sibling: a planted
        // symlink there must not redirect the stamp write.
        let victim = dir.path().join("victim.txt");
        std::fs::write(&victim, "precious").expect("write victim");
        let stamp = dir.path().join("update-last-auto-check");
        std::os::unix::fs::symlink(
            &victim,
            dir.path().join("update-last-auto-check.tmp"),
        )
        .expect("plant tmp symlink");
        write_file_atomic(&stamp, "12345").expect("write stamp");
        assert_eq!(
            std::fs::read_to_string(&victim).expect("read victim"),
            "precious",
            "planted .tmp symlink was written through"
        );
        assert_eq!(
            std::fs::read_to_string(&stamp).expect("read stamp"),
            "12345"
        );
    }

    #[tokio::test]
    async fn unified_proxy_save_materializes_template_sets_and_clears_both_fields()
    -> Result<(), Box<dyn std::error::Error>> {
        let cfg_dir = tempfile::tempdir()?;
        let data_dir = tempfile::tempdir()?;
        let state = super::GuiState::new_for_test();

        // Missing config.toml must materialize the full default template before
        // patching proxy_http and proxy_https together.
        super::update_proxy_url_in_dir(
            &state,
            state.config_lock.clone().lock_owned().await,
            cfg_dir.path(),
            data_dir.path(),
            Some("http://127.0.0.1:7890".to_owned()),
            |guard| async move { (Ok(()), guard) },
        )
        .await?;

        let cfg_path = cfg_dir.path().join("config.toml");
        let raw = std::fs::read_to_string(&cfg_path)?;
        assert!(
            raw.contains("[emby]") && raw.contains("[gui]"),
            "full default template must be materialized, got:\n{raw}"
        );
        let cfg = etlp_config::Config::load_file(&cfg_path)?;
        assert_eq!(
            cfg.dev.proxy_http.as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(
            cfg.dev.proxy_https.as_deref(),
            Some("http://127.0.0.1:7890")
        );

        // Clearing removes both keys in one write.
        super::update_proxy_url_in_dir(
            &state,
            state.config_lock.clone().lock_owned().await,
            cfg_dir.path(),
            data_dir.path(),
            None,
            |guard| async move { (Ok(()), guard) },
        )
        .await?;
        let cleared = etlp_config::Config::load_file(&cfg_path)?;
        assert_eq!(cleared.dev.proxy_http, None);
        assert_eq!(cleared.dev.proxy_https, None);
        Ok(())
    }

    #[tokio::test]
    async fn unified_proxy_save_rolls_back_verbatim_on_reload_failure()
    -> Result<(), Box<dyn std::error::Error>> {
        let cfg_dir = tempfile::tempdir()?;
        let data_dir = tempfile::tempdir()?;
        let cfg_path = cfg_dir.path().join("config.toml");
        let original = concat!(
            "# keep my comment\n",
            "[dev]\n",
            "proxy_http = \"\" # explicit empty\n",
            "proxy_https = \"http://legacy.local:8443\"\n",
        );
        std::fs::write(&cfg_path, original)?;
        let original_bytes = std::fs::read(&cfg_path)?;

        let state = super::GuiState::new_for_test();
        let err = super::update_proxy_url_in_dir(
            &state,
            state.config_lock.clone().lock_owned().await,
            cfg_dir.path(),
            data_dir.path(),
            Some("http://127.0.0.1:7890".to_owned()),
            |guard| async move {
                (Err("simulated client rebuild failure".to_owned()), guard)
            },
        )
        .await;
        assert!(err.is_err());

        // Exact byte snapshot (comments + empty string + legacy split value)
        // must be restored verbatim.
        let after_bytes = std::fs::read(&cfg_path)?;
        assert_eq!(after_bytes, original_bytes);
        Ok(())
    }
    #[test]
    fn normalize_proxy_input_mirrors_frontend_semantics() {
        // Same corpus as proxyUrl.test.ts (frontend), so the two
        // implementations cannot drift on these shapes.
        for (raw, expected) in [
            ("", None),
            ("   ", None),
            ("127.0.0.1:7890", Some("http://127.0.0.1:7890")),
            ("  HTTP://127.0.0.1:7890  ", Some("http://127.0.0.1:7890")),
            (
                "HTTPS://proxy.example.com:8443",
                Some("https://proxy.example.com:8443"),
            ),
            ("[::1]:7890", Some("http://[::1]:7890")),
            (
                "user:pass@127.0.0.1:7890",
                Some("http://user:pass@127.0.0.1:7890"),
            ),
            ("http://127.0.0.1:7890/", Some("http://127.0.0.1:7890")),
        ] {
            assert_eq!(
                super::normalize_proxy_input(Some(raw)).expect(raw),
                expected.map(str::to_owned),
                "input: {raw}"
            );
        }
        for raw in [
            "socks5://127.0.0.1:1080",
            "SOCKS5H://127.0.0.1:1080",
            "ftp://proxy.local:21",
        ] {
            let err = super::normalize_proxy_input(Some(raw)).expect_err(raw);
            assert!(err.contains("unsupported proxy scheme"), "{raw}: {err}");
        }
        for raw in [
            "http://",
            "https://",
            "http:///127.0.0.1:7890",
            "http://127.0.0.1:abc",
            "http://127.0.0.1:0",
            "http://127.0.0.1:99999",
            "127.0.0.1:",
            "http://[::1]:",
            "127.0.0.1 7890",
            "http://127.0.0.1:7890/path",
            "http://127.0.0.1:7890?a=1",
            "http://127.0.0.1:7890?",
            "http://127.0.0.1:7890#",
            "http://127.0.0.1:7890#frag",
            "http://127.0.0.1:7890\\",
            "http://127.0.0.1:7890/.",
            "http://127.0.0.1:7890/..",
            "http://127.0.0.1:7890//",
            "://127.0.0.1:7890",
        ] {
            assert!(
                super::normalize_proxy_input(Some(raw)).is_err(),
                "expected invalid: {raw}"
            );
        }
        // Errors never echo the (possibly credential-bearing) value.
        let err = super::normalize_proxy_input(Some(
            "socks5://user:secret@127.0.0.1:1080",
        ))
        .expect_err("socks rejected");
        assert!(!err.contains("secret"), "error leaked value: {err}");
    }

    #[test]
    fn enabled_illegal_proxy_fails_closed_disabled_is_inert() {
        let mut cfg = etlp_config::Config::with_defaults(
            std::path::PathBuf::from("config.toml"),
        );
        cfg.dev.proxy_http = Some("socks5://127.0.0.1:1080".to_owned());
        // Disabled: retained inertly, no validation.
        cfg.dev.proxy_enabled = false;
        assert!(super::validate_enabled_proxy_config(&cfg).is_ok());
        assert!(super::build_server_clients(&cfg).is_ok());
        // Enabled: fail closed instead of silently going direct.
        cfg.dev.proxy_enabled = true;
        let err = super::validate_enabled_proxy_config(&cfg)
            .expect_err("illegal enabled proxy");
        assert!(err.contains("dev.proxy_http"), "{err}");
        assert!(super::build_server_clients(&cfg).is_err());
        assert!(super::sync_proxy(&cfg).is_err());
    }

    #[test]
    fn config_field_candidate_rejects_illegal_enabled_proxy_result() {
        // The candidate guard is the only thing standing between
        // a single-field patch and persisting/adopting a config
        // whose enabled proxy is illegal on the *other* side (or
        // was hand-edited in): every row must discriminate.
        let legal = serde_json::json!("http://127.0.0.1:7891");
        let mut pre = etlp_config::Config::with_defaults(
            std::path::PathBuf::from("config.toml"),
        );
        pre.dev.proxy_http = Some("http://127.0.0.1:7890".to_owned());
        pre.dev.proxy_https = Some("socks5://127.0.0.1:1080".to_owned());
        pre.dev.proxy_enabled = true;
        // Patching the legal side, clearing the legal side, an
        // unrelated field, and re-affirming the switch all keep
        // the illegal https side: rejected, naming it.
        for (section, key, value) in [
            ("dev", "proxy_http", legal.clone()),
            ("dev", "proxy_http", serde_json::Value::Null),
            ("emby", "fullscreen", serde_json::json!(true)),
            ("dev", "log_level", serde_json::json!("info")),
            ("dev", "proxy_enabled", serde_json::json!(true)),
        ] {
            let err = super::validate_config_field_candidate(
                &pre, section, key, &value,
            )
            .expect_err("illegal enabled result must be rejected");
            assert!(err.contains("dev.proxy_https"), "{section}.{key}: {err}");
        }
        // Repair rows validate: fix the illegal side, clear it,
        // switch off, or remove the switch key (default off).
        for (section, key, value) in [
            ("dev", "proxy_https", legal.clone()),
            ("dev", "proxy_https", serde_json::Value::Null),
            ("dev", "proxy_enabled", serde_json::json!(false)),
            ("dev", "proxy_enabled", serde_json::Value::Null),
        ] {
            super::validate_config_field_candidate(&pre, section, key, &value)
                .unwrap_or_else(|e| {
                    panic!("repair {section}.{key} must validate: {e}")
                });
        }
        // Mirror image: illegal http side.
        pre.dev.proxy_http = Some("socks5://127.0.0.1:1080".to_owned());
        pre.dev.proxy_https = Some("http://127.0.0.1:7890".to_owned());
        let err = super::validate_config_field_candidate(
            &pre,
            "dev",
            "proxy_https",
            &legal,
        )
        .expect_err("illegal http side must be rejected");
        assert!(err.contains("dev.proxy_http"), "{err}");

        // Disabled: retained illegal addresses are inert for
        // unrelated patches, but switching on over them rejects.
        pre.dev.proxy_enabled = false;
        super::validate_config_field_candidate(
            &pre,
            "emby",
            "fullscreen",
            &serde_json::json!(true),
        )
        .expect("unrelated patch while disabled");
        let err = super::validate_config_field_candidate(
            &pre,
            "dev",
            "proxy_enabled",
            &serde_json::json!(true),
        )
        .expect_err("enabling over illegal address must reject");
        assert!(err.contains("dev.proxy_http"), "{err}");
        // A non-bool switch value is deferred to the patch
        // layer's full-Config type validation (also pre-write).
        super::validate_config_field_candidate(
            &pre,
            "dev",
            "proxy_enabled",
            &serde_json::json!("yes"),
        )
        .expect("non-bool switch deferred to patch layer");
    }

    #[tokio::test]
    async fn reload_precheck_rejects_illegal_enabled_proxy_before_side_effects()
    -> Result<(), Box<dyn std::error::Error>> {
        // GUI reload must validate before Trakt reconcile, live
        // log settings, and the port store/switch: an illegal
        // enabled proxy keeps the previous runtime untouched.
        let cfg_dir = tempfile::tempdir()?;
        std::fs::write(
            cfg_dir.path().join("config.toml"),
            "[server]\nlisten_port = 58099\n\
             [dev]\nproxy_http = \"socks5://127.0.0.1:1080\"\n\
             proxy_enabled = true\n",
        )?;
        let state = super::GuiState::new_for_test();
        state.port.store(58000, Ordering::Release);
        let err =
            super::reload_config_in_dir_locked(&state, (), cfg_dir.path())
                .await
                .0
                .expect_err("illegal enabled proxy must reject reload");
        assert!(err.contains("dev.proxy_http"), "{err}");
        assert_eq!(
            state.port.load(Ordering::Acquire),
            58000,
            "port must not be stored/switched on rejected reload"
        );
        Ok(())
    }

    #[tokio::test]
    async fn unified_proxy_save_fixes_existing_illegal_enabled_proxy()
    -> Result<(), Box<dyn std::error::Error>> {
        // The unified save is the repair path for a hand-edited
        // illegal enabled proxy: it replaces both sides at once,
        // so candidate + patched-document validation pass and
        // the fix lands (single-field patches cannot, by design).
        let cfg_dir = tempfile::tempdir()?;
        let data_dir = tempfile::tempdir()?;
        let cfg_path = cfg_dir.path().join("config.toml");
        let illegal = "[dev]\n\
            proxy_http = \"socks5://127.0.0.1:1080\"\n\
            proxy_https = \"socks5://127.0.0.1:1080\"\n\
            proxy_enabled = true\n";
        std::fs::write(&cfg_path, illegal)?;
        let state = super::GuiState::new_for_test();

        // An illegal replacement is still rejected before any
        // write/reload, leaving the file byte-identical.
        let reloads = std::cell::Cell::new(0u32);
        let err = super::update_proxy_url_in_dir(
            &state,
            state.config_lock.clone().lock_owned().await,
            cfg_dir.path(),
            data_dir.path(),
            Some("ftp://127.0.0.1:21".to_owned()),
            |guard| {
                reloads.set(reloads.get() + 1);
                async move { (Ok(()), guard) }
            },
        )
        .await
        .expect_err("illegal replacement must be rejected");
        assert!(err.contains("unsupported proxy scheme"), "{err}");
        assert_eq!(std::fs::read_to_string(&cfg_path)?, illegal);
        assert_eq!(reloads.get(), 0);

        // A legal replacement fixes both sides and reloads once.
        super::update_proxy_url_in_dir(
            &state,
            state.config_lock.clone().lock_owned().await,
            cfg_dir.path(),
            data_dir.path(),
            Some("http://127.0.0.1:7890".to_owned()),
            |guard| {
                reloads.set(reloads.get() + 1);
                async move { (Ok(()), guard) }
            },
        )
        .await?;
        assert_eq!(reloads.get(), 1);
        let cfg = etlp_config::Config::load_file(&cfg_path)?;
        assert!(cfg.dev.proxy_enabled);
        assert_eq!(
            cfg.dev.proxy_http.as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(
            cfg.dev.proxy_https.as_deref(),
            Some("http://127.0.0.1:7890")
        );
        etlp_config::validate_enabled_proxy_config(&cfg)
            .expect("fixed config adopts");

        // Clearing over a re-illegalized enabled proxy also
        // lands: both sides become empty (no proxy configured).
        std::fs::write(&cfg_path, illegal)?;
        super::update_proxy_url_in_dir(
            &state,
            state.config_lock.clone().lock_owned().await,
            cfg_dir.path(),
            data_dir.path(),
            None,
            |guard| async move { (Ok(()), guard) },
        )
        .await?;
        let cfg = etlp_config::Config::load_file(&cfg_path)?;
        assert_eq!(cfg.dev.proxy_http, None);
        assert_eq!(cfg.dev.proxy_https, None);
        Ok(())
    }

    #[test]
    fn proxy_guards_run_before_adoption_side_effects() {
        // Wiring/order pins for guards whose entry points are
        // bound to platform dirs (Tauri commands) and so cannot
        // be driven directly here: deleting or moving a guard
        // after the side effect it protects must turn this red.
        // Behaviour of the guards themselves is covered by the
        // candidate/reload/unified tests above.
        let src = include_str!("commands.rs");
        let prod = src.split("#[cfg(test)]\nmod tests").next().unwrap();
        let slice = |start: &str, end: &str| -> &str {
            let a = prod.find(start).expect(start);
            let b = prod[a..].find(end).expect(end) + a;
            &prod[a..b]
        };
        let before = |body: &str, first: &str, second: &str| {
            let a = body.find(first).expect(first);
            let b = body.find(second).expect(second);
            assert!(a < b, "{first} must precede {second}");
        };

        // update_config_field: candidate guard before the patch
        // lands; post-patch guard before live log apply, Trakt
        // reconcile, reload, and in-memory adoption.
        let body = slice(
            "pub async fn update_config_field",
            "pub fn validate_bangumi_mapping",
        );
        before(
            body,
            "validate_config_field_candidate(&pre_config",
            "patch_fields_prevalidated(",
        );
        before(
            body,
            "validate_enabled_proxy_config(new_config)?",
            "handle.set_level(level)",
        );
        before(
            body,
            "validate_enabled_proxy_config(new_config)?",
            "trakt_post_save_action(",
        );
        before(
            body,
            "validate_enabled_proxy_config(new_config)?",
            "reload_config_locked(&state, cfg_guard).await;",
        );
        before(
            body,
            "validate_enabled_proxy_config(&cfg)?",
            "*cfg = new_config",
        );

        // reload: precheck before reconcile / log / port switch.
        let body = slice(
            "async fn reload_config_in_dir_locked",
            "async fn switch_running_server_port_locked",
        );
        before(
            body,
            "validate_enabled_proxy_config(&new_config)",
            "reconcile_trakt_client_id(state, guard, &new_config)",
        );
        before(
            body,
            "validate_enabled_proxy_config(&new_config)",
            "apply_live_log_settings(state, &new_config)",
        );
        before(
            body,
            "validate_enabled_proxy_config(&new_config)",
            "state.port.store(new_port",
        );

        // switch-to-builtin: guard before the legacy-token gate
        // and before any credential-clearing patch.
        let body = slice(
            "pub async fn switch_trakt_to_builtin",
            "pub async fn refresh_bangumi_auth",
        );
        before(
            body,
            "validate_enabled_proxy_config(&config)?",
            "ensure_legacy_token_gated_before_client_id_change(",
        );
        before(
            body,
            "validate_enabled_proxy_config(&config)?",
            "clear_trakt_custom_credentials(switching",
        );

        // reset: the re-read (possibly adopted-instead-of-template)
        // config is validated before reconcile and reload; the
        // shared restore/reset write helper validates before the
        // gate and before the write itself.
        let body = slice("pub async fn reset_config", "pub fn get_app_version");
        before(
            body,
            "validate_enabled_proxy_config(&fresh)",
            "reconcile_trakt_client_id(&state, cfg_guard, &fresh)",
        );
        before(
            body,
            "validate_enabled_proxy_config(&fresh)",
            "reload_config_locked(&state, cfg_guard).await;",
        );
        let body = slice(
            "async fn write_config_after_trakt_gate",
            "fn trakt_client_id_patch_next_custom",
        );
        before(
            body,
            "validate_enabled_proxy_config(next_config)?",
            "ensure_trakt_gate_before_config_write(",
        );
        before(
            body,
            "validate_enabled_proxy_config(next_config)?",
            "write(guard).await",
        );
    }

    #[tokio::test]
    async fn unified_proxy_save_rejects_illegal_before_any_write()
    -> Result<(), Box<dyn std::error::Error>> {
        let cfg_dir = tempfile::tempdir()?;
        let data_dir = tempfile::tempdir()?;
        let state = super::GuiState::new_for_test();
        let reloads = std::cell::Cell::new(0u32);
        let err = super::update_proxy_url_in_dir(
            &state,
            state.config_lock.clone().lock_owned().await,
            cfg_dir.path(),
            data_dir.path(),
            Some("socks5://127.0.0.1:1080".to_owned()),
            |guard| {
                reloads.set(reloads.get() + 1);
                async move { (Ok(()), guard) }
            },
        )
        .await
        .expect_err("illegal proxy must be rejected");
        assert!(err.contains("unsupported proxy scheme"), "{err}");
        // No materialization, no patch, no reload.
        assert!(!cfg_dir.path().join("config.toml").exists());
        assert_eq!(reloads.get(), 0);

        // A bare host:port is normalized by the backend itself.
        super::update_proxy_url_in_dir(
            &state,
            state.config_lock.clone().lock_owned().await,
            cfg_dir.path(),
            data_dir.path(),
            Some("127.0.0.1:7890".to_owned()),
            |guard| async move { (Ok(()), guard) },
        )
        .await?;
        let cfg = etlp_config::Config::load_file(
            &cfg_dir.path().join("config.toml"),
        )?;
        assert_eq!(
            cfg.dev.proxy_http.as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(
            cfg.dev.proxy_https.as_deref(),
            Some("http://127.0.0.1:7890")
        );
        Ok(())
    }

    #[tokio::test]
    async fn unified_proxy_reload_failure_reapplies_restored_config()
    -> Result<(), Box<dyn std::error::Error>> {
        let cfg_dir = tempfile::tempdir()?;
        let data_dir = tempfile::tempdir()?;
        let cfg_path = cfg_dir.path().join("config.toml");
        let original = "[dev]\nproxy_http = \"http://old.local:8080\"\n";
        std::fs::write(&cfg_path, original)?;
        let state = super::GuiState::new_for_test();
        // First reload (patched config) fails after applying
        // side effects; the rollback must run reload again on
        // the restored snapshot so runtime matches disk.
        let calls = std::cell::Cell::new(0u32);
        let err = super::update_proxy_url_in_dir(
            &state,
            state.config_lock.clone().lock_owned().await,
            cfg_dir.path(),
            data_dir.path(),
            Some("http://127.0.0.1:7890".to_owned()),
            |guard| {
                let n = calls.get() + 1;
                calls.set(n);
                async move {
                    if n == 1 {
                        (Err("simulated reload failure".to_owned()), guard)
                    } else {
                        (Ok(()), guard)
                    }
                }
            },
        )
        .await
        .expect_err("reload failure surfaces");
        assert_eq!(err, "simulated reload failure");
        assert_eq!(calls.get(), 2, "rollback must reapply via reload");
        assert_eq!(std::fs::read_to_string(&cfg_path)?, original);
        Ok(())
    }

    #[tokio::test]
    async fn unified_proxy_rollback_preserves_hand_edit_during_reload()
    -> Result<(), Box<dyn std::error::Error>> {
        // P2-1: a hand edit landing while the patched config
        // reloads must survive the rollback; only the proxy
        // fields return to their prior values, and the reapply
        // reload observes hand edit + restored proxy together.
        let cfg_dir = tempfile::tempdir()?;
        let data_dir = tempfile::tempdir()?;
        let cfg_path = cfg_dir.path().join("config.toml");
        let original = "[emby]\nplayer = \"mpv\"\n\
            [dev]\nproxy_http = \"http://old.local:8080\"\n";
        std::fs::write(&cfg_path, original)?;
        let state = super::GuiState::new_for_test();
        let calls = std::cell::Cell::new(0u32);
        let seen_on_reapply =
            std::rc::Rc::new(std::cell::RefCell::new(String::new()));
        let err = super::update_proxy_url_in_dir(
            &state,
            state.config_lock.clone().lock_owned().await,
            cfg_dir.path(),
            data_dir.path(),
            Some("http://127.0.0.1:7890".to_owned()),
            |guard| {
                let n = calls.get() + 1;
                calls.set(n);
                let cfg_path = cfg_path.clone();
                let seen_on_reapply = std::rc::Rc::clone(&seen_on_reapply);
                async move {
                    if n == 1 {
                        // Concurrent hand edit during reload,
                        // then the reload itself fails.
                        let current =
                            std::fs::read_to_string(&cfg_path).unwrap();
                        std::fs::write(
                            &cfg_path,
                            current.replace(
                                "player = \"mpv\"",
                                "player = \"vlc\" # hand edit",
                            ),
                        )
                        .unwrap();
                        (Err("simulated reload failure".to_owned()), guard)
                    } else {
                        *seen_on_reapply.borrow_mut() =
                            std::fs::read_to_string(&cfg_path).unwrap();
                        (Ok(()), guard)
                    }
                }
            },
        )
        .await
        .expect_err("reload failure surfaces");
        assert_eq!(err, "simulated reload failure");
        assert_eq!(calls.get(), 2, "rollback must reapply via reload");
        let after = std::fs::read_to_string(&cfg_path)?;
        assert!(
            after.contains("player = \"vlc\" # hand edit"),
            "hand edit lost in rollback: {after}"
        );
        assert!(
            after.contains("proxy_http = \"http://old.local:8080\""),
            "proxy not restored: {after}"
        );
        assert!(!after.contains("7890"), "patch survived: {after}");
        assert!(
            seen_on_reapply.borrow().contains("player = \"vlc\""),
            "reapply must observe the preserved hand edit"
        );
        Ok(())
    }

    #[tokio::test]
    async fn unified_proxy_rollback_reports_broken_hand_edit_without_clobbering()
    -> Result<(), Box<dyn std::error::Error>> {
        // A hand edit that breaks TOML during reload cannot be
        // inverse-patched; rollback must report failure and
        // leave the broken file (the user's edit) untouched
        // instead of silently restoring the snapshot over it.
        let cfg_dir = tempfile::tempdir()?;
        let data_dir = tempfile::tempdir()?;
        let cfg_path = cfg_dir.path().join("config.toml");
        std::fs::write(
            &cfg_path,
            "[dev]\nproxy_http = \"http://old.local:8080\"\n",
        )?;
        let state = super::GuiState::new_for_test();
        let calls = std::cell::Cell::new(0u32);
        let err = super::update_proxy_url_in_dir(
            &state,
            state.config_lock.clone().lock_owned().await,
            cfg_dir.path(),
            data_dir.path(),
            Some("http://127.0.0.1:7890".to_owned()),
            |guard| {
                let n = calls.get() + 1;
                calls.set(n);
                let cfg_path = cfg_path.clone();
                async move {
                    if n == 1 {
                        let current =
                            std::fs::read_to_string(&cfg_path).unwrap();
                        std::fs::write(&cfg_path, format!("{current}[dev\n"))
                            .unwrap();
                    }
                    (Err("simulated reload failure".to_owned()), guard)
                }
            },
        )
        .await
        .expect_err("reload failure surfaces");
        assert!(
            err.contains("rollback failed"),
            "broken hand edit must surface as rollback failure: {err}"
        );
        assert_eq!(calls.get(), 1, "no reapply after failed rollback");
        let after = std::fs::read_to_string(&cfg_path)?;
        assert!(after.ends_with("[dev\n"), "hand edit clobbered: {after}");
        Ok(())
    }

    #[test]
    fn read_lines_before_clamps_stale_end_and_caps_page() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.log");
        // 3,000 short lines: max_lines beyond the cap clamps.
        let content: String = (0..3000).map(|i| format!("line{i}\n")).collect();
        std::fs::write(&path, &content).unwrap();
        let len = content.len() as u64;
        let (start, lines, offsets) =
            read_lines_before(&path, len + 1_000_000, usize::MAX).unwrap();
        assert_eq!(lines.len(), super::LOG_PAGE_MAX_LINES);
        assert_eq!(lines.last().map(String::as_str), Some("line2999"));
        assert_eq!(offsets.len(), lines.len());
        assert!(start > 0);
        // Stale end after truncation clamps instead of erroring.
        std::fs::write(&path, "a\nb\n").unwrap();
        let (start, lines, _) = read_lines_before(&path, len, 10).unwrap();
        assert_eq!(lines, vec!["a".to_owned(), "b".to_owned()]);
        assert_eq!(start, 0);
    }

    #[test]
    fn read_lines_before_byte_cap_bounds_huge_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.log");
        let huge = "x".repeat((super::LOG_PAGE_MAX_BYTES as usize) * 2);
        std::fs::write(&path, format!("first\n{huge}\nlast\n")).unwrap();
        let len = std::fs::metadata(&path).unwrap().len();
        let (start, lines, offsets) =
            read_lines_before(&path, len, 200).unwrap();
        // Only the complete tail line fits the byte window; the
        // partial huge line is dropped, not returned whole.
        assert_eq!(lines, vec!["last".to_owned()]);
        assert_eq!(offsets, vec![len - 5]);
        assert_eq!(start, len - 5);
        // Paging before it returns a bounded segment of the huge
        // line, so paging can continue without unbounded IPC.
        let (seg_start, seg_lines, _) =
            read_lines_before(&path, start, 200).unwrap();
        assert_eq!(seg_lines.len(), 1);
        assert!(
            seg_lines[0].len() <= super::LOG_PAGE_MAX_BYTES as usize,
            "segment {} exceeds byte cap",
            seg_lines[0].len()
        );
        assert!(seg_start > 0 && seg_start < start);
    }

    #[test]
    fn clear_cache_tree_reports_unreadable_root_instead_of_success() {
        let dir = tempfile::tempdir().unwrap();
        // Missing cache: success, nothing freed.
        let (freed, errors) =
            super::clear_cache_tree(&dir.path().join("missing"), None);
        assert_eq!(freed, 0);
        assert!(errors.is_empty(), "{errors:?}");
        // A regular file at the cache path: read_dir would fail;
        // that must surface, not report a successful clear.
        let file_root = dir.path().join("cache");
        std::fs::write(&file_root, b"not a dir").unwrap();
        let (freed, errors) = super::clear_cache_tree(&file_root, None);
        assert_eq!(freed, 0);
        assert!(!errors.is_empty(), "file root must error");
        assert!(file_root.exists());
    }

    #[cfg(unix)]
    #[test]
    fn clear_cache_tree_removes_links_without_following_them() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let precious = outside.join("precious.txt");
        std::fs::write(&precious, b"keep me").unwrap();
        let cache = dir.path().join("cache");
        std::fs::create_dir_all(cache.join("sub")).unwrap();
        std::os::unix::fs::symlink(&outside, cache.join("link-dir")).unwrap();
        std::os::unix::fs::symlink(&precious, cache.join("sub/link-file"))
            .unwrap();
        std::fs::write(cache.join("real.bin"), b"1234").unwrap();

        let (freed, errors) = super::clear_cache_tree(&cache, None);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(freed, 4);
        assert_eq!(std::fs::read(&precious).unwrap(), b"keep me");
        assert!(!cache.join("link-dir").exists());
        assert!(!cache.join("sub").exists());
        assert!(!cache.join("real.bin").exists());

        // A symlink at the cache root itself is refused, and its
        // target is left untouched.
        let root_link = dir.path().join("cache-link");
        std::os::unix::fs::symlink(&outside, &root_link).unwrap();
        let (_freed, errors) = super::clear_cache_tree(&root_link, None);
        assert!(!errors.is_empty(), "root link must be refused");
        assert_eq!(std::fs::read(&precious).unwrap(), b"keep me");
        assert!(root_link.exists());
    }
}
