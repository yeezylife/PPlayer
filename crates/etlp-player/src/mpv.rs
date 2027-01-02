//! High-level mpv control.
//!
//! [`MpvHandle`] wraps the spawned mpv process and its [`MpvClient`] IPC
//! connection. Typed command methods (`time_pos`, `set_chapter_list`, …)
//! build on the raw JSON IPC implemented in [`crate::transport`].

use std::sync::atomic::{AtomicU64, Ordering};

use etlp_core::{IntroMarkers, MediaChapter, Subtitle};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

use crate::transport::{ClientError, EventHandler, MpvClient};

// ── Error ─────────────────────────────────────────────────────────────────────

/// Errors from mpv process launch or IPC communication.
#[derive(Debug, Error)]
pub enum PlayerError {
    /// IPC-level error (connect, read, write, mpv error string).
    #[error("IPC: {0}")]
    Ipc(#[from] ClientError),
    /// OS-level IO error (spawn, socket).
    #[error("IO: {0}")]
    Io(#[from] std::io::Error),
    /// JSON (de)serialization error.
    #[error("JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// Could not connect to mpv IPC after all retry attempts.
    #[error("failed to connect to mpv IPC after retries")]
    ConnectTimeout,
    /// The mpv process exited before the IPC handshake completed.
    #[error("mpv process exited before IPC handshake completed")]
    ChildExited,
    /// The connected mpv positively reported a different PID than the
    /// spawned child. A missing/unreadable `pid` property never produces
    /// this error (the check fails open instead), so `actual` is always a
    /// real reported PID.
    #[error("mpv IPC PID mismatch: expected {expected}, got {actual}")]
    PidMismatch { expected: u32, actual: u64 },
    /// The resolved IPC endpoint is already accepting connections, so
    /// spawning would hijack (or be shadowed by) the mpv that owns it —
    /// typically a previous player that intentionally survived an etlp
    /// restart. Deliberately no silent fallback to a generated endpoint:
    /// that would run a second mpv alongside the still-playing owner,
    /// break companion scripts pinned to the configured pipe, and desync
    /// the caller's live-session claim on the static path. The message
    /// must therefore tell the user exactly how to unblock the launch.
    #[error(
        "mpv IPC endpoint {0} is already in use by another mpv instance \
         (likely a previous player that is still running); close that \
         mpv, or remove/change dev.mpv_input_ipc_server in config.toml \
         to use an auto-generated endpoint, then retry"
    )]
    IpcEndpointInUse(String),
}

// ── IPC socket path ───────────────────────────────────────────────────────────

/// Process-local monotonic instance counter for globally unique IPC paths.
static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(0);

/// Platform-specific mpv IPC socket / named-pipe path.
///
/// Unix:    `/tmp/pipe_name_<pid>_<seq>_<nanos>.pipe`
/// Windows: `\\.\pipe\pipe_name_<pid>_<seq>_<nanos>`
///
/// The PID, per-process monotonic sequence and timestamp make every generated
/// path globally unique across restarts and concurrent instances, so a new
/// mpv can never collide with a socket still owned by an old or recovered one.
#[derive(Debug, Clone)]
pub struct IpcPath {
    /// Full path passed to `--input-ipc-server` and to `MpvClient::connect`.
    pub path: std::path::PathBuf,
}

impl IpcPath {
    /// Generate a new, globally unique socket path.
    pub fn generate() -> Self {
        let seq = NEXT_INSTANCE.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());

        #[cfg(unix)]
        {
            Self {
                path: std::path::PathBuf::from(format!(
                    "/tmp/pipe_name_{pid}_{seq}_{nanos}.pipe"
                )),
            }
        }
        #[cfg(windows)]
        {
            Self {
                path: std::path::PathBuf::from(format!(
                    r"\\.\pipe\pipe_name_{pid}_{seq}_{nanos}"
                )),
            }
        }
    }

    /// Override with a user-configured static path (dev config `mpv_input_ipc_server`).
    pub fn from_static(path: impl Into<std::path::PathBuf>) -> Self {
        Self { path: path.into() }
    }
}

/// Where the resolved IPC endpoint came from — the single source both
/// spawn-time gates (live-owner pre-check, PID handshake) key off, so
/// they can never disagree with the endpoint actually handed to mpv.
///
/// Previously the endpoint resolved `ipc_path`-first while both gates
/// keyed off `static_ipc.is_some()`: a static endpoint passed only via
/// `ipc_path` bypassed both checks (hijacking a surviving mpv), and a
/// generated `ipc_path` paired with an unrelated `static_ipc` got a PID
/// check against a wrapper/shim child that could false-kill a healthy
/// player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IpcEndpointKind {
    /// Freshly generated inside `spawn`: globally unique by
    /// construction, so no gate is needed.
    Generated,
    /// Supplied via `LaunchArgs::ipc_path` (pre-claimed by the caller)
    /// without a matching `static_ipc`: the caller asserts it is unique
    /// to this launch (normally a generated path it claimed first).
    /// Still live-owner-checked — that check only ever refuses a spawn
    /// onto an endpoint someone already owns, it never kills — so a
    /// shared/static path passed this way cannot hijack its owner. No
    /// PID handshake: this shape is indistinguishable from a claimed
    /// generated path behind a wrapper/shim whose child PID legitimately
    /// differs from the endpoint owner's.
    Preclaimed,
    /// The configured static endpoint (`static_ipc`, whether claimed
    /// into `ipc_path` as well or not): shared across launches and
    /// possibly still owned by a surviving mpv, so it gets both the
    /// live-owner pre-check and (for non-launcher exes) the PID
    /// handshake.
    Static,
}

/// The endpoint `spawn` will actually use, plus its provenance.
#[derive(Debug)]
struct ResolvedIpc {
    ipc: IpcPath,
    kind: IpcEndpointKind,
}

impl ResolvedIpc {
    /// Refuse to spawn onto an endpoint that already accepts
    /// connections. Every explicitly supplied endpoint is checked;
    /// only a path generated inside `spawn` is exempt (unique by
    /// construction, and checking it could only race its own creation).
    fn needs_live_owner_check(&self) -> bool {
        self.kind != IpcEndpointKind::Generated
    }

    /// Verify the connected endpoint's PID against the spawned child.
    /// Static endpoints only, and never for launcher exes whose child
    /// PID cannot be compared with the endpoint owner's.
    fn needs_pid_check(&self, is_launcher: bool) -> bool {
        self.kind == IpcEndpointKind::Static && !is_launcher
    }
}

/// Resolve the launch endpoint from the two `LaunchArgs` fields.
///
/// Blank (`""` / whitespace-only) values count as absent in both
/// fields: verbatim, `--input-ipc-server=` leaves mpv with no IPC at
/// all and the launch only fails after the full connect-retry budget
/// (~31s) with no progress reporting. Config loading already
/// normalizes a blank `mpv_input_ipc_server` to `None`; normalizing
/// here too keeps direct `LaunchArgs` callers safe.
///
/// Precedence: a non-blank `ipc_path` is the endpoint (the caller
/// claimed it before spawn, so it must win); it is `Static` only when
/// it equals the non-blank `static_ipc`. Otherwise a non-blank
/// `static_ipc` is the endpoint, and with neither a unique path is
/// generated.
fn resolve_ipc(
    ipc_path: Option<&std::path::Path>,
    static_ipc: Option<&str>,
) -> ResolvedIpc {
    let claimed = ipc_path.filter(|p| !is_blank_path(p));
    let configured = static_ipc
        .filter(|s| !s.trim().is_empty())
        .map(std::path::Path::new);
    match (claimed, configured) {
        (Some(path), Some(static_path)) if path == static_path => ResolvedIpc {
            ipc: IpcPath::from_static(path.to_path_buf()),
            kind: IpcEndpointKind::Static,
        },
        (Some(path), configured) => {
            if let Some(static_path) = configured {
                // The claimed endpoint wins (it is what the caller
                // reserved), but the configured static endpoint being
                // silently ignored is exactly the inconsistency that
                // used to bypass/false-trigger the gates — say so.
                tracing::warn!(
                    claimed = %path.display(),
                    static_ipc = %static_path.display(),
                    "mpv IPC: pre-claimed endpoint differs from \
                     configured static endpoint; using the claimed one"
                );
            }
            ResolvedIpc {
                ipc: IpcPath::from_static(path.to_path_buf()),
                kind: IpcEndpointKind::Preclaimed,
            }
        }
        (None, Some(static_path)) => ResolvedIpc {
            ipc: IpcPath::from_static(static_path.to_path_buf()),
            kind: IpcEndpointKind::Static,
        },
        (None, None) => ResolvedIpc {
            ipc: IpcPath::generate(),
            kind: IpcEndpointKind::Generated,
        },
    }
}

/// `true` for an empty or whitespace-only path. Non-UTF-8 paths are
/// never blank (they cannot be all-whitespace in any encoding we
/// would trim), so they pass through verbatim.
fn is_blank_path(path: &std::path::Path) -> bool {
    path.as_os_str().is_empty()
        || path.to_str().is_some_and(|s| s.trim().is_empty())
}

// ── Chapter ───────────────────────────────────────────────────────────────────

/// A single entry in mpv's internal playlist.
///
/// Returned by `get_property playlist` — only the fields relevant for
/// redirect and progress tracking are deserialized.
#[derive(Debug, Clone, Deserialize)]
pub struct MpvPlaylistEntry {
    /// The URL or local path currently held in this slot.
    pub filename: String,
    /// `true` when this is the entry currently being played.
    #[serde(default)]
    pub playing: Option<bool>,
    /// `true` when this is the "current" entry (selected but may be paused).
    #[serde(default)]
    pub current: Option<bool>,
}

impl MpvPlaylistEntry {
    /// Returns `true` when mpv marks this entry as currently playing.
    #[must_use]
    pub fn is_playing(&self) -> bool {
        self.playing.unwrap_or(false) || self.current.unwrap_or(false)
    }
}

/// A chapter entry as mpv reports / accepts it.
///
/// Maps to the JSON object `{"title": "...", "time": ...}` used by mpv's
/// `get_property chapter-list` / `set_property chapter-list`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Chapter {
    pub title: String,
    /// Chapter start time in seconds.
    pub time: f64,
}

impl Chapter {
    /// Convert a normalized [`MediaChapter`] into an mpv IPC chapter entry.
    #[must_use]
    pub fn from_media_chapter(chapter: &MediaChapter) -> Self {
        Self {
            title: chapter.title.clone(),
            time: chapter.time,
        }
    }

    /// Build an `[Opening, Main]` chapter list from intro markers.
    ///
    /// Returns `None` when the markers are incomplete.
    pub fn from_intro(intro: &IntroMarkers) -> Option<Vec<Self>> {
        let (start, end) = (intro.start?, intro.end?);
        Some(vec![
            Chapter {
                title: "Opening".into(),
                time: start as f64,
            },
            Chapter {
                title: "Main".into(),
                time: end as f64,
            },
        ])
    }
}

// ── LoadMode ──────────────────────────────────────────────────────────────────

/// How `loadfile` adds the new file to mpv's playlist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadMode {
    /// Replace the current playlist and start playing.
    Replace,
    /// Append to the end; start if the playlist is empty.
    AppendPlay,
    /// Append to the end without starting (used when `--pause` is active).
    Append,
}

