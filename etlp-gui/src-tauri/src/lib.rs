//! Tauri application entry point for etlp GUI.

pub mod backup;
pub mod commands;
pub mod config_patch;
pub mod elevated_fs;
pub mod webview_memory;

use tauri::menu::{MenuBuilder, MenuItemBuilder, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{Manager, PhysicalPosition, PhysicalSize, WindowEvent};
use tauri_plugin_autostart::MacosLauncher;

use commands::GuiState;

pub(crate) const MAIN_WINDOW_LABEL: &str = "main";
const WINDOW_TITLE: &str = "Kiseki";
// Local deviation: the default window stays 1400x900 (with maximized
// persistence, see `WindowState`); the upstream 680x500 minimum is
// adopted so the compact layout / frontend min-size scaling works.
const DEFAULT_WINDOW_WIDTH: f64 = 1400.0;
const DEFAULT_WINDOW_HEIGHT: f64 = 900.0;
const MIN_WINDOW_WIDTH: f64 = 680.0;
const MIN_WINDOW_HEIGHT: f64 = 500.0;
const UPDATE_DEFER_POLL: std::time::Duration =
    std::time::Duration::from_secs(15);
pub const CUSTOM_APP_ICON_FILE: &str = "custom-app-icon.png";
pub const TRAY_ICON_ID: &str = "main";
const WINDOW_STATE_FILE: &str = "window-state.json";
const WINDOW_STATE_DEBOUNCE_MS: u64 = 400;
const WINDOW_STATE_RETRY_DELAY: std::time::Duration =
    std::time::Duration::from_secs(5);
pub const SERVER_STATE_FILE: &str = "server-state.json";

#[derive(Debug, serde::Deserialize, serde::Serialize)]
struct ServerState {
    running: bool,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize,
)]
struct WindowState {
    width: u32,
    height: u32,
    x: Option<i32>,
    y: Option<i32>,
    /// Whether the window was maximized. `width`/`height`/`x`/`y` always
    /// hold the last *normal* (unmaximized) bounds so unmaximizing after a
    /// restart returns to a sane window instead of a screen-sized one.
    /// `None` marks a legacy state file written before this field existed;
    /// restore migrates it (see `migrate_legacy_maximized`).
    #[serde(default)]
    maximized: Option<bool>,
}

#[derive(Default)]
struct WindowStateBuffer {
    path: Option<std::path::PathBuf>,
    pending: Option<WindowState>,
    last_written: Option<WindowState>,
    dirty_epoch: u64,
    /// The pending state has already failed one write attempt, so
    /// re-recording the identical geometry must schedule a retry
    /// instead of being deduplicated away forever. Consumed when
    /// that retry is scheduled; a further failure re-arms it.
    write_failed: bool,
}

/// Coalesces, deduplicates, and atomically persists normal window geometry.
///
/// Lock order is strictly `disk_lock` -> `inner`. `record` never acquires
/// `disk_lock`, so UI thread move/resize events stay completely non-blocking.
#[derive(Default)]
struct WindowStateSaver {
    inner: std::sync::Mutex<WindowStateBuffer>,
    disk_lock: std::sync::Mutex<()>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlushOutcome {
    Clean,
    Superseded,
    Written,
    /// The pending state is retained and `write_failed` is armed,
    /// so the next identical-geometry record (or the one delayed
    /// retry in `schedule_window_state_save`) tries again.
    Failed,
}

/// Validate a live *normal* (unmaximized) geometry observation for
/// persistence. `min_width`/`min_height` are physical-pixel minimums
/// for the window's current scale factor (local deviation: upstream
/// compared against fixed 680x500 physical pixels, which at high DPI
/// would persist a window far below the logical minimum). Maximized
/// observations never reach here as live bounds — `capture_window_state`
/// merges them into the last normal bounds instead (see
/// `merged_window_state`) — so `maximized` is rejected defensively.
fn filter_valid_window_state(
    minimized: bool,
    maximized: bool,
    width: u32,
    height: u32,
    pos: Option<(i32, i32)>,
    min_width: u32,
    min_height: u32,
) -> Option<WindowState> {
    if minimized || maximized || width < min_width || height < min_height {
        return None;
    }
    // Win32 reports (-32000, -32000) for iconic windows during transitions.
    if matches!(pos, Some((-32000, -32000))) {
        return None;
    }
    Some(WindowState {
        width,
        height,
        x: pos.map(|(x, _)| x),
        y: pos.map(|(_, y)| y),
        maximized: Some(false),
    })
}

impl WindowStateSaver {
    fn set_path(&self, path: std::path::PathBuf) {
        let mut buf = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        buf.path = Some(path);
    }

    fn seed(&self, path: std::path::PathBuf, state: WindowState) {
        let mut buf = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        buf.path = Some(path);
        buf.last_written = Some(state);
        buf.pending = None;
        buf.write_failed = false;
    }

    /// Latest known state (pending, else last written), if any. A
    /// maximized observation merges into this instead of re-reading
    /// the state file on every resize event.
    fn current(&self) -> Option<WindowState> {
        let buf = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        buf.pending.or(buf.last_written)
    }

    /// Record a new valid geometry. Returns `Some(epoch)` when a fresh
    /// debounced write should be scheduled, or `None` when deduplicated.
    fn record(
        &self,
        path: Option<std::path::PathBuf>,
        state: WindowState,
    ) -> Option<u64> {
        let mut buf = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let path_arrived = path.is_some() && buf.path.is_none();
        if let Some(p) = path {
            buf.path = Some(p);
        }
        if buf.pending == Some(state) {
            // Identical geometry is normally deduplicated, but a
            // pending state whose write already failed (or which
            // could not be written for lack of a path) must retry:
            // otherwise it would sit unwritten until the geometry
            // happens to change or the app exits.
            if buf.write_failed || path_arrived {
                buf.write_failed = false;
                buf.dirty_epoch = buf.dirty_epoch.saturating_add(1);
                return Some(buf.dirty_epoch);
            }
            return None;
        }
        if buf.pending.is_none() && buf.last_written == Some(state) {
            return None;
        }
        buf.pending = Some(state);
        buf.write_failed = false;
        buf.dirty_epoch = buf.dirty_epoch.saturating_add(1);
        Some(buf.dirty_epoch)
    }

    /// Arm the identical-geometry retry after a failed write of
    /// `epoch`'s pending state. A newer pending state (epoch moved
    /// on while the write was in flight) already has its own
    /// scheduled flush, so it is left alone.
    fn arm_write_retry(&self, epoch: u64) {
        let mut buf = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if buf.dirty_epoch == epoch && buf.pending.is_some() {
            buf.write_failed = true;
        }
    }

    fn flush_if_epoch(&self, expected_epoch: u64) -> FlushOutcome {
        self.flush_inner(Some(expected_epoch))
    }

    fn flush_now(&self) -> FlushOutcome {
        self.flush_inner(None)
    }

    fn flush_inner(&self, expected_epoch: Option<u64>) -> FlushOutcome {
        let _disk_guard =
            self.disk_lock.lock().unwrap_or_else(|e| e.into_inner());
        let (path, state, epoch) = {
            let mut buf = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(expected) = expected_epoch
                && buf.dirty_epoch != expected
            {
                return FlushOutcome::Superseded;
            }
            let Some(state) = buf.pending else {
                return FlushOutcome::Clean;
            };
            let Some(path) = buf.path.clone() else {
                return FlushOutcome::Clean;
            };
            if buf.last_written == Some(state) {
                buf.pending = None;
                buf.write_failed = false;
                return FlushOutcome::Clean;
            }
            (path, state, buf.dirty_epoch)
        };

        let body = match serde_json::to_string_pretty(&state) {
            Ok(body) => body,
            Err(e) => {
                eprintln!("[kiseki] serialize window state: {e}");
                self.arm_write_retry(epoch);
                return FlushOutcome::Failed;
            }
        };
        if let Err(e) = commands::write_file_atomic(&path, &body) {
            eprintln!("[kiseki] write window state: {e}");
            self.arm_write_retry(epoch);
            return FlushOutcome::Failed;
        }

        let mut buf = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        buf.last_written = Some(state);
        if buf.dirty_epoch == epoch {
            buf.pending = None;
            buf.write_failed = false;
        }
        FlushOutcome::Written
    }
}

// ── Language helpers ──────────────────────────────────────────────────────────

/// Detects whether the system UI language is Chinese using platform-native
/// APIs (via sys-locale). Falls back to LANG/LC_ALL/LANGUAGE env vars for
/// environments where the native API is unavailable.
pub fn sys_is_chinese() -> bool {
    // sys-locale uses NSLocale on macOS, GetUserDefaultLocaleName on Windows,
    // and setlocale() on Linux — all more reliable than env vars for GUI apps.
    let native = sys_locale::get_locale()
        .or_else(|| sys_locale::get_locales().next())
        .unwrap_or_default()
        .to_lowercase();
    if !native.is_empty() {
        return native.starts_with("zh");
    }
    // Fallback: check common locale env vars.
    for key in ["LANG", "LANGUAGE", "LC_ALL", "LC_MESSAGES"] {
        let val = std::env::var(key).unwrap_or_default().to_lowercase();
        if val.starts_with("zh") {
            return true;
        }
    }
    false
}

struct TrayLabels {
    tooltip: &'static str,
    show: &'static str,
    reload: &'static str,
    about: &'static str,
    quit: &'static str,
}

impl TrayLabels {
    fn detect() -> Self {
        if sys_is_chinese() {
            Self {
                tooltip: "Kiseki",
                show: "显示主窗口",
                reload: "重载配置",
                about: "关于",
                quit: "退出",
            }
        } else {
            Self {
                tooltip: "Kiseki",
                show: "Show Window",
                reload: "Reload Config",
                about: "About",
                quit: "Quit",
            }
        }
    }
}

// ── PATH augmentation (macOS) ─────────────────────────────────────────────────

#[cfg(target_os = "macos")]
fn augment_path() {
    const EXTRA: &[&str] = &[
        "/opt/homebrew/bin",
        "/opt/homebrew/sbin",
        "/usr/local/bin",
        "/usr/local/sbin",
    ];
    let current = std::env::var("PATH").unwrap_or_default();
    let mut parts: Vec<&str> = current.split(':').collect();
    for &p in EXTRA.iter().rev() {
        if !parts.contains(&p) {
            parts.insert(0, p);
        }
    }
    // SAFETY: called before any threads spawn.
    unsafe { std::env::set_var("PATH", parts.join(":")) };
}

#[cfg(not(target_os = "macos"))]
fn augment_path() {}

// ── Tray icon decoding ────────────────────────────────────────────────────────

/// The tray icon asset and whether it should render as a monochrome template.
///
/// macOS renders the black glyph as a template image for light/dark adaptation.
/// Linux uses the pre-rendered light emblem for dark panels. Windows uses the
/// full-colour squircle-rounded app icon for high visibility across both light
/// and dark taskbars and within the overflow drawer.
pub(crate) fn tray_icon_asset() -> (&'static [u8], bool) {
    #[cfg(target_os = "macos")]
    {
        (include_bytes!("../icons/tray-icon.png"), true)
    }
    #[cfg(target_os = "linux")]
    {
        (include_bytes!("../icons/tray-icon-linux.png"), false)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        (include_bytes!("../icons/tray-icon-windows.png"), false)
    }
}

/// Ceiling on a decoded icon's pixel buffer (4096×4096 RGBA).
/// Icons render at tray/header size; anything larger is a
/// decompression bomb — a tiny PNG whose header claims enormous
/// dimensions — not artwork, and must be rejected from the
/// header before the buffer is allocated.
const MAX_ICON_DECODED_BYTES: u64 = 64 * 1024 * 1024;

/// Decode a PNG icon (bundled tray asset or user-picked custom
/// icon) into `(rgba_bytes, width, height)`.
///
/// Returns an error instead of panicking so a corrupt/unsupported asset only
/// costs the custom tray icon rather than the whole process.
pub fn decode_png_icon(
    bytes: &[u8],
) -> Result<(Vec<u8>, u32, u32), Box<dyn std::error::Error>> {
    use image::ImageDecoder as _;
    let cursor = std::io::Cursor::new(bytes);
    let decoder = image::codecs::png::PngDecoder::new(cursor)?;
    let (w, h) = decoder.dimensions();
    let total = decoder.total_bytes();
    if total > MAX_ICON_DECODED_BYTES {
        return Err(format!(
            "icon {w}x{h} decodes to {total} bytes, over the \
             {MAX_ICON_DECODED_BYTES}-byte limit"
        )
        .into());
    }
    let mut buf = vec![0u8; usize::try_from(total)?];
    decoder.read_image(&mut buf)?;
    Ok((buf, w, h))
}

fn decode_tray_icon(
    bytes: &[u8],
) -> Result<(Vec<u8>, u32, u32), Box<dyn std::error::Error>> {
    decode_png_icon(bytes)
}

// ── Tray menu builder ─────────────────────────────────────────────────────────

fn build_tray_menu(
    app: &impl tauri::Manager<tauri::Wry>,
    labels: &TrayLabels,
) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    let about = MenuItemBuilder::with_id("about", labels.about).build(app)?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let show = MenuItemBuilder::with_id("show", labels.show).build(app)?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let reload =
        MenuItemBuilder::with_id("reload", labels.reload).build(app)?;
    let sep3 = PredefinedMenuItem::separator(app)?;
    let quit = MenuItemBuilder::with_id("quit", labels.quit).build(app)?;

    MenuBuilder::new(app)
        .items(&[&about, &sep1, &show, &sep2, &reload, &sep3, &quit])
        .build()
}

/// Pre-rendered 32px Kiseki icon used as the notification icon source.
/// Windows displays toast attribution icons at about 16px; feeding the 32px
/// source keeps that scaling at 2:1 instead of the 128px app icon's 8:1.
#[cfg(any(target_os = "windows", test))]
const EMBEDDED_NOTIFICATION_ICON_PNG: &[u8] =
    include_bytes!("../icons/32x32.png");

/// Previous 128px app icon source, retained only to recreate legacy toast icon
/// file names so Windows notification caches that still point at a deleted
/// pre-32px file find the refreshed icon again.
#[cfg(any(target_os = "windows", test))]
const LEGACY_APP_ICON_PNG: &[u8] = include_bytes!("../../public/app-icon.png");

/// Width of the low-alpha white rim added to the dedicated notification icon.
#[cfg(any(target_os = "windows", test))]
const TOAST_ICON_BORDER_PX: u32 = 2;

/// Legacy 128px icon rim width used by earlier builds.
#[cfg(any(target_os = "windows", test))]
const LEGACY_TOAST_ICON_BORDER_PX: u32 = 8;

#[cfg(any(target_os = "windows", test))]
fn toast_icon_border_px(width: u32, height: u32) -> u32 {
    TOAST_ICON_BORDER_PX.min(width / 8).min(height / 8)
}

#[cfg(any(target_os = "windows", test))]
fn build_icon_png_with_rim(
    source_png: &[u8],
    rim_px: u32,
    rim_alpha: u8,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    use image::ImageEncoder as _;

    let mut icon = image::load_from_memory_with_format(
        source_png,
        image::ImageFormat::Png,
    )?
    .to_rgba8();
    let (width, height) = icon.dimensions();
    let border = rim_px.min(width / 8).min(height / 8);
    if border > 0 {
        let right_start = width.saturating_sub(border);
        let bottom_start = height.saturating_sub(border);
        let border_rgba = [255u8, 255, 255, rim_alpha];
        for y in 0..height {
            for x in 0..width {
                if x < border
                    || y < border
                    || x >= right_start
                    || y >= bottom_start
                {
                    icon.put_pixel(x, y, image::Rgba(border_rgba));
                }
            }
        }
    }
    let mut out = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(&mut out);
    encoder.write_image(
        icon.as_raw(),
        width,
        height,
        image::ExtendedColorType::Rgba8,
    )?;
    Ok(out)
}

/// Build the dedicated notification icon from the pre-rendered 32px icon.
///
/// Windows 11 inspects border-pixel brightness (without accounting for alpha)
/// and auto-inverts dark toast attribution icons. Painting a near-invisible
/// alpha-1 white rim prevents that heuristic without adding a visible frame,
/// while keeping the bundled app/taskbar icons untouched.
#[cfg(any(target_os = "windows", test))]
fn build_notification_icon_png() -> Result<Vec<u8>, Box<dyn std::error::Error>>
{
    build_icon_png_with_rim(
        EMBEDDED_NOTIFICATION_ICON_PNG,
        toast_icon_border_px(32, 32),
        1,
    )
}

#[cfg(any(target_os = "windows", test))]
fn icon_hash_suffix(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};

    let digest = Sha256::digest(bytes);
    let mut suffix = String::with_capacity(16);
    for byte in digest.iter().take(8) {
        use std::fmt::Write as _;
        let _ = write!(suffix, "{byte:02x}");
    }
    suffix
}

/// Recreate the pre-32px content-hashed file names so Windows notification
/// icon caches pointing at the previously materialized files resolve again.
#[cfg(any(target_os = "windows", test))]
fn legacy_notification_icon_file_names() -> Vec<String> {
    let names = [1u8, 255u8];
    let mut out = Vec::new();
    for alpha in names {
        if let Ok(bytes) = build_icon_png_with_rim(
            LEGACY_APP_ICON_PNG,
            LEGACY_TOAST_ICON_BORDER_PX,
            alpha,
        ) {
            out.push(format!("toast_icon_{}.png", icon_hash_suffix(&bytes)));
        }
    }
    out
}

/// Overwrite every historical notification icon alias with the latest bytes so
/// Windows caches that resolved a previous `IconUri` path keep showing the
/// fresh icon instead of a missing file.
#[cfg(any(target_os = "windows", test))]
fn refresh_notification_icon_aliases(
    dir: &std::path::Path,
    current_name: &str,
    icon_bytes: &[u8],
) {
    let write_alias = |path: &std::path::Path| {
        // Local deviation: regular-file primitive, so a FIFO/device
        // planted at an alias path fails fast instead of blocking.
        if let Err(e) = etlp_core::write_regular_file(path, icon_bytes) {
            tracing::warn!(
                "failed to refresh notification icon alias at {}: {e}",
                path.display()
            );
        }
    };
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            let is_legacy_family = name_str == "app_icon.png"
                || ((name_str.starts_with("toast_icon_")
                    || name_str.starts_with("app_icon_"))
                    && name_str.ends_with(".png"));
            if name_str != current_name && is_legacy_family {
                write_alias(&entry.path());
            }
        }
    }
    for legacy_name in legacy_notification_icon_file_names() {
        if legacy_name != current_name {
            write_alias(&dir.join(legacy_name));
        }
    }
}

/// Materialize the low-alpha-rim Kiseki toast icon under a content-hashed name
/// and refresh every historical alias with the same bytes.
///
/// A versioned name forces Windows to notice artwork changes, while refreshing
/// historical aliases keeps notification caches that still remember an older
/// `IconUri` path from rendering a missing-file placeholder.
#[cfg(any(target_os = "windows", test))]
fn materialize_notification_icon(
    dir: &std::path::Path,
) -> Option<std::path::PathBuf> {
    let icon_bytes = match build_notification_icon_png() {
        Ok(bytes) => bytes,
        Err(e) => {
            tracing::warn!("failed to build notification icon: {e}");
            return None;
        }
    };
    let suffix = icon_hash_suffix(&icon_bytes);
    let file_name = format!("toast_icon_{suffix}.png");
    let path = dir.join(&file_name);
    if let Err(e) = std::fs::create_dir_all(dir)
        .and_then(|()| etlp_core::write_regular_file(&path, &icon_bytes))
    {
        tracing::warn!(
            "failed to materialize notification icon at {}: {e}",
            path.display()
        );
        return None;
    }
    refresh_notification_icon_aliases(dir, &file_name, &icon_bytes);
    Some(path)
}

