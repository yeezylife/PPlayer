//! TOML configuration loading and string-match rules for etlp.
//!
//! Wraps the on-disk `config.toml` file and exposes typed section structs.
//! Every field carries a sensible default so a minimal config file only needs
//! to specify the keys that differ from the defaults.

pub mod matching;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub use etlp_core::ChaptersPriority;
use serde::Deserialize;
use thiserror::Error;

/// Errors raised while locating or parsing the configuration file.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// No `config.toml` existed in the search directory.
    #[error("no config file found in {0}")]
    NotFound(PathBuf),

    /// The file could not be read.
    #[error("failed to read config {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// The file was not valid TOML.
    #[error("failed to parse config {path}: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
}

/// Convenience alias for config results.
pub type Result<T> = std::result::Result<T, ConfigError>;

// ── Section structs ───────────────────────────────────────────────────────────

/// `[emby]` section — player selection and launch options.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct EmbySection {
    /// Player to launch (`mpv` / `vlc` / `mpc` / `potplayer` / `iina` / …).
    pub player: String,
    /// Launch the player in full-screen mode.
    pub fullscreen: bool,
    /// Mute audio on launch (mpv `--mute=yes`).
    pub disable_audio: bool,
}

impl Default for EmbySection {
    fn default() -> Self {
        Self {
            player: "mpv".to_owned(),
            fullscreen: false,
            disable_audio: false,
        }
    }
}

/// Bounds for `[dev] log_max_size_mb` (in mebibytes). These mirror the clamps
/// `etlp-logging`'s `LogRotation::from_mb` applies at consumption; keep the two
/// in sync. Enforced again at load time so a hand-edited config can never push
/// an out-of-range value into the app state or the GUI.
pub const LOG_MAX_SIZE_MB_MIN: u64 = 20;
pub const LOG_MAX_SIZE_MB_MAX: u64 = 200;

/// Bounds for `[dev] log_max_files` (the active file included). Mirror
/// `etlp-logging`'s `MAX_MAX_FILES`; see [`LOG_MAX_SIZE_MB_MIN`].
pub const LOG_MAX_FILES_MIN: usize = 1;
pub const LOG_MAX_FILES_MAX: usize = 14;

/// Default completion threshold percentage.
pub const DEFAULT_COMPLETION_PERCENT: u32 = 90;

/// Smallest valid completion threshold percentage.
pub const COMPLETION_PERCENT_MIN: u32 = 1;

/// Largest valid completion threshold percentage.
pub const COMPLETION_PERCENT_MAX: u32 = 100;

/// Default seconds to rewind when saving resume progress.
/// Local deviation from upstream (default 0): keep the established
/// 2-second resume rewind feel unless the user configures otherwise.
pub const DEFAULT_RESUME_REWIND_SEC: u32 = 2;

/// Largest valid resume rewind offset in seconds.
pub const RESUME_REWIND_SEC_MAX: u32 = 60;

/// Default local HTTP listen port. Kept at the historical value so existing
/// userscripts and installations continue to work after migration.
pub const DEFAULT_LISTEN_PORT: u32 = 58_000;

/// Default `[dev] log_level`.
/// Local deviation from upstream (`"info"`): keep the established
/// pre-Kiseki `"debug"` posture. This constant, the GUI template
/// (`default_config.toml`) and the CLI template (`DEFAULT_CONFIG_TOML`)
/// must agree, so deleting the line from a config file never silently
/// changes the logging posture.
pub const DEFAULT_LOG_LEVEL: &str = "debug";

/// Default `[dev] skip_certificate_verify`.
/// Local deviation from upstream (`false`): keep the established
/// pre-Kiseki `true` posture so self-signed media servers keep working.
/// Same three-way agreement requirement as [`DEFAULT_LOG_LEVEL`]:
/// deleting the line must not silently re-enable verification.
pub const DEFAULT_SKIP_CERTIFICATE_VERIFY: bool = true;

/// Smallest valid TCP port accepted for the local HTTP server.
pub const LISTEN_PORT_MIN: u32 = 1;

/// Largest valid TCP port accepted for the local HTTP server.
pub const LISTEN_PORT_MAX: u32 = u16::MAX as u32;

/// `[server]` section — local HTTP service options.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ServerSection {
    /// Local HTTP listen port for the browser userscript and callbacks.
    pub listen_port: u32,
}

impl Default for ServerSection {
    fn default() -> Self {
        Self {
            listen_port: DEFAULT_LISTEN_PORT,
        }
    }
}

/// `[dev]` section — developer / advanced options.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct DevSection {
    /// Absolute path to the player binary; overrides `emby.player` for lookup.
    pub player_path: Option<String>,
    /// mpv `--input-ipc-server` socket path. Absent or blank means an
    /// auto-generated unique endpoint per launch (blank is normalized to
    /// `None` at load; passing `--input-ipc-server=` verbatim would leave
    /// mpv with no IPC at all). A non-blank value pins every launch to
    /// that shared endpoint.
    pub mpv_input_ipc_server: Option<String>,
    /// Enable log masking (mix sensitive tokens into placeholder text).
    pub mix_log: bool,
    /// Minimum log level: `trace` / `debug` / `info` / `warn` / `error`.
    /// Defaults to [`DEFAULT_LOG_LEVEL`] (`"debug"`, local deviation).
    pub log_level: String,
    /// Optional path to a log file; absent means stderr only.
    pub log_file: Option<PathBuf>,
    /// Maximum size of a single log file, in megabytes, before it rotates.
    pub log_max_size_mb: u64,
    /// Maximum number of log files to keep (the active file included).
    pub log_max_files: usize,
    /// Kill leftover player processes on startup.
    pub kill_process_at_start: bool,
    /// Proxy for HTTP traffic (`http://host:port`).  Also forwarded to the
    /// player via `--http-proxy` when it speaks HTTP/HTTPS.
    pub proxy_http: Option<String>,
    /// Proxy for HTTPS traffic.  Usually an HTTP proxy server that speaks
    /// CONNECT tunnelling (`http://host:port`), but can also be `https://`.
    pub proxy_https: Option<String>,
    /// When `false`, all proxy URLs are retained but every connection is made
    /// directly.  Private IP ranges (RFC 1918) are always bypassed.
    pub proxy_enabled: bool,
    /// Disable TLS certificate verification (insecure; for local dev only).
    /// Defaults to [`DEFAULT_SKIP_CERTIFICATE_VERIFY`] (`true`, local
    /// deviation for self-signed media servers).
    pub skip_certificate_verify: bool,
    /// Hosts whose `.strm` files are played in-place without redirect.
    pub strm_direct_host: Vec<String>,
    /// `[from, to, …]` pairs used to rewrite the resolved stream URL.
    pub stream_redirect: Vec<String>,
    /// Hosts probed for a 30x redirect before handing the URL to the player.
    pub redirect_check_host: Vec<String>,
    /// Literal prefix prepended to the stream URL.
    pub stream_prefix: Vec<String>,
    /// Path prefixes that force read-from-disk mode.
    pub force_disk_mode_path: Vec<String>,
    /// Ordered `version_prefer` rules (first wins): case-insensitive
    /// regexes over version names — plain keywords match as
    /// substrings, alternation/anchors work; empty rules ignored.
    pub version_prefer: Vec<String>,
    /// Ordered keywords for subtitle selection.
    pub subtitle_priority: Vec<String>,
    /// Prepend the server title to the player window title.
    pub pretty_title: bool,
    /// Fill remaining playlist slots using `version_prefer` order.
    pub version_prefer_for_playlist: bool,
    /// Shared token for the local HTTP server. Required by
    /// `GET /send_media_file`, and by every non-health route when the
    /// request arrives from a non-loopback peer (non-loopback binds);
    /// absent or empty makes those requests reject (fail closed).
    /// Loopback peers never need it, so the GUI / userscript local flow
    /// is unaffected. (The former `server_side_href` key had no consumer
    /// left and was removed; old configs carrying it still parse, the
    /// unknown key is ignored.)
    pub http_server_token: Option<String>,
    /// Extra hostnames accepted in the local HTTP server's `Host` header
    /// (loopback names and IP literals are always accepted). Useful when the
    /// server is accessed through a LAN / mDNS / Tailscale hostname.
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    /// Ordered keywords for cross-version subtitle fallback extraction.
    ///
    /// When the selected media version has no subtitle, etlp scans other
    /// available versions and picks the first subtitle track whose
    /// `"{title},{display_title}"` matches one of these keywords.
    pub sub_extract_priority: Vec<String>,
    /// Character-translation pairs for `media_title`, in full-width-comma
    /// (`，`) separated format: `src1，dst1，src2，dst2，…`
    ///
    /// Example: `'，＇，"，＂` maps ASCII quotes to their full-width equivalents.
    /// Empty string disables translation.
    pub media_title_translate: String,
    /// Formerly a custom `User-Agent` for normal HTTP requests.
    ///
    /// Retained for config compatibility but inert: server-facing
    /// requests now present the fixed Tsukimi identity regardless of
    /// this setting (local 127.0.0.1 player-control clients excepted).
    pub user_agent: Option<String>,
    /// When true, etlp will not report playback progress back to the
    /// Emby / Jellyfin server (no `/Sessions/Playing/Progress` calls).
    pub disable_progress_report: bool,
    /// Playback completion threshold percentage (1–100, default 90).
    pub completion_percent: u32,
    /// Optional seconds to pull back when saving incomplete resume progress
    /// (`0–60`, default `2` locally to preserve the established resume feel;
    /// upstream defaults to `0` = exact stop position).
    pub resume_rewind_sec: u32,
    /// Strategy for injecting chapter markers (`fallback`/`override`/`off`).
    pub chapters_priority: ChaptersPriority,
    /// Local selection page image cache TTL days (default 30, 0 disables).
    pub local_browser_image_cache_days: i64,
    /// Local selection page API cache TTL days (default 180, 0 disables).
    pub local_browser_api_cache_days: i64,
    /// Local selection page cache size cap MB (default 1024, 0 unlimited).
    pub local_browser_cache_max_mb: i64,
}

