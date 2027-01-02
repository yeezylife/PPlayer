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
    /// player via its single `--http-proxy` flag when set.
    pub proxy_http: Option<String>,
    /// Proxy for HTTPS traffic.  Usually an HTTP proxy server that speaks
    /// CONNECT tunnelling (`http://host:port`), but can also be `https://`.
    /// Legacy single-sided config (only this set): API clients use it for
    /// HTTPS only, but the player's single `--http-proxy` flag has no
    /// per-scheme routing or private-range bypass, so mpv sends all media
    /// (HTTP and private-network targets included) through it.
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
    /// When true, skip realtime playback progress heartbeats to Emby/Jellyfin.
    /// On player exit the final stop position is still reported (or the item
    /// is marked played once the completion threshold is reached). Plex is
    /// unaffected.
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
            kill_process_at_start: false,
            proxy_http: None,
            proxy_https: None,
            // Upstream semantics accepted 2027-01-01: default off, so
            // a hand-written config with proxy URLs but no
            // `proxy_enabled` key flips to direct connections on
            // upgrade. Sync then fails with the usual failure toast /
            // history record, but nothing names the proxy switch as
            // the cause; configs written by the GUI carry the key
            // explicitly and are unaffected.
            proxy_enabled: false,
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
#[derive(Debug, Clone, Deserialize)]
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
    /// Record completed playbacks in the local Overview timeline even
    /// when no Bangumi / Trakt sync result was produced for them.
    /// Defaults to `true` (the upstream local-timeline behaviour).
    /// Accepted decision (user, 2026-12-31): the default stays
    /// `true`, so upgrading starts recording completed playbacks
    /// to the local JSONL history even when Bangumi / Trakt sync
    /// was never configured. Setting it to `false` is the privacy
    /// opt-out for local-only playback records: nothing is
    /// persisted for a completion that produced no sync result.
    /// Records that do carry a Bangumi / Trakt result are
    /// unaffected and keep persisting to the local sync history
    /// exactly as before.
    #[serde(default = "default_true")]
    pub local_playback_history: bool,
}