/// On Windows, lazily ensure `HKCU\Software\Classes\AppUserModelId\{identifier}`
/// exists with `DisplayName` and optional `IconUri` once per process before the
/// first desktop notification is sent. This applies to both portable and
/// installed builds so the dedicated low-alpha-rim toast icon is used
/// regardless of how the app was packaged. Local deviation from
/// upstream: this runs whenever a notification is actually shown —
/// `sync_notify_mode=off` only suppresses sync notifications
/// (`format_notification` returns `None`), while generic
/// notifications (service failure, autostart migration) still
/// display in `off` mode and would silently drop on a portable
/// build if the AUMID were never registered. Registration failure
/// is logged and never blocks startup or the notification itself.
#[cfg(target_os = "windows")]
fn ensure_windows_aumid(app: &tauri::AppHandle) {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let cfg = app.config();
        let identifier = cfg.identifier.as_str();
        let display_name = cfg.product_name.as_deref().unwrap_or("Kiseki");
        let data_dir = etlp_server::platform::data_dir();
        let icon_path =
            data_dir.as_deref().and_then(materialize_notification_icon);
        let icon_uri = icon_path
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned());
        if let Err(e) =
            register_hkcu_aumid(identifier, display_name, icon_uri.as_deref())
        {
            tracing::warn!("windows AUMID registration failed: {e}");
        }
    });
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn register_hkcu_aumid(
    identifier: &str,
    display_name: &str,
    icon_uri: Option<&str>,
) -> Result<(), String> {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE,
        REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegQueryValueExW,
        RegSetValueExW,
    };
    use windows::core::PCWSTR;

    struct RegKeyGuard(HKEY);
    impl Drop for RegKeyGuard {
        fn drop(&mut self) {
            // SAFETY: handle was created by RegCreateKeyExW and is owned here.
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }

    fn to_wide_nul(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn read_reg_sz(hkey: HKEY, name: &str) -> Option<String> {
        let wide_name = to_wide_nul(name);
        let mut val_type = REG_VALUE_TYPE::default();
        let mut byte_len: u32 = 0;
        // SAFETY: querying required buffer size for a string registry value.
        let status = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(wide_name.as_ptr()),
                None,
                Some(&mut val_type),
                None,
                Some(&mut byte_len),
            )
        };
        if status.is_err() || val_type != REG_SZ || byte_len == 0 {
            return None;
        }
        let u16_len = (byte_len as usize).div_ceil(2);
        let mut buf: Vec<u16> = vec![0; u16_len];
        let mut actual_bytes = byte_len;
        // SAFETY: buffer is sized to hold `actual_bytes` bytes.
        let status = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(wide_name.as_ptr()),
                None,
                Some(&mut val_type),
                Some(buf.as_mut_ptr().cast::<u8>()),
                Some(&mut actual_bytes),
            )
        };
        if status.is_err() {
            return None;
        }
        let len = (actual_bytes as usize / 2).min(buf.len());
        let trimmed = buf
            .get(..len)
            .map(|s| {
                let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
                s.get(..end).unwrap_or(s)
            })
            .unwrap_or(&[]);
        Some(String::from_utf16_lossy(trimmed))
    }

    fn write_reg_sz(hkey: HKEY, name: &str, value: &str) -> Result<(), String> {
        let wide_name = to_wide_nul(name);
        let wide_val = to_wide_nul(value);
        let byte_slice = unsafe {
            std::slice::from_raw_parts(
                wide_val.as_ptr().cast::<u8>(),
                wide_val.len() * std::mem::size_of::<u16>(),
            )
        };
        // SAFETY: wide_name and byte_slice are valid null-terminated UTF-16.
        let status = unsafe {
            RegSetValueExW(
                hkey,
                PCWSTR(wide_name.as_ptr()),
                None,
                REG_SZ,
                Some(byte_slice),
            )
        };
        if status.is_ok() {
            Ok(())
        } else {
            Err(format!("RegSetValueExW({name}) failed: {status:?}"))
        }
    }

    let subkey = to_wide_nul(&format!(
        "Software\\Classes\\AppUserModelId\\{identifier}"
    ));
    let mut hkey = HKEY::default();
    // SAFETY: creating/opening HKCU AppUserModelId key (no elevation required).
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_READ | KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
    };
    if status.is_err() {
        return Err(format!("RegCreateKeyExW failed: {status:?}"));
    }
    let guard = RegKeyGuard(hkey);

    if read_reg_sz(guard.0, "DisplayName").as_deref() != Some(display_name) {
        write_reg_sz(guard.0, "DisplayName", display_name)?;
    }
    if let Some(icon) = icon_uri
        && read_reg_sz(guard.0, "IconUri").as_deref() != Some(icon)
    {
        write_reg_sz(guard.0, "IconUri", icon)?;
    }
    // Match the app icon's dark obsidian backdrop so the Windows settings
    // entry/tile does not fall back to a white icon background.
    const ICON_BACKGROUND: &str = "FF141415";
    if read_reg_sz(guard.0, "IconBackgroundColor").as_deref()
        != Some(ICON_BACKGROUND)
    {
        write_reg_sz(guard.0, "IconBackgroundColor", ICON_BACKGROUND)?;
    }
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn ensure_windows_aumid(_app: &tauri::AppHandle) {}

/// Read the active sync notification mode from the running server config,
/// falling back to the config file on disk or the default (`failure_only`).
fn current_sync_notify_mode(
    app: &tauri::AppHandle,
) -> etlp_config::SyncNotifyMode {
    let state = app.state::<GuiState>();
    let running_cfg = state
        .app_state
        .lock()
        .ok()
        .and_then(|guard| guard.as_ref().cloned());
    if let Some(app_state) = running_cfg
        && let Ok(cfg) = app_state.config.read()
    {
        return cfg.gui.sync_notify_mode;
    }
    etlp_server::platform::config_dir()
        .and_then(|d| etlp_config::Config::load_from_dir(&d).ok())
        .map(|c| c.gui.sync_notify_mode)
        .unwrap_or_default()
}

/// Maximum number of active WinRT toast handles retained in memory so clicks
/// in Windows Notification Center remain responsive without unbounded growth.
/// Accepted residual (P2-4, recorded 2026-12-28): at the cap the oldest
/// toast is evicted and its click goes dead — including a new-episode
/// toast waiting in Notification Center, whose dedupe key is already
/// claimed. Ten is a reasonable bound (more would be unreadable anyway)
/// and sync toasts default to failure-only, so eviction is rare.
#[cfg(target_os = "windows")]
const MAX_ACTIVE_TOASTS: usize = 10;

#[cfg(target_os = "windows")]
struct MtaUsageGuard;

#[cfg(target_os = "windows")]
fn ensure_mta_alive() {
    use std::sync::OnceLock;
    use windows::Win32::System::Com::CoIncrementMTAUsage;

    static MTA_KEEPALIVE: OnceLock<MtaUsageGuard> = OnceLock::new();
    let _ = MTA_KEEPALIVE.get_or_init(|| {
        // SAFETY: Process-lifetime MTA keepalive so WinRT toast callbacks
        // continue firing after `spawn_blocking` workers return.
        let _ = unsafe { CoIncrementMTAUsage() };
        MtaUsageGuard
    });
}

#[cfg(target_os = "windows")]
struct RoInitGuard(bool);

#[cfg(target_os = "windows")]
impl RoInitGuard {
    fn init_mta() -> Result<Self, windows::core::Error> {
        use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
        use windows::Win32::System::WinRT::{
            RO_INIT_MULTITHREADED, RoInitialize,
        };

        // SAFETY: Initializes WinRT on the current thread; `Ok(())` covers
        // both `S_OK` and `S_FALSE`, each requiring a matching `RoUninitialize`.
        match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
            Ok(()) => Ok(Self(true)),
            Err(err) if err.code() == RPC_E_CHANGED_MODE => Ok(Self(false)),
            Err(err) => Err(err),
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for RoInitGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: Balances the `RoInitialize` call on this thread; the
            // process MTA stays alive via `ensure_mta_alive()`.
            unsafe {
                windows::Win32::System::WinRT::RoUninitialize();
            }
        }
    }
}

#[cfg(target_os = "windows")]
fn active_toasts() -> &'static std::sync::Mutex<
    std::collections::VecDeque<(
        u64,
        windows::UI::Notifications::ToastNotification,
    )>,
> {
    static STORE: std::sync::OnceLock<
        std::sync::Mutex<
            std::collections::VecDeque<(
                u64,
                windows::UI::Notifications::ToastNotification,
            )>,
        >,
    > = std::sync::OnceLock::new();
    STORE.get_or_init(|| {
        std::sync::Mutex::new(std::collections::VecDeque::new())
    })
}

#[cfg(target_os = "windows")]
fn next_toast_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[cfg(target_os = "windows")]
fn store_active_toast(
    id: u64,
    toast: windows::UI::Notifications::ToastNotification,
) {
    let mut evicted = Vec::new();
    if let Ok(mut guard) = active_toasts().lock() {
        while guard.len() >= MAX_ACTIVE_TOASTS {
            if let Some(old) = guard.pop_front() {
                evicted.push(old);
            }
        }
        guard.push_back((id, toast));
    }
    // Release COM objects outside the mutex so any synchronous teardown
    // callback cannot re-enter the non-reentrant lock.
    drop(evicted);
}

#[cfg(target_os = "windows")]
fn remove_active_toast(
    id: u64,
) -> Vec<windows::UI::Notifications::ToastNotification> {
    let mut removed = Vec::new();
    if let Ok(mut guard) = active_toasts().lock() {
        while let Some(pos) =
            guard.iter().position(|(entry_id, _)| *entry_id == id)
        {
            if let Some((_, toast)) = guard.remove(pos) {
                removed.push(toast);
            }
        }
    }
    removed
}

#[cfg(any(target_os = "windows", test))]
fn escape_toast_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // Strip XML 1.0 illegal characters (controls other
            // than tab/newline/CR, plus the U+FFFE/U+FFFF
            // noncharacters) so one bad title cannot make
            // LoadXml reject the whole toast.
            c if (c < '\u{20}' && c != '\t' && c != '\n' && c != '\r')
                || c == '\u{fffe}'
                || c == '\u{ffff}' => {}
            c => out.push(c),
        }
    }
    out
}

/// Outcome of a WinRT toast attempt, distinguishing failures before
/// `Show` (safe to fall back to the notification plugin) from a `Show`
/// error, where the toast may already be enqueued and a plugin fallback
/// would duplicate it. (Local deviation from upstream.)
#[cfg(target_os = "windows")]
enum ToastSendOutcome {
    Sent,
    FailedBeforeShow,
    ShowFailed,
}

/// What a toast click does. Only the WinRT path can
/// deliver clicks; the notification-plugin fallback (and
/// non-Windows) has no click callback, so there the
/// toast is display-only — same as before.
#[derive(Clone)]
enum ToastClick {
    MainWindow,
    Overview,
    PlayNewEpisode(etlp_server::sync_notify::NewEpisodePlayTarget),
}

// Click handling is deliberately in-process only (local deviation /
// accepted residual): the `Activated` handler below lives in this
// process, with no COM activator or launch-activation registration.
// While the app runs, banner and Notification Center clicks work; after
// the app exits, clicking a leftover Notification Center entry does
// nothing (it cannot relaunch the app) — including a
// new-episode toast, whose click-to-play therefore only
// works while the app runs. Building a COM activator to
// fix that is explicitly out of scope.

/// Build the native Windows WinRT `ToastGeneric` XML for a formatted
/// notification.
///
/// Uses the clean N3 two-column `<group><subgroup>` layout (no duplicate
/// `appLogoOverride` app icon, no redundant action buttons, and a muted
/// `attribution` footer) when structured rows are present, or falls back to
/// plain `<text>` lines for ad-hoc notifications.
#[cfg(any(target_os = "windows", test))]
fn build_windows_toast_xml(
    title: &str,
    body: &str,
    rows: &[etlp_server::ToastRow],
    attribution: Option<&str>,
    silent: bool,
) -> String {
    use std::fmt::Write as _;

    let mut xml = String::with_capacity(256);
    xml.push_str("<toast><visual><binding template=\"ToastGeneric\">");
    let _ = write!(xml, "<text>{}</text>", escape_toast_xml(title));
    if rows.is_empty() {
        let _ = write!(xml, "<text>{}</text>", escape_toast_xml(body));
    } else {
        for row in rows {
            let label = if row.label.trim().is_empty() {
                " ".to_owned()
            } else {
                escape_toast_xml(&row.label)
            };
            let value = escape_toast_xml(&row.value);
            let _ = write!(
                xml,
                "<group>\
                 <subgroup hint-weight=\"26\"><text hint-style=\"captionSubtle\" hint-maxLines=\"1\">{label}</text></subgroup>\
                 <subgroup hint-weight=\"74\"><text hint-style=\"caption\" hint-maxLines=\"1\">{value}</text></subgroup>\
                 </group>",
            );
        }
    }
    if let Some(attr) = attribution.filter(|s| !s.trim().is_empty()) {
        let _ = write!(
            xml,
            "<text placement=\"attribution\">{}</text>",
            escape_toast_xml(attr),
        );
    }
    xml.push_str("</binding></visual>");
    // Silent toasts (new-episode notice mid-playback) carry an
    // explicit silent audio element; no sound at all.
    if silent {
        xml.push_str("<audio silent=\"true\"/>");
    }
    xml.push_str("</toast>");
    xml
}

/// Decide whether the WinRT dedup group may be applied.
///
/// WinRT replacement is keyed by `(tag, group)`: a group applied
/// *without* a distinguishing tag makes every toast in that group
/// replace the previous one, whatever show it was about. So when
/// a tag was intended but `SetTag` failed, the group must be
/// dropped too — the toast then simply does not de-duplicate.
/// A group supplied with no tag at all keeps the caller's
/// group-only semantics, and blank strings count as absent.
#[cfg(any(target_os = "windows", test))]
fn dedup_group_to_apply<'a>(
    dedup_group: Option<&'a str>,
    dedup_tag: Option<&str>,
    tag_applied: bool,
) -> Option<&'a str> {
    let group = dedup_group.filter(|g| !g.trim().is_empty())?;
    let tag_intended = dedup_tag.is_some_and(|t| !t.trim().is_empty());
    if tag_intended && !tag_applied {
        None
    } else {
        Some(group)
    }
}

#[cfg(target_os = "windows")]
#[allow(clippy::too_many_arguments)]
fn send_windows_clickable_toast(
    app: &tauri::AppHandle,
    title: &str,
    body: &str,
    click: ToastClick,
    silent: bool,
    rows: &[etlp_server::ToastRow],
    attribution: Option<&str>,
    dedup_group: Option<&str>,
    dedup_tag: Option<&str>,
) -> ToastSendOutcome {
    let show_attempted = std::cell::Cell::new(false);
    match send_windows_clickable_toast_inner(
        app,
        title,
        body,
        click,
        silent,
        rows,
        attribution,
        dedup_group,
        dedup_tag,
        &show_attempted,
    ) {
        Ok(()) => ToastSendOutcome::Sent,
        Err((step, err)) if show_attempted.get() => {
            tracing::warn!(
                step,
                error = %err,
                "WinRT toast Show failed; not falling back, the toast may already be enqueued"
            );
            ToastSendOutcome::ShowFailed
        }
        Err((step, err)) => {
            tracing::warn!(
                step,
                error = %err,
                "windows clickable toast failed; falling back to tauri_plugin_notification"
            );
            ToastSendOutcome::FailedBeforeShow
        }
    }
}

#[cfg(target_os = "windows")]
fn send_windows_clickable_toast_inner(
    app: &tauri::AppHandle,
    title: &str,
    body: &str,
    click: ToastClick,
    silent: bool,
    rows: &[etlp_server::ToastRow],
    attribution: Option<&str>,
    dedup_group: Option<&str>,
    dedup_tag: Option<&str>,
    show_attempted: &std::cell::Cell<bool>,
) -> Result<(), (&'static str, windows::core::Error)> {
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::Foundation::TypedEventHandler;
    use windows::UI::Notifications::{
        ToastDismissalReason, ToastDismissedEventArgs, ToastFailedEventArgs,
        ToastNotification, ToastNotificationManager,
    };
    use windows::core::{HSTRING, IInspectable};

    ensure_mta_alive();
    let _ro_guard = RoInitGuard::init_mta().map_err(|e| ("ro_init_mta", e))?;

    let xml = build_windows_toast_xml(title, body, rows, attribution, silent);
    let doc = XmlDocument::new().map_err(|e| ("xml_document_new", e))?;
    doc.LoadXml(&HSTRING::from(xml))
        .map_err(|e| ("xml_load", e))?;

    let toast = ToastNotification::CreateToastNotification(&doc)
        .map_err(|e| ("create_toast", e))?;
    // Tag first, group second: the group is only safe once a
    // distinguishing tag is in place. Applying the group and then
    // failing SetTag would leave every sync toast in one group
    // with an empty tag, each replacing the last regardless of
    // show/account. On SetTag failure both are dropped (see
    // `dedup_group_to_apply`) and the toast just does not dedup.
    let mut applied_tag: Option<&str> = None;
    if let Some(tag) = dedup_tag.filter(|s| !s.trim().is_empty()) {
        match toast.SetTag(&HSTRING::from(tag)) {
            Ok(()) => applied_tag = Some(tag),
            Err(err) => {
                tracing::warn!(
                    step = "set_tag",
                    tag,
                    error = %err,
                    "windows toast SetTag failed; continuing without dedup"
                );
            }
        }
    }
    let mut applied_group: Option<&str> = None;
    if let Some(group) =
        dedup_group_to_apply(dedup_group, dedup_tag, applied_tag.is_some())
    {
        match toast.SetGroup(&HSTRING::from(group)) {
            Ok(()) => applied_group = Some(group),
            Err(err) => {
                tracing::warn!(
                    step = "set_group",
                    group,
                    error = %err,
                    "windows toast SetGroup failed; continuing without group dedup"
                );
            }
        }
    }

    let toast_id = next_toast_id();

    let app_for_activate = app.clone();
    // One-shot: the first click consumes the action, so a
    // repeated Activated (banner + center) cannot replay.
    let click = std::sync::Mutex::new(Some(click));
    let activate_handler =
        TypedEventHandler::<ToastNotification, IInspectable>::new(
            move |_, _| {
                // Keep the toast alive until the handler returns; COM release
                // also happens outside the mutex.
                let _keep = remove_active_toast(toast_id);
                let click = click
                    .lock()
                    .ok()
                    .and_then(|mut slot| slot.take())
                    .unwrap_or(ToastClick::MainWindow);
                match click {
                    ToastClick::PlayNewEpisode(target) => {
                        play_new_episode_from_toast(&app_for_activate, target);
                    }
                    ToastClick::Overview | ToastClick::MainWindow => {
                        let app_on_main = app_for_activate.clone();
                        let overview = matches!(click, ToastClick::Overview);
                        let _ =
                            app_for_activate.run_on_main_thread(move || {
                                // Only sync-result toasts jump to
                                // Overview; generic notifications
                                // (service failure, autostart) just
                                // bring the window forward.
                                if overview {
                                    show_overview_page(&app_on_main);
                                } else {
                                    show_main_window(&app_on_main);
                                }
                            });
                    }
                }
                Ok(())
            },
        );
    toast
        .Activated(&activate_handler)
        .map_err(|e| ("bind_activated", e))?;

    let dismiss_handler = TypedEventHandler::<
        ToastNotification,
        ToastDismissedEventArgs,
    >::new(move |_, args| {
        let should_remove = args
            .as_ref()
            .and_then(|a| a.Reason().ok())
            .is_some_and(|reason| {
                reason == ToastDismissalReason::UserCanceled
                    || reason == ToastDismissalReason::ApplicationHidden
            });
        let _keep = should_remove.then(|| remove_active_toast(toast_id));
        Ok(())
    });
    toast
        .Dismissed(&dismiss_handler)
        .map_err(|e| ("bind_dismissed", e))?;

    let fail_handler = TypedEventHandler::<
        ToastNotification,
        ToastFailedEventArgs,
    >::new(move |_, args| {
        let code = args
            .as_ref()
            .and_then(|a| a.ErrorCode().ok())
            .map(|hr| hr.0);
        tracing::warn!(
            toast_id,
            hresult = ?code,
            "windows toast Failed callback fired"
        );
        let _keep = remove_active_toast(toast_id);
        Ok(())
    });
    toast
        .Failed(&fail_handler)
        .map_err(|e| ("bind_failed", e))?;

    let aumid = HSTRING::from(app.config().identifier.as_str());
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&aumid)
        .map_err(|e| ("create_notifier", e))?;

    // Store before `Show` so immediate callbacks can cleanly find/remove it.
    store_active_toast(toast_id, toast.clone());
    show_attempted.set(true);
    if let Err(err) = notifier.Show(&toast) {
        drop(remove_active_toast(toast_id));
        return Err(("show_toast", err));
    }
    tracing::debug!(
        toast_id,
        rows = rows.len(),
        group = applied_group.unwrap_or(""),
        tag = applied_tag.unwrap_or(""),
        "windows toast dispatched"
    );
    Ok(())
}