impl Default for DevSection {
    fn default() -> Self {
        Self {
            player_path: None,
            mpv_input_ipc_server: None,
            mix_log: true,
            // Local deviation: "debug", not upstream "info" (see
            // DEFAULT_LOG_LEVEL); templates must agree.
            log_level: DEFAULT_LOG_LEVEL.to_owned(),
            log_file: None,
            log_max_size_mb: 50,
            log_max_files: 7,
            kill_process_at_start: true,
            proxy_http: None,
            proxy_https: None,
            proxy_enabled: true,
            // Local deviation: true, not upstream false (see
            // DEFAULT_SKIP_CERTIFICATE_VERIFY); templates must agree.
            skip_certificate_verify: DEFAULT_SKIP_CERTIFICATE_VERIFY,
            strm_direct_host: Vec::new(),
            stream_redirect: Vec::new(),
            redirect_check_host: Vec::new(),
            stream_prefix: Vec::new(),
            force_disk_mode_path: Vec::new(),
            version_prefer: Vec::new(),
            subtitle_priority: Vec::new(),
            pretty_title: true,
            version_prefer_for_playlist: true,
            http_server_token: None,
            allowed_hosts: Vec::new(),
            sub_extract_priority: Vec::new(),
            media_title_translate: String::new(),
            user_agent: None,
            disable_progress_report: false,
            completion_percent: DEFAULT_COMPLETION_PERCENT,
            resume_rewind_sec: DEFAULT_RESUME_REWIND_SEC,
            chapters_priority: ChaptersPriority::Fallback,
            local_browser_image_cache_days: 30,
            local_browser_api_cache_days: 180,
            local_browser_cache_max_mb: 1024,
        }
    }
}

/// `[playlist]` section — playlist assembly options.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct PlaylistSection {
    /// Maximum episodes in the player playlist (`0` = no limit).
    pub item_limit: u32,
    /// Regex that selects one version per episode (empty = no filter).
    pub version_filter: String,
}

/// `[dandan]` section — local DanDanPlay integration.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct DanDanSection {
    /// Local DanDanPlay API port.
    pub port: u16,
    /// Optional API key for DanDanPlay.
    pub api_key: Option<String>,
}

impl Default for DanDanSection {
    fn default() -> Self {
        Self {
            port: 8080,
            api_key: None,
        }
    }
}

/// Update release channel checked by the GUI updater.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateChannel {
    /// Upstream official releases (`PiliPili-Team/etlp`).
    #[default]
    Stable,
    /// Nightly pre-release builds (`PiliPili-Squad/etlp`, `nightly` tag),
    /// while still surfacing newer upstream stable releases.
    Nightly,
}

/// Controls when desktop notifications are emitted for Bangumi / Trakt sync
/// outcomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncNotifyMode {
    /// Never emit desktop notifications for sync outcomes.
    Off,
    /// Emit desktop notifications only on failures or partial failures.
    #[default]
    FailureOnly,
    /// Emit desktop notifications on both successful progress updates and failures.
    All,
}

impl SyncNotifyMode {
    /// Stable TOML/DTO string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::FailureOnly => "failure_only",
            Self::All => "all",
        }
    }
}

/// `[gui]` section — download and cache options.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct GuiSection {
    /// Download speed cap in MiB/s (0 = unlimited).
    pub speed_limit_mb: u64,
    /// Directory for the download cache; defaults to `{working_dir}/cache`.
    pub server_cache_path: Option<PathBuf>,
    /// Directory for saving downloaded media files.
    ///
    /// When absent etlp uses the platform default (`~/Downloads` on macOS/Linux,
    /// `%USERPROFILE%\Downloads` on Windows).
    pub download_dir: Option<PathBuf>,
    /// Launch hidden to the tray instead of showing the main window. Pairs with
    /// OS autostart so the app starts quietly on login.
    pub silent_start: bool,
    /// Periodically check GitHub for a newer release and surface an update hint.
    /// Local deviation: off by default; the updater points at upstream
    /// Kiseki releases, so PPlayer builds must not auto-check (manual
    /// check remains available).
    pub check_update: bool,
    /// Release channel used when checking for and installing updates.
    ///
    /// `None` means the user has not explicitly pinned a channel, so the GUI
    /// follows the running build's channel (nightly builds default to `Nightly`,
    /// release builds default to `Stable`).
    pub update_channel: Option<UpdateChannel>,
    /// Legacy launch-at-login flag. The OS registration (LaunchAgent) is now the
    /// source of truth; this field is read only once, to carry an old AppleScript
    /// preference forward, after which the migration strips it from the config.
    pub autostart: bool,
    /// Controls desktop notification emission for Bangumi / Trakt sync results.
    pub sync_notify_mode: SyncNotifyMode,
}

fn default_redirect_uri() -> String {
    trakt_redirect_uri(DEFAULT_LISTEN_PORT)
}

/// Return the local Trakt OAuth callback URI for the given server port.
///
/// NOTE (unverified compatibility): this localhost callback is
/// the upstream etlp/Kiseki design. Trakt's current PKCE docs
/// require an HTTPS redirect URI and advise against localhost;
/// whether Trakt accepts this URI for secret-less PKCE apps has
/// not been verified against a real Trakt application. If it
/// does not, PKCE login needs an HTTPS callback scheme or
/// Device Flow instead.
#[must_use]
pub fn trakt_redirect_uri(listen_port: u32) -> String {
    format!("http://localhost:{listen_port}/trakt_auth")
}

/// Lower bound (seconds) for the repeated-mark throttle window.
pub const MIN_DUPLICATE_THROTTLE_SECS: u64 = 0;

/// Upper bound (seconds) for the repeated-mark throttle window (30 days).
pub const MAX_DUPLICATE_THROTTLE_SECS: u64 = 2_592_000;

/// Throttle window (seconds) used when the key is absent, e.g. a config written
/// before the field existed (older versions hard-coded 600s; migrated installs
/// adopt this shorter, configurable default).
pub const DEFAULT_DUPLICATE_THROTTLE_SECS: u64 = 300;

fn default_duplicate_throttle_secs() -> u64 {
    DEFAULT_DUPLICATE_THROTTLE_SECS
}

/// Public Trakt `Client ID` baked in at build time.
///
/// Official release builds inject `KISEKI_TRAKT_CLIENT_ID` so users can
/// authorize Kiseki against Trakt without registering their own API
/// application. Builds without the environment variable resolve to `None` and
/// keep working as long as the user supplies a personal `client_id`.
pub const TRAKT_BUILTIN_CLIENT_ID: Option<&str> =
    option_env!("KISEKI_TRAKT_CLIENT_ID");

/// `[trakt]` section — Trakt.tv scrobble integration.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct TraktSection {
    /// Master switch for Trakt synchronization. Defaults to enabled.
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub client_id: String,
    pub client_secret: String,
    /// Trakt username (not the display nickname) used for history lookups.
    pub user_name: String,
    /// OAuth redirect URI registered with Trakt.
    #[serde(default = "default_redirect_uri")]
    pub redirect_uri: String,
    /// Comma-separated host keywords that trigger the Trakt scrobble.
    pub enable_host: String,
    /// Allow re-marking the same episode/movie within a single process run.
    /// When `false` (default), each item is marked at most once per run in
    /// memory (restarting the app allows re-watching later). When `true`,
    /// re-watching records another play subject to `duplicate_throttle_secs`.
    /// Backfill of earlier episodes is always de-duplicated against the
    /// existing history regardless of this flag.
    pub allow_duplicate: bool,
    /// Throttle window, in seconds, applied when `allow_duplicate` is `true`:
    /// finishing the same item again within this window is recorded only once
    /// (`0` disables throttling). Ignored when `allow_duplicate` is `false`.
    /// Configs predating this field migrate to [`DEFAULT_DUPLICATE_THROTTLE_SECS`].
    #[serde(default = "default_duplicate_throttle_secs")]
    pub duplicate_throttle_secs: u64,
}

impl TraktSection {
    /// Effective repeated-mark throttle window.
    #[must_use]
    pub fn duplicate_throttle(&self) -> Duration {
        Duration::from_secs(
            self.duplicate_throttle_secs.clamp(
                MIN_DUPLICATE_THROTTLE_SECS,
                MAX_DUPLICATE_THROTTLE_SECS,
            ),
        )
    }