impl LoadMode {
    fn as_str(self) -> &'static str {
        match self {
            LoadMode::Replace => "replace",
            LoadMode::AppendPlay => "append-play",
            LoadMode::Append => "append",
        }
    }
}

// ── LoadOptions ───────────────────────────────────────────────────────────────

/// Per-file options appended to the `loadfile` command.
///
/// Corresponds to the `options` string in Python's
/// `mpv.command('loadfile', path, mode, index, options)`.
#[derive(Debug, Clone, Default)]
pub struct LoadOptions {
    /// Title shown in mpv's OSD and in the playlist.
    pub media_title: Option<String>,
    /// Start position in seconds (None = from beginning).
    pub start_sec: Option<f64>,
    /// External subtitle URL or path.
    pub sub_file: Option<String>,
    /// Previously active main subtitle (for `sub-files-remove/append`).
    pub sub_file_prev: Option<String>,
    /// Embedded subtitle track index.
    pub sub_inner_index: Option<i64>,
    /// Path to a ffmetadata chapters file.
    pub chapters_file: Option<String>,
}

impl LoadOptions {
    /// Render as the comma-separated options string expected by `loadfile`.
    pub fn build(&self) -> String {
        let mut parts: Vec<String> = Vec::new();

        if let Some(t) = &self.media_title {
            parts.push(format!("force-media-title=\"{t}\""));
            parts.push(format!("osd-playing-msg=\"{t}\""));
        }
        if let Some(s) = self.start_sec {
            parts.push(format!("start={s}"));
        }
        if let Some(f) = &self.sub_file {
            if let Some(prev) = &self.sub_file_prev {
                parts.push(format!("sub-files-remove={prev}"));
                parts.push(format!("sub-files-append={prev}"));
                parts.push(format!("sub-files-append={f}"));
            } else {
                parts.push(format!("sub-file={f}"));
            }
        }
        if let Some(i) = self.sub_inner_index {
            parts.push(format!("sid={i}"));
        }
        if let Some(c) = &self.chapters_file {
            parts.push(format!("chapters-file=\"{c}\""));
        }
        parts.join(",")
    }

    /// Render as a JSON value for the `options` argument of mpv's IPC
    /// `loadfile` command.
    ///
    /// Returns a JSON object (`{"force-media-title": ..., ...}`) so titles
    /// containing commas or quotes are passed verbatim without comma-splitting
    /// or quote-escaping issues. Falls back to the legacy comma-separated
    /// string only when `sub_file_prev` is set alongside `sub_file`, because
    /// that rotation emits duplicate `sub-files-append` keys which a JSON
    /// object cannot represent.
    pub fn to_ipc_value(&self) -> Option<Value> {
        if self.sub_file.is_some() && self.sub_file_prev.is_some() {
            let s = self.build();
            return (!s.is_empty()).then_some(Value::String(s));
        }

        let mut map = serde_json::Map::new();
        if let Some(t) = &self.media_title {
            map.insert("force-media-title".into(), Value::String(t.clone()));
            map.insert("osd-playing-msg".into(), Value::String(t.clone()));
        }
        if let Some(s) = self.start_sec {
            map.insert("start".into(), Value::String(s.to_string()));
        }
        if let Some(f) = &self.sub_file {
            map.insert("sub-file".into(), Value::String(f.clone()));
        }
        if let Some(i) = self.sub_inner_index {
            map.insert("sid".into(), Value::String(i.to_string()));
        }
        if let Some(c) = &self.chapters_file {
            map.insert("chapters-file".into(), Value::String(c.clone()));
        }
        (!map.is_empty()).then_some(Value::Object(map))
    }
}

// ── LaunchArgs ────────────────────────────────────────────────────────────────

/// Everything needed to start mpv and connect to it.
///
/// Field values are resolved from config before constructing this struct —
/// `etlp-player` intentionally does not depend on `etlp-config`.
#[derive(Clone)]
pub struct LaunchArgs {
    /// Path to the mpv / iina-cli / mpvnet executable.
    pub exe: String,
    /// The first file/URL to play.
    pub media_path: String,
    /// Human-readable title for OSD.
    pub media_title: String,
    /// Start position (None = from beginning).
    pub start_sec: Option<f64>,
    /// Subtitle for the first episode.
    pub sub: Subtitle,
    /// Pause at start and build a playlist.
    pub is_multiple_episodes: bool,
    /// Disk / Blu-ray mode (changes subtitle + start_sec handling).
    pub mount_disk_mode: bool,
    /// Intro markers for the first episode (chapter injection).
    pub intro: IntroMarkers,
    /// Start fullscreen.
    pub fullscreen: bool,
    /// Disable audio track.
    pub disable_audio: bool,
    pub audio_inner_index: Option<i64>,
    /// Proxy URL forwarded to mpv (`http://`, `https://`, or bare `host:port`).
    ///
    /// SOCKS5 proxies are not passed to mpv because mpv does not support them
    /// via `--http-proxy`; they are silently skipped here and only take effect
    /// for etlp's own HTTP requests (Emby/Jellyfin API, Trakt, Bangumi).
    pub http_proxy: Option<String>,
    /// Configured static IPC socket path (dev config
    /// `mpv_input_ipc_server`). `None` or blank means an auto-generated
    /// unique endpoint. When [`Self::ipc_path`] is also set it must
    /// carry this same path for the endpoint to count as static (see
    /// `resolve_ipc`); a differing claimed path wins and is treated as
    /// pre-claimed/unique.
    pub static_ipc: Option<String>,
    /// Event handler forwarded to [`MpvClient`].
    pub event_handler: Option<EventHandler>,
    /// When set, `media_path` is a playlist file and playback starts at this
    /// index. `--force-media-title` / `--osd-playing-msg` are suppressed
    /// because titles come from the playlist's `#EXTINF` fields instead.
    pub playlist_start: Option<usize>,
    /// Pre-claimed IPC socket path (local deviation P2-4): the
    /// caller generated and claimed this path before spawn so a
    /// live-session collision is detected before a player exists,
    /// not after. `None` (or blank) keeps the static/generate
    /// behavior. A non-blank value is the endpoint actually used;
    /// unless it equals [`Self::static_ipc`] the caller asserts it is
    /// unique to this launch (see `resolve_ipc`).
    pub ipc_path: Option<std::path::PathBuf>,
    /// Write mpv's own log to this file.
    /// stdout/stderr → null handles terminal silence; the log file lets us
    /// inspect mpv internals without re-enabling terminal output.
    pub mpv_log_file: Option<std::path::PathBuf>,
}

// ── Command-line builder ──────────────────────────────────────────────────────

/// Lowercased executable file name (parent directories ignored).
fn exe_file_name_lower(path: &str) -> String {
    path.rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
        .to_lowercase()
}

/// Normalize a configured proxy address for mpv's `--http-proxy`, or
/// `None` when no proxy should be passed (blank, or a scheme mpv does
/// not support there).
///
/// Adoption validation (`etlp_config::normalize_proxy_input`) accepts
/// hand-edited forms — surrounding whitespace, an uppercase scheme, a
/// bare `host:port`, a trailing `/`, an empty string — but discards
/// the normalized value, and the reqwest consumers re-normalize on
/// their own (trim, empty-filter, `Url::parse` scheme folding). mpv
/// is the one consumer that cannot: it must apply the same
/// normalization here or a proxy that validates and works for API
/// requests silently does not reach the player (`HTTP://…` skipped
/// as an unknown scheme, `""` becoming `--http-proxy=http://`).
/// Only the scheme is folded; the authority (host case, userinfo) is
/// passed through verbatim.
fn mpv_http_proxy_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = match trimmed.split_once("://") {
        Some((scheme, rest)) => {
            let scheme = scheme.to_ascii_lowercase();
            if (scheme != "http" && scheme != "https") || rest.is_empty() {
                return None;
            }
            format!("{scheme}://{rest}")
        }
        None => format!("http://{trimmed}"),
    };
    let candidate = candidate.strip_suffix('/').unwrap_or(&candidate);
    // A bare `/` (rejected by adoption validation, but never emit a
    // hostless proxy URL if one reaches here) leaves no authority.
    let authority = candidate.split_once("://").map(|(_, rest)| rest)?;
    (!authority.is_empty()).then(|| candidate.to_owned())
}