/// Toast click on a new-episode notice: play that
/// episode through the server's selector pipeline
/// (409 single-play gate included). When the local
/// service is stopped the click first (re)starts it —
/// retrying the play alone could never succeed — then
/// plays. A refusal — player still running, server
/// removed, fetch failed, service would not start —
/// comes back as a failure toast that carries the same
/// play target, so clicking it retries the whole
/// start-then-play sequence (the common case is the
/// 409 while the tail episode is still playing: close
/// the player, then click the failure toast). Success
/// needs no toast; the player window is the feedback.
fn play_new_episode_from_toast(
    app: &tauri::AppHandle,
    target: etlp_server::sync_notify::NewEpisodePlayTarget,
) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        // Ok: played. Err((service_not_running, message)):
        // service_not_running means even starting the
        // local service failed, so the failure toast
        // names that instead of the raw start error
        // (kept in the log).
        let result: Result<(), (bool, String)> = async {
            let state = {
                let gui = app.state::<commands::GuiState>();
                commands::ensure_server_running(&app, &gui)
                    .await
                    .map_err(|e| (true, e))?
            };
            etlp_server::routes::local::play_new_episode(&state, &target)
                .await
                .map_err(|(_, message)| (false, message))
        }
        .await;
        if let Err((service_not_running, message)) = result {
            if service_not_running {
                tracing::warn!(
                    "new-episode toast: service start failed: {message}"
                );
            }
            let (title, body) =
                etlp_server::sync_notify::new_episode_play_failure_notification(
                    sys_is_chinese(),
                    service_not_running,
                    &message,
                );
            let app_handle = app.clone();
            // The original toast's click was one-shot and is
            // already consumed; hand the target to the
            // failure toast so its click retries the play
            // instead of just raising the window.
            let retry = ToastClick::PlayNewEpisode(target.clone());
            drop(tauri::async_runtime::spawn_blocking(move || {
                show_notification(&app_handle, &title, &body, retry, false);
            }));
        }
    });
}

/// Centralized programmatic application exit (tray quit, updater install).
/// Flushes any pending valid window geometry and marks `app_exiting` before
/// calling `app.exit(0)` so `CloseRequested` lets the window close instead
/// of hiding it to the tray. (Local deviation: no close-to-tray notice
/// is ever sent; closing hides silently.)
pub(crate) fn request_app_exit(app: &tauri::AppHandle) {
    if let Some(saver) = app.try_state::<WindowStateSaver>() {
        saver.flush_now();
    }
    app.state::<GuiState>().mark_app_exiting();
    app.exit(0);
}

/// Early config load outcome for startup decisions that must
/// distinguish a genuinely missing config from one that exists
/// but could not be loaded. Collapsing both into `None` made a
/// parse failure (e.g. an explicit `silent_start = false` plus a
/// typo elsewhere) fall back to the `silent_start = true`
/// default and launch hidden, with no window to fix the typo in.
enum EarlyConfig {
    Loaded(Box<etlp_config::Config>),
    /// No config file yet: fresh-install defaults may apply.
    Missing,
    /// A config exists (or its directory cannot even be
    /// determined) but loading failed: fail visible.
    Unavailable,
}

impl EarlyConfig {
    fn load() -> Self {
        let Some(dir) = etlp_server::platform::config_dir() else {
            return Self::Unavailable;
        };
        Self::from_dir(&dir)
    }

    fn from_dir(dir: &std::path::Path) -> Self {
        match etlp_config::Config::load_from_dir(dir) {
            Ok(config) => Self::Loaded(Box::new(config)),
            Err(etlp_config::ConfigError::NotFound(_)) => {
                // `NotFound` alone is not proof of absence:
                // `load_from_dir` also classifies a dangling
                // `config.toml` symlink as missing (right for
                // fresh-install materialisation, which seeds
                // the target), and a dangling config-*directory*
                // symlink makes the joined path simply not
                // exist. Either link's target being deleted
                // means a config the user had — possibly with
                // `silent_start = false` — so fail visible
                // instead of hiding on the default, mirroring
                // the CLI subcommand re-check.
                match etlp_config::config_absent_without_dangling_link(dir) {
                    Ok(()) => Self::Missing,
                    Err(_) => Self::Unavailable,
                }
            }
            Err(_) => Self::Unavailable,
        }
    }

    fn config(&self) -> Option<&etlp_config::Config> {
        match self {
            Self::Loaded(config) => Some(config),
            Self::Missing | Self::Unavailable => None,
        }
    }
}

fn resolve_silent_start(
    initial_config: &EarlyConfig,
    is_autostart: bool,
    is_explicit_silent: bool,
) -> bool {
    if is_explicit_silent {
        return true;
    }
    if !is_autostart {
        return false;
    }
    match initial_config {
        // Loaded: the saved value, which is the upstream default
        // `true` when the key is absent and the explicit value
        // when present.
        EarlyConfig::Loaded(config) => config.gui.silent_start,
        // Genuinely missing config + `--autostart`: the accepted
        // upstream default hides the window.
        EarlyConfig::Missing => etlp_config::GuiSection::default().silent_start,
        // Present but unloadable: never hide. The user needs the
        // window (and the startup error) to repair the config;
        // an explicit `silent_start = false` must not be
        // overridden by a typo elsewhere in the file.
        EarlyConfig::Unavailable => false,
    }
}

/// Show a best-effort system notification. The caller has already decided
/// this notification should display (sync mode gating happens in
/// `format_notification`), so the portable AUMID is always ensured first —
/// including for generic notifications shown while sync mode is `off`.
/// Failures are ignored so notification problems never affect the app.
/// (Local deviation from upstream.)
fn show_notification(
    app: &tauri::AppHandle,
    title: &str,
    body: &str,
    click: ToastClick,
    silent: bool,
) {
    show_notification_inner(
        app,
        title,
        body,
        click,
        silent,
        &[],
        None,
        None,
        None,
    );
}

/// Show a formatted sync-result notification: structured two-column rows,
/// attribution footer and WinRT group/tag dedup from upstream, with the
/// local click behaviour (opens Overview). The mode snapshot that produced
/// `formatted` already gated display (`format_notification` returns `None`
/// when `off`), so no second mode check is needed here.
fn show_formatted_notification(
    app: &tauri::AppHandle,
    formatted: &etlp_server::FormattedNotification,
) {
    show_notification_inner(
        app,
        &formatted.title,
        &formatted.body,
        ToastClick::Overview,
        false,
        &formatted.rows,
        Some(formatted.attribution.as_str()),
        Some(formatted.dedup_group.as_str()),
        Some(formatted.dedup_tag.as_str()),
    );
}

#[allow(clippy::too_many_arguments)]
fn show_notification_inner(
    app: &tauri::AppHandle,
    title: &str,
    body: &str,
    click: ToastClick,
    silent: bool,
    rows: &[etlp_server::ToastRow],
    attribution: Option<&str>,
    dedup_group: Option<&str>,
    dedup_tag: Option<&str>,
) {
    ensure_windows_aumid(app);
    #[cfg(target_os = "windows")]
    match send_windows_clickable_toast(
        app,
        title,
        body,
        click,
        silent,
        rows,
        attribution,
        dedup_group,
        dedup_tag,
    ) {
        // ShowFailed: the toast may already be enqueued; a plugin
        // fallback would show a duplicate, so stop here.
        ToastSendOutcome::Sent | ToastSendOutcome::ShowFailed => return,
        ToastSendOutcome::FailedBeforeShow => {}
    }
    // Accepted residual (Windows is the supported
    // path): the plugin fallback has no click callback,
    // and its silent() may not silence desktop toasts
    // outside iOS, so a fallback new-episode toast can
    // be audible and non-actionable there. It also has
    // no structured rows / dedup, so it shows title+body.
    #[cfg(not(target_os = "windows"))]
    let _ = (click, rows, attribution, dedup_group, dedup_tag);
    use tauri_plugin_notification::NotificationExt as _;
    let mut builder = app.notification().builder().title(title).body(body);
    if silent {
        builder = builder.silent();
    }
    if let Err(err) = builder.show() {
        tracing::warn!(
            error = %err,
            "fallback desktop notification failed"
        );
    }
}

/// Show a best-effort generic system notification (service failure,
/// autostart migration): clicking it brings the window forward but does
/// not jump to Overview. Failures (e.g. permissions denied) are ignored
/// so notification problems never affect the app.
fn notify(app: &tauri::AppHandle, title: &str, body: &str) {
    show_notification(app, title, body, ToastClick::MainWindow, false);
}

/// Argument passed when the OS launches Kiseki at login.
#[cfg(target_os = "windows")]
const AUTOSTART_LAUNCH_ARG: &str = "--autostart";

/// Format the Windows `Run` registry command line for an executable and args.
///
/// The executable path is always wrapped in quotes so install locations with
/// spaces (e.g. `C:\Program Files\Kiseki\Kiseki.exe`) are parsed correctly by
/// Windows at logon. `auto-launch` 0.5.0 writes the path unquoted.
#[cfg(any(target_os = "windows", test))]
fn windows_autostart_command(exe: &std::path::Path, args: &[&str]) -> String {
    let exe = format!("\"{}\"", exe.display());
    if args.is_empty() {
        exe
    } else {
        format!("{exe} {}", args.join(" "))
    }
}

/// Enable OS autostart. On Windows the plugin's unquoted `Run` value (and its
/// Task Manager `StartupApproved` bookkeeping) is overwritten with a correctly
/// quoted command line. Other platforms keep the plugin behaviour.
#[cfg(target_os = "windows")]
pub(crate) fn enable_autostart(app: &tauri::AppHandle) -> Result<(), String> {
    use tauri_plugin_autostart::ManagerExt as _;
    app.autolaunch()
        .enable()
        .map_err(|e| format!("enable autostart: {e}"))?;
    let exe = std::env::current_exe()
        .map_err(|e| format!("resolve current exe: {e}"))?;
    let app_name = app.package_info().name.clone();
    write_windows_autostart_run_value(&app_name, &exe, &[AUTOSTART_LAUNCH_ARG])
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn enable_autostart(app: &tauri::AppHandle) -> Result<(), String> {
    use tauri_plugin_autostart::ManagerExt as _;
    app.autolaunch()
        .enable()
        .map_err(|e| format!("enable autostart: {e}"))
}

/// Disable OS autostart using the same value name the plugin registered.
pub(crate) fn disable_autostart(app: &tauri::AppHandle) -> Result<(), String> {
    use tauri_plugin_autostart::ManagerExt as _;
    app.autolaunch()
        .disable()
        .map_err(|e| format!("disable autostart: {e}"))
}

/// Query the OS autostart registration directly.
pub(crate) fn is_autostart_enabled(
    app: &tauri::AppHandle,
) -> Result<bool, String> {
    use tauri_plugin_autostart::ManagerExt as _;
    app.autolaunch()
        .is_enabled()
        .map_err(|e| format!("query autostart: {e}"))
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn write_windows_autostart_run_value(
    app_name: &str,
    exe: &std::path::Path,
    args: &[&str],
) -> Result<(), String> {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegCloseKey,
        RegOpenKeyExW, RegSetValueExW,
    };
    use windows::core::{PCWSTR, w};

    let name_wide: Vec<u16> =
        app_name.encode_utf16().chain(std::iter::once(0)).collect();
    let command = windows_autostart_command(exe, args);
    let cmd_wide: Vec<u16> =
        command.encode_utf16().chain(std::iter::once(0)).collect();
    let cmd_bytes: Vec<u8> =
        cmd_wide.iter().flat_map(|u| u.to_ne_bytes()).collect();

    let mut hkey = HKEY::default();
    // SAFETY: opening HKCU Run key for writing a REG_SZ value.
    let opened = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        )
    };
    if opened.is_err() {
        return Err(format!("open HKCU Run key: {opened:?}"));
    }
    // SAFETY: hkey is valid; the name and UTF-16 command bytes live for the
    // duration of the call.
    let status = unsafe {
        RegSetValueExW(
            hkey,
            PCWSTR(name_wide.as_ptr()),
            Some(0),
            REG_SZ,
            Some(&cmd_bytes),
        )
    };
    // SAFETY: closing handle opened above.
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if status.is_ok() {
        Ok(())
    } else {
        Err(format!("set HKCU Run\\{app_name}: {status:?}"))
    }
}

/// On Windows, re-register the autostart entry to keep the exe path and
/// `--autostart` argument up to date in the registry Run key (with quotes).
///
/// `tauri-plugin-autostart` stores the exe path and args in the registry when
/// `enable()` is called. Re-calling `enable()` keeps the stored path and
/// args in sync with the current build. No-op on non-Windows builds.
#[cfg(target_os = "windows")]
fn refresh_portable_autostart(app: &tauri::AppHandle) {
    if let Ok(true) = is_autostart_enabled(app)
        && let Err(e) = enable_autostart(app)
    {
        eprintln!("[kiseki] autostart path refresh failed: {e}");
    }
}

#[cfg(not(target_os = "windows"))]
fn refresh_portable_autostart(_app: &tauri::AppHandle) {}

/// One-time migration from the legacy AppleScript launch-at-login backend to
/// LaunchAgent.
///
/// The AppleScript backend could neither disable itself reliably (`osascript`
/// returned status 1) nor read its own state, so the preference was mirrored in
/// `gui.autostart`. LaunchAgent fixes both, so this:
///   1. carries a saved `autostart = true` forward by registering the agent,
///   2. best-effort removes any stale login item the AppleScript backend left,
///   3. drops the now-redundant `gui.autostart` key from the config.
///
/// A marker file guards the migration so it runs at most once. Every step is
/// best-effort: failures are logged (and surfaced to the user for the login-item
/// cleanup) but never block startup. The marker is written only when every
/// step succeeded (Local deviation): a failed enable/cleanup/strip is
/// retried on the next launch instead of being permanently skipped.
/// Returns `true` when the caller must defer the cross-brand takeover this
/// launch to preserve `Disabled` evidence (see below).
fn migrate_autostart(app: &tauri::AppHandle, legacy_pref: bool) -> bool {
    let Some(cfg_dir) = etlp_server::platform::config_dir() else {
        return false;
    };
    let marker = cfg_dir.join(".autostart_launchagent_migrated");
    if marker.exists() {
        return false;
    }

    // Cross-version upgrade: `gui.autostart` may be a stale mirror from
    // before the user disabled the legacy entry in the OS. The OS state
    // wins — never enable Kiseki from the saved preference alone when the
    // legacy registration is explicitly disabled.
    let legacy = has_legacy_kiseki_autostart();

    let mut migration_ok = true;

    // 1. Carry a saved "on" preference forward to the reliable backend.
    if legacy_pref_should_enable(legacy_pref, legacy)
        && !is_autostart_enabled(app).unwrap_or(false)
        && let Err(e) = enable_autostart(app)
    {
        eprintln!("[kiseki] autostart migrate enable failed: {e}");
        migration_ok = false;
    }

    // 2. Remove any stale login item the AppleScript backend left behind.
    if let Err(e) = remove_legacy_login_item() {
        migration_ok = false;
        eprintln!("[kiseki] autostart legacy login-item cleanup failed: {e}");
        let (title, body) = if sys_is_chinese() {
            (
                "开机自启方式已更新",
                "若“系统设置 → 通用 → 登录项”中仍残留 Genshin 项，请手动移除。",
            )
        } else {
            (
                "Launch-at-login updated",
                "If a stale \"Genshin\" entry remains under System Settings → \
                 General → Login Items, please remove it manually.",
            )
        };
        let app_handle = app.clone();
        let title = title.to_owned();
        let body = body.to_owned();
        drop(tauri::async_runtime::spawn_blocking(move || {
            notify(&app_handle, &title, &body);
        }));
    }

    // 3. Drop the redundant persisted preference; OS state is now the truth.
    let path = etlp_config::existing_config_path(&cfg_dir)
        .unwrap_or_else(|| cfg_dir.join("config.toml"));
    if path.exists()
        && let Err(e) = config_patch::patch_field(
            &path,
            "gui",
            "autostart",
            &serde_json::Value::Null,
        )
    {
        eprintln!("[kiseki] autostart config strip failed: {e}");
        migration_ok = false;
    }

    // 4. Record completion so the migration runs only once — only on
    // full success, so a transient failure retries next launch
    // instead of leaving autostart unmigrated forever.
    if migration_ok && let Err(e) = etlp_core::write_regular_file(&marker, b"1")
    {
        eprintln!("[kiseki] autostart migration marker write failed: {e}");
        migration_ok = false;
    }

    // If any step failed while the legacy entry is Disabled, the stale
    // preference may still be in the config. Defer the cross-brand
    // takeover so it does not clean up the Disabled evidence this launch;
    // otherwise the next launch would see Absent + stale preference and
    // re-enable autostart against the user's choice.
    preserve_disabled_evidence(legacy, migration_ok)
}

/// Remove the legacy macOS login item the AppleScript autostart backend
/// registered, if present.
///
/// The `exists` guard makes the call succeed whether or not the item is there;
/// it errors only when Automation permission for System Events is denied — the
/// case the caller surfaces to the user. No-op on non-macOS platforms.
#[cfg(target_os = "macos")]
fn remove_legacy_login_item() -> std::io::Result<()> {
    let status = std::process::Command::new("osascript")
        .arg("-e")
        .arg("tell application \"System Events\"")
        .arg("-e")
        .arg(
            "if exists login item \"Genshin\" then \
             delete login item \"Genshin\"",
        )
        .arg("-e")
        .arg("end tell")
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "osascript exited with {status}"
        )))
    }
}

/// No-op stub on platforms without a legacy AppleScript login item.
#[cfg(not(target_os = "macos"))]
fn remove_legacy_login_item() -> std::io::Result<()> {
    Ok(())
}

const KISEKI_AUTOSTART_MIGRATED_MARKER: &str = ".autostart_kiseki_migrated";
const KISEKI_INHERIT_AUTOSTART_MARKER: &str = ".inherit_autostart";

/// Legacy autostart registration state as the user last left it.
///
/// `Disabled` means the entry still exists but the user turned it off
/// (Windows Task Manager `StartupApproved`, Linux `Hidden=true` /
/// `X-GNOME-Autostart-enabled=false`). Migration must respect that choice:
/// clean the legacy entry up, but never re-enable autostart for Kiseki.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LegacyAutostart {
    Absent,
    Enabled,
    Disabled,
}