    /// Effective Trakt `Client ID`: the user-configured value when non-empty,
    /// otherwise the compile-time built-in [`TRAKT_BUILTIN_CLIENT_ID`].
    ///
    /// Returns `None` when neither source is available, which lets callers skip
    /// Trakt work instead of issuing requests with an empty API key.
    #[must_use]
    pub fn effective_client_id(&self) -> Option<&str> {
        let configured = self.client_id.trim();
        if !configured.is_empty() {
            return Some(configured);
        }
        TRAKT_BUILTIN_CLIENT_ID
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Whether this build carries a usable built-in Trakt `Client ID`.
    #[must_use]
    pub fn has_builtin_client_id() -> bool {
        TRAKT_BUILTIN_CLIENT_ID
            .map(str::trim)
            .is_some_and(|s| !s.is_empty())
    }

    /// Whether the user configured a personal `Client ID` (legacy/app-owner
    /// setup) rather than relying on the built-in one.
    #[must_use]
    pub fn using_custom_client_id(&self) -> bool {
        !self.client_id.trim().is_empty()
    }

    /// Effective Trakt `Client Secret`: the trimmed user-configured value while
    /// a personal `Client ID` is in use, otherwise an empty string.
    ///
    /// The built-in Kiseki `Client ID` is a public device-flow application that
    /// has no secret. Forwarding a leftover `client_secret` from an earlier
    /// personal app would send credentials that do not belong to that Client
    /// ID, so it is always dropped in that case.
    #[must_use]
    pub fn effective_client_secret(&self) -> &str {
        if self.using_custom_client_id() {
            self.client_secret.trim()
        } else {
            ""
        }
    }
}

impl Default for TraktSection {
    fn default() -> Self {
        Self {
            enabled: true,
            client_id: String::new(),
            client_secret: String::new(),
            user_name: String::new(),
            redirect_uri: default_redirect_uri(),
            enable_host: String::new(),
            allow_duplicate: false,
            duplicate_throttle_secs: DEFAULT_DUPLICATE_THROTTLE_SECS,
        }
    }
}

fn default_bangumi_genres() -> String {
    "动画|anime".to_owned()
}

fn default_true() -> bool {
    true
}

/// Emby's built-in public TMDB API key, used as a fallback when the user has
/// not configured a personal key. This is the key shipped with Emby server
/// itself and is safe to use as a read-only fallback.
pub const TMDB_BUILTIN_API_KEY: &str = "f6bd687ffa63cd282b6ff2c6877f2669";

/// `[tmdb]` section — TMDB API key for air-date lookups.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
#[serde(default)]
pub struct TmdbSection {
    /// Personal TMDB API key. When absent or empty, [`TMDB_BUILTIN_API_KEY`]
    /// is used as a fallback so air-date lookups work out of the box.
    pub api_key: Option<String>,
}

impl TmdbSection {
    /// Returns the effective API key: the user-configured value when present
    /// and non-empty, otherwise [`TMDB_BUILTIN_API_KEY`].
    #[must_use]
    pub fn effective_api_key(&self) -> &str {
        self.api_key
            .as_deref()
            .filter(|k| !k.is_empty())
            .unwrap_or(TMDB_BUILTIN_API_KEY)
    }
}

/// Lower bound (seconds) for the Bangumi repeated-mark throttle window.
/// Mirrors [`MIN_DUPLICATE_THROTTLE_SECS`] used for Trakt.
pub const MIN_BANGUMI_THROTTLE_SECS: u64 = 0;

/// Upper bound (seconds) for the Bangumi repeated-mark throttle window
/// (30 days). Mirrors [`MAX_DUPLICATE_THROTTLE_SECS`] used for Trakt.
pub const MAX_BANGUMI_THROTTLE_SECS: u64 = MAX_DUPLICATE_THROTTLE_SECS;

/// Default Bangumi throttle window when the key is absent from the config.
pub const DEFAULT_BANGUMI_THROTTLE_SECS: u64 = 300;

fn default_bangumi_throttle_secs() -> u64 {
    DEFAULT_BANGUMI_THROTTLE_SECS
}

/// Source preference for an episode or movie's air date during Bangumi synchronization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DatePreference {
    /// Prefer the locally-reported premiere date from the media server (Emby / Jellyfin);
    /// fall back to TMDB when absent.
    #[default]
    Emby,
    /// Prefer the canonical air date from TMDB; fall back to the media server
    /// when absent or when the item has no TMDB ID.
    Tmdb,
}

impl DatePreference {
    /// Stable TOML/diagnostic string representation (`"emby"` / `"tmdb"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Emby => "emby",
            Self::Tmdb => "tmdb",
        }
    }
}

/// `[bangumi]` section — bgm.tv integration.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct BangumiSection {
    /// Master switch for Bangumi synchronization. Defaults to enabled.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Comma-separated host keywords that enable the sync; empty (the
    /// default) disables it, and a real `.` is the all-hosts wildcard.
    /// Local deviation from upstream, whose default is `.`.
    pub enable_host: String,
    /// bgm.tv username or UID used to read the user's own collection.
    pub username: String,
    /// Personal access token for the bgm.tv API.
    pub access_token: String,
    /// Whether new collection entries are marked private. Defaults to `true`.
    #[serde(default = "default_true")]
    pub private: bool,
    /// Regex matched against the series genres; only matching series sync.
    #[serde(default = "default_bangumi_genres")]
    pub genres: String,
    /// When an item lacks a `ProviderIds.Bangumi`, resolve the subject by
    /// searching bgm by title (native title / series name) and walking the
    /// sequel chain to the right season. Defaults to enabled.
    #[serde(default = "default_true")]
    pub title_search_fallback: bool,
    /// User-defined provider→Bangumi subject mappings, one DSL line each, e.g.
    /// `tmdb:10000|type:tv|S4 -> bgm:20000|E+59`. Parsed and applied as the
    /// highest-priority subject resolver (see `etlp-sync::bangumi_map`).
    #[serde(default)]
    pub subject_map: Vec<String>,
    /// When enabled (default), a partial view below the shared completion
    /// threshold still registers the subject as "watching" so it appears in
    /// the user's collection. When disabled, the "watching" mark is skipped
    /// for partial views; the subject is only collected once an episode
    /// crosses the completion threshold.
    #[serde(default = "default_true")]
    pub mark_watching: bool,
    /// When enabled, automatically upgrade a subject's collection state from
    /// Watching (3) to Watched (2) once every main episode (type=0) has been
    /// marked.  Only fires after a successful episode sync; never fires mid-series
    /// because unreleased episodes occupy the slot.  Defaults to `false` so users
    /// who prefer to manage their completion status manually are not surprised.
    #[serde(default)]
    pub auto_mark_subject_watched: bool,
    /// History-backfill scope when a media-server season maps to several
    /// Bangumi collections (split arcs). When `false` (default), only the
    /// collection that contains the currently-watched episode has its earlier
    /// episodes marked. When `true`, every earlier collection the media server
    /// reports as played is also backfilled, so the whole media-server season
    /// is mirrored across all of its Bangumi collections.
    #[serde(default)]
    pub history_follow_media_server: bool,
    /// Allow re-marking the same episode/movie within a single process run.
    /// When `false` (default), each item is marked at most once per run in
    /// memory. When `true`, finishing the same item again re-marks it subject
    /// to `duplicate_throttle_secs`.
    #[serde(default)]
    pub allow_duplicate: bool,
    /// Throttle window, in seconds, applied when `allow_duplicate` is `true`:
    /// finishing the same item again within this window is marked only once
    /// (`0` disables throttling). Ignored when `allow_duplicate` is `false`.
    #[serde(default = "default_bangumi_throttle_secs")]
    pub duplicate_throttle_secs: u64,
    /// Source preference for an episode/movie's air date during Bangumi synchronization.
    /// - `"emby"` (default): Prefer the locally-reported premiere date from Emby / Jellyfin;
    ///   fall back to TMDB when absent.
    /// - `"tmdb"`: Prefer the canonical air date from TMDB; fall back to the media server
    ///   when absent or when the item has no TMDB ID.
    #[serde(default)]
    pub date_preference: DatePreference,
}

impl BangumiSection {
    /// Effective repeated-mark throttle window.
    #[must_use]
    pub fn duplicate_throttle(&self) -> Duration {
        Duration::from_secs(
            self.duplicate_throttle_secs
                .clamp(MIN_BANGUMI_THROTTLE_SECS, MAX_BANGUMI_THROTTLE_SECS),
        )
    }
}

impl Default for BangumiSection {
    fn default() -> Self {
        Self {
            enabled: true,
            enable_host: String::new(),
            username: String::new(),
            access_token: String::new(),
            private: true,
            genres: default_bangumi_genres(),
            title_search_fallback: true,
            subject_map: Vec::new(),
            mark_watching: true,
            auto_mark_subject_watched: false,
            history_follow_media_server: false,
            allow_duplicate: false,
            duplicate_throttle_secs: DEFAULT_BANGUMI_THROTTLE_SECS,
            date_preference: DatePreference::Emby,
        }
    }
}

/// A single path-translation entry (one element of `[[path_map]]`).
#[derive(Debug, Clone, Deserialize)]
pub struct PathMapEntry {
    /// Source path prefix (as seen by the media server).
    pub src: String,
    /// Destination path prefix (as seen by the local player).
    pub dst: String,
}

// ── Internal serde target ─────────────────────────────────────────────────────

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct RawConfig {
    server: ServerSection,
    emby: EmbySection,
    dev: DevSection,
    playlist: PlaylistSection,
    dandan: DanDanSection,
    gui: GuiSection,
    trakt: TraktSection,
    bangumi: BangumiSection,
    tmdb: TmdbSection,
    path_map: Vec<PathMapEntry>,
}

// ── Public Config ─────────────────────────────────────────────────────────────