/// Build the mpv argument list (without the executable path itself).
///
/// Pure function — easy to unit-test without spawning a process.
pub fn build_args(args: &LaunchArgs, ipc: &IpcPath) -> Vec<String> {
    let exe_name = exe_file_name_lower(&args.exe);
    let is_iina = exe_name.contains("iina");
    let is_mpvnet = exe_name.contains("mpvnet");
    let is_darwin = cfg!(target_os = "macos");

    // In playlist mode use --playlist=<file> so that --playlist-start=N
    // indexes into the expanded entries rather than the unexpanded sub-playlist.
    //
    // iina-cli is the exception: it opens media given as positional `[files]`
    // and treats a bare `--mpv-playlist=` as just an mpv option, so passing the
    // playlist that way launches IINA with no file to open (no window). The
    // playlist path is therefore passed positionally for iina — mpv still
    // auto-detects the `.m3u8` as a playlist and honors `--playlist-start`.
    let positional_media = is_iina || args.playlist_start.is_none();
    let mut cmd: Vec<String> = if positional_media {
        Vec::new()
    } else {
        vec![format!("--playlist={}", args.media_path)]
    };

    if args.sub.none {
        cmd.push("--sid=no".to_owned());
    } else if let Some(idx) = args.sub.inner_index {
        cmd.push(format!("--sid={idx}"));
    }
    if let Some(idx) = args.audio_inner_index {
        cmd.push(format!("--aid={idx}"));
    }
    // Fixed Tsukimi UA so stream/subtitle fetches present the same
    // client as the API identity; do not drop or make configurable.
    cmd.push(format!("--user-agent={}", etlp_core::UA_KISEKI));
    if let Some(sub) = &args.sub.external
        && !is_iina
        && !is_mpvnet
    {
        cmd.push(format!("--sub-files-toggle={sub}"));
        // iina + !mount_disk needs save_sub_file; deferred to server layer.
    }

    // In playlist mode titles come from #EXTINF; suppress the static overrides.
    if args.playlist_start.is_none() && (!args.mount_disk_mode || !is_iina) {
        cmd.push(format!("--force-media-title={}", args.media_title));
        cmd.push(format!("--osd-playing-msg={}", args.media_title));
    }

    if let Some(n) = args.playlist_start {
        cmd.push(format!("--playlist-start={n}"));
    }

    cmd.push("--force-window=immediate".into());
    if !args.mount_disk_mode
        && let Some(proxy) = &args.http_proxy
    {
        match mpv_http_proxy_url(proxy) {
            Some(proxy_url) => {
                tracing::debug!(proxy = %proxy_url, "mpv: --http-proxy set");
                cmd.push(format!("--http-proxy={proxy_url}"));
            }
            None if !proxy.trim().is_empty() => {
                tracing::debug!(
                    proxy = %proxy,
                    "mpv: proxy scheme not supported by --http-proxy, skipping"
                );
            }
            None => {}
        }
    }

    // In multi-episode playlist mode, passing `--start` on mpv's CLI pollutes
    // subsequent playlist items because mpv saves it as a persistent option.
    // A single-entry initial `.m3u8` (`playlist_start == Some(0)` with
    // `is_multiple_episodes == false`) still passes `--start` for immediate
    // resume; the server clears `options/start` once the first frame opens.
    // Also skipped for iina in disk mode.
    if let Some(sec) = args.start_sec
        && !args.is_multiple_episodes
        && args.playlist_start.is_none_or(|n| n == 0)
        && !(is_iina && args.mount_disk_mode)
    {
        cmd.push(format!("--start={sec}"));
    }

    if is_darwin {
        cmd.push("--focus-on=open".into());
    }

    let ipc_str = ipc.path.to_string_lossy();
    cmd.push(format!("--input-ipc-server={ipc_str}"));
    cmd.push("--script-opts-append=autoload-disabled=yes".into());
    // Emby/etlp owns playback progress; prevent mpv's watch_later from
    // overriding the start position or accumulating stale stream entries.
    cmd.push("--resume-playback=no".into());
    cmd.push("--save-position-on-quit=no".into());
    // stdout/stderr are redirected to null at spawn time; the log file captures
    // mpv internals without --really-quiet which would suppress --log-file too.
    if let Some(ref log_file) = args.mpv_log_file {
        cmd.push(format!("--log-file={}", log_file.display()));
    }

    if args.fullscreen {
        cmd.push("--fullscreen=yes".into());
    }
    if args.disable_audio {
        cmd.push("--mute=yes".into());
    }
    if args.is_multiple_episodes {
        cmd.push("--pause".into());
    }

    // iina passes mpv args with a `--mpv-` prefix instead of `--`. Gated on the
    // exe name alone (not the OS): iina-cli only ships on macOS, so `is_iina` is
    // a sufficient and platform-independent signal — keeping the arg shape (and
    // these tests) deterministic everywhere.
    if is_iina {
        cmd = cmd
            .into_iter()
            .map(|s| {
                if s.starts_with("--") {
                    format!("--mpv-{}", s.trim_start_matches("--"))
                } else {
                    s
                }
            })
            .collect();

        // When iina-cli detects anything on stdin it auto-adds `--stdin`, and
        // IINA then opens `stdin` (an empty stream → "Failed to recognize file
        // format") instead of our file. Force it off. `--no-stdin` is an
        // iina-cli flag, not an mpv option, so it is added after the `--mpv-`
        // rewrite and must not carry that prefix.
        cmd.insert(0, "--no-stdin".into());
    }

    // Place positional media paths after all options. Only native `mpv`
    // supports POSIX `--` as an end-of-options terminator (`iina-cli` treats
    // `--` as a delimiter for mpv pass-through flags, and `mpv.net` ignores
    // bare `--`); `MpvHandle::spawn` additionally rejects leading-`-` paths
    // for all mpv-family players.
    if positional_media {
        if !is_iina && !is_mpvnet {
            cmd.push("--".into());
        }
        cmd.push(args.media_path.clone());
    }

    cmd
}

// ── Retry-connect ─────────────────────────────────────────────────────────────

/// Connect to the mpv IPC socket with exponential retry.
///
/// Delay sequence: `[0.05, 0.1, 0.15, 0.3, 0.5]` then `2.0` × 15 attempts.
pub async fn connect_with_retry(
    path: &std::path::Path,
    event_handler: Option<EventHandler>,
) -> Result<MpvClient, PlayerError> {
    const INITIAL_DELAYS_MS: &[u64] = &[50, 100, 150, 300, 500];
    const LONG_DELAY_MS: u64 = 2000;
    const LONG_RETRIES: usize = 15;

    let total_attempts = INITIAL_DELAYS_MS.len() + LONG_RETRIES;
    for attempt in 0..total_attempts {
        let delay_ms = INITIAL_DELAYS_MS
            .get(attempt)
            .copied()
            .unwrap_or(LONG_DELAY_MS);
        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        if let Ok(client) =
            MpvClient::connect(path, event_handler.clone()).await
        {
            return Ok(client);
        }
    }
    Err(PlayerError::ConnectTimeout)
}

// ── MpvHandle ─────────────────────────────────────────────────────────────────

/// Return `true` when `exe_path` is a wrapper/launcher whose spawned child PID
/// may differ from the process owning mpv's IPC endpoint.
fn is_launcher_exe(exe_path: &str) -> bool {
    let exe_name = exe_file_name_lower(exe_path);
    exe_name.contains("iina")
        || exe_name.contains("mpvnet")
        || exe_name == "mpv.com"
}

/// Kill and reap a spawned child. Only called on a positive identity
/// mismatch (the endpoint owner reported a different PID, or the child
/// already exited while the endpoint is live — in which case the kill is
/// a no-op and this merely reaps). Inconclusive handshakes (slow start,
/// missing `pid` property, connect timeout) must never kill a player that
/// would previously have played.
fn kill_and_reap(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Attempts for the `pid` handshake before failing open.
const PID_CHECK_ATTEMPTS: usize = 5;
/// Per-attempt bound: `MpvClient::command` has no timeout of its own, so a
/// slow-starting/wedged endpoint that accepts the connection but never
/// replies must not hang the spawn forever.
const PID_CHECK_ATTEMPT_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(1);
/// Delay between `pid` handshake attempts.
const PID_CHECK_RETRY_DELAY: std::time::Duration =
    std::time::Duration::from_millis(200);

/// Verify that the connected mpv instance is the process with
/// `expected_pid`, failing open when identity cannot be established.
///
/// Only a positively reported, different PID is an error
/// ([`PlayerError::PidMismatch`], which the caller treats as grounds to
/// kill the spawned child). Everything inconclusive — an old mpv without
/// a `pid` property, the property being unavailable while mpv is still
/// starting, a non-numeric reply, a query error, or a reply that never
/// arrives — is retried a bounded number of times and then allowed
/// through, preserving the pre-handshake behavior where such players
/// simply played. The static endpoint was already pre-checked for a live
/// owner before spawning, so failing open only leaves the narrow race
/// where another process claims the endpoint between that check and our
/// connect *and* withholds/misreports its PID.
async fn verify_mpv_pid(
    client: &MpvClient,
    expected_pid: u32,
) -> Result<(), PlayerError> {
    verify_mpv_pid_with(
        client,
        expected_pid,
        PID_CHECK_ATTEMPTS,
        PID_CHECK_ATTEMPT_TIMEOUT,
        PID_CHECK_RETRY_DELAY,
    )
    .await
}

/// [`verify_mpv_pid`] with explicit bounds, so tests need not wait out the
/// production retry schedule.
async fn verify_mpv_pid_with(
    client: &MpvClient,
    expected_pid: u32,
    attempts: usize,
    attempt_timeout: std::time::Duration,
    retry_delay: std::time::Duration,
) -> Result<(), PlayerError> {
    let attempts = attempts.max(1);
    let mut reason = "pid query not attempted";
    for attempt in 0..attempts {
        if attempt > 0 {
            tokio::time::sleep(retry_delay).await;
        }
        // Dropping the command future on timeout leaves its pending entry
        // in the client until a late reply or disconnect clears it; the
        // bounded attempt count bounds that residue too.
        match tokio::time::timeout(
            attempt_timeout,
            client.command("get_property", &[json!("pid")]),
        )
        .await
        {
            Ok(Ok(Some(value))) => match value.as_u64() {
                Some(actual) if actual == u64::from(expected_pid) => {
                    return Ok(());
                }
                Some(actual) => {
                    return Err(PlayerError::PidMismatch {
                        expected: expected_pid,
                        actual,
                    });
                }
                None => reason = "pid property was not an unsigned integer",
            },
            // "property unavailable": mpv may still be starting; retry.
            Ok(Ok(None)) => reason = "pid property unavailable",
            // Old mpv without a `pid` property: definitive, retrying
            // cannot help. Fail open immediately instead of delaying
            // every launch.
            Ok(Err(ClientError::Mpv(err))) if err.0 == "property not found" => {
                tracing::warn!(
                    expected_pid,
                    "mpv has no pid property (old version?); \
                     skipping IPC identity check"
                );
                return Ok(());
            }
            // A dead connection cannot heal by retrying on the same
            // client, and it is not evidence the endpoint belongs to
            // another process. Fail open; the manager's loops observe
            // the dead IPC from here.
            Ok(Err(ClientError::Disconnected | ClientError::Io(_))) => {
                tracing::warn!(
                    expected_pid,
                    "mpv IPC disconnected during pid check; \
                     proceeding without identity verification"
                );
                return Ok(());
            }
            Ok(Err(ClientError::Mpv(_))) => {
                reason = "pid query returned an mpv error";
            }
            Ok(Err(ClientError::Json(_))) => {
                reason = "pid query failed to encode";
            }
            Err(_elapsed) => reason = "pid query timed out",
        }
    }
    tracing::warn!(
        expected_pid,
        attempts,
        reason,
        "mpv pid check inconclusive; proceeding without identity \
         verification (fail-open)"
    );
    Ok(())
}

/// A running mpv instance: spawned OS process + live IPC connection.
pub struct MpvHandle {
    /// The IPC client — use directly for raw commands not covered by the typed API.
    pub client: MpvClient,
    /// The child process handle.  `None` in unit tests / when constructed without spawn.
    child: Option<std::process::Child>,
    /// True when the executable is iina-cli (macOS mpv front-end).
    pub is_iina: bool,
    /// True when the executable is mpvnet (Windows mpv front-end).
    pub is_mpvnet: bool,
    /// Path to the IPC socket / named pipe.
    pub ipc_path: std::path::PathBuf,
}

impl MpvHandle {
    /// Start mpv and return a connected handle.
    ///
    /// Spawns the process, waits for the IPC socket to appear (with retry),
    /// and sends the `etlp-cmd-pipe` script message that some companion Lua
    /// scripts use. Chapter injection is handled asynchronously after
    /// `file-loaded` by `PlayerManager`.
    pub async fn spawn(args: LaunchArgs) -> Result<Self, PlayerError> {
        crate::executable::validate_media_path(&args.media_path)?;
        // Single source of truth for the endpoint and both gates below:
        // resolve once (blank = absent, claimed path wins, static only
        // when the actual endpoint is the configured one), then key
        // every check off the resolution — never off a raw field that
        // may not describe the endpoint actually handed to mpv.
        let resolved =
            resolve_ipc(args.ipc_path.as_deref(), args.static_ipc.as_deref());
        let ipc = &resolved.ipc;
        // An explicitly supplied endpoint may still be owned by an mpv
        // from a previous Kiseki process (mpv intentionally survives
        // restarts). Reject an already-live endpoint before spawning so
        // launcher exes (IINA, mpv.net, mpv.com), whose child PID cannot
        // be compared with the endpoint owner's PID, do not hijack an
        // older player. Recorded residual (accepted): the check is a
        // single connect; a Windows pipe whose instances are all busy
        // fails it with ERROR_PIPE_BUSY and is let through, so a second
        // mpv may contend for the same pipe name. Pre-existing static
        // behaviour; needs real-device pipe semantics before tightening.
        // No fallback to a generated endpoint: see
        // `PlayerError::IpcEndpointInUse`.
        if resolved.needs_live_owner_check()
            && MpvClient::connect(&ipc.path, None).await.is_ok()
        {
            return Err(PlayerError::IpcEndpointInUse(
                ipc.path.display().to_string(),
            ));
        }
        let cmd_args = build_args(&args, ipc);
        let mut child = std::process::Command::new(&args.exe)
            .args(&cmd_args)
            // Detach stdin too: an inherited stdin makes iina-cli believe a file
            // is being piped in and open `stdin` instead of our media file.
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()?;

        let exe_name = exe_file_name_lower(&args.exe);
        let is_iina = exe_name.contains("iina");
        let is_mpvnet = exe_name.contains("mpvnet");
        // iina-cli / mpv.net / mpv.com are launchers: they may hand off to
        // another process (IINA app / mpv.exe) whose PID owns the IPC endpoint
        // and may exit themselves, so their child PID cannot be compared with
        // mpv's reported pid. Generated IPC paths are globally unique, so
        // skipping the PID handshake for these launchers cannot reconnect an
        // old player.
        let is_launcher = is_launcher_exe(&args.exe);

        let client =
            match connect_with_retry(&ipc.path, args.event_handler.clone())
                .await
            {
                Ok(client) => client,
                Err(err) => {
                    // A connect timeout is not an identity mismatch: a
                    // slow-starting mpv may still come up and play, as it
                    // did before the handshake existed. Never kill it;
                    // only reap if it already exited so no zombie is
                    // left behind.
                    let _ = child.try_wait();
                    return Err(err);
                }
            };

        // For generated/pre-claimed IPC paths uniqueness already guarantees
        // we cannot attach to an older player, and wrappers/shims may spawn
        // the real mpv as a child with a different PID — PID-checking those
        // shapes would false-kill a healthy player, so only a resolved
        // static endpoint (actual endpoint == configured one) is checked,
        // and only for non-launcher processes. Static endpoints were also
        // pre-checked for an existing owner above. The check fails open on
        // anything inconclusive (old mpv without `pid`, slow start); the
        // child is killed only on a positive mismatch.
        let needs_pid_check = resolved.needs_pid_check(is_launcher);
        if needs_pid_check {
            match child.try_wait() {
                // The endpoint is live but our child is gone, so the
                // owner positively is not the process we spawned.
                Ok(Some(_)) => {
                    kill_and_reap(&mut child);
                    return Err(PlayerError::ChildExited);
                }
                Ok(None) => {}
                // Inconclusive, not a mismatch: let the pid check decide.
                Err(err) => {
                    tracing::warn!(
                        error = %err,
                        "could not poll spawned mpv child; \
                         falling through to pid check"
                    );
                }
            }
            if let Err(err) = verify_mpv_pid(&client, child.id()).await {
                kill_and_reap(&mut child);
                return Err(err);
            }
        }

        let handle = Self {
            client,
            child: Some(child),
            is_iina,
            is_mpvnet,
            ipc_path: ipc.path.clone(),
        };

        // Notify companion Lua scripts of the IPC pipe path.
        let pipe_str = ipc.path.to_string_lossy();
        handle
            .client
            .command(
                "script-message",
                &[json!("etlp-cmd-pipe"), json!(pipe_str.as_ref())],
            )
            .await
            .ok(); // non-fatal; no Lua script may be loaded

        Ok(handle)
    }

    /// Construct a handle from an existing IPC client without an owned child process
    /// (e.g. when reconnecting to an orphaned player after a service restart).
    #[must_use]
    pub fn from_client(
        client: MpvClient,
        is_iina: bool,
        is_mpvnet: bool,
        ipc_path: std::path::PathBuf,
    ) -> Self {
        Self {
            client,
            child: None,
            is_iina,
            is_mpvnet,
            ipc_path,
        }
    }

    /// Check whether the child process has already exited.
    ///
    /// Returns `None` when there is no child (test / externally-managed handle).
    pub fn try_wait(
        &mut self,
    ) -> Option<std::io::Result<Option<std::process::ExitStatus>>> {
        self.child.as_mut().map(std::process::Child::try_wait)
    }

    /// OS process id of the spawned mpv process.
    ///
    /// Returns `None` for test / externally-managed handles with no child.
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(std::process::Child::id)
    }
}