impl Default for GuiSection {
    fn default() -> Self {
        Self {
            speed_limit_mb: 0,
            server_cache_path: None,
            download_dir: None,
            silent_start: true,
            check_update: false,
            update_channel: None,
            autostart: false,
            sync_notify_mode: SyncNotifyMode::default(),
            local_playback_history: true,
        }
    }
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
    ///
    /// Local deviation (existing-config closure): a field missing from
    /// an existing config file deserializes to empty (disabled, the
    /// pre-port posture), *not* to the fresh-install `.` wildcard in
    /// [`TraktSection::default`]. Fresh templates/`with_defaults`
    /// carry `.` explicitly, so upgrading never silently enables
    /// Trakt sync for configs that never opted in; an explicit
    /// `enable_host = ""` likewise stays disabled.
    #[serde(default)]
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

/// Fresh-install Trakt defaults: `enable_host = "."` (all hosts).
///
/// This is deliberately *not* what a missing `[trakt]` section/field
/// in an existing config file deserializes to (see the `enable_host`
/// field docs): only fresh templates and
/// [`Config::with_defaults`](crate::Config::with_defaults) — which
/// funnel through this `Default` impl, not serde — start enabled.
impl Default for TraktSection {
    fn default() -> Self {
        Self {
            enabled: true,
            client_id: String::new(),
            client_secret: String::new(),
            user_name: String::new(),
            redirect_uri: default_redirect_uri(),
            enable_host: ".".to_owned(),
            allow_duplicate: false,
            duplicate_throttle_secs: DEFAULT_DUPLICATE_THROTTLE_SECS,
        }
    }
}

/// `[trakt]` section for an existing config file that has no such
/// section: identical to the fresh defaults except `enable_host`
/// stays empty (disabled), matching the pre-port posture so an
/// upgrade cannot silently enable Trakt sync.
fn trakt_section_missing_from_existing_config() -> TraktSection {
    TraktSection {
        enable_host: String::new(),
        ..TraktSection::default()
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
    // Missing section in an existing file: keep Trakt disabled (see
    // `trakt_section_missing_from_existing_config`). `RawConfig`'s
    // derived `Default` (fresh `with_defaults`) still uses
    // `TraktSection::default`, i.e. `enable_host = "."`.
    #[serde(default = "trakt_section_missing_from_existing_config")]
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

/// What occupies the canonical config path in a directory.
///
/// Local deviation (bad-config-shape closure): `is_file()` alone
/// conflates a genuinely absent config with a present but
/// unusable one (a directory, a symlink loop, a FIFO, an
/// unreadable path). Treating the latter as missing made callers
/// materialize-or-fall-back to fresh-install defaults — including
/// Trakt `enable_host = "."` — silently running with sync fully
/// open over a config the user actually has. Only
/// [`ConfigPresence::Missing`] may take the fresh-install path;
/// [`ConfigPresence::Invalid`] must fail closed with the error
/// surfaced.
#[derive(Debug)]
pub enum ConfigPresence {
    /// No config yet: the path (or its parent) does not exist, or
    /// it is a dangling symlink whose target does not exist yet
    /// (materializing seeds the target, keeping the link).
    Missing,
    /// A regular file is present (possibly through symlinks).
    Present(PathBuf),
    /// Something is present but cannot be a config file, or its
    /// shape cannot even be determined (permission error, symlink
    /// loop, non-regular file).
    Invalid {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// Classify the canonical config path in `dir` (see
/// [`ConfigPresence`]).
#[must_use]
pub fn config_presence(dir: &Path) -> ConfigPresence {
    let path = dir.join(CONFIG_FILE_NAME);
    match std::fs::metadata(&path) {
        Ok(meta) if meta.is_file() => ConfigPresence::Present(path),
        Ok(_) => ConfigPresence::Invalid {
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "config path exists but is not a regular file",
            ),
            path,
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // Genuinely absent, or a dangling symlink: only the
            // latter has a link at the path itself. A dangling
            // chain ending at a missing target is still a fresh
            // install (seeding creates the target); a chain that
            // cannot be resolved (loop, permission) is present
            // but invalid, never missing.
            match std::fs::symlink_metadata(&path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    ConfigPresence::Missing
                }
                Ok(meta) if meta.file_type().is_symlink() => {
                    match resolve_symlink_target(&path) {
                        Ok(_) => ConfigPresence::Missing,
                        Err(source) => ConfigPresence::Invalid { path, source },
                    }
                }
                // Raced with a create/delete between the two stats,
                // or a non-link whose target vanished: treat as
                // missing; the subsequent load/materialize
                // re-checks and surfaces any real error.
                Ok(_) => ConfigPresence::Missing,
                Err(source) => ConfigPresence::Invalid { path, source },
            }
        }
        Err(source) => ConfigPresence::Invalid { path, source },
    }
}

/// Whether `dir` genuinely has no config yet, so fresh-install
/// defaults (Trakt `enable_host = "."`) may apply. A present but
/// unreadable/invalid-shape config returns `false`: callers must
/// fail closed instead of running defaults with sync open.
#[must_use]
pub fn config_genuinely_missing(dir: &Path) -> bool {
    matches!(config_presence(dir), ConfigPresence::Missing)
}

/// Stricter absence proof for fail-closed callers (GUI startup
/// visibility, CLI subcommands): `Ok(())` only when no config
/// exists *and* no dangling symlink hides where it would be —
/// neither at `config.toml` itself nor at `dir` or any ancestor
/// of it. [`config_presence`] deliberately calls a dangling
/// `config.toml` link [`ConfigPresence::Missing`] so fresh-install
/// materialisation can seed its target, and it cannot see a
/// dangling directory link at all (the joined path simply does
/// not exist). For a caller deciding "no config, run defaults /
/// connect directly", both shapes mean a config the user had —
/// possibly with `silent_start = false` or an enabled proxy —
/// whose target was deleted, so they must fail closed instead.
/// `Err(path)` names the dangling (or uncheckable) link. A
/// genuinely missing directory chain is still `Ok(())`, as is a
/// directory reached through a live symlink.
pub fn config_absent_without_dangling_link(
    dir: &Path,
) -> std::result::Result<(), PathBuf> {
    let path = dir.join(CONFIG_FILE_NAME);
    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        // Present (a dangling link, or raced with a create) or
        // uncheckable: not proof of absence either way.
        _ => return Err(path),
    }
    for ancestor in dir.ancestors() {
        // A relative path's ancestor chain ends in "" (the
        // implicit current directory). That is not a link to
        // check, and on Windows `symlink_metadata("")` fails
        // with InvalidFilename rather than NotFound, which
        // would misread every relative config dir (the CLI
        // search's "." entry, an explicit `--config-dir cfg`)
        // as uncheckable and refuse a genuinely absent config.
        if ancestor.as_os_str().is_empty() {
            continue;
        }
        match std::fs::symlink_metadata(ancestor) {
            Ok(meta) if meta.file_type().is_symlink() => {
                match std::fs::metadata(ancestor) {
                    Ok(target) if target.is_dir() => {}
                    // Dangling, looping, pointing at a non-directory,
                    // or unresolvable: the config directory the user
                    // pointed at is gone, not never-existed.
                    _ => return Err(ancestor.to_path_buf()),
                }
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(ancestor.to_path_buf()),
        }
    }
    Ok(())
}

/// The path of the config file in `dir`, if a regular file is
/// present there.
///
/// Returns `None` when no config file is present yet — including
/// a present-but-invalid shape (directory, symlink loop), which
/// [`config_presence`] distinguishes; callers deciding whether
/// fresh-install defaults may apply must use
/// [`config_genuinely_missing`], not this. Because there is only
/// one canonical name, the file callers write to always matches
/// the one the app loaded — no shadow file can ever reset the
/// user's settings.
#[must_use]
pub fn existing_config_path(dir: &Path) -> Option<PathBuf> {
    match config_presence(dir) {
        ConfigPresence::Present(path) => Some(path),
        ConfigPresence::Missing | ConfigPresence::Invalid { .. } => None,
    }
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
    let target = resolve_symlink_target(path)?;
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

/// Resolve `path` through symlinks to the file a config write should
/// replace (see `resolve_symlink_target`). Exposed for the GUI's raw
/// snapshot rollback, which must follow a symlinked `config.toml`
/// (dotfiles setups) exactly like [`write_config_str`] instead of
/// replacing the link itself with a regular file.
pub fn resolve_config_write_target(path: &Path) -> std::io::Result<PathBuf> {
    resolve_symlink_target(path)
}

/// Resolve `path` through symlinks to the file a write should replace.
///
/// Existing targets go through [`std::fs::canonicalize`] (whole chain).
/// A dangling link cannot canonicalize, so its target is resolved
/// manually (relative targets against the link's directory), following
/// further links up to a bound; the write then creates the target file
/// and the link stays intact. Non-links (including not-yet-existing
/// paths) return `path` as-is.
///
/// A chain that exceeds the hop bound — a symlink loop, or an
/// implausibly long chain — is an error, never a fallback to writing
/// over the link itself: the atomic replace in the caller would
/// otherwise silently swap the user's symlink (e.g. a dotfiles link)
/// for a regular file instead of surfacing the loop.
fn resolve_symlink_target(path: &Path) -> std::io::Result<PathBuf> {
    let mut current = path.to_path_buf();
    // Bound chain following like the kernel's ELOOP limit: at most
    // 40 links are followed, the 41st is the error.
    let mut hops = 0;
    loop {
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                // Canonicalize only the initial path: retrying it
                // after each manual hop would let a 41..=80-link
                // chain to an existing target slip past the bound
                // below (once the remaining chain fits the kernel
                // limit, canonicalize succeeds), contradicting the
                // strict hop bound. After the first hop, resolution
                // is manual-only.
                if hops == 0
                    && let Ok(canonical) = std::fs::canonicalize(&current)
                {
                    return Ok(canonical);
                }
                if hops >= 40 {
                    return Err(std::io::Error::other(format!(
                        "too many levels of symbolic links (ELOOP) \
                         resolving {}",
                        path.display()
                    )));
                }
                hops += 1;
                // Dangling (or looping) link: follow it manually.
                // A read_link failure here (e.g. the link vanished
                // mid-resolve) propagates instead of falling back to
                // replacing the link path itself.
                let link = std::fs::read_link(&current)?;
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
            Ok(_) => return Ok(current),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(current);
            }
            Err(e) => return Err(e),
        }
    }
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
    // Follow a symlinked config like `write_config_str`: a link to an
    // existing file is "already exists" (never overwritten), while a
    // dangling link seeds its target and stays intact. `create_new`
    // on the link itself would report `AlreadyExists` for both and
    // leave a dangling-link config unmaterialized forever.
    let target = resolve_symlink_target(path)?;
    if let Some(dir) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let body = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    // A seeded config may carry tokens (a user template adopted
    // verbatim): create it owner-only on Unix instead of inheriting
    // the umask default (typically world-readable 0o644), matching
    // `write_config_str`'s restrictive tempfile default for new
    // files. Existing files are never touched (AlreadyExists).
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = match etlp_core::open_regular_file_with_options(
        &target,
        &mut options,
    ) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Ok(false);
        }
        Err(e) => return Err(e),
    };
    write_created_config_file(&target, file, |file| {
        #[cfg(target_os = "windows")]
        file.write_all(&[0xEF, 0xBB, 0xBF])?;
        file.write_all(body.as_bytes())?;
        file.sync_all()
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

// ── Proxy legality ───────────────────────────────────────────────────────────
//
// `Config::parse_toml` / `load_file` deliberately stay permissive
// about an illegal *enabled* proxy: the GUI must be able to load
// such a hand-edited config to display and repair it (unified
// proxy save, switching the proxy off), and the patch layer must
// be able to read it before writing the fix. Legality is instead
// enforced at every *adoption* boundary — any path that would
// run with the config (GUI write/reload/start, the server's
// per-request hot reload, CLI startup/subcommands) must call
// [`validate_enabled_proxy_config`] first and fail closed / keep
// the previous config, never silently connect directly.

/// Normalize and validate one proxy address, mirroring the
/// frontend `normalizeProxyInput` (`proxyUrl.ts`) semantics:
/// empty clears, a bare `host:port` gains `http://`, only
/// `http://`/`https://` proxy servers are supported, an
/// explicit port is required (mpv/libcurl defaults a
/// port-less proxy to 1080 while reqwest uses the scheme
/// default 80/443, so the consumers would diverge), and
/// malformed authorities, empty/zero/out-of-range ports,
/// whitespace, and path/query/fragment are rejected. The
/// backend must not trust the frontend to have validated:
/// without this, an illegal address was persisted and the
/// client builders silently fell back to direct connections.
/// Error messages never echo the value (it may carry proxy
/// credentials).
pub fn normalize_proxy_input(
    raw: Option<&str>,
) -> std::result::Result<Option<String>, String> {
    let trimmed = raw.map(str::trim).unwrap_or_default();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("invalid proxy URL format".to_owned());
    }

    let (scheme, candidate) =
        if let Some((raw_scheme, rest)) = trimmed.split_once("://") {
            let valid_scheme = raw_scheme
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
                && raw_scheme.chars().all(|c| {
                    c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')
                });
            if !valid_scheme {
                return Err("invalid proxy URL format".to_owned());
            }
            let scheme = raw_scheme.to_ascii_lowercase();
            if scheme != "http" && scheme != "https" {
                return Err(format!(
                    "unsupported proxy scheme: {scheme} (only http/https)"
                ));
            }
            if rest.is_empty() || rest.starts_with('/') {
                return Err("invalid proxy URL format".to_owned());
            }
            let candidate = format!("{scheme}://{rest}");
            (scheme, candidate)
        } else {
            if trimmed.starts_with('/') {
                return Err("invalid proxy URL format".to_owned());
            }
            ("http".to_owned(), format!("http://{trimmed}"))
        };

    // Reject shapes WHATWG URL parsing tolerates or folds away:
    // bare `?`/`#`, backslashes, non-root or dot path segments,
    // and an explicit empty port (`127.0.0.1:`).
    let after_scheme = &candidate[scheme.len() + 3..];
    if after_scheme.contains(['?', '#', '\\']) {
        return Err("invalid proxy URL format".to_owned());
    }
    let (authority, path) = match after_scheme.find('/') {
        Some(idx) => (&after_scheme[..idx], &after_scheme[idx..]),
        None => (after_scheme, ""),
    };
    if !path.is_empty() && path != "/" {
        return Err("invalid proxy URL format".to_owned());
    }
    let host_port = match authority.rfind('@') {
        Some(idx) => &authority[idx + 1..],
        None => authority,
    };
    if host_port.is_empty() {
        return Err("invalid proxy URL format".to_owned());
    }
    // An explicit port is required, checked on the raw
    // authority text: URL parsing elides an explicit default
    // port (`http://host:80` parses port-less), which is fine
    // for every consumer and must stay accepted, while a
    // truly port-less address diverges (see above).
    if host_port.starts_with('[') {
        let Some(close) = host_port.find(']') else {
            return Err("invalid proxy URL format".to_owned());
        };
        let after_bracket = &host_port[close + 1..];
        if !after_bracket.starts_with(':') || after_bracket.len() == 1 {
            return Err("invalid proxy URL format".to_owned());
        }
    } else {
        match host_port.rfind(':') {
            Some(idx) if idx + 1 < host_port.len() => {}
            _ => return Err("invalid proxy URL format".to_owned()),
        }
    }

    let parsed = url::Url::parse(&candidate)
        .map_err(|_| "invalid proxy URL format".to_owned())?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err("invalid proxy URL format".to_owned());
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err("invalid proxy URL format".to_owned());
    }
    if parsed.port() == Some(0) {
        return Err("invalid proxy URL format".to_owned());
    }
    if parsed.query().is_some()
        || parsed.fragment().is_some()
        || !matches!(parsed.path(), "" | "/")
    {
        return Err("invalid proxy URL format".to_owned());
    }

    Ok(Some(
        candidate.strip_suffix('/').unwrap_or(&candidate).to_owned(),
    ))
}

/// Fail closed when the proxy switch is on but a configured
/// proxy address is illegal: adopting such a config would make
/// every client silently connect directly instead of through
/// the proxy the user enabled. A disabled proxy retains its
/// addresses inertly, so they are not validated here (saving an
/// address still validates it via [`normalize_proxy_input`]).
///
/// Validation discards the normalized form, so the stored value
/// may still be a hand-edited shape (surrounding whitespace,
/// uppercase scheme, bare `host:port`, trailing `/`, empty).
/// Every consumer must therefore re-normalize equivalently —
/// trim, blank-as-unset (including for the HTTPS fallback),
/// bare-address `http://`, scheme case folding — as the reqwest
/// clients (`etlp-net`, `etlp-sync`) and mpv's `--http-proxy`
/// builder (`etlp-player`) each do; a consumer that reads the
/// raw value diverges silently from the rest.
pub fn validate_enabled_proxy_config(
    config: &Config,
) -> std::result::Result<(), String> {
    if !config.dev.proxy_enabled {
        return Ok(());
    }
    for (key, value) in [
        ("proxy_http", config.dev.proxy_http.as_deref()),
        ("proxy_https", config.dev.proxy_https.as_deref()),
    ] {
        normalize_proxy_input(value)
            .map_err(|e| format!("invalid dev.{key}: {e}"))?;
    }
    Ok(())
}

impl Config {
    /// Load `config.toml` from `dir`.
    ///
    /// [`ConfigError::NotFound`] means genuinely missing (fresh
    /// install; defaults may apply). A present but
    /// invalid-shape config (directory, symlink loop, unreadable)
    /// is [`ConfigError::Io`], never `NotFound`, so no caller can
    /// mistake it for a new install and run fresh defaults with
    /// Trakt sync fully open.
    pub fn load_from_dir(dir: &Path) -> Result<Self> {
        match config_presence(dir) {
            ConfigPresence::Present(path) => Self::load_file(&path),
            ConfigPresence::Missing => {
                Err(ConfigError::NotFound(dir.to_path_buf()))
            }
            ConfigPresence::Invalid { path, source } => {
                Err(ConfigError::Io { path, source })
            }
        }
    }