/// Whether a saved `gui.autostart = true` preference may enable Kiseki
/// during the legacy-backend migration. An explicitly disabled legacy
/// registration overrides the (possibly stale) saved preference.
fn legacy_pref_should_enable(
    legacy_pref: bool,
    legacy: LegacyAutostart,
) -> bool {
    legacy_pref && legacy != LegacyAutostart::Disabled
}

/// Whether the cross-brand takeover must be deferred to keep `Disabled`
/// evidence alive until the stale saved preference is stripped.
fn preserve_disabled_evidence(
    legacy: LegacyAutostart,
    migration_ok: bool,
) -> bool {
    legacy == LegacyAutostart::Disabled && !migration_ok
}

/// Windows `StartupApproved\Run` values are 12 bytes; the first byte is
/// `0x02` when the entry is enabled and `0x03` when the user disabled it
/// in Task Manager (the `Run` value itself is left in place).
#[cfg(any(target_os = "windows", test))]
fn startup_approved_disabled(first_byte: Option<u8>) -> bool {
    first_byte == Some(0x03)
}

/// Whether a `.desktop` autostart file is user-disabled via
/// `Hidden=true` or `X-GNOME-Autostart-enabled=false` in its
/// `[Desktop Entry]` section.
#[cfg(any(target_os = "linux", test))]
fn desktop_autostart_disabled(content: &str) -> bool {
    let mut in_desktop_entry = false;
    for line in content.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_desktop_entry = line.eq_ignore_ascii_case("[Desktop Entry]");
            continue;
        }
        if !in_desktop_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        if (key.eq_ignore_ascii_case("Hidden")
            && value.eq_ignore_ascii_case("true"))
            || (key.eq_ignore_ascii_case("X-GNOME-Autostart-enabled")
                && value.eq_ignore_ascii_case("false"))
        {
            return true;
        }
    }
    false
}

/// One-time cross-brand autostart takeover from legacy `Genshin` / `etlp`
/// registrations to `Kiseki` across Windows (NSIS & Portable), macOS, and Linux.
///
/// Uses `etlp_server::platform::config_dir()` (`<exe_dir>\config` in Windows
/// Portable mode, `%APPDATA%\kiseki` / `~/.config/kiseki` in installed mode).
///
/// Always enables Kiseki autostart FIRST and confirms success before removing
/// legacy OS entries so a failed enable never silently drops user autostart.
/// A legacy entry the user explicitly disabled is only cleaned up, never
/// re-enabled (see [`LegacyAutostart::Disabled`]).
fn migrate_kiseki_autostart(app: &tauri::AppHandle) {
    let Some(cfg_dir) = etlp_server::platform::config_dir() else {
        return;
    };
    migrate_kiseki_autostart_in_dir(
        &cfg_dir,
        has_legacy_kiseki_autostart,
        || enable_autostart(app),
        remove_legacy_kiseki_autostart,
    );
}

fn migrate_kiseki_autostart_in_dir<FDetect, FEnable, FRemove>(
    cfg_dir: &std::path::Path,
    detect_legacy_os: FDetect,
    enable_kiseki: FEnable,
    remove_legacy_os: FRemove,
) where
    FDetect: FnOnce() -> LegacyAutostart,
    FEnable: FnOnce() -> Result<(), String>,
    FRemove: FnOnce() -> Result<(), String>,
{
    let marker = cfg_dir.join(KISEKI_AUTOSTART_MIGRATED_MARKER);
    if marker.exists() {
        return;
    }

    if let Err(e) = std::fs::create_dir_all(cfg_dir) {
        eprintln!("[kiseki] autostart migration mkdir failed: {e}");
        return;
    }

    let inherit_marker = cfg_dir.join(KISEKI_INHERIT_AUTOSTART_MARKER);
    let had_inherit_marker = inherit_marker.exists();
    let legacy = detect_legacy_os();

    let mut migration_complete = true;
    if legacy == LegacyAutostart::Disabled {
        // The user explicitly disabled the legacy entry; respecting that
        // choice wins over any inherit marker. Delete the inherit marker
        // FIRST: if legacy cleanup then partially succeeds (e.g. the Run
        // value is gone but StartupApproved removal fails), the next launch
        // detects Absent and must not let a surviving marker re-enable
        // autostart. If the marker itself cannot be deleted, defer the
        // whole migration so the next launch still sees Disabled and
        // retries, instead of cleaning up into the Absent+marker state.
        let marker_cleared = !had_inherit_marker
            || match std::fs::remove_file(&inherit_marker) {
                Ok(()) => true,
                Err(e) => {
                    eprintln!(
                        "[kiseki] inherit autostart marker removal failed: {e}"
                    );
                    migration_complete = false;
                    false
                }
            };
        if marker_cleared && let Err(e) = remove_legacy_os() {
            eprintln!("[kiseki] disabled legacy autostart cleanup failed: {e}");
            migration_complete = false;
        }
    } else if had_inherit_marker || legacy == LegacyAutostart::Enabled {
        match enable_kiseki() {
            Ok(()) => {
                if legacy == LegacyAutostart::Enabled
                    && let Err(e) = remove_legacy_os()
                {
                    eprintln!("[kiseki] legacy autostart cleanup failed: {e}");
                    // Retry cleanup on next launch (enable_kiseki is idempotent).
                    migration_complete = false;
                }
                if had_inherit_marker {
                    let _ = std::fs::remove_file(&inherit_marker);
                }
            }
            Err(e) => {
                eprintln!("[kiseki] autostart takeover enable failed: {e}");
                migration_complete = false;
            }
        }
    }

    if migration_complete
        && let Err(e) = etlp_core::write_regular_file(&marker, b"1")
    {
        eprintln!("[kiseki] autostart migration marker write failed: {e}");
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn has_legacy_kiseki_autostart() -> LegacyAutostart {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegOpenKeyExW,
        RegQueryValueExW,
    };
    use windows::core::w;

    // Probe one registry value under HKCU, returning its raw bytes.
    let query_value = |subkey: windows::core::PCWSTR| -> Option<Vec<u8>> {
        let mut hkey = HKEY::default();
        // SAFETY: opening an HKCU key read-only with static wide literals.
        let opened = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                subkey,
                Some(0),
                KEY_READ,
                &mut hkey,
            )
        };
        if opened.is_err() {
            return None;
        }
        let mut byte_len: u32 = 0;
        // SAFETY: probing the legacy "Genshin" value size on a valid hkey.
        let status = unsafe {
            RegQueryValueExW(
                hkey,
                w!("Genshin"),
                None,
                None,
                None,
                Some(&mut byte_len),
            )
        };
        let mut buf = vec![0u8; byte_len as usize];
        let status = if status.is_ok() && byte_len > 0 {
            // SAFETY: reading the value into a buffer of the probed size.
            unsafe {
                RegQueryValueExW(
                    hkey,
                    w!("Genshin"),
                    None,
                    None,
                    Some(buf.as_mut_ptr()),
                    Some(&mut byte_len),
                )
            }
        } else {
            status
        };
        // SAFETY: closing the handle opened above.
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        if status.is_ok() {
            buf.truncate(byte_len as usize);
            Some(buf)
        } else {
            None
        }
    };

    if query_value(w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"))
        .is_none()
    {
        return LegacyAutostart::Absent;
    }
    // Task Manager disabling leaves the Run value in place and records the
    // choice under StartupApproved; respect it instead of re-enabling.
    let approved = query_value(w!(
        "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run"
    ));
    if startup_approved_disabled(
        approved.as_deref().and_then(|b| b.first().copied()),
    ) {
        LegacyAutostart::Disabled
    } else {
        LegacyAutostart::Enabled
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn remove_legacy_kiseki_autostart() -> Result<(), String> {
    use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, RegCloseKey, RegDeleteValueW,
        RegOpenKeyExW,
    };
    use windows::core::w;

    // Delete the legacy "Genshin" value under one HKCU subkey; a missing
    // key or value is already the desired end state.
    let delete_value = |subkey: windows::core::PCWSTR| -> Result<(), String> {
        let mut hkey = HKEY::default();
        // SAFETY: opening an HKCU key to delete the legacy "Genshin" value.
        let opened = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                subkey,
                Some(0),
                KEY_SET_VALUE,
                &mut hkey,
            )
        };
        if opened.is_err() {
            return if opened == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                Err(format!("open HKCU subkey: {opened:?}"))
            };
        }
        // SAFETY: deleting the legacy "Genshin" value on a valid hkey.
        let status = unsafe { RegDeleteValueW(hkey, w!("Genshin")) };
        // SAFETY: closing the handle opened above.
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        if status.is_ok() || status == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(format!("delete HKCU Genshin value: {status:?}"))
        }
    };

    delete_value(w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"))?;
    // Also drop the Task Manager StartupApproved record so it does not
    // linger as an orphan pointing at a removed entry.
    delete_value(w!(
        "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run"
    ))
}

#[cfg(target_os = "macos")]
fn legacy_macos_launch_agents() -> Vec<std::path::PathBuf> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let dir = home.join("Library").join("LaunchAgents");
    ["Genshin.plist", "com.pilipili.etlp.plist", "etlp.plist"]
        .into_iter()
        .map(|name| dir.join(name))
        .filter(|p| p.exists())
        .collect()
}

#[cfg(target_os = "macos")]
fn has_legacy_kiseki_autostart() -> LegacyAutostart {
    if legacy_macos_launch_agents().is_empty() {
        LegacyAutostart::Absent
    } else {
        LegacyAutostart::Enabled
    }
}

#[cfg(target_os = "macos")]
fn remove_legacy_kiseki_autostart() -> Result<(), String> {
    let mut first_err: Option<String> = None;
    for plist in legacy_macos_launch_agents() {
        let _ = std::process::Command::new("launchctl")
            .arg("unload")
            .arg(&plist)
            .status();
        if let Err(e) = std::fs::remove_file(&plist)
            && first_err.is_none()
        {
            first_err = Some(format!("remove {}: {e}", plist.display()));
        }
    }
    let _ = remove_legacy_login_item();
    match first_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

#[cfg(target_os = "linux")]
fn legacy_linux_autostart_files() -> Vec<std::path::PathBuf> {
    // `auto-launch` 0.5 hardcodes `~/.config/autostart` and ignores
    // `XDG_CONFIG_HOME`, so scan both `~/.config/autostart` and
    // `$XDG_CONFIG_HOME/autostart` (deduplicated).
    let mut dirs_to_check = Vec::new();
    if let Some(home) = dirs::home_dir() {
        dirs_to_check.push(home.join(".config").join("autostart"));
    }
    if let Some(cfg_base) = dirs::config_dir() {
        let xdg_dir = cfg_base.join("autostart");
        if !dirs_to_check.contains(&xdg_dir) {
            dirs_to_check.push(xdg_dir);
        }
    }
    let mut found = Vec::new();
    for dir in dirs_to_check {
        for name in [
            "Genshin.desktop",
            "etlp.desktop",
            "com.pilipili.etlp.desktop",
        ] {
            let candidate = dir.join(name);
            if candidate.exists() && !found.contains(&candidate) {
                found.push(candidate);
            }
        }
    }
    found
}

#[cfg(target_os = "linux")]
fn has_legacy_kiseki_autostart() -> LegacyAutostart {
    let files = legacy_linux_autostart_files();
    if files.is_empty() {
        return LegacyAutostart::Absent;
    }
    // Any still-enabled entry counts as enabled; only when every legacy
    // entry is user-disabled do we treat the registration as disabled.
    let any_enabled = files.iter().any(|f| {
        etlp_core::read_regular_file_to_string(f)
            .map(|content| !desktop_autostart_disabled(&content))
            .unwrap_or(true)
    });
    if any_enabled {
        LegacyAutostart::Enabled
    } else {
        LegacyAutostart::Disabled
    }
}

#[cfg(target_os = "linux")]
fn remove_legacy_kiseki_autostart() -> Result<(), String> {
    let mut first_err: Option<String> = None;
    for desktop in legacy_linux_autostart_files() {
        if let Err(e) = std::fs::remove_file(&desktop)
            && first_err.is_none()
        {
            first_err = Some(format!("remove {}: {e}", desktop.display()));
        }
    }
    match first_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "linux"
)))]
fn has_legacy_kiseki_autostart() -> LegacyAutostart {
    LegacyAutostart::Absent
}

#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "linux"
)))]
fn remove_legacy_kiseki_autostart() -> Result<(), String> {
    Ok(())
}

/// Show or hide the macOS dock icon by switching the activation policy.
///
/// `Regular` shows the dock icon; `Accessory` hides it so the app keeps running
/// in the menu-bar tray with no dock presence. No-op on non-macOS platforms.
#[cfg(target_os = "macos")]
fn set_dock_visible(app: &tauri::AppHandle, visible: bool) {
    let policy = if visible {
        tauri::ActivationPolicy::Regular
    } else {
        tauri::ActivationPolicy::Accessory
    };
    let _ = app.set_activation_policy(policy);
}

#[cfg(not(target_os = "macos"))]
fn set_dock_visible(_app: &tauri::AppHandle, _visible: bool) {}

/// Lightweight mode: after the main window stays hidden for this long,
/// destroy the webview window (freeing WebView2 memory) and the tray
/// icon. The backend server keeps running; running Kiseki.exe again
/// (single-instance) recreates both window and tray.
const LIGHTWEIGHT_AFTER: std::time::Duration =
    std::time::Duration::from_secs(180);

fn schedule_lightweight(app: &tauri::AppHandle) {
    let generation = app.state::<GuiState>().bump_window_hide_epoch();
    spawn_lightweight_timer(app, generation, LIGHTWEIGHT_AFTER);
}

/// Destroy the hidden window and tray once `delay` elapses, unless the
/// window was reopened meanwhile (generation changed) or an in-app update
/// is running — destroying the WebView mid-update would orphan the update
/// UI, so destruction defers until the update finishes.
fn spawn_lightweight_timer(
    app: &tauri::AppHandle,
    generation: u64,
    delay: std::time::Duration,
) {
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(delay);
        loop {
            if app.state::<GuiState>().current_window_hide_epoch() != generation
            {
                return; // reopened meanwhile
            }
            if app.state::<GuiState>().is_update_in_progress() {
                std::thread::sleep(UPDATE_DEFER_POLL);
                continue;
            }
            break;
        }
        let app2 = app.clone();
        if let Err(e) = app.run_on_main_thread(move || {
            // Serialize the final checks with `show_main_window` on the
            // main thread so a freshly reopened window is never destroyed.
            if app2.state::<GuiState>().current_window_hide_epoch()
                != generation
            {
                return;
            }
            if app2.state::<GuiState>().is_update_in_progress() {
                // An update started after the timer thread's last check;
                // retry shortly instead of dropping the destroy entirely.
                spawn_lightweight_timer(&app2, generation, UPDATE_DEFER_POLL);
                return;
            }
            match app2.get_webview_window(MAIN_WINDOW_LABEL) {
                None => {
                    drop(app2.remove_tray_by_id(TRAY_ICON_ID));
                }
                Some(w) => match w.is_visible() {
                    Ok(false) => {
                        let _ = w.destroy();
                        drop(app2.remove_tray_by_id(TRAY_ICON_ID));
                        // WebView memory is released; ask Windows to
                        // trim the now-idle working set as well.
                        trim_idle_working_set();
                    }
                    Ok(true) => {}
                    Err(_) => {
                        // Visibility unknown; retry rather than either
                        // destroying a possibly visible window or giving
                        // up on lightweight mode entirely.
                        spawn_lightweight_timer(
                            &app2,
                            generation,
                            UPDATE_DEFER_POLL,
                        );
                    }
                },
            }
        }) {
            eprintln!("[kiseki] schedule lightweight destroy failed: {e}");
        }
    });
}

/// Notify the frontend whether the native window is actually visible.
/// `document.hidden` alone is unreliable in Tauri/WebView2 (it may never
/// flip on hide/show), so polling pauses key off this event as well.
fn emit_window_visibility(app: &tauri::AppHandle, visible: bool) {
    use tauri::Emitter as _;
    let _ = app.emit("main-window-visibility", visible);
}

static WINDOW_MINIMIZED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn cancel_lightweight(app: &tauri::AppHandle) {
    let _ = app.state::<GuiState>().bump_window_hide_epoch();
}

/// Create the main window on demand — at first show, or after lightweight
/// destroy — with the geometry and frame previously declared statically in
/// tauri.conf.json. No static window means silent startup spawns zero
/// WebView processes until the user explicitly opens the UI.
fn create_main_window(app: &tauri::AppHandle) -> Option<tauri::WebviewWindow> {
    if let Some(existing) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        return Some(existing);
    }

    app.state::<GuiState>().mark_main_window_not_ready();

    let builder = tauri::WebviewWindowBuilder::new(
        app,
        MAIN_WINDOW_LABEL,
        tauri::WebviewUrl::App("index.html".into()),
    )
    .title(WINDOW_TITLE)
    .inner_size(DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT)
    .min_inner_size(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT)
    .center()
    .visible(false)
    .transparent(false);
    #[cfg(target_os = "windows")]
    let builder = builder.additional_browser_args(
        webview_memory::WINDOWS_ADDITIONAL_BROWSER_ARGS,
    );
    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true);
    match builder.build() {
        Ok(window) => {
            prepare_main_window(app, &window);
            Some(window)
        }
        Err(e) => {
            eprintln!("[kiseki] create main window: {e}");
            // A concurrent create may have won the race for the label.
            app.get_webview_window(MAIN_WINDOW_LABEL)
        }
    }
}

fn prepare_main_window(app: &tauri::AppHandle, window: &tauri::WebviewWindow) {
    let generation = webview_memory::on_window_created(window);
    // Bind destruction to this window instance: the handler
    // captures its generation, so a late `Destroyed` from a
    // lightweight-destroyed window cannot clear the successor
    // window's memory-target bookkeeping or ready flag (the
    // global handler below deliberately does not handle
    // `Destroyed` for the same reason).
    let app_handle = app.clone();
    window.on_window_event(move |event| {
        if matches!(event, WindowEvent::Destroyed)
            && webview_memory::on_window_destroyed(generation)
        {
            app_handle.state::<GuiState>().mark_main_window_not_ready();
            // The WebView is gone, but the Trakt device-auth poll
            // (if any) intentionally keeps running in the
            // background until it completes, expires, or is
            // explicitly cancelled.
        }
    });
    restore_window_state(app, window);
    apply_window_frame(window);
    #[cfg(target_os = "windows")]
    if let Ok((icon_buf, icon_w, icon_h)) =
        decode_png_icon(include_bytes!("../icons/icon-windows-rounded.png"))
    {
        let icon = tauri::image::Image::new_owned(icon_buf, icon_w, icon_h);
        let _ = window.set_icon(icon);
    }

    // Default to the opaque classic dark shell on startup; the frontend syncs
    // the user's saved `uiStyle` via `set_window_visual_style` once mounted.
    apply_window_material(window, "classic", None);
}