/// Loaded configuration backed by a TOML file.
///
/// Every section has a `Default` implementation, so missing sections or keys
/// silently fall back to the documented defaults.
#[derive(Debug, Clone)]
pub struct Config {
    pub server: ServerSection,
    pub emby: EmbySection,
    pub dev: DevSection,
    pub playlist: PlaylistSection,
    pub dandan: DanDanSection,
    pub gui: GuiSection,
    pub trakt: TraktSection,
    pub bangumi: BangumiSection,
    pub tmdb: TmdbSection,
    /// Ordered src→dst path-translation pairs (`[[path_map]]` array).
    pub path_map: Vec<PathMapEntry>,
    path: PathBuf,
}

/// The single canonical config file name. The app reads and writes exactly
/// this file, so the loaded path always matches the written path.
pub const CONFIG_FILE_NAME: &str = "config.toml";

/// The path of the config file in `dir`, if it exists.
///
/// Returns `None` when no config is present yet. Because there is only one
/// canonical name, the file callers write to always matches the one the app
/// loaded — no shadow file can ever reset the user's settings.
#[must_use]
pub fn existing_config_path(dir: &Path) -> Option<PathBuf> {
    let path = dir.join(CONFIG_FILE_NAME);
    path.is_file().then_some(path)
}

/// Write TOML config text to `path` with platform-appropriate encoding,
/// creating any missing parent directories.
///
/// On Windows the content is prefixed with a UTF-8 BOM so editors that would
/// otherwise fall back to the legacy ANSI code page (e.g. Notepad on older
/// builds) render multi-byte comments correctly instead of as mojibake. On
/// other platforms any leading BOM is stripped to keep files clean. Because
/// [`Config::load_file`] tolerates a BOM, the round-trip is lossless on every
/// OS — a config saved on Windows still parses on macOS/Linux and vice versa.
pub fn write_config_str(path: &Path, content: &str) -> std::io::Result<()> {
    // Follow a symlinked config (dotfiles setups link `config.toml` into a
    // synced repo): replacing the link itself with a regular file would
    // silently detach it from its target. The atomic replace below then
    // happens on the target, in the target's directory.
    let target = resolve_symlink_target(path);
    let dir = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;

    let body = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut bytes = Vec::with_capacity(body.len() + 3);
    #[cfg(target_os = "windows")]
    bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    bytes.extend_from_slice(body.as_bytes());

    // Write to a sibling temp file and atomically replace the target so a
    // crash or failed write never leaves a truncated/corrupt config behind.
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(&bytes)?;
    tmp.as_file().sync_all()?;
    // Preserve the existing file's permissions across the replace (the temp
    // file would otherwise reset e.g. a deliberately tightened 0o600 or a
    // shared 0o664 to tempfile's default). `Permissions` carries the unix
    // mode bits, and on Windows the readonly attribute (best effort: ACLs
    // are not carried). A brand-new file keeps tempfile's restrictive
    // default, which suits a config holding tokens.
    if let Ok(meta) = std::fs::metadata(&target) {
        tmp.as_file().set_permissions(meta.permissions())?;
    }
    tmp.persist(&target).map_err(|e| e.error)?;
    Ok(())
}

/// Resolve `path` through symlinks to the file a write should replace.
///
/// Existing targets go through [`std::fs::canonicalize`] (whole chain).
/// A dangling link cannot canonicalize, so its target is resolved
/// manually (relative targets against the link's directory), following
/// further links up to a bound; the write then creates the target file
/// and the link stays intact. Non-links (and unresolvable loops, where
/// the subsequent write surfaces the real error) return `path` as-is.
fn resolve_symlink_target(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    // Bound chain following like the kernel's ELOOP limit.
    for _ in 0..40 {
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                if let Ok(canonical) = std::fs::canonicalize(&current) {
                    return canonical;
                }
                let Ok(link) = std::fs::read_link(&current) else {
                    break;
                };
                current = if link.is_absolute() {
                    link
                } else {
                    current
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or_else(|| Path::new("."))
                        .join(link)
                };
            }
            _ => return current,
        }
    }
    current
}

/// Like [`write_config_str`], but never overwrites an existing file:
/// returns `Ok(false)` when `path` already exists (left byte-identical),
/// `Ok(true)` when this call created it. The existence check and the
/// creation are one atomic `create_new`, so a seeding writer racing a
/// concurrent create/patch cannot clobber the winner's file (Local
/// deviation: config-writer closure — seeding paths must not overwrite).
/// If the write itself fails after creation, the partial file this
/// call created is removed again so the next startup can re-seed
/// instead of tripping over a truncated config forever; a
/// pre-existing file (the `AlreadyExists` path) is never touched.
pub fn write_config_str_if_absent(
    path: &Path,
    content: &str,
) -> std::io::Result<bool> {
    use std::io::Write as _;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let body = content.strip_prefix('\u{feff}').unwrap_or(content);
    let file = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Ok(false);
        }
        Err(e) => return Err(e),
    };
    write_created_config_file(path, file, |file| {
        #[cfg(target_os = "windows")]
        file.write_all(&[0xEF, 0xBB, 0xBF])?;
        file.write_all(body.as_bytes())
    })
}

/// Finish writing a config file this call just created with
/// `create_new`: run `write`, and on failure remove the partial file
/// (closing it first, which Windows requires before deletion) so a
/// later seed can recreate it from scratch. Only ever called on a
/// file the caller itself created — never on a pre-existing path.
/// Factored out so tests can inject a write failure (a real one,
/// e.g. a full disk, cannot be staged portably; a symlink to
/// `/dev/full` never reaches the write because `create_new` on an
/// existing symlink fails with `AlreadyExists`).
fn write_created_config_file(
    path: &Path,
    mut file: std::fs::File,
    write: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
) -> std::io::Result<bool> {
    match write(&mut file) {
        Ok(()) => Ok(true),
        Err(e) => {
            drop(file);
            // Best-effort: the write error is the one to report; if
            // removal also fails there is nothing more to do here.
            let _ = std::fs::remove_file(path);
            Err(e)
        }
    }
}

impl Config {
    /// Load `config.toml` from `dir`.
    pub fn load_from_dir(dir: &Path) -> Result<Self> {
        let path = dir.join(CONFIG_FILE_NAME);
        if path.is_file() {
            return Self::load_file(&path);
        }
        Err(ConfigError::NotFound(dir.to_path_buf()))
    }

    /// Load a specific TOML config file, tolerating a UTF-8 BOM.
    pub fn load_file(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path).map_err(|source| {
            ConfigError::Io {
                path: path.to_path_buf(),
                source,
            }
        })?;
        Self::parse_toml(&raw, path)
    }

    /// Parse config TOML text (tolerating a UTF-8 BOM) as if loaded from
    /// `path`, without touching the filesystem. Lets callers validate a
    /// candidate config before persisting it over the live file.
    pub fn parse_toml(content: &str, path: &Path) -> Result<Self> {
        let content = content.strip_prefix('\u{feff}').unwrap_or(content);
        let inner: RawConfig =
            toml::from_str(content).map_err(|source| ConfigError::Parse {
                path: path.to_path_buf(),
                source,
            })?;
        Ok(Self::from_raw(inner, path.to_path_buf()))
    }

    /// Reload from the originally loaded path.
    pub fn reload(&mut self) -> Result<()> {
        *self = Self::load_file(&self.path)?;
        Ok(())
    }

    /// The path this config was loaded from.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Src→dst translation pairs as `(src, dst)` tuples.
    ///
    /// Convenience method for callers that already use `Vec<(String, String)>`.
    #[must_use]
    pub fn path_translation_pairs(&self) -> Vec<(String, String)> {
        self.path_map
            .iter()
            .map(|e| (e.src.clone(), e.dst.clone()))
            .collect()
    }

    /// Write a minimal default config to `path`, creating parent dirs.
    ///
    /// The template is validated as a full [`Config`] before persisting,
    /// and an existing file is never overwritten (`AlreadyExists`): the
    /// CLI reaches this only when loading failed, which includes an
    /// existing-but-invalid config that must be preserved for repair, not
    /// silently replaced with defaults (Local deviation: config-writer
    /// closure). Callers that intentionally reset use their own
    /// validated overwrite path.
    pub fn write_default(path: &Path) -> std::io::Result<()> {
        Self::parse_toml(DEFAULT_CONFIG_TOML, path).map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, e)
        })?;
        match write_config_str_if_absent(path, DEFAULT_CONFIG_TOML)? {
            true => Ok(()),
            false => Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "config file already exists; not overwritten",
            )),
        }
    }

    /// Return a `Config` with all fields at their defaults, pointing at `path`.
    ///
    /// Use this when the config file exists but cannot be parsed — the caller
    /// gets a safe in-memory default without touching the user's file on disk.
    pub fn with_defaults(path: PathBuf) -> Self {
        Self::from_raw(RawConfig::default(), path)
    }

    fn from_raw(raw: RawConfig, path: PathBuf) -> Self {
        // Clamp every range-bounded field at the single load boundary that all
        // entry points (file, reload, in-memory defaults) funnel through, so a
        // hand-edited config can never bypass a GUI-enforced limit: the stored
        // values the rest of the app and the GUI observe are always in range.
        let mut server = raw.server;
        server.listen_port =
            server.listen_port.clamp(LISTEN_PORT_MIN, LISTEN_PORT_MAX);

        let mut dev = raw.dev;
        if dev
            .player_path
            .as_deref()
            .is_some_and(|p| p.trim().is_empty())
        {
            dev.player_path = None;
        }
        // Blank means "auto-generated endpoint", same as absent. Left
        // as-is it would reach mpv as `--input-ipc-server=`, which
        // disables IPC entirely: playback starts but progress reporting
        // can never connect and the launch only fails after the full
        // connect-retry budget (~31s).
        if dev
            .mpv_input_ipc_server
            .as_deref()
            .is_some_and(|p| p.trim().is_empty())
        {
            dev.mpv_input_ipc_server = None;
        }
        dev.log_max_size_mb = dev
            .log_max_size_mb
            .clamp(LOG_MAX_SIZE_MB_MIN, LOG_MAX_SIZE_MB_MAX);
        dev.log_max_files = dev
            .log_max_files
            .clamp(LOG_MAX_FILES_MIN, LOG_MAX_FILES_MAX);
        dev.completion_percent = dev
            .completion_percent
            .clamp(COMPLETION_PERCENT_MIN, COMPLETION_PERCENT_MAX);
        dev.resume_rewind_sec =
            dev.resume_rewind_sec.min(RESUME_REWIND_SEC_MAX);

        let playlist = raw.playlist;

        let mut trakt = raw.trakt;
        trakt.duplicate_throttle_secs = trakt
            .duplicate_throttle_secs
            .clamp(MIN_DUPLICATE_THROTTLE_SECS, MAX_DUPLICATE_THROTTLE_SECS);

        let mut bangumi = raw.bangumi;
        bangumi.duplicate_throttle_secs = bangumi
            .duplicate_throttle_secs
            .clamp(MIN_BANGUMI_THROTTLE_SECS, MAX_BANGUMI_THROTTLE_SECS);

        Self {
            server,
            emby: raw.emby,
            dev,
            playlist,
            dandan: raw.dandan,
            gui: raw.gui,
            trakt,
            bangumi,
            tmdb: raw.tmdb,
            path_map: raw.path_map,
            path,
        }
    }
}