    /// Load a specific TOML config file, tolerating a UTF-8 BOM.
    ///
    /// A non-regular file at `path` (FIFO, directory, device) is
    /// an IO error, never read: opening a FIFO would block until
    /// a writer appears, deadlocking callers holding the config
    /// lock (see [`etlp_core::open_regular_file`]). Every config read goes
    /// through here or [`Self::load_from_dir`], so no entry point
    /// can bypass the presence closure with a bare read.
    pub fn load_file(path: &Path) -> Result<Self> {
        let raw =
            etlp_core::read_regular_file_to_string(path).map_err(|source| {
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
        // A whitespace-only token is unconfigured, and a pasted
        // token's surrounding whitespace is not part of it.
        // Trimming at this single load boundary makes every
        // downstream `is_empty` gate (sync skip, account
        // fingerprint, GUI status) agree, instead of a blank
        // token reaching the API as `Bearer    ` and failing
        // as a rejected credential.
        bangumi.access_token = bangumi.access_token.trim().to_owned();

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
# kill_process_at_start = false
# pretty_title = true
# user_agent = \"Kiseki\"   # inert: identity is fixed to Tsukimi, this no longer takes effect

[trakt]
# Fresh installs sync Trakt for every host (\".\"). This line is explicit:
# deleting it from an existing config disables Trakt sync (empty), it does
# not fall back to \".\".
enable_host = \".\"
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
    fn enabled_proxy_legality_is_an_adoption_check_not_a_parse_check() {
        // Parsing stays permissive so the GUI can load and repair
        // a hand-edited illegal enabled proxy; adoption paths
        // reject it via `validate_enabled_proxy_config`.
        let path = Path::new("config.toml");
        let illegal = "[dev]\n\
            proxy_http = \"socks5://user:secret@127.0.0.1:1080\"\n\
            proxy_https = \"http://127.0.0.1:7890\"\n\
            proxy_enabled = true\n";
        let cfg = Config::parse_toml(illegal, path)
            .expect("illegal enabled proxy still parses for repair");
        let err = validate_enabled_proxy_config(&cfg)
            .expect_err("enabled illegal proxy must fail adoption");
        assert!(err.contains("dev.proxy_http"), "{err}");
        assert!(!err.contains("secret"), "error leaked value: {err}");

        // The other side is named when it is the illegal one.
        let mut cfg = cfg;
        cfg.dev.proxy_http = Some("http://127.0.0.1:7890".to_owned());
        cfg.dev.proxy_https = Some("127.0.0.1:".to_owned());
        let err = validate_enabled_proxy_config(&cfg)
            .expect_err("illegal https side must fail adoption");
        assert!(err.contains("dev.proxy_https"), "{err}");

        // Disabled: retained addresses are inert. Enabled with
        // both sides legal (bare host:port included) or empty
        // (no proxy configured) adopts fine.
        cfg.dev.proxy_enabled = false;
        assert!(validate_enabled_proxy_config(&cfg).is_ok());
        cfg.dev.proxy_enabled = true;
        cfg.dev.proxy_https = Some("127.0.0.1:7890".to_owned());
        assert!(validate_enabled_proxy_config(&cfg).is_ok());
        cfg.dev.proxy_http = None;
        cfg.dev.proxy_https = Some(String::new());
        assert!(validate_enabled_proxy_config(&cfg).is_ok());
    }

    #[test]
    fn normalize_proxy_input_shared_semantics() {
        assert_eq!(normalize_proxy_input(None).expect("none"), None);
        assert_eq!(
            normalize_proxy_input(Some(" 127.0.0.1:7890 ")).expect("bare"),
            Some("http://127.0.0.1:7890".to_owned())
        );
        // An explicit default port stays accepted even though
        // URL parsing elides it.
        assert_eq!(
            normalize_proxy_input(Some("http://127.0.0.1:80"))
                .expect("default port"),
            Some("http://127.0.0.1:80".to_owned())
        );
        assert_eq!(
            normalize_proxy_input(Some("https://proxy.example.com:443"))
                .expect("default tls port"),
            Some("https://proxy.example.com:443".to_owned())
        );
        for raw in [
            "socks5://127.0.0.1:1080",
            "http://127.0.0.1:0",
            "http://127.0.0.1:99999",
            "http://127.0.0.1:7890/path",
            "127.0.0.1:",
            // Port-less: mpv/libcurl would default to 1080
            // while reqwest uses the scheme default.
            "127.0.0.1",
            "http://127.0.0.1",
            "http://127.0.0.1/",
            "https://proxy.example.com",
            "[::1]",
            "http://[::1]",
            "user:pass@127.0.0.1",
        ] {
            assert!(
                normalize_proxy_input(Some(raw)).is_err(),
                "expected invalid: {raw}"
            );
        }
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
        assert!(!cfg.dev.kill_process_at_start);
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
    fn proxy_defaults_to_disabled() {
        let defaults = DevSection::default();
        assert!(!defaults.proxy_enabled);
        let dir = tempdir().expect("tempdir");
        write_config(dir.path(), "config.toml", "[emby]\nplayer = \"mpv\"\n");
        let cfg = Config::load_from_dir(dir.path()).expect("load");
        assert!(!cfg.dev.proxy_enabled);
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
    fn bangumi_whitespace_only_token_loads_as_unconfigured() {
        let dir = tempdir().expect("tempdir");
        write_config(
            dir.path(),
            "config.toml",
            "[bangumi]\naccess_token = \"   \"\n",
        );
        let cfg = Config::load_from_dir(dir.path()).expect("load");
        assert!(cfg.bangumi.access_token.is_empty());

        let dir = tempdir().expect("tempdir");
        write_config(
            dir.path(),
            "config.toml",
            "[bangumi]\naccess_token = \"  tok  \"\n",
        );
        let cfg = Config::load_from_dir(dir.path()).expect("load");
        assert_eq!(cfg.bangumi.access_token, "tok");
    }

    #[test]
    fn trakt_enable_host_fresh_defaults_to_dot() {
        // Fresh-install posture only: struct default, in-memory
        // defaults, and the seeded CLI template all start at ".".
        assert_eq!(TraktSection::default().enable_host, ".");
        let fresh = Config::with_defaults(PathBuf::from("config.toml"));
        assert_eq!(fresh.trakt.enable_host, ".");
        let seeded =
            Config::parse_toml(DEFAULT_CONFIG_TOML, Path::new("c.toml"))
                .expect("default template parses");
        assert_eq!(seeded.trakt.enable_host, ".");
    }

    #[test]
    fn trakt_enable_host_missing_in_existing_config_stays_disabled()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        // Missing field, missing section, and explicit empty all keep
        // the pre-port disabled posture; only an explicit "." (or a
        // fresh template) enables every host. Discriminates against
        // the fresh default leaking into existing configs on upgrade.
        for (label, text, expected) in [
            ("missing field", "[trakt]\nclient_id = \"x\"\n", ""),
            ("missing section", "[emby]\nplayer = \"mpv\"\n", ""),
            ("explicit empty", "[trakt]\nenable_host = \"\"\n", ""),
            ("explicit dot", "[trakt]\nenable_host = \".\"\n", "."),
            (
                "explicit list",
                "[trakt]\nenable_host = \"emby.example\"\n",
                "emby.example",
            ),
        ] {
            let dir = tempdir()?;
            write_config(dir.path(), "config.toml", text);
            let cfg = Config::load_from_dir(dir.path())?;
            assert_eq!(cfg.trakt.enable_host, expected, "{label}");
        }
        Ok(())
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

    #[cfg(unix)]
    #[test]
    fn write_config_str_if_absent_creates_owner_only_file() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        assert!(
            write_config_str_if_absent(&path, "[emby]\nplayer = \"iina\"\n")
                .expect("seed absent")
        );
        let mode = std::fs::metadata(&path).expect("meta").permissions().mode()
            & 0o777;
        assert_eq!(mode, 0o600, "seeded config must not be world-readable");
    }

    #[cfg(unix)]
    #[test]
    fn write_config_str_if_absent_seeds_dangling_symlink_target() {
        use std::os::unix::fs::symlink;

        let dir = tempdir().expect("tempdir");
        let link = dir.path().join("config.toml");
        symlink("sub/real.toml", &link).expect("dangling symlink");
        assert!(
            write_config_str_if_absent(&link, "[emby]\nplayer = \"iina\"\n")
                .expect("seed dangling link target"),
            "dangling link must materialize its target, not read as existing"
        );
        assert!(
            std::fs::symlink_metadata(&link)
                .expect("link meta")
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            Config::load_file(&link)
                .expect("load through link")
                .emby
                .player,
            "iina"
        );
        // Now the target exists: a second seed must not overwrite it.
        assert!(
            !write_config_str_if_absent(&link, "[emby]\nplayer = \"vlc\"\n")
                .expect("seed existing target")
        );
        assert_eq!(
            Config::load_file(&link).expect("reload").emby.player,
            "iina"
        );
    }

    #[cfg(unix)]
    #[test]
    fn write_config_str_symlink_loop_errors_and_keeps_links() {
        use std::os::unix::fs::symlink;

        let dir = tempdir().expect("tempdir");
        let a = dir.path().join("a.toml");
        let b = dir.path().join("b.toml");
        symlink(&b, &a).expect("link a -> b");
        symlink(&a, &b).expect("link b -> a");

        // Both writers must surface the loop instead of atomically
        // replacing one of the links with a regular file.
        let err = write_config_str(&a, "[emby]\nplayer = \"vlc\"\n")
            .expect_err("loop must error");
        assert!(
            err.to_string().contains("ELOOP"),
            "error must name the loop, got: {err}"
        );
        let err = write_config_str_if_absent(&a, "[emby]\n")
            .expect_err("loop must error on seed path too");
        assert!(err.to_string().contains("ELOOP"), "got: {err}");
        for link in [&a, &b] {
            assert!(
                std::fs::symlink_metadata(link)
                    .expect("link meta")
                    .file_type()
                    .is_symlink(),
                "loop links must stay intact: {}",
                link.display()
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn write_config_str_41_hop_chain_to_existing_target_errors() {
        use std::os::unix::fs::symlink;

        let dir = tempdir().expect("tempdir");
        let target = dir.path().join("real.toml");
        std::fs::write(&target, "[emby]\nplayer = \"iina\"\n")
            .expect("write target");
        // 41 links in a row ending at an existing file: one past
        // the 40-hop bound. Canonicalizing after a manual hop
        // would rescue this chain (the remaining 40 links fit the
        // kernel limit); the bound must still error and leave
        // every link and the target untouched.
        let mut next = target.clone();
        for i in (0..41).rev() {
            let link = dir.path().join(format!("link{i}.toml"));
            symlink(&next, &link).expect("chain link");
            next = link;
        }
        let head = next;
        let err = write_config_str(&head, "[emby]\nplayer = \"vlc\"\n")
            .expect_err("41-hop chain must exceed the bound");
        assert!(
            err.to_string().contains("ELOOP"),
            "error must name the bound, got: {err}"
        );
        assert!(
            std::fs::symlink_metadata(&head)
                .expect("head meta")
                .file_type()
                .is_symlink(),
            "head link must stay intact"
        );
        assert_eq!(
            Config::load_file(&target).expect("load target").emby.player,
            "iina",
            "target must be untouched"
        );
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
    fn config_presence_distinguishes_missing_from_invalid_shape() {
        // Genuinely missing: fresh-install defaults may apply.
        let dir = tempdir().expect("tempdir");
        assert!(config_genuinely_missing(dir.path()));
        assert!(matches!(
            Config::load_from_dir(dir.path()),
            Err(ConfigError::NotFound(_))
        ));

        // A directory at the config path is present-but-invalid,
        // never missing: load must fail closed (Io), not report
        // NotFound for callers to run fresh defaults with Trakt
        // sync fully open.
        std::fs::create_dir(dir.path().join(CONFIG_FILE_NAME))
            .expect("config directory");
        assert!(!config_genuinely_missing(dir.path()));
        assert_eq!(existing_config_path(dir.path()), None);
        let err = Config::load_from_dir(dir.path())
            .expect_err("directory config must not load as missing");
        assert!(
            matches!(err, ConfigError::Io { .. }),
            "directory config must be Io, got: {err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn config_presence_symlink_shapes() {
        use std::os::unix::fs::symlink;

        // Dangling symlink: genuinely missing (materializing
        // seeds the target), so fresh defaults may apply.
        let dir = tempdir().expect("tempdir");
        symlink("sub/real.toml", dir.path().join(CONFIG_FILE_NAME))
            .expect("dangling symlink");
        assert!(config_genuinely_missing(dir.path()));
        assert!(matches!(
            Config::load_from_dir(dir.path()),
            Err(ConfigError::NotFound(_))
        ));

        // Symlink loop: present-but-invalid, fail closed.
        let dir = tempdir().expect("tempdir");
        let other = dir.path().join("other.toml");
        symlink(&other, dir.path().join(CONFIG_FILE_NAME))
            .expect("loop link a");
        symlink(dir.path().join(CONFIG_FILE_NAME), &other)
            .expect("loop link b");
        assert!(!config_genuinely_missing(dir.path()));
        let err = Config::load_from_dir(dir.path())
            .expect_err("symlink loop must not load as missing");
        assert!(
            matches!(err, ConfigError::Io { .. }),
            "symlink loop must be Io, got: {err}"
        );

        // Symlink to a directory: present-but-invalid.
        let dir = tempdir().expect("tempdir");
        let target = dir.path().join("real-dir");
        std::fs::create_dir(&target).expect("target dir");
        symlink(&target, dir.path().join(CONFIG_FILE_NAME))
            .expect("symlink to dir");
        assert!(!config_genuinely_missing(dir.path()));
        assert!(matches!(
            Config::load_from_dir(dir.path()),
            Err(ConfigError::Io { .. })
        ));

        // Symlink to a regular file: present and loadable.
        let dir = tempdir().expect("tempdir");
        let target = dir.path().join("real.toml");
        std::fs::write(&target, "[emby]\nplayer = \"iina\"\n")
            .expect("write target");
        symlink(&target, dir.path().join(CONFIG_FILE_NAME))
            .expect("symlink to file");
        assert!(!config_genuinely_missing(dir.path()));
        assert_eq!(
            existing_config_path(dir.path()),
            Some(dir.path().join(CONFIG_FILE_NAME))
        );
        assert_eq!(
            Config::load_from_dir(dir.path())
                .expect("load through link")
                .emby
                .player,
            "iina"
        );
    }

    #[test]
    fn config_absent_without_dangling_link_relative_dirs() {
        // Relative dirs are the CLI search's "." entry and an
        // explicit `--config-dir cfg`. Their ancestor chain ends
        // in "", which must not be probed: on Windows probing it
        // errors InvalidFilename (not NotFound) and would refuse
        // a genuinely absent config. This test only discriminates
        // on Windows; on Unix "" probes as NotFound either way.
        assert!(
            config_absent_without_dangling_link(Path::new(
                "no-such-relative-config-dir-7b67d17"
            ))
            .is_ok()
        );
        assert!(
            config_absent_without_dangling_link(Path::new(
                "no-such-relative-config-dir-7b67d17/sub"
            ))
            .is_ok()
        );
    }

    #[cfg(unix)]
    #[test]
    fn config_absent_without_dangling_link_shapes() {
        use std::os::unix::fs::symlink;

        // Genuinely missing, including a missing directory chain.
        let dir = tempdir().expect("tempdir");
        assert!(config_absent_without_dangling_link(dir.path()).is_ok());
        assert!(
            config_absent_without_dangling_link(
                &dir.path().join("no/such/dir")
            )
            .is_ok()
        );

        // Dangling config.toml link: missing for materialisation,
        // not absent for fail-closed callers.
        symlink("gone.toml", dir.path().join(CONFIG_FILE_NAME))
            .expect("dangling config link");
        assert_eq!(
            config_absent_without_dangling_link(dir.path()),
            Err(dir.path().join(CONFIG_FILE_NAME))
        );

        // Dangling directory link: the joined config path does
        // not exist, so only the ancestor walk can see it.
        let dir = tempdir().expect("tempdir");
        let link = dir.path().join("link-dir");
        symlink(dir.path().join("gone"), &link).expect("dangling dir link");
        assert_eq!(
            config_absent_without_dangling_link(&link),
            Err(link.clone())
        );
        // ...including below the dangling link.
        assert_eq!(
            config_absent_without_dangling_link(&link.join("sub")),
            Err(link)
        );

        // Live directory link with no config inside: absent.
        let real = dir.path().join("real");
        std::fs::create_dir(&real).expect("real dir");
        let live = dir.path().join("live-dir");
        symlink(&real, &live).expect("live dir link");
        assert!(config_absent_without_dangling_link(&live).is_ok());
    }

    /// Run `f` on a thread and fail (rather than hang the suite)
    /// if it does not finish promptly: a regression to a bare
    /// blocking read of a FIFO must surface as a test failure,
    /// not a stuck CI job.
    #[cfg(unix)]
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

    #[cfg(unix)]
    fn make_fifo(path: &Path) {
        let status = std::process::Command::new("mkfifo")
            .arg(path)
            .status()
            .expect("run mkfifo");
        assert!(status.success(), "mkfifo {}", path.display());
    }

    #[cfg(unix)]
    #[test]
    fn fifo_config_is_rejected_without_blocking() {
        // A FIFO at the config path is present-but-invalid, and
        // every read entry point rejects it promptly instead of
        // blocking on open until a writer appears (which, under
        // the GUI config lock, deadlocked all config operations).
        let dir = tempdir().expect("tempdir");
        let fifo = dir.path().join(CONFIG_FILE_NAME);
        make_fifo(&fifo);
        assert!(!config_genuinely_missing(dir.path()));
        assert_eq!(existing_config_path(dir.path()), None);

        let dir_path = dir.path().to_path_buf();
        let err = without_hanging(move || Config::load_from_dir(&dir_path))
            .expect_err("FIFO config must not load");
        assert!(
            matches!(err, ConfigError::Io { .. }),
            "FIFO config must be Io, got: {err}"
        );

        // Direct `load_file` (the reload / hot-reload entry
        // points) is closed too, not just the presence path.
        let fifo_path = fifo.clone();
        let err = without_hanging(move || Config::load_file(&fifo_path))
            .expect_err("FIFO load_file must not block or load");
        assert!(
            err.to_string().contains("not a regular file"),
            "unexpected error: {err}"
        );

        // The shared regular-file readers reject it as well.
        let fifo_path = fifo.clone();
        let err =
            without_hanging(move || etlp_core::read_regular_file(&fifo_path))
                .expect_err("FIFO read_regular_file must error");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);

        // A symlink to a FIFO is the same shape through the link.
        let dir = tempdir().expect("tempdir");
        let target = dir.path().join("real-fifo");
        make_fifo(&target);
        let link = dir.path().join(CONFIG_FILE_NAME);
        std::os::unix::fs::symlink(&target, &link).expect("symlink to FIFO");
        assert!(!config_genuinely_missing(dir.path()));
        let link_path = link.clone();
        let err = without_hanging(move || Config::load_file(&link_path))
            .expect_err("symlink-to-FIFO load_file must error");
        assert!(
            err.to_string().contains("not a regular file"),
            "unexpected error: {err}"
        );

        // A symlink to a regular file still loads (no overreach).
        let dir = tempdir().expect("tempdir");
        let target = dir.path().join("real.toml");
        std::fs::write(&target, "[emby]\nplayer = \"iina\"\n")
            .expect("write target");
        let link = dir.path().join(CONFIG_FILE_NAME);
        std::os::unix::fs::symlink(&target, &link).expect("symlink to file");
        assert_eq!(
            Config::load_file(&link)
                .expect("load through link")
                .emby
                .player,
            "iina"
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
    fn gui_local_playback_history_defaults_on_and_parses_opt_out()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        // Absent key (and the in-code default) keep the upstream
        // local-timeline behaviour; only an explicit `false` opts out.
        assert!(GuiSection::default().local_playback_history);
        let dir = tempdir()?;
        write_config(dir.path(), "config.toml", "[gui]\ncheck_update = true\n");
        let cfg = Config::load_from_dir(dir.path())?;
        assert!(cfg.gui.local_playback_history);
        assert!(cfg.gui.silent_start);

        let defaults = GuiSection::default();
        assert!(defaults.silent_start);
        assert!(!defaults.check_update);

        write_config(
            dir.path(),
            "config.toml",
            "[gui]\nlocal_playback_history = false\n",
        );
        let cfg = Config::load_from_dir(dir.path())?;
        assert!(!cfg.gui.local_playback_history);

        // Explicit `silent_start = false` is preserved.
        write_config(
            dir.path(),
            "config.toml",
            "[gui]\nsilent_start = false\n",
        );
        let explicit_false = Config::load_from_dir(dir.path())?;
        assert!(!explicit_false.gui.silent_start);

        Ok(())
    }

    #[test]
    fn gui_legacy_onboarding_and_sync_history_keys_are_ignored()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        // Local deviation: no onboarding flow and no configurable
        // recent-sync persistence (the JSONL history for sync records
        // is always on, capped in the GUI; only local-only playback
        // records have an opt-out, `local_playback_history`). Configs
        // written by upstream builds that carry those keys must still
        // load, with the keys ignored.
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