/// Build the tray icon with its menu and handlers. Used at startup and
/// when single-instance relaunch revives the UI after lightweight mode
/// destroyed the tray.
fn create_tray(app: &tauri::AppHandle) -> tauri::Result<()> {
    let labels = TrayLabels::detect();
    let menu = build_tray_menu(app, &labels)?;
    let (tray_icon_bytes, tray_is_template) = tray_icon_asset();
    let mut tray_builder = TrayIconBuilder::with_id(TRAY_ICON_ID);
    match decode_tray_icon(tray_icon_bytes) {
        Ok((tray_buf, tray_w, tray_h)) => {
            let tray_img =
                tauri::image::Image::new_owned(tray_buf, tray_w, tray_h);
            tray_builder = tray_builder
                .icon(tray_img)
                .icon_as_template(tray_is_template);
        }
        Err(e) => eprintln!("[kiseki] tray icon decode failed: {e}"),
    }
    let _tray = tray_builder
        .tooltip(labels.tooltip)
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "show" => {
                show_main_window(app);
            }
            "reload" => {
                let app_c = app.clone();
                tauri::async_runtime::spawn(async move {
                    let state = app_c.state::<GuiState>();
                    let _ =
                        commands::restart_server(app_c.clone(), state).await;
                });
            }
            "about" => show_about_modal(app),
            "quit" => request_app_exit(app),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            use tauri::tray::{MouseButton, MouseButtonState, TrayIconEvent};
            // Left-click: bring the window to front. Do NOT rebuild the
            // menu here — rebuilding while the menu animation is in
            // progress causes visible flicker on macOS.
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(())
}

/// Reveal the main window, creating it (and the tray, after lightweight
/// destroy) on demand. Returns whether a window exists to show.
fn show_main_window(app: &tauri::AppHandle) -> bool {
    cancel_lightweight(app);
    set_dock_visible(app, true);
    if app.tray_by_id(TRAY_ICON_ID).is_none()
        && let Err(e) = create_tray(app)
    {
        eprintln!("[kiseki] recreate tray: {e}");
    }
    let window = app
        .get_webview_window(MAIN_WINDOW_LABEL)
        .or_else(|| create_main_window(app));
    if let Some(w) = window {
        WINDOW_MINIMIZED.store(false, std::sync::atomic::Ordering::SeqCst);
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        emit_window_visibility(app, true);
        webview_memory::on_window_shown(app);
        true
    } else {
        // Creation failed and the pending lightweight timer was cancelled
        // above; reschedule so the tray does not linger forever with no
        // window behind it.
        schedule_lightweight(app);
        false
    }
}

#[cfg(target_os = "windows")]
fn trim_idle_working_set() {
    use windows::Win32::System::Threading::{
        GetCurrentProcess, SetProcessWorkingSetSize,
    };

    // SAFETY: `GetCurrentProcess()` returns the pseudo-handle for the current
    // process, and passing `usize::MAX` (`(SIZE_T)-1`) for both limits is the
    // documented Win32 hint asking the memory manager to trim idle pages from
    // the working set without altering hard quotas.
    let res = unsafe {
        SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX)
    };
    if let Err(e) = res {
        tracing::debug!(error = %e, "idle working set trim skipped");
    }
}

#[cfg(not(target_os = "windows"))]
fn trim_idle_working_set() {}

fn show_about_modal(app: &tauri::AppHandle) {
    use tauri::Emitter as _;

    // Always set the one-shot flag first: if the window does not exist yet,
    // or exists but the frontend has not mounted its listener, the emit
    // below would be lost and the flag is consumed on mount instead. When
    // the listener is live it consumes (clears) the flag itself, so a later
    // window recreate does not reopen About spuriously.
    let existed = app.get_webview_window(MAIN_WINDOW_LABEL).is_some();
    app.state::<GuiState>().set_pending_about();
    if !show_main_window(app) {
        // No window could be created; drop the flag rather than surprising
        // the user with About on some later, unrelated open.
        app.state::<GuiState>().take_pending_about_flag();
        return;
    }
    if existed {
        let _ = app.emit("show-about", ());
    }
}

#[cfg(target_os = "windows")]
fn show_overview_page(app: &tauri::AppHandle) {
    use tauri::Emitter as _;

    let window_exists = app.get_webview_window(MAIN_WINDOW_LABEL).is_some();
    let emit_live = app
        .state::<GuiState>()
        .request_overview_navigation(window_exists);
    if !show_main_window(app) {
        // No window could be created; drop any queued PENDING rather
        // than surprising the user with Overview on a later, unrelated
        // tray open (mirrors show_about_modal).
        app.state::<GuiState>().clear_pending_overview_navigation();
        return;
    }
    if emit_live {
        let _ = app.emit("navigate-overview", ());
    }
}

fn window_state_path(_app: &tauri::AppHandle) -> Option<std::path::PathBuf> {
    // Local deviation: state files live in the portable data dir
    // (`data/` next to the exe) instead of the Tauri app-config dir
    // under %APPDATA%, so they travel with the portable package and
    // survive identifier renames. Pre-existing %APPDATA% copies are
    // intentionally ignored (no migration).
    etlp_server::platform::data_dir().map(|dir| dir.join(WINDOW_STATE_FILE))
}

fn read_window_state(app: &tauri::AppHandle) -> Option<WindowState> {
    let path = window_state_path(app)?;
    let body = etlp_core::read_regular_file_to_string(&path).ok()?;
    serde_json::from_str(&body)
        .map_err(|e| eprintln!("[kiseki] read window state: {e}"))
        .ok()
}

fn write_window_state(app: &tauri::AppHandle, state: &WindowState) {
    let Some(path) = window_state_path(app) else {
        return;
    };
    if let Some(parent) = path.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        eprintln!("[kiseki] create window state dir: {e}");
        return;
    }
    let Ok(body) = serde_json::to_string_pretty(state) else {
        return;
    };
    if let Err(e) = etlp_core::write_regular_file(&path, body.as_bytes()) {
        eprintln!("[kiseki] write window state: {e}");
    }
}

fn server_state_path(_app: &tauri::AppHandle) -> Option<std::path::PathBuf> {
    // See `window_state_path`: portable data dir, no %APPDATA% copy.
    etlp_server::platform::data_dir().map(|dir| dir.join(SERVER_STATE_FILE))
}

pub(crate) fn read_server_state(app: &tauri::AppHandle) -> bool {
    let Some(path) = server_state_path(app) else {
        return true;
    };
    let Ok(body) = etlp_core::read_regular_file_to_string(&path) else {
        return true;
    };
    serde_json::from_str::<ServerState>(&body)
        .map(|s| s.running)
        .unwrap_or(true)
}

pub(crate) fn write_server_state(app: &tauri::AppHandle, running: bool) {
    let Some(path) = server_state_path(app) else {
        return;
    };
    if let Some(parent) = path.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        eprintln!("[kiseki] create server state dir: {e}");
        return;
    }
    let state = ServerState { running };
    if let Ok(body) = serde_json::to_string_pretty(&state)
        && let Err(e) = etlp_core::write_regular_file(&path, body.as_bytes())
    {
        eprintln!("[kiseki] write server state: {e}");
    }
}

/// Default normal bounds: 1400x900 logical, centered in the given work
/// area and clamped to fit smaller displays. On a 1920x1080 screen at
/// 100% scaling with a 40px taskbar (1920x1040 work area) this is
/// exactly 1400x900 at (260, 70).
fn centered_default_bounds(
    monitor_x: i32,
    monitor_y: i32,
    monitor_width: u32,
    monitor_height: u32,
    scale_factor: f64,
) -> WindowState {
    let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };
    let width = ((DEFAULT_WINDOW_WIDTH * scale).round() as u32)
        .clamp(1, monitor_width.max(1));
    let height = ((DEFAULT_WINDOW_HEIGHT * scale).round() as u32)
        .clamp(1, monitor_height.max(1));
    WindowState {
        width,
        height,
        x: Some(
            monitor_x.saturating_add_unsigned(
                monitor_width.saturating_sub(width) / 2,
            ),
        ),
        y: Some(monitor_y.saturating_add_unsigned(
            monitor_height.saturating_sub(height) / 2,
        )),
        maximized: Some(false),
    }
}

/// Physical-pixel minimum size for a display scale factor. The
/// `MIN_WINDOW_*` constants are logical pixels (as passed to
/// `min_inner_size`); persisted bounds are physical, so comparisons must
/// scale first. Rounded down: the OS may enforce a physical minimum one
/// pixel below the exact product at fractional scale factors, and
/// persist must not reject that legitimate smallest window; on
/// restore the OS clamps back up to the logical minimum anyway.
/// Invalid scale factors fall back to 100%. A tiny but valid positive
/// scale must still yield at least 1px per dimension, or a 0x0 window
/// would pass the persist gate.
fn physical_min_size(scale_factor: f64) -> (u32, u32) {
    let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };
    (
        ((MIN_WINDOW_WIDTH * scale).floor() as u32).max(1),
        ((MIN_WINDOW_HEIGHT * scale).floor() as u32).max(1),
    )
}

/// Migrate a legacy state file (no `maximized` field). The old code saved
/// the live bounds even while maximized, so a legacy size covering the
/// whole work area almost certainly means "was maximized", not a normal
/// window that large. Migrate to maximized with centered default normal
/// bounds. A legacy window merely close to full-screen is left alone.
/// Recorded residuals: the 16px tolerance assumes the frameless Windows
/// shape (inner size ~= work area while maximized); a framed platform
/// whose maximized inner height is a title bar short of the work area
/// can miss migration. Conversely a legacy normal window covering the
/// work area in both dimensions is migrated and its normal bounds reset
/// to defaults — accepted, consequence is bounded.
fn migrate_legacy_maximized(
    state: &WindowState,
    work_x: i32,
    work_y: i32,
    work_width: u32,
    work_height: u32,
    scale_factor: f64,
) -> Option<WindowState> {
    if state.maximized.is_some()
        || state.width < work_width.saturating_sub(16)
        || state.height < work_height.saturating_sub(16)
    {
        return None;
    }
    let mut migrated = centered_default_bounds(
        work_x,
        work_y,
        work_width,
        work_height,
        scale_factor,
    );
    migrated.maximized = Some(true);
    Some(migrated)
}

fn default_bounds_from_monitor(
    monitor: Option<&tauri::Monitor>,
) -> WindowState {
    if let Some(monitor) = monitor {
        // Center in the work area, not the full resolution, so the
        // default window never sits under the taskbar/Dock.
        let work = monitor.work_area();
        return centered_default_bounds(
            work.position.x,
            work.position.y,
            work.size.width,
            work.size.height,
            monitor.scale_factor(),
        );
    }
    WindowState {
        width: DEFAULT_WINDOW_WIDTH as u32,
        height: DEFAULT_WINDOW_HEIGHT as u32,
        x: None,
        y: None,
        maximized: Some(false),
    }
}

fn primary_default_bounds(window: &tauri::WebviewWindow) -> WindowState {
    default_bounds_from_monitor(
        window.primary_monitor().ok().flatten().as_ref(),
    )
}

fn restore_window_state(app: &tauri::AppHandle, window: &tauri::WebviewWindow) {
    let saved_state = read_window_state(app);
    let mut state =
        saved_state.unwrap_or_else(|| primary_default_bounds(window));

    // Target the monitor holding the saved top-left corner, else the
    // primary monitor. Recorded residuals: a window deliberately spanning
    // two monitors is clamped back into one, and top-left matching can
    // pick the neighbouring monitor for an edge-snapped window (invisible
    // border offsets); both are acceptable on a single display.
    let monitors = window.available_monitors().unwrap_or_default();
    let saved_position = state.x.zip(state.y);
    let containing = saved_position.and_then(|(x, y)| {
        monitors.iter().find(|monitor| {
            let position = monitor.position();
            let size = monitor.size();
            x >= position.x
                && x < position.x.saturating_add_unsigned(size.width)
                && y >= position.y
                && y < position.y.saturating_add_unsigned(size.height)
        })
    });
    // A saved position on no current monitor (display unplugged, stale
    // coordinates) is invalid: fall back to centered on the primary
    // monitor instead of clamping to a screen edge.
    let position_valid = containing.is_some();
    let target = containing.or_else(|| {
        window
            .primary_monitor()
            .ok()
            .flatten()
            .and_then(|primary| {
                monitors.iter().find(|m| {
                    m.position() == primary.position()
                        && m.size() == primary.size()
                })
            })
            .or_else(|| monitors.first())
    });

    // One-time migration of legacy state (see migrate_legacy_maximized);
    // written back so later persists read the migrated form.
    if let Some(monitor) = target {
        let work = monitor.work_area();
        if let Some(migrated) = migrate_legacy_maximized(
            &state,
            work.position.x,
            work.position.y,
            work.size.width,
            work.size.height,
            monitor.scale_factor(),
        ) {
            state = migrated;
            write_window_state(app, &state);
        }
    }

    // Seed the debounced saver (upstream) with what is actually on
    // disk — the migrated state when migration just wrote it back —
    // so its dedupe never suppresses the first real change. With no
    // readable state file only the path is set: seeding the centered
    // defaults as "last written" could dedupe away the first genuine
    // write of identical geometry.
    if let (Some(path), Some(saver)) =
        (window_state_path(app), app.try_state::<WindowStateSaver>())
    {
        if saved_state.is_some() {
            saver.seed(path, state);
        } else {
            saver.set_path(path);
        }
    }

    let (width, height, x, y) = match target {
        Some(monitor) => {
            // Clamp into the work area so the window never hides under
            // the taskbar/Dock; minimums are physical pixels for this
            // monitor's scale factor.
            let work = monitor.work_area();
            let (min_width, min_height) =
                physical_min_size(monitor.scale_factor());
            let width = state
                .width
                .max(min_width)
                .min(work.size.width.max(min_width));
            let height = state
                .height
                .max(min_height)
                .min(work.size.height.max(min_height));
            // No valid saved position (first run, invalid stale
            // position, or maximized before any normal bounds existed):
            // center the normal bounds in the work area.
            let centered_x = work.position.x.saturating_add_unsigned(
                work.size.width.saturating_sub(width) / 2,
            );
            let centered_y = work.position.y.saturating_add_unsigned(
                work.size.height.saturating_sub(height) / 2,
            );
            let (x, y) = if position_valid {
                (state.x.unwrap_or(centered_x), state.y.unwrap_or(centered_y))
            } else {
                (centered_x, centered_y)
            };
            let max_x = work
                .position
                .x
                .saturating_add_unsigned(work.size.width.saturating_sub(width));
            let max_y = work.position.y.saturating_add_unsigned(
                work.size.height.saturating_sub(height),
            );
            (
                width,
                height,
                x.clamp(work.position.x, max_x.max(work.position.x)),
                y.clamp(work.position.y, max_y.max(work.position.y)),
            )
        }
        // Recorded residual: with no monitors reported (not a desktop
        // Windows shape) the saved bounds are applied unvalidated and
        // legacy migration above is skipped, so a later persist can
        // fossilize full-screen bounds as Some(false).
        None => {
            let (min_width, min_height) =
                physical_min_size(window.scale_factor().unwrap_or(1.0));
            (
                state.width.max(min_width),
                state.height.max(min_height),
                state.x.unwrap_or(0),
                state.y.unwrap_or(0),
            )
        }
    };
    let _ = window.set_size(PhysicalSize::new(width, height));
    let _ = window.set_position(PhysicalPosition::new(x, y));

    if state.maximized == Some(true) {
        // Recorded residual: maximizing a still-hidden window can flash
        // one blank frame on some platforms; the caller shows the
        // window right after restore, so this is barely observable.
        let _ = window.maximize();
    }
}

/// Merge a live window observation into the persisted state. While
/// maximized, the live size/position describe the full screen, so only
/// the flag flips and the last normal bounds survive; otherwise the live
/// bounds become the new normal bounds. Returns `None` when there is
/// nothing worth persisting (e.g. a minimized window's degenerate size).
fn merged_window_state(
    existing: Option<WindowState>,
    // Lazy: only consulted when maximized with no usable existing
    // state, so high-frequency move/resize events never query the
    // platform for it.
    default_bounds: impl FnOnce() -> WindowState,
    width: u32,
    height: u32,
    x: Option<i32>,
    y: Option<i32>,
    maximized: bool,
    // Physical-pixel minimums for the window's current scale factor.
    min_width: u32,
    min_height: u32,
) -> Option<WindowState> {
    if maximized {
        // A legacy state that restore did not migrate (maximized ==
        // None) may still hold live full-screen bounds saved by the
        // old code while maximized; there is no way here to tell
        // those from legitimate large normal bounds. Keeping them
        // would fossilize the abnormal geometry as the normal bounds
        // under Some(true), so fall back to centered defaults. The
        // bounded cost: a legacy normal window maximized before any
        // unmaximized persist unmaximizes to the defaults once.
        let mut state = match existing {
            Some(state) if state.maximized.is_some() => state,
            _ => default_bounds(),
        };
        state.maximized = Some(true);
        return Some(state);
    }
    // Unmaximized, the live bounds are authoritative and recorded
    // as-is, legacy or not: they are the window the user is actually
    // looking at, so persisting them cannot fossilize geometry the
    // user never saw as a normal window.
    if width < min_width || height < min_height {
        return None;
    }
    Some(WindowState {
        width,
        height,
        x,
        y,
        maximized: Some(false),
    })
}

/// Capture the window's current geometry for persistence, if it is
/// worth persisting. The window is created hidden and
/// `restore_window_state` resizes/moves it before first show; those
/// Resized/Moved events must not overwrite the saved state with
/// builder defaults, so only user-visible geometry counts.
/// Minimized windows report degenerate geometry (e.g. position
/// -32000 on Windows) and are likewise skipped. While maximized,
/// the live bounds are the full screen: only the flag flips and
/// the last normal bounds (from the saver, else disk, else centered
/// defaults) survive — see `merged_window_state`.
fn capture_valid_window_state(window: &tauri::Window) -> Option<WindowState> {
    if !window.is_visible().unwrap_or(false)
        || window.is_minimized().unwrap_or(false)
    {
        return None;
    }
    let size = window.inner_size().ok()?;
    let maximized = window.is_maximized().unwrap_or(false);
    let position = window.outer_position().ok();
    let (min_width, min_height) =
        physical_min_size(window.scale_factor().unwrap_or(1.0));
    if maximized {
        let app = window.app_handle();
        let existing = app
            .try_state::<WindowStateSaver>()
            .and_then(|saver| saver.current())
            .or_else(|| read_window_state(app));
        return merged_window_state(
            existing,
            || {
                default_bounds_from_monitor(
                    window.primary_monitor().ok().flatten().as_ref(),
                )
            },
            size.width,
            size.height,
            position.map(|p| p.x),
            position.map(|p| p.y),
            true,
            min_width,
            min_height,
        );
    }
    filter_valid_window_state(
        false,
        false,
        size.width,
        size.height,
        position.map(|p| (p.x, p.y)),
        min_width,
        min_height,
    )
}

fn schedule_window_state_save(window: &tauri::Window) {
    let app = window.app_handle();
    let Some(state) = capture_valid_window_state(window) else {
        return;
    };
    let Some(saver) = app.try_state::<WindowStateSaver>() else {
        return;
    };
    let path = window_state_path(app);
    let Some(epoch) = saver.record(path, state) else {
        return;
    };
    let app_handle = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(
            WINDOW_STATE_DEBOUNCE_MS,
        ))
        .await;
        let flush_app = app_handle.clone();
        let outcome = tauri::async_runtime::spawn_blocking(move || {
            flush_app
                .try_state::<WindowStateSaver>()
                .map(|saver| saver.flush_if_epoch(epoch))
        })
        .await
        .ok()
        .flatten();
        if outcome == Some(FlushOutcome::Failed) {
            // One delayed retry for a transient failure (locked
            // file, briefly unavailable data dir) even if the
            // geometry never changes again. Bounded to a single
            // retry: a persistent failure re-arms `write_failed`,
            // so the next identical-geometry record or the exit
            // flush retries instead of a hot loop here. The epoch
            // is unchanged by a failed flush, and a newer record
            // supersedes this retry via its own epoch.
            tokio::time::sleep(WINDOW_STATE_RETRY_DELAY).await;
            drop(tauri::async_runtime::spawn_blocking(move || {
                if let Some(saver) = app_handle.try_state::<WindowStateSaver>()
                {
                    saver.flush_if_epoch(epoch);
                }
            }));
        }
    });
}