impl Drop for MpvHandle {
    fn drop(&mut self) {
        // Reap only an already-exited child. A still-running mpv is left
        // orphaned on purpose: it must survive etlp restarts so
        // `recover_active_sessions` can reconnect to it.
        if let Some(child) = self.child.as_mut() {
            let _ = child.try_wait();
        }
    }
}

// ── High-level command helpers ────────────────────────────────────────────────

impl MpvHandle {
    // ── Properties ────────────────────────────────────────────────────────────

    /// Current playback position in seconds, or `None` when mpv has not yet
    /// started playing (property unavailable).
    pub async fn time_pos(&self) -> Result<Option<f64>, PlayerError> {
        let v = self
            .client
            .command("get_property", &[json!("time-pos")])
            .await?;
        Ok(v.and_then(|x| x.as_f64()))
    }

    /// Media title as mpv sees it (may differ from the forced title).
    pub async fn media_title(&self) -> Result<Option<String>, PlayerError> {
        let v = self
            .client
            .command("get_property", &[json!("media-title")])
            .await?;
        Ok(v.and_then(|x| x.as_str().map(str::to_owned)))
    }

    /// Playback speed multiplier.
    pub async fn speed(&self) -> Result<Option<f64>, PlayerError> {
        let v = self
            .client
            .command("get_property", &[json!("speed")])
            .await?;
        Ok(v.and_then(|x| x.as_f64()))
    }

    /// Total media duration in seconds.
    pub async fn duration(&self) -> Result<Option<f64>, PlayerError> {
        let v = self
            .client
            .command("get_property", &[json!("duration")])
            .await?;
        Ok(v.and_then(|x| x.as_f64()))
    }

    /// Whether the player has reached the end of the file.
    pub async fn eof_reached(&self) -> Result<Option<bool>, PlayerError> {
        let v = self
            .client
            .command("get_property", &[json!("eof-reached")])
            .await?;
        Ok(v.and_then(|x| x.as_bool()))
    }

    /// The current chapter index (0-based), or `None` when unavailable.
    pub async fn chapter_index(&self) -> Result<Option<i64>, PlayerError> {
        let v = self
            .client
            .command("get_property", &[json!("chapter")])
            .await?;
        Ok(v.and_then(|x| x.as_i64()))
    }

    /// The current chapter list.
    pub async fn chapter_list(&self) -> Result<Vec<Chapter>, PlayerError> {
        let v = self
            .client
            .command("get_property", &[json!("chapter-list")])
            .await?;
        match v {
            // Property unavailable and explicit null mean the same:
            // no chapters (yet).
            None | Some(serde_json::Value::Null) => Ok(Vec::new()),
            Some(val) => Ok(serde_json::from_value(val)?),
        }
    }

    // ── Mutating commands ─────────────────────────────────────────────────────

    /// Pause or resume playback.
    pub async fn set_pause(&self, paused: bool) -> Result<(), PlayerError> {
        let val = if paused { "yes" } else { "no" };
        self.client
            .command("set", &[json!("pause"), json!(val)])
            .await?;
        Ok(())
    }

    /// Inject a chapter list into the currently playing file.
    pub async fn set_chapter_list(
        &self,
        chapters: &[Chapter],
    ) -> Result<(), PlayerError> {
        let v = serde_json::to_value(chapters)?;
        self.client
            .command("set_property", &[json!("chapter-list"), v])
            .await?;
        Ok(())
    }

    /// Skip to the next chapter (add 1 to the chapter index).
    ///
    /// Used by the intro-skip logic to jump past an `Opening` chapter.
    pub async fn advance_chapter(&self) -> Result<(), PlayerError> {
        self.client
            .command("add", &[json!("chapter"), json!(1i64)])
            .await?;
        Ok(())
    }

    /// Set an arbitrary mpv property by name.
    pub async fn set_property_value(
        &self,
        name: &str,
        value: Value,
    ) -> Result<(), PlayerError> {
        self.client
            .command("set_property", &[json!(name), value])
            .await?;
        Ok(())
    }

    /// Reset the `start` option to "none" across options and start property so
    /// that an initial `--start` flag does not pollute subsequent playlist
    /// entries.
    pub async fn reset_start_option(&self) -> Result<(), PlayerError> {
        let _ = self
            .set_property_value("options/start", json!("none"))
            .await;
        self.set_property_value("start", json!("none")).await
    }

    // ── Playlist ──────────────────────────────────────────────────────────────

    /// Detect whether mpv supports the new `loadfile` command format (≥ 0.38).
    ///
    /// The new format includes an `index` argument between the mode and the
    /// options argument.  Cache the result and pass it to [`Self::loadfile`].
    pub async fn detect_new_loadfile_format(&self) -> bool {
        detect_new_loadfile_format_client(&self.client).await
    }

    /// Add or replace a file in mpv's playlist.
    ///
    /// `new_format`: pass the result of [`Self::detect_new_loadfile_format`],
    /// cached after the first call.  When `false`, the `index` argument is
    /// omitted (old mpv compat).
    pub async fn loadfile(
        &self,
        path: &str,
        mode: LoadMode,
        opts: &LoadOptions,
        new_format: bool,
    ) -> Result<(), PlayerError> {
        loadfile_client(&self.client, path, mode, opts, new_format).await
    }

    /// Jump to a playlist index.
    pub async fn playlist_play_index(
        &self,
        index: i64,
    ) -> Result<(), PlayerError> {
        self.client
            .command("playlist-play-index", &[json!(index)])
            .await?;
        Ok(())
    }

    /// Step to the previous playlist entry.
    pub async fn playlist_prev(&self) -> Result<(), PlayerError> {
        self.client.command("playlist-prev", &[]).await?;
        Ok(())
    }

    /// Step to the next playlist entry.
    pub async fn playlist_next(&self) -> Result<(), PlayerError> {
        self.client.command("playlist-next", &[]).await?;
        Ok(())
    }

    /// Retrieve mpv's current playlist.
    pub async fn get_playlist(
        &self,
    ) -> Result<Vec<MpvPlaylistEntry>, PlayerError> {
        let val = self
            .client
            .command("get_property", &[json!("playlist")])
            .await?;
        match val {
            None | Some(serde_json::Value::Null) => Ok(Vec::new()),
            Some(v) => {
                let entries: Vec<MpvPlaylistEntry> = serde_json::from_value(v)?;
                Ok(entries)
            }
        }
    }

    /// Move the playlist entry at `from` to position `to`.
    pub async fn playlist_move(
        &self,
        from: i64,
        to: i64,
    ) -> Result<(), PlayerError> {
        self.client
            .command("playlist-move", &[json!(from), json!(to)])
            .await?;
        Ok(())
    }

    /// Remove the playlist entry at `index`.
    pub async fn playlist_remove(&self, index: i64) -> Result<(), PlayerError> {
        self.client
            .command("playlist-remove", &[json!(index)])
            .await?;
        Ok(())
    }