/// Minimal default configuration written on first run.
///
/// The commented values are the built-in defaults and must agree with
/// [`DevSection::default`] (and the GUI template): in particular
/// `log_level = "debug"` / `skip_certificate_verify = true` are local
/// deviations from upstream `"info"` / `false`, kept identical across
/// struct default and both templates so deleting a line from a config
/// never silently changes posture. Guarded by
/// `default_template_agrees_with_struct_defaults`.
const DEFAULT_CONFIG_TOML: &str = "\
# etlp configuration — https://github.com/your-org/etlp
# All keys shown here are the built-in defaults; uncomment and edit as needed.

[emby]
# player = \"mpv\"
# fullscreen = false
# disable_audio = false

[server]
# listen_port = 58000

[dev]
# Local deviation: \"debug\", not upstream \"info\"; matches the built-in
# default, so deleting this line does not change logging.
# log_level = \"debug\"
# Local deviation: true, not upstream false (self-signed media servers);
# matches the built-in default, so deleting this line keeps it.
# skip_certificate_verify = true
# Blank or absent = auto-generated unique mpv IPC endpoint per launch.
# mpv_input_ipc_server = \"\"
# log_max_size_mb = 50   # rotate once the log exceeds this size (20–200 MB)
# log_max_files = 7      # number of rotated log files to keep (1–14)
# kill_process_at_start = true
# pretty_title = true
# user_agent = \"Kiseki\"   # inert: identity is fixed to Tsukimi, this no longer takes effect
";

#[cfg(test)]
mod tests {
    use std::io::Write;

    use tempfile::tempdir;

    use super::*;

    const SAMPLE: &str = r#"
[emby]
player = "mpv"
fullscreen = false

[playlist]
item_limit = 50

[dev]
version_prefer = ["VCB", "Baha"]
speed_dummy = 1.5
"#;

    fn write_config(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        let mut f = std::fs::File::create(&path).expect("create temp config");
        f.write_all(body.as_bytes()).expect("write temp config");
        path
    }

    #[test]
    fn parse_toml_validates_without_filesystem() {
        let path = Path::new("config.toml");
        let cfg = Config::parse_toml(SAMPLE, path).expect("valid sample");
        assert_eq!(cfg.emby.player, "mpv");
        assert_eq!(cfg.path(), path);
        // BOM tolerated, same as load_file.
        assert!(Config::parse_toml("\u{feff}[emby]\n", path).is_ok());
        // Valid TOML but invalid Config must be rejected pre-persist.
        assert!(
            Config::parse_toml("[server]\nlisten_port = \"abc\"\n", path)
                .is_err()
        );
    }

    #[test]
    fn typed_fields_read_values() {
        let dir = tempdir().expect("tempdir");
        write_config(dir.path(), "config.toml", SAMPLE);
        let cfg = Config::load_from_dir(dir.path()).expect("load");

        assert_eq!(cfg.emby.player, "mpv");
        assert!(!cfg.emby.fullscreen);
        assert_eq!(cfg.playlist.item_limit, 50);
        assert_eq!(cfg.dev.version_prefer, vec!["VCB", "Baha"]);
    }

    #[test]
    fn missing_keys_use_defaults() {
        let dir = tempdir().expect("tempdir");
        write_config(dir.path(), "config.toml", "[emby]\nplayer = \"vlc\"\n");
        let cfg = Config::load_from_dir(dir.path()).expect("load");

        // explicit
        assert_eq!(cfg.emby.player, "vlc");
        // all defaulted
        assert!(!cfg.emby.disable_audio);
        assert!(cfg.dev.mix_log);
        // Local deviations (upstream: "info" / false). Deleting these
        // lines from a config must land on the same posture the GUI and
        // CLI templates seed.
        assert_eq!(cfg.dev.log_level, "debug");
        assert_eq!(cfg.dev.log_level, DEFAULT_LOG_LEVEL);
        assert!(cfg.dev.skip_certificate_verify);
        assert_eq!(
            cfg.dev.skip_certificate_verify,
            DEFAULT_SKIP_CERTIFICATE_VERIFY
        );
        assert_eq!(cfg.dev.mpv_input_ipc_server, None);
        assert_eq!(cfg.dev.log_max_size_mb, 50);
        assert_eq!(cfg.dev.log_max_files, 7);
        assert!(cfg.dev.kill_process_at_start);
        assert_eq!(cfg.playlist.item_limit, 0);
        assert_eq!(cfg.dandan.port, 8080);
        assert_eq!(cfg.server.listen_port, DEFAULT_LISTEN_PORT);
        assert_eq!(cfg.gui.speed_limit_mb, 0);
        assert!(cfg.dev.version_prefer.is_empty());
        assert_eq!(
            cfg.trakt.redirect_uri,
            trakt_redirect_uri(DEFAULT_LISTEN_PORT)
        );
        assert!(cfg.trakt.enabled);
        assert!(cfg.trakt.user_name.is_empty());
        // A config predating the field migrates to the default window.
        assert_eq!(
            cfg.trakt.duplicate_throttle_secs,
            DEFAULT_DUPLICATE_THROTTLE_SECS
        );
        // bangumi defaults
        assert!(cfg.bangumi.enabled);
        assert!(cfg.bangumi.enable_host.is_empty());
        assert!(cfg.bangumi.access_token.is_empty());
        assert!(cfg.bangumi.private);
        assert_eq!(cfg.bangumi.genres, "动画|anime");
    }