fn flush_window_state_now(window: &tauri::Window) {
    let app = window.app_handle();
    let Some(saver) = app.try_state::<WindowStateSaver>() else {
        return;
    };
    if let Some(state) = capture_valid_window_state(window) {
        let _ = saver.record(window_state_path(app), state);
    }
    saver.flush_now();
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn window_material_color(style: &str, light: bool) -> tauri::window::Color {
    if light {
        match style {
            "kiseki" => tauri::window::Color(247, 246, 241, 255),
            "classic" => tauri::window::Color(248, 248, 248, 255),
            "charcoal" => tauri::window::Color(244, 244, 243, 255),
            "slate" => tauri::window::Color(243, 245, 248, 255),
            "vesper" => tauri::window::Color(248, 246, 242, 255),
            "github-dark" => tauri::window::Color(255, 255, 255, 255),
            "vscode" => tauri::window::Color(248, 248, 248, 255),
            "one-dark" => tauri::window::Color(248, 249, 251, 255),
            "tokyo-night" => tauri::window::Color(243, 244, 248, 255),
            "catppuccin" => tauri::window::Color(239, 241, 245, 255),
            "dracula" => tauri::window::Color(248, 247, 251, 255),
            "everforest" => tauri::window::Color(247, 244, 232, 255),
            "nord" => tauri::window::Color(236, 239, 244, 255),
            _ => tauri::window::Color(248, 248, 248, 255),
        }
    } else {
        match style {
            "kiseki" => tauri::window::Color(16, 16, 15, 255),
            "charcoal" => tauri::window::Color(24, 24, 27, 255),
            "slate" => tauri::window::Color(25, 29, 38, 255),
            "vesper" => tauri::window::Color(16, 16, 16, 255),
            "github-dark" => tauri::window::Color(13, 17, 23, 255),
            "vscode" => tauri::window::Color(30, 30, 30, 255),
            "one-dark" => tauri::window::Color(40, 44, 52, 255),
            "tokyo-night" => tauri::window::Color(26, 27, 38, 255),
            "catppuccin" => tauri::window::Color(30, 30, 46, 255),
            "dracula" => tauri::window::Color(40, 42, 54, 255),
            "everforest" => tauri::window::Color(45, 53, 59, 255),
            "nord" => tauri::window::Color(46, 52, 64, 255),
            _ => tauri::window::Color(13, 13, 15, 255),
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn apply_window_material(
    window: &tauri::WebviewWindow,
    style: &str,
    mode: Option<&str>,
) {
    // Keep the native window opaque (alpha = 255) on all styles so WebView2
    // stays on its opaque compositing fast path; sync the base color to match
    // the active flat theme.
    let color = window_material_color(style, mode == Some("light"));
    if let Err(e) = window.set_background_color(Some(color)) {
        eprintln!("[kiseki] opaque background: {e}");
    }
}

#[cfg(target_os = "windows")]
fn apply_window_frame(window: &tauri::WebviewWindow) {
    if let Err(e) = window.set_decorations(false) {
        eprintln!("[kiseki] undecorated window: {e}");
    }
}

#[cfg(not(target_os = "windows"))]
fn apply_window_frame(_window: &tauri::WebviewWindow) {}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn apply_window_material(
    _window: &tauri::WebviewWindow,
    _style: &str,
    _mode: Option<&str>,
) {
}

#[tauri::command]
fn set_window_visual_style(
    app: tauri::AppHandle,
    style: String,
    mode: Option<String>,
) {
    if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        apply_window_material(&window, &style, mode.as_deref());
    }
}

// ── Windows UAC elevation ─────────────────────────────────────────────────────

/// Check whether `portable.bin` is present alongside the exe but the directory
/// is not writable, and if so relaunch the process via the UAC "runas" verb.
///
/// Returns `true` if an elevated copy was launched (caller should exit).
/// Returns `false` when elevation is not needed or the user cancelled UAC.
#[cfg(target_os = "windows")]
fn try_request_elevation() -> bool {
    use std::os::windows::ffi::OsStrExt as _;
    use windows::Win32::UI::Shell::{IsUserAnAdmin, ShellExecuteW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{PCWSTR, w};

    // Only intervene when portable mode was requested but is not active
    // (i.e. portable.bin marker exists but exe dir is not writable).
    if !etlp_server::platform::portable_requested() {
        return false;
    }
    if etlp_server::platform::is_portable() {
        return false; // already writable — nothing to do
    }
    // Already elevated but still can't write — a different problem; don't loop.
    // SAFETY: returns BOOL with no preconditions.
    if unsafe { IsUserAnAdmin() }.as_bool() {
        return false;
    }

    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let mut exe_wide: Vec<u16> = exe.as_os_str().encode_wide().collect();
    exe_wide.push(0);

    // Reconstruct the argument string (skip argv[0]).
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args_joined = args.join(" ");
    let args_wide: Vec<u16> = if args_joined.is_empty() {
        Vec::new()
    } else {
        let mut v: Vec<u16> = args_joined.encode_utf16().collect();
        v.push(0);
        v
    };

    // SAFETY: exe_wide and args_wide are valid null-terminated UTF-16 buffers
    // that outlive the call; all other parameters are constants or null.
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("runas"),
            PCWSTR(exe_wide.as_ptr()),
            if args_wide.is_empty() {
                PCWSTR::null()
            } else {
                PCWSTR(args_wide.as_ptr())
            },
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };

    // ShellExecuteW returns a value > 32 on success.
    result.0.addr() > 32
}

#[cfg(not(target_os = "windows"))]
fn try_request_elevation() -> bool {
    false
}

// ── Entry point ───────────────────────────────────────────────────────────────

pub fn run() {
    augment_path();

    // Windows Portable: if portable.bin is present but the exe directory is not
    // writable, request UAC elevation and relaunch. The elevated copy will have
    // write access; this process exits immediately after the UAC prompt.
    // If the user cancels UAC the app continues normally with the %APPDATA%
    // directory fallback (no data is lost — config never existed there yet).
    if try_request_elevation() {
        std::process::exit(0);
    }

    // SAFETY: single-threaded at this point.
    unsafe { std::env::set_var(etlp_server::platform::ENV_RUNTIME, "app") };

    // Announce portable mode via environment variable so child processes
    // (e.g. updater.exe) can inherit the layout information.
    if etlp_server::platform::is_portable() {
        // SAFETY: single-threaded at this point.
        unsafe { std::env::set_var(etlp_server::platform::ENV_PORTABLE, "1") };
    }

    // Losslessly migrate legacy non-portable `etlp` config and data directories
    // into `kiseki` BEFORE creating any directories, opening logs, or reading
    // config. No-op in Windows Portable mode.
    etlp_server::platform::migrate_legacy_etlp_dirs();

    // Initialise logging to a file in the data directory so the Logs tab can
    // tail it. Do this before any Tauri threads start.
    let data_dir = etlp_server::platform::data_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    if let Err(e) = std::fs::create_dir_all(&data_dir) {
        eprintln!(
            "[kiseki] create data dir failed: path={} error={e}",
            data_dir.display()
        );
    }
    // Relocate legacy flat-layout files (etlp.log, mpv.log, bangumi cache) into
    // the new log/ and cache/ sub-directories before opening any of them.
    etlp_server::platform::migrate_layout(&data_dir);
    let log_dir = etlp_server::platform::log_dir_in(&data_dir);
    if let Err(e) = std::fs::create_dir_all(&log_dir) {
        eprintln!(
            "[kiseki] create log dir failed: path={} error={e}",
            log_dir.display()
        );
    }
    let log_file = log_dir.join(commands::APP_LOG_FILE);

    // Read the config early so we can honour dev.log_level from the very first
    // log line and decide whether to start hidden. The outcome stays
    // three-state (`EarlyConfig`): only a genuinely missing config may
    // take fresh-install defaults such as silent autostart; a present
    // but unloadable config fails visible (the server re-reads and
    // reports the error on startup).
    let initial_config = EarlyConfig::load();
    let initial_log_level = initial_config
        .config()
        .map(|c| c.dev.log_level.clone())
        .unwrap_or_else(|| "info".to_owned());
    // Silent start: when enabled, launch straight to the tray without showing
    // the main window (pairs with OS autostart for a quiet login).
    // Manual launches (clicking the shortcut / exe) always display the main
    // window so the user is never left wondering where the UI is.
    let is_autostart = std::env::args().any(|a| a == "--autostart");
    let is_explicit_silent = std::env::args().any(|a| {
        a == "--silent"
            || a == "-silent"
            || a == "--minimized"
            || a == "--hidden"
    });
    let silent_start =
        resolve_silent_start(&initial_config, is_autostart, is_explicit_silent);
    // Saved launch-at-login preference; reconciled against the OS in `setup` so
    // the persisted value stays the source of truth even if the registration
    // drifted (e.g. the macOS backend that cannot read its own state back).
    let want_autostart = initial_config
        .config()
        .map(|c| c.gui.autostart)
        .unwrap_or(false);

    let rotation = initial_config
        .config()
        .map(|c| {
            etlp_logging::LogRotation::from_mb(
                c.dev.log_max_size_mb,
                c.dev.log_max_files,
            )
        })
        .unwrap_or_default();
    let initial_mix_log = initial_config
        .config()
        .map(|c| c.dev.mix_log)
        .unwrap_or(true);
    let masker = etlp_logging::Masker::new(initial_mix_log);
    if let Some(cfg) = initial_config.config() {
        masker.set_users(&[&cfg.bangumi.username, &cfg.trakt.user_name]);
    }
    let log_handle = etlp_logging::init(
        masker,
        &initial_log_level,
        Some(log_file.as_path()),
        rotation,
    )
    .ok();

    if let Some(d) = etlp_server::platform::config_dir() {
        eprintln!("[kiseki] config dir: {}", d.display());
    }
    eprintln!("[kiseki] data   dir: {}", data_dir.display());
    eprintln!("[kiseki] log    file: {}", log_file.display());

    let gui_state = {
        let s = GuiState::default();
        if let Ok(mut lf) = s.log_file.lock() {
            *lf = log_file;
        }
        if let Ok(mut h) = s.log_handle.lock() {
            *h = log_handle.map(std::sync::Arc::new);
        }
        // Recent-sync history was seeded from the JSONL store in
        // `GuiState::default`, before the window mounts.
        let restored = s.sync_history.lock().map(|b| b.len()).unwrap_or(0);
        eprintln!("[kiseki] restored {restored} recent sync record(s)");
        s
    };

    let result = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if !args.iter().any(|a| a == "--autostart") {
                show_main_window(app);
            }
        }))
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec!["--autostart"]),
        ))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .manage(gui_state)
        .manage(WindowStateSaver::default())
        .setup(move |app| {
            // Migrate the legacy AppleScript launch-at-login backend to
            // LaunchAgent (best-effort, runs once). LaunchAgent reports its own
            // state reliably, so afterwards the OS registration is the single
            // source of truth and there is no per-startup reconcile.
            let preserve_disabled = migrate_autostart(app.handle(), want_autostart);

            // One-time cross-brand autostart takeover from legacy `Genshin` /
            // `etlp` entries to `Kiseki` (covers Windows NSIS & Portable,
            // macOS LaunchAgent, and Linux autostart desktop entries).
            // Deferred only while Disabled evidence must be preserved (see
            // `migrate_autostart`); it retries on the next launch.
            if !preserve_disabled {
                migrate_kiseki_autostart(app.handle());
            }

            // Keep the portable autostart registry entry pointing at the
            // current exe location (no-op on non-Windows / non-portable).
            refresh_portable_autostart(app.handle());

            // ── Sync result notification & in-memory history consumer ─────────
            let (sync_tx, mut sync_rx) = tokio::sync::mpsc::unbounded_channel::<
                etlp_server::HostEvent,
            >();
            let sync_history_store = {
                let state = app.state::<GuiState>();
                let store = state.sync_history_store.clone();
                // Bind the channel to the store's clear epoch once,
                // here where both are created (Local deviation):
                // every batch is then stamped at emit time, so a
                // clear landing while it sits in the channel drops
                // it instead of resurrecting cleared history.
                // Cloning the epoch handle is safe even under a
                // poisoned store lock — it only clones the shared
                // counter; appends/clears still fail on the poison.
                let history_epoch = store
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .epoch_handle();
                if let Ok(mut slot) = state.sync_notify_sink.lock() {
                    *slot = Some(etlp_server::SyncNotifySink::new(
                        sync_tx,
                        history_epoch,
                    ));
                }
                store
            };
            let notify_app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                while let Some(event) = sync_rx.recv().await {
                    // Playback launch failures are generic toasts,
                    // not sync-mode gated and never persisted.
                    let (batch, epoch) = match event {
                        etlp_server::HostEvent::SyncBatch {
                            batch,
                            history_epoch,
                        } => (batch, history_epoch),
                        etlp_server::HostEvent::PlaybackLaunchFailed {
                            media_title,
                            outcome,
                        } => {
                            let (title, body) = outcome
                                .notification(&media_title, sys_is_chinese());
                            let app_handle = notify_app.clone();
                            drop(tauri::async_runtime::spawn_blocking(
                                move || {
                                    show_notification(
                                        &app_handle,
                                        &title,
                                        &body,
                                        ToastClick::MainWindow,
                                        false,
                                    );
                                },
                            ));
                            continue;
                        }
                        // New episode past the playlist tail:
                        // silent toast, held server-side until
                        // the player exited and writeback
                        // finished; not sync-mode gated, never
                        // persisted.
                        etlp_server::HostEvent::NewEpisodeAvailable {
                            series_name,
                            season_number,
                            episode_index,
                            play_target,
                        } => {
                            let (title, body) =
                                etlp_server::HostEvent::new_episode_notification(
                                    &series_name,
                                    season_number,
                                    episode_index,
                                    sys_is_chinese(),
                                );
                            let app_handle = notify_app.clone();
                            drop(tauri::async_runtime::spawn_blocking(
                                move || {
                                    show_notification(
                                        &app_handle,
                                        &title,
                                        &body,
                                        ToastClick::PlayNewEpisode(
                                            play_target,
                                        ),
                                        true,
                                    );
                                },
                            ));
                            continue;
                        }
                    };
                    // `epoch` was stamped at emit time (Local
                    // deviation): if the user cleared history while
                    // this batch sat in the channel, the append+push
                    // below drops it from both file and memory
                    // instead of resurrecting cleared records. The
                    // toast still fires — clearing history does not
                    // mute sync notifications.
                    let actionable = batch.retain_actionable();
                    if actionable.is_empty() {
                        continue;
                    }
                    // Persist + in-memory insert as one critical
                    // section under the store lock; a persist failure
                    // only logs — it must not block history display
                    // or the toast.
                    let gui_state = notify_app.state::<GuiState>();
                    match commands::append_and_push_recent_syncs(
                        &sync_history_store,
                        &gui_state.sync_history,
                        &actionable,
                        epoch,
                    ) {
                        Ok(true) => {}
                        Ok(false) => {
                            tracing::debug!(
                                "sync history batch dropped: cleared \
                                 while in flight"
                            );
                        }
                        Err(e) => {
                            tracing::warn!(
                                "sync history persist failed: {e}"
                            );
                        }
                    }
                    let mode = current_sync_notify_mode(&notify_app);
                    if let Some(formatted) =
                        etlp_server::sync_notify::format_notification(
                            &actionable,
                            mode,
                            sys_is_chinese(),
                        )
                    {
                        let app_handle = notify_app.clone();
                        drop(tauri::async_runtime::spawn_blocking(move || {
                            // Sync-result toast: structured rows +
                            // dedup, click opens Overview.
                            show_formatted_notification(
                                &app_handle,
                                &formatted,
                            );
                        }));
                    }
                }
            });

            // ── Tray icon ──────────────────────────────────────────────────────
            create_tray(app.handle())?;

            // Periodic WebView2 memory-target reevaluation (1 s, Windows
            // only) so the focused-idle threshold triggers without a
            // frontend timer.
            webview_memory::spawn_monitor(app.handle().clone());

            // No static main window: on silent start the app lives in the
            // tray with zero WebView processes until the user opens the UI
            // (lightweight destroy then removes the tray as before).
            if silent_start {
                set_dock_visible(app.handle(), false);
                schedule_lightweight(app.handle());
            } else {
                show_main_window(app.handle());
            }

            // Background startup update check, independent of WebView lifetime
            // and silent-start state. Result is stored in GuiState and pushed
            // to the frontend when a newer release is found.
            let update_app = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                commands::run_startup_update_check(update_app).await;
            });

            let server_wanted = read_server_state(app.handle());
            if server_wanted {
                let app_handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    let state = app_handle.state::<GuiState>();
                    match commands::start_server(app_handle.clone(), state)
                        .await
                    {
                        Ok(port) => {
                            tracing::info!(port, "service started");
                        }
                        Err(e) => {
                            tracing::error!("service failed to start: {e}");
                            let body = if sys_is_chinese() {
                                format!("服务启动失败：{e}")
                            } else {
                                format!("Failed to start service: {e}")
                            };
                            let notify_handle = app_handle.clone();
                            drop(tauri::async_runtime::spawn_blocking(
                                move || {
                                    notify(&notify_handle, "Kiseki", &body);
                                },
                            ));
                        }
                    }
                });
            }

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::start_server,
            commands::stop_server,
            commands::restart_server,
            commands::get_server_status,
            commands::start_window_drag,
            commands::get_config,
            commands::update_config_field,
            commands::update_proxy_url,
            commands::reload_config,
            commands::open_config_folder,
            commands::edit_config,
            commands::refresh_bangumi_auth,
            commands::test_trakt_auth,
            commands::test_bangumi_auth,
            commands::get_log_lines,
            commands::tail_log,
            commands::read_log_before,
            commands::clear_log_position,
            commands::clear_log_file,
            commands::open_log_folder,
            commands::get_log_paths,
            commands::get_cache_size,
            commands::clear_cache,
            commands::list_config_backups,
            commands::backup_config,
            commands::restore_config,
            commands::delete_config_backup,
            commands::reveal_config_backup,
            commands::reset_config,
            commands::pick_player_path,
            commands::pick_folder,
            commands::path_exists,
            commands::default_download_dir,
            commands::get_app_version,
            commands::check_update,
            commands::get_startup_update,
            commands::download_and_apply_update,
            commands::check_is_portable,
            commands::list_system_fonts,
            commands::set_autostart,
            commands::get_autostart,
            commands::get_custom_app_icon,
            commands::pick_custom_app_icon,
            commands::reset_custom_app_icon,
            commands::validate_bangumi_mapping,
            commands::export_bangumi_map,
            commands::import_bangumi_map,
            commands::import_bangumi_map_url,
            commands::validate_regex,
            commands::take_pending_about,
            commands::take_pending_overview,
            commands::get_recent_syncs,
            commands::clear_recent_syncs,
            commands::start_trakt_device_auth,
            commands::cancel_trakt_device_auth,
            commands::get_trakt_account_status,
            commands::fetch_trakt_username,
            commands::switch_trakt_to_builtin,
            commands::build_sync_diagnostic_markdown,
            set_window_visual_style,
            webview_memory::report_ui_activity,
        ])
        .on_window_event(|window, event| {
            match event {
                WindowEvent::Resized(_) => {
                    schedule_window_state_save(window);
                    // Minimize/restore also arrive as Resized; notify the
                    // frontend only on an actual minimized-state change.
                    let minimized = window.is_minimized().unwrap_or(false);
                    if WINDOW_MINIMIZED
                        .swap(minimized, std::sync::atomic::Ordering::SeqCst)
                        != minimized
                    {
                        emit_window_visibility(
                            window.app_handle(),
                            !minimized && window.is_visible().unwrap_or(true),
                        );
                    }
                }

                WindowEvent::Moved(_)
                | WindowEvent::ScaleFactorChanged { .. } => {
                    schedule_window_state_save(window);
                }

                WindowEvent::CloseRequested { api, .. } => {
                    let app_handle = window.app_handle();
                    let state = app_handle.state::<GuiState>();
                    if state.is_app_exiting() {
                        // Programmatic quit or update installer exit:
                        // flush any cached valid geometry and let the
                        // window close without hiding to the tray.
                        flush_window_state_now(window);
                        return;
                    }
                    // Closing the window only hides it — the app keeps
                    // running in the tray, silently (local deviation:
                    // no close-to-tray notice). Drop the dock icon too
                    // so the dock stays in sync with the window; it is
                    // restored whenever the window is shown again.
                    // Lightweight mode later destroys the hidden
                    // WebView and tray (see `schedule_lightweight`).
                    flush_window_state_now(window);
                    let _ = window.hide();
                    emit_window_visibility(app_handle, false);
                    webview_memory::on_window_hidden(app_handle);
                    set_dock_visible(app_handle, false);
                    // Hiding the window must not abort an in-flight Trakt
                    // device-code login: the background poll continues until
                    // authorized, expired, or explicitly cancelled.
                    api.prevent_close();
                    schedule_lightweight(app_handle);
                }

                // `Destroyed` is handled by the per-window handler
                // registered in `prepare_main_window`, bound to
                // that window's generation; handling it here too
                // would let a replaced window's late event clear
                // its successor's state.
                WindowEvent::Destroyed => {}

                _ => {}
            }
        })
        .build(tauri::generate_context!())
        .map(|app| {
            app.run(|_app, event| {
                // Lightweight mode destroys the only window and the
                // tray; keep the backend alive. Explicit quit (exit
                // code set) still exits.
                if let tauri::RunEvent::ExitRequested { code, api, .. } = event
                    && code.is_none()
                {
                    api.prevent_exit();
                }
            })
        });

    if let Err(e) = result {
        eprintln!("[kiseki] fatal: failed to run application: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod toast_dedup_tests {
    use super::dedup_group_to_apply;

    #[test]
    fn group_applies_only_with_its_tag() {
        // Success path: tag applied, group dedups as before.
        assert_eq!(
            dedup_group_to_apply(Some("kiseki-sync"), Some("s-abc"), true),
            Some("kiseki-sync")
        );
        // SetTag failed: retaining the group would collapse every
        // sync toast into one replacement slot.
        assert_eq!(
            dedup_group_to_apply(Some("kiseki-sync"), Some("s-abc"), false),
            None
        );
        // Group-only caller (no tag intended): unchanged.
        assert_eq!(
            dedup_group_to_apply(Some("kiseki-sync"), None, false),
            Some("kiseki-sync")
        );
        // Blank tag counts as no tag; blank/absent group is absent.
        assert_eq!(
            dedup_group_to_apply(Some("kiseki-sync"), Some("  "), false),
            Some("kiseki-sync")
        );
        assert_eq!(dedup_group_to_apply(Some(" "), Some("s-abc"), true), None);
        assert_eq!(dedup_group_to_apply(None, Some("s-abc"), true), None);
    }
}

#[cfg(test)]
mod window_state_tests {
    use super::*;

    fn normal() -> WindowState {
        WindowState {
            width: 1120,
            height: 700,
            x: Some(100),
            y: Some(80),
            maximized: Some(false),
        }
    }

    fn defaults() -> WindowState {
        centered_default_bounds(0, 0, 1920, 1080, 1.0)
    }

    #[test]
    fn maximized_keeps_last_normal_bounds() {
        let state = merged_window_state(
            Some(normal()),
            defaults,
            2560,
            1440,
            Some(-8),
            Some(-8),
            true,
            900,
            650,
        )
        .expect("state");
        assert_eq!(state.maximized, Some(true));
        assert_eq!((state.width, state.height), (1120, 700));
        assert_eq!((state.x, state.y), (Some(100), Some(80)));
    }

    #[test]
    fn maximized_without_existing_uses_defaults() {
        let state = merged_window_state(
            None,
            defaults,
            2560,
            1440,
            Some(0),
            Some(0),
            true,
            900,
            650,
        )
        .expect("state");
        assert_eq!(state.maximized, Some(true));
        assert_eq!((state.width, state.height), (1400, 900));
        assert_eq!((state.x, state.y), (Some(260), Some(90)));
    }

    #[test]
    fn maximized_with_unmigrated_legacy_uses_defaults() {
        // Legacy state restore could not migrate (no maximized
        // field) may hold full-screen bounds; maximizing must not
        // fossilize them as the normal bounds under Some(true).
        let legacy: WindowState = serde_json::from_str(
            r#"{"width":1920,"height":1010,"x":-8,"y":-8}"#,
        )
        .expect("legacy state");
        assert_eq!(legacy.maximized, None);
        let state = merged_window_state(
            Some(legacy),
            defaults,
            1920,
            1040,
            Some(-8),
            Some(-8),
            true,
            900,
            650,
        )
        .expect("state");
        assert_eq!(state.maximized, Some(true));
        assert_eq!((state.width, state.height), (1400, 900));
        assert_eq!((state.x, state.y), (Some(260), Some(90)));
    }

    #[test]
    fn unmaximized_records_live_bounds_and_clears_flag() {
        let mut existing = normal();
        existing.maximized = Some(true);
        let state = merged_window_state(
            Some(existing),
            defaults,
            1280,
            800,
            Some(40),
            Some(30),
            false,
            900,
            650,
        )
        .expect("state");
        assert_eq!(state.maximized, Some(false));
        assert_eq!((state.width, state.height), (1280, 800));
        assert_eq!((state.x, state.y), (Some(40), Some(30)));
    }

    #[test]
    fn degenerate_unmaximized_size_is_not_persisted() {
        assert!(
            merged_window_state(
                None, defaults, 0, 0, None, None, false, 900, 650
            )
            .is_none()
        );
    }

    #[test]
    fn physical_minimum_rejects_below_logical_minimum_at_high_dpi() {
        // 150% scaling: 1000 physical px is only ~667 logical, below the
        // 680 logical minimum, so it must not be persisted as normal.
        let (min_width, min_height) = physical_min_size(1.5);
        assert_eq!((min_width, min_height), (1020, 750));
        assert!(
            merged_window_state(
                None,
                defaults,
                1000,
                800,
                Some(0),
                Some(0),
                false,
                min_width,
                min_height
            )
            .is_none()
        );
    }

    #[test]
    fn physical_min_size_invalid_scale_falls_back_to_100_percent() {
        for scale in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(physical_min_size(scale), (680, 500), "scale {scale}");
        }
        assert_eq!(physical_min_size(1.25), (850, 625));
        // A tiny but valid positive scale floors to 0; the minimum
        // must stay at least 1px so 0x0 never passes the gate.
        assert_eq!(physical_min_size(0.0001), (1, 1));
    }

    #[test]
    fn default_bounds_closure_not_called_when_unused() {
        // Maximized with existing state and unmaximized both must not
        // consult default_bounds (the lazy primary_monitor query).
        let state = merged_window_state(
            Some(normal()),
            || panic!("default_bounds must stay lazy"),
            2560,
            1440,
            Some(-8),
            Some(-8),
            true,
            900,
            650,
        )
        .expect("state");
        assert_eq!(state.maximized, Some(true));
        let state = merged_window_state(
            None,
            || panic!("default_bounds must stay lazy"),
            1280,
            800,
            Some(40),
            Some(30),
            false,
            900,
            650,
        )
        .expect("state");
        assert_eq!(state.maximized, Some(false));
    }

    #[test]
    fn default_bounds_centered_on_1080p() {
        let state = centered_default_bounds(0, 0, 1920, 1080, 1.0);
        assert_eq!((state.width, state.height), (1400, 900));
        assert_eq!((state.x, state.y), (Some(260), Some(90)));
        assert_eq!(state.maximized, Some(false));
    }

    #[test]
    fn default_bounds_clamped_to_smaller_monitor() {
        let state = centered_default_bounds(0, 0, 1280, 720, 1.0);
        assert_eq!((state.width, state.height), (1280, 720));
        assert_eq!((state.x, state.y), (Some(0), Some(0)));
    }

    #[test]
    fn default_bounds_scale_with_dpi_and_offset_monitor() {
        // 125% scaling on a secondary 1920x1080 monitor at x=1920:
        // 1400x900 logical is 1750x1125 physical, height clamped.
        let state = centered_default_bounds(1920, 0, 1920, 1080, 1.25);
        assert_eq!((state.width, state.height), (1750, 1080));
        assert_eq!((state.x, state.y), (Some(1920 + 85), Some(0)));
    }

    #[test]
    fn default_bounds_invalid_scale_falls_back_to_100_percent() {
        for scale in [0.0, -1.0, f64::NAN] {
            let state = centered_default_bounds(0, 0, 1920, 1080, scale);
            assert_eq!(
                (state.width, state.height),
                (1400, 900),
                "scale {scale}"
            );
            assert_eq!((state.x, state.y), (Some(260), Some(90)));
        }
    }

    #[test]
    fn legacy_state_file_without_maximized_still_parses() {
        let state: WindowState = serde_json::from_str(
            r#"{"width":1120,"height":700,"x":10,"y":20}"#,
        )
        .expect("legacy state");
        assert_eq!(state.maximized, None);
        assert_eq!(state.width, 1120);
    }

    #[test]
    fn legacy_fullscreen_state_migrates_to_maximized() {
        // Old code saved live bounds while maximized: inner size covers
        // the work area (1920x1040 with taskbar), position at (-8, -8).
        let legacy: WindowState = serde_json::from_str(
            r#"{"width":1920,"height":1040,"x":-8,"y":-8}"#,
        )
        .expect("legacy state");
        let migrated = migrate_legacy_maximized(&legacy, 0, 0, 1920, 1040, 1.0)
            .expect("migrated");
        assert_eq!(migrated.maximized, Some(true));
        // Normal bounds reset to centered defaults in the work area.
        assert_eq!((migrated.width, migrated.height), (1400, 900));
        assert_eq!((migrated.x, migrated.y), (Some(260), Some(70)));
    }

    #[test]
    fn legacy_near_fullscreen_normal_window_is_not_migrated() {
        let legacy: WindowState = serde_json::from_str(
            r#"{"width":1800,"height":1000,"x":60,"y":20}"#,
        )
        .expect("legacy state");
        assert!(
            migrate_legacy_maximized(&legacy, 0, 0, 1920, 1040, 1.0).is_none()
        );
    }

    #[test]
    fn legacy_migration_tolerance_boundary() {
        // Work area 1920x1040, tolerance 16px: 1904x1024 is the
        // smallest legacy size that migrates; one pixel less in either
        // dimension does not.
        let at_boundary: WindowState =
            serde_json::from_str(r#"{"width":1904,"height":1024,"x":0,"y":0}"#)
                .expect("legacy state");
        assert!(
            migrate_legacy_maximized(&at_boundary, 0, 0, 1920, 1040, 1.0)
                .is_some()
        );
        for json in [
            r#"{"width":1903,"height":1024,"x":0,"y":0}"#,
            r#"{"width":1904,"height":1023,"x":0,"y":0}"#,
        ] {
            let below: WindowState =
                serde_json::from_str(json).expect("legacy state");
            assert!(
                migrate_legacy_maximized(&below, 0, 0, 1920, 1040, 1.0)
                    .is_none(),
                "{json}"
            );
        }
    }

    #[test]
    fn current_state_is_never_migrated() {
        let mut state = normal();
        state.width = 1920;
        state.height = 1040;
        assert!(
            migrate_legacy_maximized(&state, 0, 0, 1920, 1040, 1.0).is_none()
        );
        state.maximized = Some(true);
        assert!(
            migrate_legacy_maximized(&state, 0, 0, 1920, 1040, 1.0).is_none()
        );
    }
}

#[cfg(test)]
mod autostart_migration_tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn stale_pref_never_enables_over_disabled_legacy() {
        // Cross-version upgrade: saved preference says on, but the user
        // disabled the legacy entry in the OS — OS state wins.
        assert!(!legacy_pref_should_enable(true, LegacyAutostart::Disabled));
        assert!(legacy_pref_should_enable(true, LegacyAutostart::Enabled));
        assert!(legacy_pref_should_enable(true, LegacyAutostart::Absent));
        assert!(!legacy_pref_should_enable(false, LegacyAutostart::Enabled));
        // Failed strip while Disabled must preserve the evidence for the
        // next launch; success (or any other state) needs no deferral.
        assert!(preserve_disabled_evidence(LegacyAutostart::Disabled, false));
        assert!(!preserve_disabled_evidence(LegacyAutostart::Disabled, true));
        assert!(!preserve_disabled_evidence(LegacyAutostart::Absent, false));
    }

    #[test]
    fn windows_autostart_command_quotes_exe_path_with_spaces() {
        let spaced =
            std::path::Path::new(r"C:\Program Files\Kiseki\Kiseki.exe");
        assert_eq!(
            windows_autostart_command(spaced, &["--autostart"]),
            r#""C:\Program Files\Kiseki\Kiseki.exe" --autostart"#
        );

        let plain = std::path::Path::new(r"C:\Kiseki\Kiseki.exe");
        assert_eq!(
            windows_autostart_command(plain, &[]),
            r#""C:\Kiseki\Kiseki.exe""#
        );
    }

    #[test]
    fn portable_config_dir_takes_over_legacy_run_key_and_writes_marker() {
        let dir = tempfile::tempdir().expect("tempdir");
        let portable_cfg = dir.path().join("config");
        let enabled = Cell::new(false);
        let removed = Cell::new(false);

        migrate_kiseki_autostart_in_dir(
            &portable_cfg,
            || LegacyAutostart::Enabled,
            || {
                enabled.set(true);
                Ok(())
            },
            || {
                assert!(
                    enabled.get(),
                    "Kiseki autostart must be enabled before removing legacy entry"
                );
                removed.set(true);
                Ok(())
            },
        );

        assert!(enabled.get());
        assert!(removed.get());
        assert!(
            portable_cfg
                .join(KISEKI_AUTOSTART_MIGRATED_MARKER)
                .is_file()
        );

        // Second invocation is an idempotent no-op.
        let ran_again = Cell::new(false);
        migrate_kiseki_autostart_in_dir(
            &portable_cfg,
            || {
                ran_again.set(true);
                LegacyAutostart::Enabled
            },
            || Ok(()),
            || Ok(()),
        );
        assert!(!ran_again.get());
    }

    #[test]
    fn nsis_inherit_marker_enables_autostart_and_cleans_up_marker() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cfg = dir.path().join("kiseki");
        std::fs::create_dir_all(&cfg).expect("mkdir");
        std::fs::write(cfg.join(KISEKI_INHERIT_AUTOSTART_MARKER), b"1")
            .expect("write inherit marker");

        let enabled = Cell::new(false);
        let removed = Cell::new(false);

        migrate_kiseki_autostart_in_dir(
            &cfg,
            || LegacyAutostart::Absent,
            || {
                enabled.set(true);
                Ok(())
            },
            || {
                removed.set(true);
                Ok(())
            },
        );

        assert!(enabled.get());
        assert!(!removed.get());
        assert!(!cfg.join(KISEKI_INHERIT_AUTOSTART_MARKER).exists());
        assert!(cfg.join(KISEKI_AUTOSTART_MIGRATED_MARKER).is_file());
    }

    #[test]
    fn failed_enable_preserves_legacy_entry_and_defers_marker() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cfg = dir.path().join("config");
        let removed = Cell::new(false);

        migrate_kiseki_autostart_in_dir(
            &cfg,
            || LegacyAutostart::Enabled,
            || Err("access denied".to_owned()),
            || {
                removed.set(true);
                Ok(())
            },
        );

        assert!(
            !removed.get(),
            "legacy autostart must NOT be deleted when enabling Kiseki fails"
        );
        assert!(
            !cfg.join(KISEKI_AUTOSTART_MIGRATED_MARKER).exists(),
            "marker must NOT be written so next launch retries takeover"
        );
    }

    #[test]
    fn failed_remove_defers_marker_so_next_launch_retries_cleanup() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cfg = dir.path().join("config");
        let enabled = Cell::new(false);

        migrate_kiseki_autostart_in_dir(
            &cfg,
            || LegacyAutostart::Enabled,
            || {
                enabled.set(true);
                Ok(())
            },
            || Err("permission denied".to_owned()),
        );

        assert!(enabled.get());
        assert!(
            !cfg.join(KISEKI_AUTOSTART_MIGRATED_MARKER).exists(),
            "marker must NOT be written when legacy cleanup fails"
        );
    }
    #[test]
    fn disabled_legacy_entry_is_cleaned_without_reenabling() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cfg = dir.path().join("kiseki");
        std::fs::create_dir_all(&cfg).expect("mkdir");
        // Even a stale inherit marker must not override the user's
        // explicit disable.
        std::fs::write(cfg.join(KISEKI_INHERIT_AUTOSTART_MARKER), b"1")
            .expect("write inherit marker");

        let enabled = Cell::new(false);
        let removed = Cell::new(false);
        migrate_kiseki_autostart_in_dir(
            &cfg,
            || LegacyAutostart::Disabled,
            || {
                enabled.set(true);
                Ok(())
            },
            || {
                removed.set(true);
                Ok(())
            },
        );

        assert!(!enabled.get(), "disabled legacy autostart must stay off");
        assert!(removed.get(), "legacy entry is still cleaned up");
        assert!(!cfg.join(KISEKI_INHERIT_AUTOSTART_MARKER).exists());
        assert!(cfg.join(KISEKI_AUTOSTART_MIGRATED_MARKER).is_file());
    }

    #[test]
    fn failed_disabled_cleanup_defers_marker() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cfg = dir.path().join("config");
        migrate_kiseki_autostart_in_dir(
            &cfg,
            || LegacyAutostart::Disabled,
            || panic!("must not enable"),
            || Err("permission denied".to_owned()),
        );
        assert!(!cfg.join(KISEKI_AUTOSTART_MIGRATED_MARKER).exists());
    }

    #[test]
    fn partial_disabled_cleanup_cannot_reenable_via_stale_marker() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cfg = dir.path().join("kiseki");
        std::fs::create_dir_all(&cfg).expect("mkdir");
        std::fs::write(cfg.join(KISEKI_INHERIT_AUTOSTART_MARKER), b"1")
            .expect("write inherit marker");

        // First launch: Disabled, but legacy cleanup partially fails
        // (e.g. Run value removed, StartupApproved removal denied).
        migrate_kiseki_autostart_in_dir(
            &cfg,
            || LegacyAutostart::Disabled,
            || panic!("must not enable"),
            || Err("permission denied".to_owned()),
        );
        // The inherit marker must already be gone, or the next launch
        // would see Absent + marker and re-enable autostart.
        assert!(!cfg.join(KISEKI_INHERIT_AUTOSTART_MARKER).exists());
        assert!(!cfg.join(KISEKI_AUTOSTART_MIGRATED_MARKER).exists());

        // Second launch: partial cleanup made detection Absent.
        let enabled = Cell::new(false);
        migrate_kiseki_autostart_in_dir(
            &cfg,
            || LegacyAutostart::Absent,
            || {
                enabled.set(true);
                Ok(())
            },
            || Ok(()),
        );
        assert!(
            !enabled.get(),
            "partial disabled cleanup must not re-enable via stale marker"
        );
        assert!(cfg.join(KISEKI_AUTOSTART_MIGRATED_MARKER).is_file());
    }

    #[test]
    fn undeletable_inherit_marker_defers_disabled_cleanup() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cfg = dir.path().join("kiseki");
        // A directory where the marker file belongs makes remove_file fail.
        std::fs::create_dir_all(cfg.join(KISEKI_INHERIT_AUTOSTART_MARKER))
            .expect("mkdir marker");

        let removed = Cell::new(false);
        migrate_kiseki_autostart_in_dir(
            &cfg,
            || LegacyAutostart::Disabled,
            || panic!("must not enable"),
            || {
                removed.set(true);
                Ok(())
            },
        );
        // Defer everything: cleaning up now would leave Absent + marker
        // for the next launch, which would re-enable autostart.
        assert!(!removed.get());
        assert!(!cfg.join(KISEKI_AUTOSTART_MIGRATED_MARKER).exists());
    }

    #[test]
    fn startup_approved_first_byte_marks_disabled() {
        assert!(startup_approved_disabled(Some(0x03)));
        assert!(!startup_approved_disabled(Some(0x02)));
        assert!(!startup_approved_disabled(None));
    }

    #[test]
    fn desktop_entry_disable_flags_are_detected() {
        assert!(desktop_autostart_disabled(
            "[Desktop Entry]\nType=Application\nHidden=true\n"
        ));
        assert!(desktop_autostart_disabled(
            "[Desktop Entry]\nX-GNOME-Autostart-enabled=false\n"
        ));
        assert!(!desktop_autostart_disabled(
            "[Desktop Entry]\nHidden=false\nX-GNOME-Autostart-enabled=true\n"
        ));
        // Flags outside [Desktop Entry] do not count.
        assert!(!desktop_autostart_disabled(
            "[Desktop Action x]\nHidden=true\n"
        ));
    }

    #[test]
    fn decode_png_icon_rejects_huge_dimensions_from_header() {
        // A tiny PNG claiming 100000x100000 RGBA: the
        // decoded-size cap must reject it before any pixel
        // buffer is allocated (or read_image is attempted).
        fn crc32(bytes: &[u8]) -> u32 {
            let mut crc = 0xFFFF_FFFFu32;
            for &byte in bytes {
                crc ^= u32::from(byte);
                for _ in 0..8 {
                    let mask = (crc & 1).wrapping_neg();
                    crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
                }
            }
            !crc
        }
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(b"IHDR");
        ihdr.extend_from_slice(&100_000u32.to_be_bytes());
        ihdr.extend_from_slice(&100_000u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(&ihdr);
        png.extend_from_slice(&crc32(&ihdr).to_be_bytes());
        // Minimal IDAT (empty zlib stream) + IEND: the decoder
        // scans to IDAT during construction, so a header-only
        // file would fail EOF before the cap is consulted.
        let mut idat = b"IDAT".to_vec();
        idat.extend_from_slice(&[
            0x78, 0x9c, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01,
        ]);
        png.extend_from_slice(&8u32.to_be_bytes());
        png.extend_from_slice(&idat);
        png.extend_from_slice(&crc32(&idat).to_be_bytes());
        png.extend_from_slice(&0u32.to_be_bytes());
        png.extend_from_slice(b"IEND");
        png.extend_from_slice(&crc32(b"IEND").to_be_bytes());

        let err = super::decode_png_icon(&png)
            .expect_err("huge icon must be rejected");
        assert!(
            err.to_string().contains("over the"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn notification_icon_uses_low_alpha_rim_and_refreshes_aliases() {
        let dir = tempfile::tempdir().expect("tempdir");
        let stale = dir.path().join("toast_icon_0000000000000000.png");
        let legacy_app = dir.path().join("app_icon_0000000000000000.png");
        let legacy_plain = dir.path().join("app_icon.png");
        let unrelated = dir.path().join("other.png");
        std::fs::write(&stale, b"stale").expect("write stale icon");
        std::fs::write(&legacy_app, b"old app icon")
            .expect("write legacy app icon");
        std::fs::write(&legacy_plain, b"old plain app icon")
            .expect("write legacy plain app icon");
        std::fs::write(&unrelated, b"keep").expect("write unrelated file");
        let first = super::materialize_notification_icon(dir.path())
            .expect("icon should materialize in tempdir");
        let name = first
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_owned();
        assert_eq!(
            std::fs::read(&stale).expect("read refreshed alias"),
            std::fs::read(&first).expect("read icon"),
            "existing toast icon aliases must be refreshed in place"
        );
        assert_eq!(
            std::fs::read(&legacy_app).expect("read refreshed legacy app icon"),
            std::fs::read(&first).expect("read icon"),
            "legacy app_icon_* aliases must be refreshed in place"
        );
        assert_eq!(
            std::fs::read(&legacy_plain)
                .expect("read refreshed plain app icon"),
            std::fs::read(&first).expect("read icon"),
            "legacy v0.4 app_icon.png alias must be refreshed in place"
        );
        assert_eq!(
            std::fs::read(&unrelated).expect("read unrelated"),
            b"keep",
            "unrelated files must be preserved"
        );
        let legacy_names = super::legacy_notification_icon_file_names();
        assert_eq!(legacy_names.len(), 2);
        for legacy in &legacy_names {
            assert_ne!(legacy, &name);
            let legacy_path = dir.path().join(legacy);
            assert!(
                legacy_path.is_file(),
                "deleted legacy cache target {legacy} must be recreated"
            );
            assert_eq!(
                std::fs::read(&legacy_path).expect("read legacy alias"),
                std::fs::read(&first).expect("read icon"),
                "recreated legacy toast icons must contain the latest icon"
            );
        }
        assert!(
            name.starts_with("toast_icon_") && name.ends_with(".png"),
            "unexpected icon file name: {name}"
        );
        assert_ne!(
            name.as_str(),
            "app_icon.png",
            "notification icon must use a versioned path so Windows refreshes cached AUMID icons"
        );
        let bytes = std::fs::read(&first).expect("read icon");
        let source_icon = include_bytes!("../icons/32x32.png").as_slice();
        assert_ne!(
            bytes.as_slice(),
            source_icon,
            "toast icon must be a dedicated bright-rimmed variant"
        );
        let (rgba, width, height) =
            super::decode_png_icon(&bytes).expect("decode toast icon");
        let (source_rgba, source_width, source_height) =
            super::decode_png_icon(source_icon)
                .expect("decode 32px source icon");
        assert_eq!((width, height), (source_width, source_height));
        assert_eq!((width, height), (32, 32));
        let border = super::toast_icon_border_px(width, height);
        assert_eq!(border, super::TOAST_ICON_BORDER_PX);
        let mut border_pixels = 0usize;
        for (idx, (toast_pixel, source_pixel)) in rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(source_rgba.as_chunks::<4>().0.iter())
            .enumerate()
        {
            let x = (idx as u32) % width;
            let y = (idx as u32) / width;
            let is_border = x < border
                || y < border
                || x >= width - border
                || y >= height - border;
            if is_border {
                assert_eq!(
                    *toast_pixel,
                    [255u8, 255, 255, 1],
                    "border pixel ({x}, {y}) must be low-alpha white"
                );
                border_pixels += 1;
            } else {
                assert_eq!(
                    toast_pixel, source_pixel,
                    "interior artwork must stay unchanged at ({x}, {y})"
                );
            }
        }
        assert!(border_pixels > 0);
        assert_eq!(
            super::materialize_notification_icon(dir.path()),
            Some(first),
            "content-hashed path must stay stable across calls"
        );
    }

    #[test]
    fn escape_toast_xml_strips_xml_illegal_characters() {
        assert_eq!(
            super::escape_toast_xml("a\u{0}b\u{1f}c\u{fffe}d\u{ffff}e"),
            "abcde"
        );
        // Legal whitespace and markup escaping are preserved.
        assert_eq!(
            super::escape_toast_xml("a\tb\nc & <d>"),
            "a\tb\nc &amp; &lt;d&gt;"
        );
        let xml = super::build_windows_toast_xml(
            "title\u{fffe}",
            "body\u{ffff}\u{7}",
            &[],
            None,
            false,
        );
        assert!(!xml.contains('\u{fffe}'));
        assert!(!xml.contains('\u{ffff}'));
        assert!(!xml.contains('\u{7}'));
    }

    #[test]
    fn windows_toast_xml_renders_clean_n3_two_column_without_duplicate_icon() {
        let rows = vec![
            etlp_server::ToastRow {
                label: "Bangumi".to_owned(),
                value: "青之箱 第二季 E37".to_owned(),
                is_failure: false,
            },
            etlp_server::ToastRow {
                label: String::new(),
                value: "未匹配到条目".to_owned(),
                is_failure: true,
            },
            etlp_server::ToastRow {
                label: "Trakt".to_owned(),
                value: "已同步".to_owned(),
                is_failure: false,
            },
        ];
        let xml = super::build_windows_toast_xml(
            "青之箱 · S1 E37",
            "fallback",
            &rows,
            Some("同步完成"),
            false,
        );
        assert!(xml.contains("<group>"));
        assert!(xml.contains("hint-weight=\"26\""));
        assert!(xml.contains("hint-weight=\"74\""));
        assert!(xml.contains("hint-maxLines=\"1\""));
        assert!(xml.contains("placement=\"attribution\">同步完成</text>"));
        assert!(!xml.contains("appLogoOverride"));
        assert!(!xml.contains("<actions>"));
        for sym in ['✓', '✗', '✕', '⚠'] {
            assert!(!xml.contains(sym));
        }
    }

    #[test]
    fn resolve_silent_start_defaults_true_on_missing_config_with_autostart() {
        use super::EarlyConfig;
        // Missing config + --autostart follows GuiSection::default().silent_start (true).
        assert!(super::resolve_silent_start(
            &EarlyConfig::Missing,
            true,
            false
        ));
        // Missing config + manual launch always shows the main window.
        assert!(!super::resolve_silent_start(
            &EarlyConfig::Missing,
            false,
            false
        ));
        // Explicit --silent always starts hidden.
        assert!(super::resolve_silent_start(
            &EarlyConfig::Missing,
            false,
            true
        ));

        // Explicit silent_start = false disables autostart hiding.
        let mut cfg = etlp_config::Config::with_defaults(
            std::path::PathBuf::from("config.toml"),
        );
        cfg.gui.silent_start = false;
        assert!(!super::resolve_silent_start(
            &EarlyConfig::Loaded(Box::new(cfg.clone())),
            true,
            false
        ));
        // Explicit silent_start = true hides only with --autostart (not manual launch).
        cfg.gui.silent_start = true;
        assert!(super::resolve_silent_start(
            &EarlyConfig::Loaded(Box::new(cfg.clone())),
            true,
            false
        ));
        assert!(!super::resolve_silent_start(
            &EarlyConfig::Loaded(Box::new(cfg)),
            false,
            false
        ));

        // Present but unloadable config fails visible even on
        // --autostart: the default must not override an explicit
        // `silent_start = false` hiding behind a typo elsewhere.
        assert!(!super::resolve_silent_start(
            &EarlyConfig::Unavailable,
            true,
            false
        ));
        // An explicit --silent flag still wins over the failure.
        assert!(super::resolve_silent_start(
            &EarlyConfig::Unavailable,
            true,
            true
        ));
    }

    #[test]
    fn early_config_distinguishes_missing_from_load_failure()
    -> Result<(), Box<dyn std::error::Error>> {
        use super::EarlyConfig;
        let dir = tempfile::tempdir()?;

        // Genuinely missing: fresh-install defaults may apply.
        let missing = EarlyConfig::from_dir(dir.path());
        assert!(matches!(missing, EarlyConfig::Missing));
        assert!(super::resolve_silent_start(&missing, true, false));

        // Explicit silent_start = false plus a typo elsewhere:
        // the load fails, and startup must show the window.
        std::fs::write(
            dir.path().join("config.toml"),
            "[gui]\nsilent_start = false\n[dev]\nlog_level = 42\n",
        )?;
        let broken = EarlyConfig::from_dir(dir.path());
        assert!(matches!(broken, EarlyConfig::Unavailable));
        assert!(!super::resolve_silent_start(&broken, true, false));

        // Missing key in a loadable config: upstream default true.
        std::fs::write(
            dir.path().join("config.toml"),
            "[gui]\ncheck_update = true\n",
        )?;
        let loaded = EarlyConfig::from_dir(dir.path());
        assert!(matches!(loaded, EarlyConfig::Loaded(_)));
        assert!(super::resolve_silent_start(&loaded, true, false));

        // Dangling config symlink (dotfiles target deleted):
        // `load_from_dir` calls it missing for materialisation,
        // but startup must fail visible, not hide on the
        // `silent_start = true` default.
        #[cfg(unix)]
        {
            let dir = tempfile::tempdir()?;
            std::os::unix::fs::symlink(
                "deleted-target.toml",
                dir.path().join("config.toml"),
            )?;
            let dangling = EarlyConfig::from_dir(dir.path());
            assert!(matches!(dangling, EarlyConfig::Unavailable));
            assert!(!super::resolve_silent_start(&dangling, true, false));

            // Dangling config-directory symlink: the joined
            // config path does not exist, but the directory the
            // user had is gone, not never-existed — same
            // fail-visible outcome.
            let dir = tempfile::tempdir()?;
            let link = dir.path().join("link-dir");
            std::os::unix::fs::symlink(dir.path().join("gone"), &link)?;
            let dangling_dir = EarlyConfig::from_dir(&link);
            assert!(matches!(dangling_dir, EarlyConfig::Unavailable));
            assert!(!super::resolve_silent_start(
                &dangling_dir,
                true,
                false
            ));
        }
        Ok(())
    }

    #[test]
    fn window_state_saver_deduplicates_and_debounces()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("window-state.json");
        let saver = super::WindowStateSaver::default();
        let s1 = super::WindowState {
            width: 1120,
            height: 700,
            x: Some(100),
            y: Some(80),
            maximized: Some(false),
        };
        let s2 = super::WindowState {
            width: 1280,
            height: 820,
            x: Some(140),
            y: Some(120),
            maximized: Some(false),
        };

        let ep1 = saver.record(Some(path.clone()), s1);
        assert!(ep1.is_some());
        // Identical geometry is deduplicated.
        assert_eq!(saver.record(None, s1), None);

        let ep2 = saver.record(None, s2);
        assert!(ep2.is_some());
        let (Some(ep1), Some(ep2)) = (ep1, ep2) else {
            return Err("expected epochs".into());
        };
        assert_ne!(ep1, ep2);

        // Stale debounce tick is superseded and writes nothing.
        assert_eq!(saver.flush_if_epoch(ep1), super::FlushOutcome::Superseded);
        assert!(!path.exists());

        // Latest debounce tick writes atomically.
        assert_eq!(saver.flush_if_epoch(ep2), super::FlushOutcome::Written);
        let written: super::WindowState =
            serde_json::from_str(&std::fs::read_to_string(&path)?)?;
        assert_eq!(written, s2);
        assert_eq!(saver.flush_if_epoch(ep2), super::FlushOutcome::Clean);
        Ok(())
    }

    #[test]
    fn window_state_saver_filters_invalid_and_flushes_last_valid_on_exit()
    -> Result<(), Box<dyn std::error::Error>> {
        assert!(
            super::filter_valid_window_state(
                true,
                false,
                1200,
                800,
                Some((10, 10)),
                680,
                500
            )
            .is_none()
        );
        assert!(
            super::filter_valid_window_state(
                false,
                true,
                1920,
                1080,
                Some((0, 0)),
                680,
                500
            )
            .is_none()
        );
        assert!(
            super::filter_valid_window_state(
                false,
                false,
                640,
                480,
                Some((10, 10)),
                680,
                500
            )
            .is_none()
        );
        assert!(
            super::filter_valid_window_state(
                false,
                false,
                680,
                500,
                Some((10, 10)),
                680,
                500
            )
            .is_some()
        );
        assert!(
            super::filter_valid_window_state(
                false,
                false,
                1200,
                800,
                Some((-32000, -32000)),
                680,
                500
            )
            .is_none()
        );

        let dir = tempfile::tempdir()?;
        let path = dir.path().join("window-state.json");
        let saver = super::WindowStateSaver::default();
        let valid = super::WindowState {
            width: 1180,
            height: 760,
            x: Some(40),
            y: Some(60),
            maximized: Some(false),
        };
        assert!(saver.record(Some(path.clone()), valid).is_some());
        // Simulate minimize / maximize event after move: must not
        // overwrite cache. (Production capture merges a maximized
        // observation into the last normal bounds instead of passing
        // its live full-screen bounds through this filter.)
        if let Some(bad) = super::filter_valid_window_state(
            true,
            false,
            160,
            28,
            Some((-32000, -32000)),
            680,
            500,
        ) {
            let _ = saver.record(None, bad);
        }
        if let Some(bad) = super::filter_valid_window_state(
            false,
            true,
            1920,
            1080,
            Some((0, 0)),
            680,
            500,
        ) {
            let _ = saver.record(None, bad);
        }

        // Exit flush still lands the last valid normal geometry.
        assert_eq!(saver.flush_now(), super::FlushOutcome::Written);
        let written: super::WindowState =
            serde_json::from_str(&std::fs::read_to_string(&path)?)?;
        assert_eq!(written, valid);
        Ok(())
    }

    #[test]
    fn window_state_saver_retries_same_geometry_after_write_failure()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        // Parent path is a regular file, so creating the state
        // file's directory (and thus the write) fails.
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"x")?;
        let path = blocker.join("window-state.json");
        let saver = super::WindowStateSaver::default();
        let state = super::WindowState {
            width: 1120,
            height: 700,
            x: Some(100),
            y: Some(80),
            maximized: Some(false),
        };

        let epoch = saver
            .record(Some(path.clone()), state)
            .ok_or("first record must schedule")?;
        // Identical geometry before any attempt stays deduplicated.
        assert_eq!(saver.record(None, state), None);
        assert_eq!(saver.flush_if_epoch(epoch), super::FlushOutcome::Failed);
        assert!(!path.exists());

        // The failure is repaired; re-recording the *same*
        // geometry must schedule a retry instead of deduping.
        std::fs::remove_file(&blocker)?;
        let retry_epoch = saver
            .record(None, state)
            .ok_or("same geometry after failure must retry")?;
        assert_ne!(retry_epoch, epoch);
        // The retry is consumed: a further identical record while
        // it is merely pending does not schedule another.
        assert_eq!(saver.record(None, state), None);
        assert_eq!(
            saver.flush_if_epoch(retry_epoch),
            super::FlushOutcome::Written
        );
        let written: super::WindowState =
            serde_json::from_str(&std::fs::read_to_string(&path)?)?;
        assert_eq!(written, state);
        Ok(())
    }

    #[test]
    fn window_state_saver_concurrent_flushes_stay_atomic_and_valid()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("window-state.json");
        let saver = std::sync::Arc::new(super::WindowStateSaver::default());
        saver.set_path(path.clone());

        let mut handles = Vec::new();
        for t in 0..6u32 {
            let saver_c = std::sync::Arc::clone(&saver);
            handles.push(std::thread::spawn(move || {
                for i in 0..12u32 {
                    let s = super::WindowState {
                        width: 1000 + t * 10 + i,
                        height: 700 + i,
                        x: Some((t * 20) as i32),
                        y: Some((i * 5) as i32),
                        maximized: Some(false),
                    };
                    let _ = saver_c.record(None, s);
                    let _ = saver_c.flush_now();
                }
            }));
        }
        for h in handles {
            h.join().map_err(|_| "worker thread panicked")?;
        }
        let final_state = super::WindowState {
            width: 1333,
            height: 777,
            x: Some(55),
            y: Some(66),
            maximized: Some(false),
        };
        let _ = saver.record(None, final_state);
        assert_eq!(saver.flush_now(), super::FlushOutcome::Written);

        let body = std::fs::read_to_string(&path)?;
        let parsed: super::WindowState = serde_json::from_str(&body)?;
        assert_eq!(parsed, final_state);
        assert!(!path.with_file_name("window-state.json.tmp").exists());
        Ok(())
    }
}