    // ── Misc ─────────────────────────────────────────────────────────────────

    /// Expand mpv property references in `expr` and return the result.
    pub async fn expand_text(
        &self,
        expr: &str,
    ) -> Result<Option<String>, PlayerError> {
        let v = self.client.command("expand-text", &[json!(expr)]).await?;
        Ok(v.and_then(|x| x.as_str().map(str::to_owned)))
    }

    /// Send a `script-message` command to all loaded Lua/JS scripts.
    pub async fn script_message(
        &self,
        args: &[&str],
    ) -> Result<(), PlayerError> {
        let json_args: Vec<Value> = args.iter().map(|s| json!(*s)).collect();
        self.client.command("script-message", &json_args).await?;
        Ok(())
    }
}

/// Detect whether mpv supports the new `loadfile` command format (≥ 0.38)
/// using a bare [`MpvClient`].
///
/// The new format includes an `index` argument between `flags` and `options`.
pub async fn detect_new_loadfile_format_client(client: &MpvClient) -> bool {
    let result = client
        .command("get_property", &[json!("command-list")])
        .await;
    match result {
        Ok(Some(val)) => {
            let cmds = match val.as_array() {
                Some(a) => a,
                None => return false,
            };
            cmds.iter().any(|c| {
                c.get("name").and_then(Value::as_str) == Some("loadfile")
                    && c.get("args").and_then(Value::as_array).is_some_and(
                        |args| {
                            args.iter().any(|a| {
                                a.get("name").and_then(Value::as_str)
                                    == Some("index")
                            })
                        },
                    )
            })
        }
        _ => false,
    }
}