    #[test]
    fn legacy_proxy_socks5_field_is_ignored() {
        let dir = tempdir().expect("tempdir");
        write_config(
            dir.path(),
            "config.toml",
            "[dev]\n\
             proxy_http = \"http://127.0.0.1:7890\"\n\
             proxy_https = \"http://127.0.0.1:7890\"\n\
             proxy_socks5 = \"socks5://127.0.0.1:1080\"\n\
             proxy_enabled = false\n",
        );
        let cfg = Config::load_from_dir(dir.path()).expect("load");

        assert_eq!(
            cfg.dev.proxy_http.as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(
            cfg.dev.proxy_https.as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert!(!cfg.dev.proxy_enabled);
    }

    #[test]
    fn duplicate_throttle_honoured_on_load() {
        let dir = tempdir().expect("tempdir");
        // Arbitrary throttle values — down to 0 — are preserved as-is at load
        // time so users have full flexibility without an artificial floor.
        write_config(
            dir.path(),
            "config.toml",
            "[trakt]\nduplicate_throttle_secs = 0\n",
        );
        let cfg = Config::load_from_dir(dir.path()).expect("load");
        assert_eq!(cfg.trakt.duplicate_throttle_secs, 0);
        assert_eq!(cfg.trakt.duplicate_throttle().as_secs(), 0);

        write_config(
            dir.path(),
            "config.toml",
            "[trakt]\nduplicate_throttle_secs = 30\n",
        );
        let cfg2 = Config::load_from_dir(dir.path()).expect("load");
        assert_eq!(cfg2.trakt.duplicate_throttle_secs, 30);
        assert_eq!(cfg2.trakt.duplicate_throttle().as_secs(), 30);

        write_config(
            dir.path(),
            "config.toml",
            "[trakt]\nduplicate_throttle_secs = 900\n",
        );
        let cfg3 = Config::load_from_dir(dir.path()).expect("load");
        assert_eq!(cfg3.trakt.duplicate_throttle_secs, 900);
        assert_eq!(cfg3.trakt.duplicate_throttle().as_secs(), 900);

        write_config(
            dir.path(),
            "config.toml",
            "[trakt]\nduplicate_throttle_secs = 99999999\n",
        );
        let cfg4 = Config::load_from_dir(dir.path()).expect("load");
        assert_eq!(
            cfg4.trakt.duplicate_throttle_secs,
            MAX_DUPLICATE_THROTTLE_SECS
        );
        assert_eq!(
            cfg4.trakt.duplicate_throttle().as_secs(),
            MAX_DUPLICATE_THROTTLE_SECS
        );
    }

    #[test]
    fn numeric_bounds_clamped_on_load() {
        let dir = tempdir().expect("tempdir");
        // Out-of-range values a user could only set by hand-editing the file are
        // pulled back into the supported range at load time, so they cannot
        // bypass the limits the GUI enforces on these same fields.
        write_config(
            dir.path(),
            "config.toml",
            "[server]\n\
             listen_port = 99999\n\
             [dev]\n\
             log_max_size_mb = 99999\n\
             log_max_files = 0\n\
             completion_percent = 0\n\
             resume_rewind_sec = 999\n\
             [playlist]\n\
             item_limit = 5000\n\
             [trakt]\n\
             duplicate_throttle_secs = 99999999\n\
             [bangumi]\n\
             duplicate_throttle_secs = 99999999\n",
        );
        let cfg = Config::load_from_dir(dir.path()).expect("load");
        assert_eq!(cfg.server.listen_port, LISTEN_PORT_MAX);
        assert_eq!(cfg.dev.log_max_size_mb, LOG_MAX_SIZE_MB_MAX);
        assert_eq!(cfg.dev.log_max_files, LOG_MAX_FILES_MIN);
        assert_eq!(cfg.dev.completion_percent, COMPLETION_PERCENT_MIN);
        assert_eq!(cfg.dev.resume_rewind_sec, RESUME_REWIND_SEC_MAX);
        assert_eq!(
            cfg.trakt.duplicate_throttle_secs,
            MAX_DUPLICATE_THROTTLE_SECS
        );
        assert_eq!(
            cfg.bangumi.duplicate_throttle_secs,
            MAX_BANGUMI_THROTTLE_SECS
        );
        // item_limit has no upper cap; value is stored as-is.
        assert_eq!(cfg.playlist.item_limit, 5000);

        // `item_limit = 0` means no limit; stored value stays 0.
        write_config(dir.path(), "config.toml", "[playlist]\nitem_limit = 0\n");
        let cfg = Config::load_from_dir(dir.path()).expect("load");
        assert_eq!(cfg.playlist.item_limit, 0);
    }

    #[test]
    fn listen_port_bounds_are_normalized_on_load() {
        let dir = tempdir().expect("tempdir");

        write_config(dir.path(), "config.toml", "[server]\nlisten_port = 0\n");
        let cfg = Config::load_from_dir(dir.path()).expect("load low port");
        assert_eq!(cfg.server.listen_port, LISTEN_PORT_MIN);

        write_config(
            dir.path(),
            "config.toml",
            "[server]\nlisten_port = 65535\n",
        );
        let cfg = Config::load_from_dir(dir.path()).expect("load max port");
        assert_eq!(cfg.server.listen_port, LISTEN_PORT_MAX);

        write_config(
            dir.path(),
            "config.toml",
            "[server]\nlisten_port = 65536\n",
        );
        let cfg = Config::load_from_dir(dir.path()).expect("load high port");
        assert_eq!(cfg.server.listen_port, LISTEN_PORT_MAX);
    }

    #[test]
    fn trakt_redirect_uri_follows_listen_port() {
        assert_eq!(
            trakt_redirect_uri(58_123),
            "http://localhost:58123/trakt_auth"
        );
    }

    #[test]
    fn bangumi_enable_host_empty_disables() {
        let dir = tempdir().expect("tempdir");
        write_config(
            dir.path(),
            "config.toml",
            "[bangumi]\nenable_host = \"\"\n",
        );
        let cfg = Config::load_from_dir(dir.path()).expect("load");
        assert!(cfg.bangumi.enable_host.is_empty());
    }

    #[test]
    fn blank_player_path_is_normalized_to_none() {
        let dir = tempdir().expect("tempdir");
        write_config(
            dir.path(),
            "config.toml",
            "[dev]\nplayer_path = \"  \\t \"\n",
        );
        let cfg = Config::load_from_dir(dir.path()).expect("load blank");
        assert_eq!(cfg.dev.player_path, None);

        write_config(
            dir.path(),
            "config.toml",
            "[dev]\nplayer_path = \"/opt/mpv\"\n",
        );
        let cfg = Config::load_from_dir(dir.path()).expect("load path");
        assert_eq!(cfg.dev.player_path.as_deref(), Some("/opt/mpv"));
    }

    #[test]
    fn blank_mpv_input_ipc_server_is_normalized_to_none() {
        // `mpv_input_ipc_server = ""` must mean the auto-generated
        // endpoint, exactly like an absent key: verbatim it becomes
        // `--input-ipc-server=`, mpv runs with no IPC, and the launch
        // burns the whole connect-retry budget with no progress.
        for blank in ["", "   ", " \t "] {
            let cfg = Config::parse_toml(
                &format!("[dev]\nmpv_input_ipc_server = {blank:?}\n"),
                Path::new("config.toml"),
            )
            .expect("parse blank ipc server");
            assert_eq!(
                cfg.dev.mpv_input_ipc_server, None,
                "blank {blank:?} must normalize to None"
            );
        }

        // A real endpoint is preserved verbatim.
        let cfg = Config::parse_toml(
            "[dev]\nmpv_input_ipc_server = \"/tmp/mpv.sock\"\n",
            Path::new("config.toml"),
        )
        .expect("parse static ipc server");
        assert_eq!(
            cfg.dev.mpv_input_ipc_server.as_deref(),
            Some("/tmp/mpv.sock")
        );
    }

    #[test]
    fn default_template_agrees_with_struct_defaults() {
        // Struct default, CLI template (this string) and GUI template
        // (default_config.toml, asserted in etlp-gui) must seed the same
        // posture; otherwise deleting a line silently flips it.
        assert!(
            DEFAULT_CONFIG_TOML.contains("# log_level = \"debug\""),
            "CLI template must show the debug default"
        );
        assert!(
            DEFAULT_CONFIG_TOML.contains("# skip_certificate_verify = true"),
            "CLI template must show the skip-verify default"
        );
        let cfg = Config::parse_toml(DEFAULT_CONFIG_TOML, Path::new("c.toml"))
            .expect("default template parses");
        let defaults = DevSection::default();
        assert_eq!(cfg.dev.log_level, defaults.log_level);
        assert_eq!(
            cfg.dev.skip_certificate_verify,
            defaults.skip_certificate_verify
        );
        assert_eq!(defaults.log_level, "debug");
        assert!(defaults.skip_certificate_verify);
    }

    #[test]
    fn bangumi_section_parses_custom_values() {
        let dir = tempdir().expect("tempdir");
        write_config(
            dir.path(),
            "config.toml",
            "[bangumi]\n\
             enable_host = \"localhost, 192.168.\"\n\
             username = \"tester\"\n\
             access_token = \"tok\"\n\
             enabled = false\n\
             private = false\n\
             genres = \"动画\"\n",
        );
        let cfg = Config::load_from_dir(dir.path()).expect("load");
        assert_eq!(cfg.bangumi.enable_host, "localhost, 192.168.");
        assert!(!cfg.bangumi.enabled);
        assert_eq!(cfg.bangumi.username, "tester");
        assert_eq!(cfg.bangumi.access_token, "tok");
        assert!(!cfg.bangumi.private);
        assert_eq!(cfg.bangumi.genres, "动画");
    }

    #[test]
    fn bom_is_tolerated() {
        let dir = tempdir().expect("tempdir");
        let body = "\u{feff}[emby]\nplayer = \"mpv\"\n".to_string();
        write_config(dir.path(), "config.toml", &body);
        let cfg = Config::load_from_dir(dir.path()).expect("load bom");
        assert_eq!(cfg.emby.player, "mpv");
    }

    #[test]
    fn write_config_str_replaces_existing_file() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        write_config_str(&path, "[emby]\nplayer = \"mpv\"\n")
            .expect("write initial config");
        write_config_str(&path, "[emby]\nplayer = \"vlc\"\n")
            .expect("replace config");

        let cfg = Config::load_file(&path).expect("load replaced config");
        assert_eq!(cfg.emby.player, "vlc");
        let raw = std::fs::read(&path).expect("read raw");
        assert!(!raw.starts_with(&[0xEF, 0xBB, 0xBF, 0xEF, 0xBB, 0xBF]));
        let entries = std::fs::read_dir(dir.path()).expect("read dir").count();
        assert_eq!(entries, 1, "temp file must not remain after persist");
    }

    #[test]
    fn write_config_str_roundtrips() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("nested").join("config.toml");
        // Parent dir does not exist yet; the writer must create it.
        write_config_str(&path, "[emby]\nplayer = \"iina\"\n")
            .expect("write config");
        let cfg = Config::load_file(&path).expect("load written config");
        assert_eq!(cfg.emby.player, "iina");
    }

    #[test]
    fn write_config_str_strips_incoming_bom() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        // Even when the source carries a BOM, the file still parses cleanly
        // (on Windows a single BOM is re-added; load_file tolerates it).
        write_config_str(&path, "\u{feff}[emby]\nplayer = \"vlc\"\n")
            .expect("write config");
        let cfg = Config::load_file(&path).expect("load");
        assert_eq!(cfg.emby.player, "vlc");
        let raw = std::fs::read(&path).expect("read raw");
        // The body must never contain a double BOM.
        assert!(!raw.starts_with(&[0xEF, 0xBB, 0xBF, 0xEF, 0xBB, 0xBF]));
    }

    #[cfg(unix)]
    #[test]
    fn write_config_str_follows_symlink_and_preserves_mode() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};

        let dir = tempdir().expect("tempdir");
        let real_dir = dir.path().join("dotfiles");
        std::fs::create_dir_all(&real_dir).expect("mkdir");
        let target = real_dir.join("config.toml");
        std::fs::write(&target, "[emby]\nplayer = \"mpv\"\n")
            .expect("write target");
        std::fs::set_permissions(
            &target,
            std::fs::Permissions::from_mode(0o640),
        )
        .expect("chmod target");
        let link = dir.path().join("config.toml");
        symlink(&target, &link).expect("symlink");

        write_config_str(&link, "[emby]\nplayer = \"vlc\"\n")
            .expect("write through link");

        // The link survives, the target got the new content, and its
        // mode was not reset to the temp file's default.
        assert!(
            std::fs::symlink_metadata(&link)
                .expect("link meta")
                .file_type()
                .is_symlink(),
            "config symlink must not be replaced by a regular file"
        );
        assert_eq!(
            Config::load_file(&target).expect("load target").emby.player,
            "vlc"
        );
        let mode = std::fs::metadata(&target)
            .expect("target meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o640, "existing mode must be preserved");
    }

    #[cfg(unix)]
    #[test]
    fn write_config_str_preserves_mode_and_creates_dangling_link_target() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};

        let dir = tempdir().expect("tempdir");
        // Plain file: mode survives the atomic replace.
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[emby]\n").expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o664))
            .expect("chmod");
        write_config_str(&path, "[emby]\nplayer = \"vlc\"\n").expect("replace");
        let mode = std::fs::metadata(&path).expect("meta").permissions().mode()
            & 0o777;
        assert_eq!(mode, 0o664);

        // Dangling relative link: the target is created, link intact.
        let link = dir.path().join("linked.toml");
        symlink("sub/real.toml", &link).expect("dangling symlink");
        write_config_str(&link, "[emby]\nplayer = \"iina\"\n")
            .expect("write dangling link");
        assert!(
            std::fs::symlink_metadata(&link)
                .expect("link meta")
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            Config::load_file(&dir.path().join("sub/real.toml"))
                .expect("load created target")
                .emby
                .player,
            "iina"
        );
    }

    #[test]
    fn removed_server_side_href_key_is_ignored() {
        // Old configs may still carry the removed dead key; it must
        // parse (unknown keys ignored) and not disturb live settings.
        let cfg = Config::parse_toml(
            "[dev]\n\
             server_side_href = \"http://192.168.1.2:58000\"\n\
             allowed_hosts = [\"nas.local\"]\n",
            Path::new("config.toml"),
        )
        .expect("legacy config parses");
        assert_eq!(cfg.dev.allowed_hosts, vec!["nas.local"]);
    }

    #[test]
    fn write_config_str_if_absent_never_overwrites() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("nested").join("config.toml");
        assert!(
            write_config_str_if_absent(&path, "[emby]\nplayer = \"iina\"\n")
                .expect("seed absent")
        );
        // A second seed (or a seed racing a patch) leaves the file alone.
        assert!(
            !write_config_str_if_absent(&path, "[emby]\nplayer = \"vlc\"\n")
                .expect("seed existing")
        );
        let cfg = Config::load_file(&path).expect("load seeded");
        assert_eq!(cfg.emby.player, "iina");
    }

    #[test]
    fn write_created_config_file_removes_partial_on_write_failure() {
        use std::io::Write as _;
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        // Stage the exact state write_config_str_if_absent is in after
        // a successful create_new, then inject a mid-write failure.
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .expect("create_new");
        let err = write_created_config_file(&path, file, |f| {
            f.write_all(b"[emby]\nplayer = \"ii")?;
            Err(std::io::Error::other("injected write failure"))
        })
        .expect_err("injected failure must propagate");
        assert_eq!(err.to_string(), "injected write failure");
        // The partial file is gone, so the next startup can re-seed
        // instead of loading (or preserving) a truncated config.
        assert!(!path.exists(), "partial config must be removed");
        assert!(
            write_config_str_if_absent(&path, "[emby]\nplayer = \"iina\"\n")
                .expect("re-seed after cleanup")
        );
        let cfg = Config::load_file(&path).expect("load re-seeded");
        assert_eq!(cfg.emby.player, "iina");
    }

    #[test]
    fn write_default_validates_template_and_preserves_existing() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        Config::write_default(&path).expect("write default");
        // The bundled template must itself be a valid full Config.
        Config::load_file(&path).expect("default template parses");
        // Existing (even invalid) config is preserved, never replaced.
        std::fs::write(&path, "[server\nbroken").expect("write broken");
        let err = Config::write_default(&path)
            .expect_err("must not overwrite existing config");
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(
            std::fs::read_to_string(&path).expect("read preserved"),
            "[server\nbroken"
        );
    }

    #[test]
    fn existing_config_path_none_when_absent() {
        let dir = tempdir().expect("tempdir");
        assert_eq!(existing_config_path(dir.path()), None);
    }

    #[test]
    fn existing_config_path_resolves_config_toml() {
        let dir = tempdir().expect("tempdir");
        assert_eq!(existing_config_path(dir.path()), None);
        write_config(dir.path(), "config.toml", "[emby]\n");
        assert_eq!(
            existing_config_path(dir.path()),
            Some(dir.path().join("config.toml")),
            "config.toml must resolve once present"
        );
    }

    #[test]
    fn missing_config_dir_errors() {
        let dir = tempdir().expect("tempdir");
        let err = Config::load_from_dir(dir.path()).unwrap_err();
        assert!(matches!(err, ConfigError::NotFound(_)));
    }

    #[test]
    fn tmdb_section_effective_key_prefers_user_key() {
        let sec = TmdbSection {
            api_key: Some("user-key".to_owned()),
        };
        assert_eq!(sec.effective_api_key(), "user-key");
    }

    #[test]
    fn tmdb_section_falls_back_to_builtin_key() {
        assert_eq!(
            TmdbSection::default().effective_api_key(),
            TMDB_BUILTIN_API_KEY
        );
        let empty = TmdbSection {
            api_key: Some(String::new()),
        };
        assert_eq!(empty.effective_api_key(), TMDB_BUILTIN_API_KEY);
    }

    #[test]
    fn bangumi_date_preference_parses_tmdb() {
        let dir = tempdir().expect("tempdir");
        write_config(
            dir.path(),
            "config.toml",
            "[bangumi]\ndate_preference = \"tmdb\"\n",
        );
        let cfg = Config::load_from_dir(dir.path()).expect("load");
        assert_eq!(cfg.bangumi.date_preference, DatePreference::Tmdb);
    }

    #[test]
    fn bangumi_new_fields_default() {
        let dir = tempdir().expect("tempdir");
        write_config(dir.path(), "config.toml", "[bangumi]\n");
        let cfg = Config::load_from_dir(dir.path()).expect("load");
        assert!(cfg.bangumi.enabled);
        assert!(!cfg.bangumi.allow_duplicate);
        // History backfill defaults to per-collection scope (false).
        assert!(!cfg.bangumi.history_follow_media_server);
        assert_eq!(
            cfg.bangumi.duplicate_throttle_secs,
            DEFAULT_BANGUMI_THROTTLE_SECS
        );
        assert_eq!(
            cfg.bangumi.duplicate_throttle().as_secs(),
            DEFAULT_BANGUMI_THROTTLE_SECS
        );
        assert_eq!(cfg.bangumi.date_preference, DatePreference::Emby);
    }

    #[test]
    fn sync_master_switches_default_on_and_parse_false() {
        let dir = tempdir().expect("tempdir");
        write_config(
            dir.path(),
            "config.toml",
            "[trakt]\nenabled = false\n[bangumi]\nenabled = false\n",
        );
        let cfg = Config::load_from_dir(dir.path()).expect("load");
        assert!(!cfg.trakt.enabled);
        assert!(!cfg.bangumi.enabled);

        let dir2 = tempdir().expect("tempdir");
        write_config(dir2.path(), "config.toml", "[trakt]\n[bangumi]\n");
        let cfg2 = Config::load_from_dir(dir2.path()).expect("load");
        assert!(cfg2.trakt.enabled);
        assert!(cfg2.bangumi.enabled);
    }

    #[test]
    fn bangumi_throttle_honoured_on_load() {
        let dir = tempdir().expect("tempdir");
        write_config(
            dir.path(),
            "config.toml",
            "[bangumi]\nduplicate_throttle_secs = 0\n",
        );
        let cfg = Config::load_from_dir(dir.path()).expect("load");
        assert_eq!(cfg.bangumi.duplicate_throttle_secs, 0);
        assert_eq!(cfg.bangumi.duplicate_throttle().as_secs(), 0);

        let dir2 = tempdir().expect("tempdir");
        write_config(
            dir2.path(),
            "config.toml",
            "[bangumi]\nduplicate_throttle_secs = 10\n",
        );
        let cfg2 = Config::load_from_dir(dir2.path()).expect("load");
        assert_eq!(cfg2.bangumi.duplicate_throttle_secs, 10);
        assert_eq!(cfg2.bangumi.duplicate_throttle().as_secs(), 10);

        let dir3 = tempdir().expect("tempdir");
        write_config(
            dir3.path(),
            "config.toml",
            "[bangumi]\nduplicate_throttle_secs = 600\n",
        );
        let cfg3 = Config::load_from_dir(dir3.path()).expect("load");
        assert_eq!(cfg3.bangumi.duplicate_throttle_secs, 600);

        let dir4 = tempdir().expect("tempdir");
        write_config(
            dir4.path(),
            "config.toml",
            "[bangumi]\nduplicate_throttle_secs = 99999999\n",
        );
        let cfg4 = Config::load_from_dir(dir4.path()).expect("load");
        assert_eq!(
            cfg4.bangumi.duplicate_throttle_secs,
            MAX_BANGUMI_THROTTLE_SECS
        );
        assert_eq!(
            cfg4.bangumi.duplicate_throttle().as_secs(),
            MAX_BANGUMI_THROTTLE_SECS
        );
    }

    #[test]
    fn bangumi_allow_duplicate_parses() {
        let dir = tempdir().expect("tempdir");
        write_config(
            dir.path(),
            "config.toml",
            "[bangumi]\nallow_duplicate = true\n",
        );
        let cfg = Config::load_from_dir(dir.path()).expect("load");
        assert!(cfg.bangumi.allow_duplicate);
    }

    #[test]
    fn bangumi_history_follow_media_server_parses() {
        let dir = tempdir().expect("tempdir");
        write_config(
            dir.path(),
            "config.toml",
            "[bangumi]\nhistory_follow_media_server = true\n",
        );
        let cfg = Config::load_from_dir(dir.path()).expect("load");
        assert!(cfg.bangumi.history_follow_media_server);
    }

    #[test]
    fn tmdb_section_parses_from_config() {
        let dir = tempdir().expect("tempdir");
        write_config(
            dir.path(),
            "config.toml",
            "[tmdb]\napi_key = \"my-key\"\n",
        );
        let cfg = Config::load_from_dir(dir.path()).expect("load");
        assert_eq!(cfg.tmdb.effective_api_key(), "my-key");
    }

    #[test]
    fn path_translation_pairs_from_path_map() {
        let body = r#"
[[path_map]]
src = "/mnt/disk1"
dst = "E:"

[[path_map]]
src = "/mnt/disk2/media"
dst = 'F:\media'
"#;
        let dir = tempdir().expect("tempdir");
        write_config(dir.path(), "config.toml", body);
        let cfg = Config::load_from_dir(dir.path()).expect("load");
        assert_eq!(
            cfg.path_translation_pairs(),
            vec![
                ("/mnt/disk1".to_owned(), "E:".to_owned()),
                ("/mnt/disk2/media".to_owned(), r"F:\media".to_owned()),
            ]
        );
    }

    #[test]
    fn gui_update_channel_parses_and_defaults() {
        let dir = tempdir().expect("tempdir");
        write_config(
            dir.path(),
            "config.toml",
            "[gui]\nupdate_channel = \"nightly\"\n",
        );
        let cfg = Config::load_from_dir(dir.path()).expect("load");
        assert_eq!(cfg.gui.update_channel, Some(UpdateChannel::Nightly));

        write_config(
            dir.path(),
            "config.toml",
            "[gui]\nupdate_channel = \"stable\"\n",
        );
        let cfg = Config::load_from_dir(dir.path()).expect("load");
        assert_eq!(cfg.gui.update_channel, Some(UpdateChannel::Stable));

        write_config(dir.path(), "config.toml", "[gui]\ncheck_update = true\n");
        let cfg = Config::load_from_dir(dir.path()).expect("load");
        assert_eq!(cfg.gui.update_channel, None);
    }

    #[test]
    fn chapters_priority_defaults_and_parses_all_variants()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        // Legacy config without chapters_priority defaults to Fallback.
        write_config(dir.path(), "config.toml", "[dev]\npretty_title = true\n");
        let cfg = Config::load_from_dir(dir.path())?;
        assert_eq!(cfg.dev.chapters_priority, ChaptersPriority::Fallback);

        write_config(
            dir.path(),
            "config.toml",
            "[dev]\nchapters_priority = \"fallback\"\n",
        );
        let cfg = Config::load_from_dir(dir.path())?;
        assert_eq!(cfg.dev.chapters_priority, ChaptersPriority::Fallback);

        write_config(
            dir.path(),
            "config.toml",
            "[dev]\nchapters_priority = \"override\"\n",
        );
        let cfg = Config::load_from_dir(dir.path())?;
        assert_eq!(cfg.dev.chapters_priority, ChaptersPriority::Override);

        write_config(
            dir.path(),
            "config.toml",
            "[dev]\nchapters_priority = \"off\"\n",
        );
        let cfg = Config::load_from_dir(dir.path())?;
        assert_eq!(cfg.dev.chapters_priority, ChaptersPriority::Off);

        Ok(())
    }

    #[test]
    fn gui_sync_notify_mode_defaults_and_parses_all_variants()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        write_config(dir.path(), "config.toml", "[gui]\ncheck_update = true\n");
        let cfg = Config::load_from_dir(dir.path())?;
        assert_eq!(cfg.gui.sync_notify_mode, SyncNotifyMode::FailureOnly);

        for (raw, expected) in [
            ("off", SyncNotifyMode::Off),
            ("failure_only", SyncNotifyMode::FailureOnly),
            ("all", SyncNotifyMode::All),
        ] {
            write_config(
                dir.path(),
                "config.toml",
                &format!("[gui]\nsync_notify_mode = \"{raw}\"\n"),
            );
            let cfg = Config::load_from_dir(dir.path())?;
            assert_eq!(cfg.gui.sync_notify_mode, expected);
            assert_eq!(cfg.gui.sync_notify_mode.as_str(), raw);
        }

        Ok(())
    }

    #[test]
    fn gui_legacy_onboarding_and_sync_history_keys_are_ignored()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        // Local deviation: no onboarding flow and no configurable
        // recent-sync persistence (the JSONL history is always on,
        // capped in the GUI). Configs written by upstream builds that
        // carry those keys must still load, with the keys ignored.
        let dir = tempdir()?;
        write_config(
            dir.path(),
            "config.toml",
            "[gui]\n\
             check_update = true\n\
             onboarding_completed = true\n\
             persist_recent_syncs = false\n\
             recent_sync_limit = 0\n",
        );
        let cfg = Config::load_from_dir(dir.path())?;
        assert!(cfg.gui.check_update);
        Ok(())
    }

    #[test]
    fn trakt_effective_client_id_prefers_configured_value() {
        let mut trakt = TraktSection::default();
        assert!(!trakt.using_custom_client_id());
        // With no configured value the built-in constant decides the outcome.
        let builtin = TRAKT_BUILTIN_CLIENT_ID
            .map(str::trim)
            .filter(|s| !s.is_empty());
        assert_eq!(trakt.effective_client_id(), builtin);
        assert_eq!(TraktSection::has_builtin_client_id(), builtin.is_some());

        trakt.client_id = "  my-app-id  ".to_owned();
        assert!(trakt.using_custom_client_id());
        assert_eq!(trakt.effective_client_id(), Some("my-app-id"));

        // Whitespace-only values are treated as unset so the built-in ID (when
        // compiled in) still applies.
        trakt.client_id = "   ".to_owned();
        assert!(!trakt.using_custom_client_id());
        assert_eq!(trakt.effective_client_id(), builtin);
    }

    #[test]
    fn trakt_effective_client_secret_only_applies_to_custom_client_id() {
        // No custom Client ID: a leftover secret must never be sent.
        let mut trakt = TraktSection {
            client_secret: "  leftover-secret  ".to_owned(),
            ..TraktSection::default()
        };
        assert_eq!(trakt.effective_client_secret(), "");

        // Custom Client ID: the trimmed secret is forwarded.
        trakt.client_id = "my-app-id".to_owned();
        assert_eq!(trakt.effective_client_secret(), "leftover-secret");

        // Whitespace-only secret resolves to the empty string.
        trakt.client_secret = "   ".to_owned();
        assert_eq!(trakt.effective_client_secret(), "");

        // Blank Client ID falls back to the built-in one: secret dropped again.
        trakt.client_secret = "leftover-secret".to_owned();
        trakt.client_id = "   ".to_owned();
        assert_eq!(trakt.effective_client_secret(), "");
    }

    #[test]
    fn trakt_section_keeps_legacy_fields_deserializable()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = tempdir()?;
        write_config(
            dir.path(),
            "config.toml",
            "[trakt]\n\
             client_id = \"legacy-id\"\n\
             client_secret = \"legacy-secret\"\n\
             user_name = \"legacy-user\"\n\
             redirect_uri = \"http://localhost:58000/trakt_auth\"\n",
        );
        let cfg = Config::load_from_dir(dir.path())?;
        assert_eq!(cfg.trakt.client_id, "legacy-id");
        assert_eq!(cfg.trakt.client_secret, "legacy-secret");
        assert_eq!(cfg.trakt.user_name, "legacy-user");
        assert_eq!(cfg.trakt.redirect_uri, "http://localhost:58000/trakt_auth");
        assert!(cfg.trakt.using_custom_client_id());
        assert_eq!(cfg.trakt.effective_client_id(), Some("legacy-id"));

        Ok(())
    }
}