/// Add or replace a file in mpv's playlist using a bare [`MpvClient`].
///
/// Passes `options` as a JSON object via [`LoadOptions::to_ipc_value`] so
/// titles containing commas or quotes are never truncated or mangled.
pub async fn loadfile_client(
    client: &MpvClient,
    path: &str,
    mode: LoadMode,
    opts: &LoadOptions,
    new_format: bool,
) -> Result<(), PlayerError> {
    let mut args: Vec<Value> = vec![json!(path), json!(mode.as_str())];
    if new_format {
        // Index -1: append/replace position, never insert.
        args.push(json!(-1));
    }
    if let Some(opts_val) = opts.to_ipc_value() {
        args.push(opts_val);
    }
    client.command("loadfile", &args).await?;
    Ok(())
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt as _, BufReader};

    // ── test helpers ──────────────────────────────────────────────────────────

    /// Create a `MpvHandle` backed by a `tokio::io::duplex()` pair.
    fn make_handle() -> (MpvHandle, tokio::io::DuplexStream) {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (r, w) = tokio::io::split(client_io);
        let client = MpvClient::from_halves(Box::new(r), Box::new(w), None);
        let handle = MpvHandle {
            client,
            child: None,
            is_iina: false,
            is_mpvnet: false,
            ipc_path: std::path::PathBuf::from("/tmp/test.pipe"),
        };
        (handle, server_io)
    }

    /// Drive the server side: read `count` requests, call `handler(req)` for
    /// each, and send back `{request_id, error: "success", data: <handler result>}`.
    async fn serve_n(
        server: tokio::io::DuplexStream,
        count: usize,
        handler: impl Fn(Value) -> Value + Send + 'static,
    ) {
        serve_n_raw(
            server,
            count,
            move |req| json!({"error": "success", "data": handler(req)}),
        )
        .await;
    }

    /// Like [`serve_n`], but `handler` returns the full response object
    /// (minus `request_id`, which is filled in), so tests can reply with
    /// mpv error strings.
    async fn serve_n_raw(
        server: tokio::io::DuplexStream,
        count: usize,
        handler: impl Fn(Value) -> Value + Send + 'static,
    ) {
        tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(server);
            let mut reader = BufReader::new(r);
            for _ in 0..count {
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                    break;
                }
                let req: Value =
                    serde_json::from_str(line.trim_end_matches('\n'))
                        .expect("parse");
                let id =
                    req.get("request_id").and_then(Value::as_u64).expect("id");
                let mut resp = handler(req);
                resp.as_object_mut()
                    .expect("response object")
                    .insert("request_id".into(), json!(id));
                let mut bytes = serde_json::to_vec(&resp).expect("encode");
                bytes.push(b'\n');
                w.write_all(&bytes).await.expect("write");
            }
        });
    }

    /// Handler replying with `replies` in order, one per request.
    fn sequence_handler(
        replies: Vec<Value>,
    ) -> impl Fn(Value) -> Value + Send + 'static {
        let replies =
            Arc::new(Mutex::new(std::collections::VecDeque::from(replies)));
        move |_| {
            replies
                .lock()
                .expect("lock")
                .pop_front()
                .expect("more requests than scripted replies")
        }
    }

    // ── IpcPath ───────────────────────────────────────────────────────────────

    #[test]
    fn ipc_path_generates_unique_paths() {
        let a = IpcPath::generate();
        let b = IpcPath::generate();
        assert_ne!(a.path, b.path);
    }

    #[test]
    fn ipc_path_many_generates_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..256 {
            let path = IpcPath::generate().path;
            assert!(seen.insert(path.clone()), "duplicate IPC path: {path:?}");
        }
    }

    #[test]
    fn ipc_path_includes_pid() {
        let p = IpcPath::generate();
        let s = p.path.to_string_lossy();
        let pid = std::process::id().to_string();
        assert!(s.contains(&format!("_{pid}_")), "path {s} lacks pid {pid}");
    }

    #[cfg(unix)]
    #[test]
    fn ipc_path_unix_format() {
        let p = IpcPath::generate();
        let s = p.path.to_string_lossy();
        assert!(s.starts_with("/tmp/pipe_name_"));
        assert!(s.ends_with(".pipe"));
        // Must fit in sockaddr_un's short path limit with room to spare.
        assert!(s.len() < 100, "unix IPC path too long: {s}");
    }

    #[cfg(windows)]
    #[test]
    fn ipc_path_windows_format() {
        let p = IpcPath::generate();
        let s = p.path.to_string_lossy();
        assert!(s.starts_with(r"\\.\pipe\pipe_name_"));
        assert!(!s.contains('/'));
    }

    // ── Endpoint resolution (single source for both spawn gates) ─────────────

    #[test]
    fn resolve_ipc_blank_static_means_generated() {
        // `mpv_input_ipc_server = ""` verbatim would be
        // `--input-ipc-server=`: mpv with no IPC, ~31s of connect
        // retries, no progress. Blank must mean auto-generated.
        for blank in ["", "   ", " \t "] {
            let r = resolve_ipc(None, Some(blank));
            assert_eq!(r.kind, IpcEndpointKind::Generated, "blank {blank:?}");
            assert!(!is_blank_path(&r.ipc.path));
            assert!(!r.needs_live_owner_check());
            assert!(!r.needs_pid_check(false));
        }
        let r = resolve_ipc(None, None);
        assert_eq!(r.kind, IpcEndpointKind::Generated);
    }

    #[test]
    fn resolve_ipc_blank_claimed_falls_through_to_static() {
        // A blank claimed path must not shadow a real static endpoint
        // (previously the blank won and mpv got no IPC).
        for blank in ["", "  "] {
            let r = resolve_ipc(
                Some(std::path::Path::new(blank)),
                Some("/tmp/static.sock"),
            );
            assert_eq!(r.kind, IpcEndpointKind::Static);
            assert_eq!(
                r.ipc.path,
                std::path::PathBuf::from("/tmp/static.sock")
            );
            assert!(r.needs_live_owner_check());
            assert!(r.needs_pid_check(false));
            assert!(!r.needs_pid_check(true), "launchers skip PID check");
        }
        // Both blank: generated, never the blank string.
        let r = resolve_ipc(Some(std::path::Path::new("")), Some(""));
        assert_eq!(r.kind, IpcEndpointKind::Generated);
        assert!(!is_blank_path(&r.ipc.path));
    }

    #[test]
    fn resolve_ipc_static_only_and_claimed_equal_static() {
        let r = resolve_ipc(None, Some("/tmp/static.sock"));
        assert_eq!(r.kind, IpcEndpointKind::Static);
        assert_eq!(r.ipc.path, std::path::PathBuf::from("/tmp/static.sock"));

        // The normal play-chain shape: static path claimed up front and
        // passed in both fields.
        let r = resolve_ipc(
            Some(std::path::Path::new("/tmp/static.sock")),
            Some("/tmp/static.sock"),
        );
        assert_eq!(r.kind, IpcEndpointKind::Static);
        assert!(r.needs_live_owner_check());
        assert!(r.needs_pid_check(false));
    }

    #[test]
    fn resolve_ipc_claimed_only_is_preclaimed_but_owner_checked() {
        // Normal generated-claimed shape — and also the former bypass
        // shape (a shared/static path passed only via `ipc_path`): the
        // live-owner check must apply either way so a surviving mpv can
        // never be hijacked, while the PID check must not (wrapper/shim
        // child PIDs legitimately differ).
        let r =
            resolve_ipc(Some(std::path::Path::new("/tmp/claimed.sock")), None);
        assert_eq!(r.kind, IpcEndpointKind::Preclaimed);
        assert_eq!(r.ipc.path, std::path::PathBuf::from("/tmp/claimed.sock"));
        assert!(r.needs_live_owner_check());
        assert!(!r.needs_pid_check(false));

        // Blank static does not turn a claimed path static.
        let r = resolve_ipc(
            Some(std::path::Path::new("/tmp/claimed.sock")),
            Some(""),
        );
        assert_eq!(r.kind, IpcEndpointKind::Preclaimed);
        assert!(r.needs_live_owner_check());
        assert!(!r.needs_pid_check(false));
    }

    #[test]
    fn resolve_ipc_claimed_differing_from_static_wins_without_pid_check() {
        // Former false-kill shape: generated claimed endpoint plus an
        // unrelated configured static path. The claimed endpoint is the
        // actual one, so gates follow it — owner-checked, but no PID
        // check against a possibly-wrapper child.
        let r = resolve_ipc(
            Some(std::path::Path::new("/tmp/pipe_name_1_2_3.pipe")),
            Some("/tmp/static.sock"),
        );
        assert_eq!(r.kind, IpcEndpointKind::Preclaimed);
        assert_eq!(
            r.ipc.path,
            std::path::PathBuf::from("/tmp/pipe_name_1_2_3.pipe")
        );
        assert!(r.needs_live_owner_check());
        assert!(!r.needs_pid_check(false));
    }

    #[test]
    fn ipc_endpoint_in_use_error_is_actionable() {
        let msg = PlayerError::IpcEndpointInUse("/tmp/static.sock".into())
            .to_string();
        assert!(msg.contains("/tmp/static.sock"), "{msg}");
        assert!(msg.contains("close that mpv"), "{msg}");
        assert!(msg.contains("dev.mpv_input_ipc_server"), "{msg}");
        assert!(msg.contains("auto-generated"), "{msg}");
        assert!(msg.contains("retry"), "{msg}");
    }

    /// Bind a real Unix socket so the live-owner gate sees an occupied
    /// endpoint; returns the listener (keep alive) and its path.
    #[cfg(unix)]
    fn occupied_endpoint()
    -> (std::os::unix::net::UnixListener, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "etlp-occupied-{}-{}.sock",
            std::process::id(),
            NEXT_INSTANCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_file(&path);
        let listener =
            std::os::unix::net::UnixListener::bind(&path).expect("bind socket");
        (listener, path)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_refuses_occupied_static_endpoint_before_spawning() {
        let (_listener, path) = occupied_endpoint();
        let mut args = default_launch();
        // Gate fires before spawn, so the exe is never executed.
        args.exe = "/nonexistent/mpv".into();
        args.static_ipc = Some(path.to_string_lossy().into_owned());
        let err = match MpvHandle::spawn(args).await {
            Ok(_) => panic!("occupied static endpoint must refuse"),
            Err(e) => e,
        };
        assert!(
            matches!(&err, PlayerError::IpcEndpointInUse(p) if p == &path.display().to_string()),
            "unexpected error: {err}"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_refuses_occupied_claimed_endpoint_without_static() {
        // Former bypass: endpoint supplied only via `ipc_path` skipped
        // the live-owner gate entirely and would hijack the owner.
        let (_listener, path) = occupied_endpoint();
        let mut args = default_launch();
        args.exe = "/nonexistent/mpv".into();
        args.ipc_path = Some(path.clone());
        args.static_ipc = None;
        let err = match MpvHandle::spawn(args).await {
            Ok(_) => panic!("occupied claimed endpoint must refuse"),
            Err(e) => e,
        };
        assert!(
            matches!(&err, PlayerError::IpcEndpointInUse(p) if p == &path.display().to_string()),
            "unexpected error: {err}"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_gate_checks_actual_claimed_endpoint_not_static_field() {
        // Claimed (actual) endpoint occupied, configured static field
        // pointing elsewhere: the gate must check the actual endpoint.
        let (_listener, path) = occupied_endpoint();
        let mut args = default_launch();
        args.exe = "/nonexistent/mpv".into();
        args.ipc_path = Some(path.clone());
        args.static_ipc = Some("/tmp/etlp-not-the-actual-endpoint.sock".into());
        let err = match MpvHandle::spawn(args).await {
            Ok(_) => panic!("occupied actual endpoint must refuse"),
            Err(e) => e,
        };
        assert!(
            matches!(&err, PlayerError::IpcEndpointInUse(p) if p == &path.display().to_string()),
            "unexpected error: {err}"
        );
        let _ = std::fs::remove_file(&path);
    }

    // ── PID verification ──────────────────────────────────────────────────────

    #[tokio::test]
    async fn verify_mpv_pid_accepts_matching_pid() {
        let (handle, server) = make_handle();
        serve_n(server, 1, |_| json!(4242)).await;
        verify_mpv_pid(&handle.client, 4242)
            .await
            .expect("matching pid must pass");
    }

    #[tokio::test]
    async fn verify_mpv_pid_rejects_mismatched_pid() {
        let (handle, server) = make_handle();
        serve_n(server, 1, |_| json!(1111)).await;
        let err = verify_mpv_pid(&handle.client, 4242)
            .await
            .expect_err("mismatched pid must be rejected");
        assert!(matches!(
            err,
            PlayerError::PidMismatch {
                expected: 4242,
                actual: 1111
            }
        ));
    }

    /// Fast bounds for the fail-open tests: 3 attempts, 50 ms each.
    async fn verify_pid_fast(
        client: &MpvClient,
        expected_pid: u32,
    ) -> Result<(), PlayerError> {
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            verify_mpv_pid_with(
                client,
                expected_pid,
                3,
                std::time::Duration::from_millis(50),
                std::time::Duration::from_millis(1),
            ),
        )
        .await
        .expect("pid check must stay bounded")
    }

    #[tokio::test]
    async fn verify_mpv_pid_fails_open_when_pid_unavailable() {
        // `null` data on every attempt (property never becomes readable):
        // inconclusive, not a mismatch — the player must not be killed.
        let (handle, server) = make_handle();
        serve_n(server, 3, |_| json!(null)).await;
        verify_pid_fast(&handle.client, 4242)
            .await
            .expect("unavailable pid must fail open");
    }

    #[tokio::test]
    async fn verify_mpv_pid_fails_open_on_property_unavailable_error() {
        let (handle, server) = make_handle();
        serve_n_raw(
            server,
            3,
            |_| json!({"error": "property unavailable", "data": null}),
        )
        .await;
        verify_pid_fast(&handle.client, 4242)
            .await
            .expect("property unavailable must fail open");
    }

    #[tokio::test]
    async fn verify_mpv_pid_fails_open_immediately_without_pid_property() {
        // Old mpv: `pid` does not exist. Definitive — exactly one query,
        // no retry delay on every launch.
        let (handle, server) = make_handle();
        let queries = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&queries);
        serve_n_raw(server, 3, move |_| {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            json!({"error": "property not found", "data": null})
        })
        .await;
        verify_pid_fast(&handle.client, 4242)
            .await
            .expect("missing pid property must fail open");
        assert_eq!(
            queries.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "property not found must not be retried"
        );
    }

    #[tokio::test]
    async fn verify_mpv_pid_retries_until_slow_start_reports_matching_pid() {
        let (handle, server) = make_handle();
        serve_n_raw(
            server,
            3,
            sequence_handler(vec![
                json!({"error": "property unavailable", "data": null}),
                json!({"error": "success", "data": null}),
                json!({"error": "success", "data": 4242}),
            ]),
        )
        .await;
        verify_pid_fast(&handle.client, 4242)
            .await
            .expect("pid appearing after retries must pass");
    }

    #[tokio::test]
    async fn verify_mpv_pid_retries_then_rejects_mismatched_pid() {
        // Retrying an inconclusive reply must not weaken the check: once
        // a real PID shows up and differs, it is still rejected.
        let (handle, server) = make_handle();
        serve_n_raw(
            server,
            2,
            sequence_handler(vec![
                json!({"error": "property unavailable", "data": null}),
                json!({"error": "success", "data": 1111}),
            ]),
        )
        .await;
        let err = verify_pid_fast(&handle.client, 4242)
            .await
            .expect_err("mismatched pid after retry must be rejected");
        assert!(matches!(
            err,
            PlayerError::PidMismatch {
                expected: 4242,
                actual: 1111
            }
        ));
    }

    #[tokio::test]
    async fn verify_mpv_pid_fails_open_on_non_numeric_pid() {
        let (handle, server) = make_handle();
        serve_n(server, 3, |_| json!("4242")).await;
        verify_pid_fast(&handle.client, 4242)
            .await
            .expect("non-numeric pid must fail open");
    }

    #[tokio::test]
    async fn verify_mpv_pid_fails_open_when_reply_never_arrives() {
        // Endpoint accepts and reads but never replies (slow start /
        // wedged): the check must time out bounded, not hang the spawn.
        let (handle, server) = make_handle();
        tokio::spawn(async move {
            let (r, _w) = tokio::io::split(server);
            let mut reader = BufReader::new(r);
            let mut line = String::new();
            while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                line.clear();
            }
        });
        verify_pid_fast(&handle.client, 4242)
            .await
            .expect("unanswered pid query must fail open");
    }

    #[tokio::test]
    async fn verify_mpv_pid_fails_open_when_ipc_disconnected() {
        let (handle, server) = make_handle();
        drop(server);
        verify_pid_fast(&handle.client, 4242)
            .await
            .expect("disconnected IPC must fail open, not kill");
    }

    // ── Chapter ───────────────────────────────────────────────────────────────

    #[test]
    fn chapter_from_intro_complete() {
        let markers = IntroMarkers {
            start: Some(0),
            end: Some(90),
        };
        let chapters = Chapter::from_intro(&markers).expect("should build");
        assert_eq!(chapters.len(), 2);
        assert_eq!(chapters.first().map(|c| c.title.as_str()), Some("Opening"));
        assert_eq!(chapters.get(1).map(|c| c.time), Some(90.0));
    }

    #[test]
    fn chapter_from_intro_incomplete() {
        let markers = IntroMarkers {
            start: Some(0),
            end: None,
        };
        assert!(Chapter::from_intro(&markers).is_none());
    }

    // ── LoadOptions ───────────────────────────────────────────────────────────

    #[test]
    fn load_options_title_only() {
        let opts = LoadOptions {
            media_title: Some("Ep 1".into()),
            ..LoadOptions::default()
        };
        let s = opts.build();
        assert!(s.contains("force-media-title=\"Ep 1\""));
        assert!(s.contains("osd-playing-msg=\"Ep 1\""));
    }

    #[test]
    fn load_options_full() {
        let opts = LoadOptions {
            media_title: Some("Ep 2".into()),
            start_sec: Some(0.0),
            sub_file: Some("http://x/s.srt".into()),
            sub_inner_index: Some(3),
            chapters_file: Some("/tmp/chap.txt".into()),
            sub_file_prev: None,
        };
        let s = opts.build();
        assert!(s.contains("start=0"));
        assert!(s.contains("sub-file=http://x/s.srt"));
        assert!(s.contains("sid=3"));
        assert!(s.contains("chapters-file=\"/tmp/chap.txt\""));
    }

    #[test]
    fn load_options_sub_file_rotation() {
        let opts = LoadOptions {
            sub_file: Some("new.srt".into()),
            sub_file_prev: Some("main.srt".into()),
            ..LoadOptions::default()
        };
        let s = opts.build();
        assert!(s.contains("sub-files-remove=main.srt"));
        assert!(s.contains("sub-files-append=main.srt"));
        assert!(s.contains("sub-files-append=new.srt"));
    }

    #[test]
    fn load_options_empty() {
        let opts = LoadOptions::default();
        assert!(opts.build().is_empty());
    }

    // ── build_args ────────────────────────────────────────────────────────────

    fn default_launch() -> LaunchArgs {
        LaunchArgs {
            exe: "/usr/local/bin/mpv".into(),
            media_path: "http://x/v.mkv".into(),
            media_title: "Test Ep".into(),
            start_sec: Some(30.0),
            sub: Subtitle::default(),
            is_multiple_episodes: false,
            mount_disk_mode: false,
            intro: IntroMarkers::default(),
            fullscreen: false,
            disable_audio: false,
            audio_inner_index: None,
            http_proxy: None,
            static_ipc: None,
            event_handler: None,
            playlist_start: None,
            ipc_path: None,
            mpv_log_file: None,
        }
    }

    #[test]
    fn build_args_contains_required_flags() {
        let args = default_launch();
        let ipc = IpcPath::generate();
        let cmd = build_args(&args, &ipc);
        let flat = cmd.join(" ");
        assert!(flat.contains("http://x/v.mkv"));
        assert!(flat.contains("--force-media-title=Test Ep"));
        assert!(flat.contains("--start=30"));
        assert!(flat.contains("--input-ipc-server="));
        assert!(flat.contains("autoload-disabled=yes"));
        assert!(flat.contains("--resume-playback=no"));
        assert!(flat.contains("--save-position-on-quit=no"));
    }

    #[test]
    fn build_args_fullscreen_and_no_audio() {
        let mut args = default_launch();
        args.fullscreen = true;
        args.disable_audio = true;
        let ipc = IpcPath::generate();
        let cmd = build_args(&args, &ipc);
        let flat = cmd.join(" ");
        assert!(flat.contains("--fullscreen=yes"));
        assert!(flat.contains("--mute=yes"));
    }

    #[test]
    fn build_args_multiple_episodes_adds_pause_and_omits_cli_start() {
        let mut args = default_launch();
        args.is_multiple_episodes = true;
        let ipc = IpcPath::generate();
        let cmd = build_args(&args, &ipc);
        let flat = cmd.join(" ");
        assert!(flat.contains("--pause"));
        // CLI --start must be omitted so subsequent episodes are not polluted.
        assert!(!flat.contains("--start="));
    }

    #[test]
    fn build_args_playlist_start_omits_cli_start() {
        let mut args = default_launch();
        args.playlist_start = Some(2);
        let ipc = IpcPath::generate();
        let cmd = build_args(&args, &ipc);
        let flat = cmd.join(" ");
        assert!(!flat.contains("--start="));
    }

    #[test]
    fn build_args_single_entry_m3u8_keeps_cli_start_and_drops_title_override() {
        let mut args = default_launch();
        args.media_path = "/tmp/etlp_playlist_0_init.m3u8".into();
        args.playlist_start = Some(0);
        args.is_multiple_episodes = false;
        let ipc = IpcPath::generate();
        let cmd = build_args(&args, &ipc);
        let flat = cmd.join(" ");
        assert!(
            cmd.iter()
                .any(|s| s == "--playlist=/tmp/etlp_playlist_0_init.m3u8")
        );
        assert!(flat.contains("--playlist-start=0"));
        assert!(flat.contains("--start=30"));
        assert!(!flat.contains("--pause"));
        assert!(!flat.contains("--force-media-title="));
        assert!(!flat.contains("--osd-playing-msg="));
    }

    #[test]
    fn build_args_proxy_http_with_multiple_episodes_does_not_disable_cache() {
        let mut args = default_launch();
        args.is_multiple_episodes = true;
        // Full http:// URL
        args.http_proxy = Some("http://127.0.0.1:8080".into());
        let ipc = IpcPath::generate();
        let cmd = build_args(&args, &ipc);
        let flat = cmd.join(" ");
        assert!(flat.contains("--http-proxy=http://127.0.0.1:8080"));
        assert!(!flat.contains("--cache=no"));
    }

    #[test]
    fn build_args_proxy_bare_host_port_treated_as_http() {
        let mut args = default_launch();
        args.http_proxy = Some("127.0.0.1:8080".into());
        let ipc = IpcPath::generate();
        let cmd = build_args(&args, &ipc);
        let flat = cmd.join(" ");
        assert!(flat.contains("--http-proxy=http://127.0.0.1:8080"));
    }

    #[test]
    fn build_args_proxy_socks5_is_skipped_for_mpv() {
        let mut args = default_launch();
        args.http_proxy = Some("socks5://127.0.0.1:1080".into());
        let ipc = IpcPath::generate();
        let cmd = build_args(&args, &ipc);
        let flat = cmd.join(" ");
        assert!(!flat.contains("--http-proxy"));
    }

    #[test]
    fn mpv_http_proxy_url_normalizes_hand_edited_forms() {
        // Every form adoption validation accepts must reach mpv in
        // the same normalized shape the reqwest consumers derive;
        // each row discriminates one normalization step.
        for (raw, expected) in [
            ("http://127.0.0.1:8080", Some("http://127.0.0.1:8080")),
            // Scheme case folding (was: skipped as unknown scheme).
            ("HTTP://127.0.0.1:8080", Some("http://127.0.0.1:8080")),
            ("HtTpS://proxy.local:8443", Some("https://proxy.local:8443")),
            // Surrounding whitespace (was: skipped / trailing space
            // embedded in the argument).
            ("  http://127.0.0.1:8080  ", Some("http://127.0.0.1:8080")),
            ("\t127.0.0.1:8080 ", Some("http://127.0.0.1:8080")),
            // Trailing slash, as normalize_proxy_input strips it.
            ("http://127.0.0.1:8080/", Some("http://127.0.0.1:8080")),
            ("127.0.0.1:8080/", Some("http://127.0.0.1:8080")),
            // Authority passes through verbatim (host case, userinfo).
            (
                "HTTP://User:Pass@Proxy.Local:8080",
                Some("http://User:Pass@Proxy.Local:8080"),
            ),
            (
                "user:pass@127.0.0.1:8080",
                Some("http://user:pass@127.0.0.1:8080"),
            ),
            // Blank means no proxy (was: `--http-proxy=http://`).
            ("", None),
            ("   ", None),
            // Unsupported schemes stay skipped, any casing.
            ("socks5://127.0.0.1:1080", None),
            ("SOCKS5://127.0.0.1:1080", None),
            // Hostless shapes never emit a proxy URL.
            ("http://", None),
            ("/", None),
        ] {
            assert_eq!(
                mpv_http_proxy_url(raw).as_deref(),
                expected,
                "raw: {raw:?}"
            );
        }
    }

    #[test]
    fn build_args_proxy_hand_edited_forms_reach_mpv() {
        let ipc = IpcPath::generate();
        for (raw, expected) in [
            (
                "HTTP://127.0.0.1:8080",
                Some("--http-proxy=http://127.0.0.1:8080"),
            ),
            (
                " 127.0.0.1:8080 ",
                Some("--http-proxy=http://127.0.0.1:8080"),
            ),
            ("", None),
            ("   ", None),
        ] {
            let mut args = default_launch();
            args.http_proxy = Some(raw.into());
            let cmd = build_args(&args, &ipc);
            match expected {
                Some(flag) => assert!(
                    cmd.iter().any(|s| s == flag),
                    "raw {raw:?}: {cmd:?}"
                ),
                None => assert!(
                    !cmd.iter().any(|s| s.starts_with("--http-proxy")),
                    "raw {raw:?}: {cmd:?}"
                ),
            }
        }
    }

    #[test]
    fn build_args_playlist_start_uses_playlist_flag_and_drops_title_override() {
        let mut args = default_launch();
        args.is_multiple_episodes = true;
        args.playlist_start = Some(5);
        let ipc = IpcPath::generate();
        let cmd = build_args(&args, &ipc);
        let flat = cmd.join(" ");
        // media_path is embedded in --playlist= rather than as a bare positional arg
        assert!(cmd.iter().any(|s| s == "--playlist=http://x/v.mkv"));
        assert!(!cmd.iter().any(|s| s == "http://x/v.mkv"));
        assert!(flat.contains("--playlist-start=5"));
        assert!(!flat.contains("--force-media-title="));
        assert!(!flat.contains("--osd-playing-msg="));
        assert!(flat.contains("--pause"));
    }

    #[test]
    fn build_args_iina_playlist_passes_file_positionally() {
        // iina-cli opens files positionally; a bare --mpv-playlist= would open
        // no window. The playlist path must be the positional file, and the
        // start index must still be forwarded (as --mpv-playlist-start).
        let mut args = default_launch();
        args.exe = "/Applications/IINA.app/Contents/MacOS/iina-cli".into();
        args.media_path = "/tmp/etlp_playlist_0.m3u8".into();
        args.is_multiple_episodes = true;
        args.playlist_start = Some(8);
        let ipc = IpcPath::generate();
        let cmd = build_args(&args, &ipc);
        let flat = cmd.join(" ");
        assert!(cmd.iter().any(|s| s == "/tmp/etlp_playlist_0.m3u8"));
        assert!(!flat.contains("--mpv-playlist=/tmp/etlp_playlist_0.m3u8"));
        assert!(!flat.contains("--playlist=/tmp/etlp_playlist_0.m3u8"));
        assert!(flat.contains("--mpv-playlist-start=8"));
        // iina-cli's own --no-stdin must be present and not --mpv- prefixed,
        // otherwise IINA opens stdin instead of the playlist file.
        assert!(cmd.iter().any(|s| s == "--no-stdin"));
        assert!(!flat.contains("--mpv-no-stdin"));
    }

    #[test]
    fn build_args_iina_single_file_disables_stdin() {
        // --no-stdin applies to every iina launch, not just playlists.
        let mut args = default_launch();
        args.exe = "/Applications/IINA.app/Contents/MacOS/iina-cli".into();
        let ipc = IpcPath::generate();
        let cmd = build_args(&args, &ipc);
        assert!(cmd.iter().any(|s| s == "--no-stdin"));
        assert!(!cmd.join(" ").contains("--mpv-no-stdin"));
    }

    #[test]
    fn build_args_iina_lookalike_parent_dir_is_plain_mpv() {
        let mut args = default_launch();
        args.exe = r"/home/iina/bin/mpv".into();
        let out = build_args(&args, &IpcPath::generate());
        assert!(!out.iter().any(|a| a.starts_with("--mpv-")));
        assert!(!out.iter().any(|a| a == "--no-stdin"));
    }

    #[test]
    fn build_args_non_iina_has_no_stdin_flag() {
        // Plain mpv must not receive iina-cli's --no-stdin flag.
        let args = default_launch();
        let ipc = IpcPath::generate();
        let cmd = build_args(&args, &ipc);
        assert!(!cmd.iter().any(|s| s == "--no-stdin"));
    }

    #[test]
    fn build_args_log_file_adds_log_flag() {
        let mut args = default_launch();
        args.mpv_log_file = Some(std::path::PathBuf::from("/tmp/mpv.log"));
        let ipc = IpcPath::generate();
        let cmd = build_args(&args, &ipc);
        let flat = cmd.join(" ");
        assert!(flat.contains("--log-file=/tmp/mpv.log"));
    }

    #[test]
    fn build_args_guards_positional_media_path_with_double_dash() {
        let mut args = default_launch();
        args.media_path = "--script=/tmp/evil.lua".into();
        let ipc = IpcPath::generate();
        let cmd = build_args(&args, &ipc);
        let len = cmd.len();
        assert!(len >= 2);
        assert_eq!(cmd.get(len - 2).map(String::as_str), Some("--"));
        assert_eq!(
            cmd.get(len - 1).map(String::as_str),
            Some("--script=/tmp/evil.lua")
        );
    }

    #[test]
    fn build_args_iina_and_mpvnet_omit_double_dash_terminator() {
        for exe in [
            "/Applications/IINA.app/Contents/MacOS/iina-cli",
            r"C:\Program Files\mpv.net\mpvnet.exe",
        ] {
            let mut args = default_launch();
            args.exe = exe.into();
            let ipc = IpcPath::generate();
            let cmd = build_args(&args, &ipc);
            assert!(!cmd.iter().any(|s| s == "--"));
            assert_eq!(cmd.last().map(String::as_str), Some("http://x/v.mkv"));
        }
    }

    #[tokio::test]
    async fn spawn_rejects_leading_dash_media_path() {
        let mut args = default_launch();
        args.media_path = "--script=/tmp/evil.lua".into();
        let err = MpvHandle::spawn(args)
            .await
            .err()
            .expect("leading-dash media_path must be rejected");
        assert!(matches!(
            err,
            PlayerError::Io(ref io_err) if io_err.kind() == std::io::ErrorKind::InvalidInput
        ));
    }

    // ── MpvHandle commands ────────────────────────────────────────────────────

    #[tokio::test]
    async fn time_pos_returns_float() {
        let (handle, server) = make_handle();
        serve_n(server, 1, |_| json!(42.5)).await;
        let pos = handle.time_pos().await.expect("ok");
        assert_eq!(pos, Some(42.5));
    }

    #[tokio::test]
    async fn eof_reached_returns_bool() {
        let (handle, server) = make_handle();
        serve_n(server, 1, |_| json!(true)).await;
        let eof = handle.eof_reached().await.expect("ok");
        assert_eq!(eof, Some(true));
    }

    #[tokio::test]
    async fn time_pos_returns_none_when_unavailable() {
        let (handle, server) = make_handle();
        // Property unavailable → ClientError mapped to Ok(None) by transport
        tokio::spawn(async move {
            let (r, mut w) = tokio::io::split(server);
            let mut reader = BufReader::new(r);
            let mut line = String::new();
            reader.read_line(&mut line).await.expect("read");
            let req: Value = serde_json::from_str(line.trim_end_matches('\n'))
                .expect("parse");
            let id = req.get("request_id").and_then(Value::as_u64).expect("id");
            let resp = json!({"request_id": id, "error": "property unavailable", "data": null});
            let mut bytes = serde_json::to_vec(&resp).expect("encode");
            bytes.push(b'\n');
            w.write_all(&bytes).await.expect("write");
        });
        let pos = handle.time_pos().await.expect("ok");
        assert_eq!(pos, None);
    }

    #[tokio::test]
    async fn chapter_list_and_playlist_null_mean_empty() {
        // Success with null data is Some(Value::Null), not None;
        // both mean "unavailable" and must yield an empty list.
        let (handle, server) = make_handle();
        serve_n(server, 1, |_| json!(null)).await;
        let chapters = handle.chapter_list().await.expect("ok");
        assert!(chapters.is_empty());

        let (handle, server) = make_handle();
        serve_n(server, 1, |_| json!(null)).await;
        let playlist = handle.get_playlist().await.expect("ok");
        assert!(playlist.is_empty());
    }

    #[tokio::test]
    async fn set_chapter_list_sends_correct_command() {
        let (handle, server) = make_handle();
        let received: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
        let rx = Arc::clone(&received);
        serve_n(server, 1, move |req| {
            *rx.lock().unwrap() = Some(req);
            json!(null)
        })
        .await;

        let chapters = vec![
            Chapter {
                title: "Opening".into(),
                time: 0.0,
            },
            Chapter {
                title: "Main".into(),
                time: 90.0,
            },
        ];
        handle.set_chapter_list(&chapters).await.expect("ok");

        let req = received.lock().unwrap().clone().expect("received");
        let cmd = req.get("command").and_then(Value::as_array).expect("cmd");
        assert_eq!(cmd.first().and_then(Value::as_str), Some("set_property"));
        assert_eq!(cmd.get(1).and_then(Value::as_str), Some("chapter-list"));
        let sent_list = cmd.get(2).and_then(Value::as_array).expect("list");
        assert_eq!(sent_list.len(), 2);
        assert_eq!(
            sent_list
                .first()
                .and_then(|c| c.get("title"))
                .and_then(Value::as_str),
            Some("Opening")
        );
    }

    #[tokio::test]
    async fn advance_chapter_sends_add_chapter_1() {
        let (handle, server) = make_handle();
        let received: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
        let rx = Arc::clone(&received);
        serve_n(server, 1, move |req| {
            *rx.lock().unwrap() = Some(req);
            json!(null)
        })
        .await;

        handle.advance_chapter().await.expect("ok");

        let req = received.lock().unwrap().clone().expect("received");
        let cmd = req.get("command").and_then(Value::as_array).expect("cmd");
        assert_eq!(cmd.first().and_then(Value::as_str), Some("add"));
        assert_eq!(cmd.get(1).and_then(Value::as_str), Some("chapter"));
        assert_eq!(cmd.get(2).and_then(Value::as_i64), Some(1));
    }

    #[tokio::test]
    async fn set_pause_sends_correct_value() {
        let (handle, server) = make_handle();
        let received: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
        let rx = Arc::clone(&received);
        serve_n(server, 1, move |req| {
            *rx.lock().unwrap() = Some(req);
            json!(null)
        })
        .await;

        handle.set_pause(true).await.expect("ok");

        let req = received.lock().unwrap().clone().expect("received");
        let cmd = req.get("command").and_then(Value::as_array).expect("cmd");
        assert_eq!(cmd.first().and_then(Value::as_str), Some("set"));
        assert_eq!(cmd.get(2).and_then(Value::as_str), Some("yes"));
    }

    #[tokio::test]
    async fn loadfile_new_format_includes_index() {
        let (handle, server) = make_handle();
        let received: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
        let rx = Arc::clone(&received);
        serve_n(server, 1, move |req| {
            *rx.lock().unwrap() = Some(req);
            json!(null)
        })
        .await;

        let opts = LoadOptions {
            media_title: Some("学生会也有洞！ S1:E3 - A, B".into()),
            start_sec: Some(0.0),
            ..LoadOptions::default()
        };
        handle
            .loadfile("http://x/ep2.mkv", LoadMode::Append, &opts, true)
            .await
            .expect("ok");

        let req = received.lock().unwrap().clone().expect("received");
        let cmd = req.get("command").and_then(Value::as_array).expect("cmd");
        assert_eq!(cmd.len(), 5);
        assert_eq!(cmd.first().and_then(Value::as_str), Some("loadfile"));
        assert_eq!(
            cmd.get(1).and_then(Value::as_str),
            Some("http://x/ep2.mkv")
        );
        assert_eq!(cmd.get(2).and_then(Value::as_str), Some("append"));
        // index = -1
        assert_eq!(cmd.get(3).and_then(Value::as_i64), Some(-1));
        // options JSON object present as 5th element, preserving commas verbatim
        let opts_obj = cmd.get(4).and_then(Value::as_object).expect("opts obj");
        assert_eq!(
            opts_obj.get("force-media-title").and_then(Value::as_str),
            Some("学生会也有洞！ S1:E3 - A, B")
        );
        assert_eq!(
            opts_obj.get("osd-playing-msg").and_then(Value::as_str),
            Some("学生会也有洞！ S1:E3 - A, B")
        );
        assert_eq!(opts_obj.get("start").and_then(Value::as_str), Some("0"));
    }

    #[tokio::test]
    async fn loadfile_old_format_omits_index() {
        let (handle, server) = make_handle();
        let received: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
        let rx = Arc::clone(&received);
        serve_n(server, 1, move |req| {
            *rx.lock().unwrap() = Some(req);
            json!(null)
        })
        .await;

        let opts = LoadOptions {
            media_title: Some("Ep 3, \"Special\"".into()),
            ..LoadOptions::default()
        };
        handle
            .loadfile("http://x/ep3.mkv", LoadMode::Append, &opts, false)
            .await
            .expect("ok");

        let req = received.lock().unwrap().clone().expect("received");
        let cmd = req.get("command").and_then(Value::as_array).expect("cmd");
        // Old format: [loadfile, url, mode, options_obj]  — 4 elements
        assert_eq!(cmd.len(), 4);
        let opts_obj = cmd.get(3).and_then(Value::as_object).expect("opts obj");
        assert_eq!(
            opts_obj.get("force-media-title").and_then(Value::as_str),
            Some("Ep 3, \"Special\"")
        );
        assert_eq!(
            opts_obj.get("osd-playing-msg").and_then(Value::as_str),
            Some("Ep 3, \"Special\"")
        );
    }

    #[tokio::test]
    async fn script_message_sends_all_args() {
        let (handle, server) = make_handle();
        let received: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
        let rx = Arc::clone(&received);
        serve_n(server, 1, move |req| {
            *rx.lock().unwrap() = Some(req);
            json!(null)
        })
        .await;

        handle
            .script_message(&["etlp-playlist-done"])
            .await
            .expect("ok");

        let req = received.lock().unwrap().clone().expect("received");
        let cmd = req.get("command").and_then(Value::as_array).expect("cmd");
        assert_eq!(cmd.first().and_then(Value::as_str), Some("script-message"));
        assert_eq!(
            cmd.get(1).and_then(Value::as_str),
            Some("etlp-playlist-done")
        );
    }

    #[tokio::test]
    async fn detect_new_loadfile_format_parses_command_list() {
        let (handle, server) = make_handle();
        // Simulate mpv returning a command-list that includes `loadfile` with an
        // `index` arg.
        serve_n(server, 1, |_| {
            json!([
                {"name": "loadfile", "args": [
                    {"name": "url"},
                    {"name": "flags"},
                    {"name": "index"},
                    {"name": "options"}
                ]},
                {"name": "quit", "args": []}
            ])
        })
        .await;
        assert!(handle.detect_new_loadfile_format().await);
    }

    #[tokio::test]
    async fn detect_new_loadfile_format_old_mpv() {
        let (handle, server) = make_handle();
        // Old mpv: loadfile has no `index` arg.
        serve_n(server, 1, |_| {
            json!([
                {"name": "loadfile", "args": [
                    {"name": "url"},
                    {"name": "flags"},
                    {"name": "options"}
                ]}
            ])
        })
        .await;
        assert!(!handle.detect_new_loadfile_format().await);
    }

    #[tokio::test]
    async fn reset_start_option_sets_start_none() {
        let (handle, server) = make_handle();
        let received: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let rx = Arc::clone(&received);
        serve_n(server, 2, move |req| {
            rx.lock().unwrap().push(req);
            json!(null)
        })
        .await;

        handle.reset_start_option().await.expect("ok");

        let reqs = received.lock().unwrap().clone();
        assert_eq!(reqs.len(), 2);

        let cmd0 = reqs
            .first()
            .and_then(|r| r.get("command"))
            .and_then(Value::as_array)
            .expect("cmd0");
        assert_eq!(cmd0.first().and_then(Value::as_str), Some("set_property"));
        assert_eq!(cmd0.get(1).and_then(Value::as_str), Some("options/start"));
        assert_eq!(cmd0.get(2).and_then(Value::as_str), Some("none"));

        let cmd1 = reqs
            .get(1)
            .and_then(|r| r.get("command"))
            .and_then(Value::as_array)
            .expect("cmd1");
        assert_eq!(cmd1.first().and_then(Value::as_str), Some("set_property"));
        assert_eq!(cmd1.get(1).and_then(Value::as_str), Some("start"));
        assert_eq!(cmd1.get(2).and_then(Value::as_str), Some("none"));
    }

    #[test]
    fn launcher_exe_exempts_wrappers_only() {
        assert!(is_launcher_exe("iina-cli"));
        assert!(is_launcher_exe(
            "/Applications/IINA.app/Contents/MacOS/iina-cli"
        ));
        assert!(is_launcher_exe(r"C:\Program Files\mpv.net\mpvnet.exe"));
        assert!(is_launcher_exe("mpvnet"));
        assert!(is_launcher_exe(r"D:\mpv\mpv.com"));
        assert!(!is_launcher_exe(r"D:\mpv\mpv.exe"));
        assert!(!is_launcher_exe("/usr/bin/mpv"));
    }
}
