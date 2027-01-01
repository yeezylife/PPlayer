//! Structured sync outcome reporting, range formatting, and desktop
//! notification text formatting for Bangumi and Trakt.

use std::collections::VecDeque;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use etlp_config::SyncNotifyMode;
use serde::{Deserialize, Serialize};

/// Why a playback launch was refused/failed before the player
/// started (local deviation P2-4): surfaced to the user via the host
/// toast channel instead of only a warn log — the HTTP request has
/// already returned 200 by the time the async launch chain runs, so
/// without this the user sees "clicked play, nothing happened".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaybackLaunchOutcome {
    /// Static IPC pipe still owned by another live manager.
    RefusedPipeCollision,
    /// All dynamic IPC pipe slots collided.
    RefusedSlotExhaustion,
    /// Session id already owned by another live manager.
    RefusedIdCollision,
    /// Player process spawn failed.
    SpawnFailed(String),
}

impl PlaybackLaunchOutcome {
    /// User-visible (title, body) for the generic host toast.
    /// Generic, not sync-mode gated: a refused launch must show
    /// even when sync notifications are off.
    #[must_use]
    pub fn notification(
        &self,
        media_title: &str,
        chinese: bool,
    ) -> (String, String) {
        let title = if chinese {
            "播放启动失败".to_owned()
        } else {
            "Playback failed to start".to_owned()
        };
        let reason = match (self, chinese) {
            (Self::RefusedPipeCollision, true) => {
                "播放器 IPC 管道仍被占用，请稍后重试".to_owned()
            }
            (Self::RefusedPipeCollision, false) => {
                "Player IPC pipe is still in use; please retry shortly"
                    .to_owned()
            }
            (Self::RefusedSlotExhaustion, true) => {
                "播放器 IPC 槽位已满，请稍后重试".to_owned()
            }
            (Self::RefusedSlotExhaustion, false) => {
                "All player IPC slots are in use; please retry shortly"
                    .to_owned()
            }
            (Self::RefusedIdCollision, true) => {
                "播放会话冲突，请稍后重试".to_owned()
            }
            (Self::RefusedIdCollision, false) => {
                "Playback session conflict; please retry shortly".to_owned()
            }
            (Self::SpawnFailed(e), true) => format!("播放器启动失败：{e}"),
            (Self::SpawnFailed(e), false) => {
                format!("Player spawn failed: {e}")
            }
        };
        let body = if media_title.trim().is_empty() {
            reason
        } else {
            format!("{} · {reason}", media_title.trim())
        };
        (title, body)
    }
}

/// Events emitted to an optional GUI host: sync batches (history +
/// sync-mode-gated toast), playback launch failures (generic
/// toast, never persisted to sync history), and a new episode
/// found past the playing playlist's tail (silent toast).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostEvent {
    SyncBatch {
        batch: SyncBatchSummary,
        /// [`SyncHistoryStore`] clear epoch captured when the
        /// batch was emitted into the channel (Local deviation),
        /// not when the host receives it: a clear landing while
        /// the batch sits in the channel must drop it instead of
        /// letting the consumer stamp it with the post-clear
        /// epoch and resurrect cleared history.
        history_epoch: u64,
    },
    PlaybackLaunchFailed {
        media_title: String,
        outcome: PlaybackLaunchOutcome,
    },
    /// Playback reached the cached tail and a newer episode
    /// exists on the server that the already-assembled
    /// playlist cannot include. Held until the player
    /// exits so it never disturbs viewing, and shown
    /// silently (no sound).
    NewEpisodeAvailable {
        series_name: String,
        season_number: Option<i64>,
        episode_index: i64,
        /// Click-to-play identity: stored server key,
        /// account user id, and episode item id — never
        /// credentials. The host re-resolves the stored
        /// entry on click and refuses if the account
        /// changed while the toast waited.
        play_target: NewEpisodePlayTarget,
    },
}

/// Identity a new-episode toast click plays: the stored
/// server key (as in the selector store), the account
/// user id the episode was found under, and the episode
/// item id on that server. The user id is an identifier,
/// not a credential — no token rides in the toast — and
/// the play path validates it against the stored entry
/// so an account switch while the toast sat in
/// Notification Center cannot play (or write progress /
/// sync) under the new account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEpisodePlayTarget {
    pub server: String,
    pub user_id: String,
    pub episode_id: String,
}

impl HostEvent {
    /// User-visible (title, body) for the new-episode toast,
    /// naming the series and the new episode number.
    #[must_use]
    pub fn new_episode_notification(
        series_name: &str,
        season_number: Option<i64>,
        episode_index: i64,
        chinese: bool,
    ) -> (String, String) {
        let name = series_name.trim();
        // Intentional localization difference: Chinese
        // hides season 1 (第N集 alone reads naturally),
        // English keeps the conventional S1E5 form.
        if chinese {
            let season = match season_number {
                Some(s) if s > 1 => format!("第{s}季"),
                _ => String::new(),
            };
            (
                format!("《{name}》{season}第{episode_index}集已更新"),
                "点击播放".to_owned(),
            )
        } else {
            let season = match season_number {
                Some(s) if s > 0 => format!(" S{s}"),
                _ => String::new(),
            };
            (
                format!("{name}{season} E{episode_index} is out"),
                "Click to play".to_owned(),
            )
        }
    }
}

/// User-visible (title, body) for a failed click-to-play
/// attempt on a new-episode toast. The failure toast
/// carries the same play target, so its click retries;
/// when the local service itself could not be (re)started
/// the body says so plainly — retry then means starting
/// the service first, then playing — without parentheses
/// around the retry hint. Other failures keep their
/// reason with a parenthesized hint.
#[must_use]
pub fn new_episode_play_failure_notification(
    chinese: bool,
    service_not_running: bool,
    message: &str,
) -> (String, String) {
    if chinese {
        let body = if service_not_running {
            "服务未运行，播放失败，点击重试".to_owned()
        } else {
            format!("{message}（点击重试）")
        };
        ("播放启动失败".to_owned(), body)
    } else {
        let body = if service_not_running {
            "Service not running, playback failed, click to retry".to_owned()
        } else {
            format!("{message} (click to retry)")
        };
        ("Playback failed to start".to_owned(), body)
    }
}

/// Channel sender used by `etlp-server` to emit host events to an
/// optional GUI host. `None` in headless CLI mode.
pub type SyncNotifySender = tokio::sync::mpsc::UnboundedSender<HostEvent>;

/// Shared clear epoch of a [`SyncHistoryStore`] (Local deviation).
/// Clones all observe the same counter: the store bumps it on every
/// successful clear, and the emit side captures it into each
/// [`HostEvent::SyncBatch`] so a batch enqueued before a clear is
/// recognisably stale whenever the host finally receives it.
#[derive(Debug, Clone, Default)]
pub struct SyncHistoryEpoch(Arc<AtomicU64>);

impl SyncHistoryEpoch {
    /// Current epoch value.
    #[must_use]
    pub fn capture(&self) -> u64 {
        self.0.load(Ordering::Acquire)
    }

    /// Invalidate every epoch captured so far.
    fn bump(&self) {
        self.0.fetch_add(1, Ordering::AcqRel);
    }
}

/// Host-event channel bundled with the history epoch its sync
/// batches must be stamped with (Local deviation). Bundling makes
/// the stamp inseparable from the send: there is no emit path that
/// enqueues a batch without capturing the epoch at emit time.
#[derive(Debug, Clone)]
pub struct SyncNotifySink {
    tx: SyncNotifySender,
    history_epoch: SyncHistoryEpoch,
}

impl SyncNotifySink {
    #[must_use]
    pub fn new(tx: SyncNotifySender, history_epoch: SyncHistoryEpoch) -> Self {
        Self { tx, history_epoch }
    }

    /// Enqueue a sync batch stamped with the epoch current at
    /// emit time.
    pub fn send_sync_batch(
        &self,
        batch: SyncBatchSummary,
    ) -> Result<(), tokio::sync::mpsc::error::SendError<HostEvent>> {
        self.tx.send(HostEvent::SyncBatch {
            batch,
            history_epoch: self.history_epoch.capture(),
        })
    }

    /// Enqueue a non-history host event (never persisted, so no
    /// epoch stamp).
    pub fn send(
        &self,
        event: HostEvent,
    ) -> Result<(), tokio::sync::mpsc::error::SendError<HostEvent>> {
        self.tx.send(event)
    }
}

static NEXT_RECORD_ID: AtomicU64 = AtomicU64::new(1);

/// Allocate a monotonically increasing in-memory identifier for a [`SyncRecord`].
#[must_use]
pub fn next_record_id() -> u64 {
    NEXT_RECORD_ID.fetch_add(1, Ordering::Relaxed)
}

/// Raise the record-id floor above `max_seen` (Local deviation): ids
/// persisted by a previous process must never be reissued after a
/// restart, or the Overview list would hold two records with one id.
/// Only ever raises; clearing history does not reset it.
fn seed_record_id_floor(max_seen: u64) {
    NEXT_RECORD_ID.fetch_max(max_seen.saturating_add(1), Ordering::Relaxed);
}

/// Advance the record-id counter so it is at least `min_next_id`.
///
/// Called after restoring persisted recent-sync records on startup with the
/// highest restored id plus one, guaranteeing ids minted by
/// [`next_record_id`] can never collide with a restored record.
pub fn seed_next_record_id(min_next_id: u64) {
    let _ = NEXT_RECORD_ID.fetch_max(min_next_id, Ordering::Relaxed);
}

/// Current wall-clock timestamp in Unix milliseconds.
#[must_use]
pub fn now_timestamp_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Supported external watch-history sync platforms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncPlatform {
    Bangumi,
    Trakt,
}

impl SyncPlatform {
    /// Short display label used in notifications and Overview details.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Bangumi => "BGM",
            Self::Trakt => "Trakt",
        }
    }
}

/// Structured outcome for one platform entry within a [`SyncRecord`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SyncOutcome {
    /// Actual progress was marked with no errors.
    Succeeded {
        target_title: String,
        #[serde(default)]
        current_summary: String,
        #[serde(default)]
        backfill_summary: String,
        #[serde(default)]
        backfill_count: usize,
        #[serde(default)]
        backfill_single_segment: bool,
        episodes_summary: String,
        url: Option<String>,
    },
    /// Completed episode(s) or movie were already marked watched on this platform.
    AlreadyWatched {
        target_title: String,
        #[serde(default)]
        current_summary: String,
        episodes_summary: String,
        url: Option<String>,
    },
    /// Some items succeeded while others failed or remained unmatched.
    Partial {
        target_title: String,
        #[serde(default)]
        current_summary: String,
        #[serde(default)]
        backfill_summary: String,
        #[serde(default)]
        backfill_count: usize,
        #[serde(default)]
        backfill_single_segment: bool,
        episodes_summary: String,
        url: Option<String>,
        reason: String,
    },
    /// Sync failed for this entry.
    Failed {
        target_title: String,
        reason: String,
        url: Option<String>,
        /// Whether the Overview failure badge should jump to Bangumi ID Mapping.
        #[serde(default)]
        open_mapping: bool,
        /// Optional provider prefix to prefill in Bangumi ID Mapping.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mapping_hint: Option<String>,
        /// Optional Bangumi search URL paired with `open_mapping` so Overview
        /// can offer a side-by-side search action without overriding mapping jump.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        search_url: Option<String>,
    },
    /// Intentional no-op (disabled, unconfigured, skipped).
    NoOp,
}

impl SyncOutcome {
    /// Whether this outcome represents a failure or partial failure.
    #[must_use]
    pub const fn is_failure_like(&self) -> bool {
        matches!(self, Self::Partial { .. } | Self::Failed { .. })
    }

    /// Whether this outcome represents newly marked progress or a failure
    /// (i.e. eligible to trigger a desktop notification). `AlreadyWatched`
    /// alone does not wake desktop notifications.
    #[must_use]
    pub const fn is_progress_or_failure(&self) -> bool {
        matches!(
            self,
            Self::Succeeded { .. } | Self::Partial { .. } | Self::Failed { .. }
        )
    }

    /// Whether this outcome is worth storing in Overview.
    #[must_use]
    pub const fn is_actionable(&self) -> bool {
        !matches!(self, Self::NoOp)
    }

    /// Backfilled episode count recorded on this platform outcome.
    #[must_use]
    pub const fn backfill_count(&self) -> usize {
        match self {
            Self::Succeeded { backfill_count, .. }
            | Self::Partial { backfill_count, .. } => *backfill_count,
            Self::AlreadyWatched { .. } | Self::Failed { .. } | Self::NoOp => 0,
        }
    }

    /// Display priority tier for ordering multi-subject results and 4-line
    /// toast truncation (lower value means higher priority):
    /// - `0`: failure or partial failure
    /// - `1`: current-session watched progress or already-watched
    /// - `2`: backfill-only success
    /// - `3`: no-op
    #[must_use]
    pub fn display_priority(&self) -> u8 {
        match self {
            Self::Failed { .. } | Self::Partial { .. } => 0,
            Self::AlreadyWatched { .. } => 1,
            Self::Succeeded {
                current_summary,
                backfill_count,
                ..
            } => {
                if !current_summary.is_empty() || *backfill_count == 0 {
                    1
                } else {
                    2
                }
            }
            Self::NoOp => 3,
        }
    }
}

/// Per-platform result attached to a [`SyncRecord`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncPlatformResult {
    pub platform: SyncPlatform,
    pub outcome: SyncOutcome,
}

/// Sanitized diagnostic snapshot attached to a failed, partially failed, or
/// unmatched Bangumi sync record.
///
/// Every field is derived from media metadata, `[bangumi]` configuration, and
/// the classified failure reason. Credentials, tokens, and server hosts/URLs
/// are never captured here, so a record can be copied into a public issue
/// without further redaction.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BangumiSyncDiagnostic {
    /// Series (or movie) title as reported by the media server.
    #[serde(default)]
    pub series_name: String,
    /// Native/original title when the media server reports one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_title: Option<String>,
    /// `"episode"` for TV entries, `"movie"` for movies.
    #[serde(default)]
    pub media_type: String,
    /// Season number for TV entries (absent for movies).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season_number: Option<u32>,
    /// Episode numbers involved in this sync attempt.
    #[serde(default)]
    pub episodes: Vec<u32>,
    /// TMDB id from the media server's provider ids, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tmdb_id: Option<String>,
    /// Series first-air date reported by the media server (Emby/Jellyfin).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emby_series_premiere: Option<String>,
    /// Episode (or movie) premiere date reported by the media server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emby_episode_air_date: Option<String>,
    /// Series first-air date fetched from TMDB, when fetched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tmdb_series_premiere: Option<String>,
    /// Episode (or movie) air date fetched from TMDB, when fetched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tmdb_episode_air_date: Option<String>,
    /// Effective `[bangumi].date_preference` (`"emby"` or `"tmdb"`).
    #[serde(default)]
    pub date_preference: String,
    /// Effective `[bangumi].genres` pattern.
    #[serde(default)]
    pub genres: String,
    /// Effective `[bangumi].title_search_fallback`.
    #[serde(default)]
    pub title_search_fallback: bool,
    /// Effective `[bangumi].history_follow_media_server`.
    #[serde(default)]
    pub history_follow_media_server: bool,
    /// Whether this attempt resolved through a user-pinned `subject_map` entry.
    #[serde(default)]
    pub subject_map_hit: bool,
    /// Classified failure/skip reason shown to the user.
    #[serde(default)]
    pub reason: String,
    /// Unix milliseconds when the diagnostic was captured.
    #[serde(default)]
    pub timestamp_ms: u64,
}

/// Safe, credential-free local playback metadata attached to a [`SyncRecord`].
///
/// Enables timeline node jump-back to Emby / Jellyfin item pages and renders
/// a local-only activity timeline even when no third-party sync provider is
/// configured. Never stores API keys, tokens, headers, or local file paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaybackMeta {
    /// Lowercase media server identifier (`"emby"`, `"jellyfin"`, `"plex"`).
    pub server: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season_number: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_type: Option<String>,
    /// Safe `host[:port]` label with credentials, paths, and queries stripped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_label: Option<String>,
    /// Validated `http`/`https` item page URL for Emby or Jellyfin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_url: Option<String>,
    /// Opaque account dimension for toast de-duplication (see
    /// [`toast_account_key`]): a domain-separated hash of the media
    /// server account id, never the raw id, username, or token.
    /// `None` when the playback carried no account id (legacy
    /// records, servers that do not report one); those records keep
    /// the account-less identity they had before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_key: Option<String>,
}

/// Opaque, stable account key for toast de-duplication.
///
/// Two accounts on the same server watching the same show must not
/// share a WinRT tag and replace each other's sync toast, but the
/// raw account id (let alone a username or token) must not ride in
/// the tag, the persisted record, or a log line. A domain-separated
/// SHA-256 of the id, truncated to 128 bits of hex, gives a stable
/// dimension that reveals nothing beyond equality. Returns `None`
/// for a blank id: unknown account, not a shared pseudo-account.
#[must_use]
pub fn toast_account_key(account_id: &str) -> Option<String> {
    use sha2::{Digest as _, Sha256};

    let id = account_id.trim();
    if id.is_empty() {
        return None;
    }
    let mut hasher = Sha256::new();
    hasher.update(b"kiseki-toast-account-v1");
    hasher.update((id.len() as u64).to_be_bytes());
    hasher.update(id.as_bytes());
    let digest = hasher.finalize();
    let mut key = String::with_capacity(32);
    for byte in digest.iter().take(16) {
        use std::fmt::Write as _;
        let _ = write!(key, "{byte:02x}");
    }
    Some(key)
}

/// Sanitize a media-server `netloc` down to a credential-free `host[:port]`
/// label. Returns `None` if empty or malformed.
#[must_use]
pub fn sanitize_host_label(netloc: &str) -> Option<String> {
    let trimmed = netloc.trim();
    if trimmed.is_empty() || trimmed.contains('\\') {
        return None;
    }
    // Truncate any path/query/fragment BEFORE stripping `userinfo@` so an `@`
    // inside a path or query string can never hijack the host authority.
    let authority = trimmed.split(['/', '?', '#']).next().unwrap_or("").trim();
    // Strip any embedded userinfo (`user:pass@host`) so secrets never persist.
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host)
        .trim();
    if host.is_empty()
        || host.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    Some(host.to_owned())
}

/// Percent-encode a media server item ID for safe inclusion in a query string.
fn percent_encode_query_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.as_bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'_' | b'.' | b'~')
        {
            out.push(char::from(*byte));
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// Whether `segment` is a WHATWG double-dot path segment (`..`, `.%2e`,
/// `%2e.`, or `%2e%2e`, matched ASCII case-insensitively).
fn is_whatwg_double_dot_segment(segment: &str) -> bool {
    segment.to_ascii_lowercase().replace("%2e", ".") == ".."
}

/// Split a media-server `netloc` into a credential-free `host[:port]` and a
/// validated base path prefix (empty when absent, leading/trailing `/` stripped).
///
/// Rejects `?`/`#`, backslashes, whitespace/control characters, and WHATWG
/// double-dot path segments so reverse-proxy subpaths stay inside the
/// configured base.
fn split_netloc_for_web_url(netloc: &str) -> Option<(String, String)> {
    let trimmed = netloc.trim();
    if trimmed.is_empty()
        || trimmed.contains('\\')
        || trimmed.contains('?')
        || trimmed.contains('#')
    {
        return None;
    }
    let (authority, raw_path) = match trimmed.split_once('/') {
        Some((authority, rest)) => (authority, Some(rest)),
        None => (trimmed, None),
    };
    let host = sanitize_host_label(authority)?;
    let base_path = match raw_path {
        None => String::new(),
        Some(raw) => {
            if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
                return None;
            }
            let path = raw.trim_matches('/');
            if path.is_empty() {
                String::new()
            } else {
                if path.split('/').any(is_whatwg_double_dot_segment) {
                    return None;
                }
                format!("/{path}")
            }
        }
    };
    Some((host, base_path))
}

/// Construct a safe, external-browser item URL for Emby or Jellyfin.
///
/// Only accepts `http`/`https` schemes, strips any userinfo from `netloc`,
/// preserves a validated reverse-proxy base path, and returns `None` for
/// Plex or missing/malformed inputs.
#[must_use]
pub fn build_playback_web_url(
    server: &str,
    scheme: &str,
    netloc: &str,
    item_id: &str,
) -> Option<String> {
    let scheme_lc = scheme.trim().to_ascii_lowercase();
    if scheme_lc != "http" && scheme_lc != "https" {
        return None;
    }
    let (host, base_path) = split_netloc_for_web_url(netloc)?;
    let id = item_id.trim();
    if id.is_empty() || id.chars().any(char::is_control) {
        return None;
    }
    let encoded = percent_encode_query_component(id);
    if server.eq_ignore_ascii_case("emby") {
        Some(format!(
            "{scheme_lc}://{host}{base_path}/web/index.html#!/item?id={encoded}"
        ))
    } else if server.eq_ignore_ascii_case("jellyfin") {
        Some(format!(
            "{scheme_lc}://{host}{base_path}/web/index.html#!/details?id={encoded}"
        ))
    } else {
        None
    }
}

/// One media/season entry shown in the Overview recent-sync list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncRecord {
    pub id: u64,
    pub timestamp_ms: u64,
    pub title: String,
    #[serde(default)]
    pub series_title: String,
    #[serde(default)]
    pub season_label: Option<String>,
    #[serde(default)]
    pub watched_summary: String,
    #[serde(default)]
    pub backfill_count: usize,
    #[serde(default)]
    pub is_movie: bool,
    pub results: Vec<SyncPlatformResult>,
    /// Sanitized Bangumi diagnostic snapshot. `None` for records that succeeded
    /// or were already watched, so persisted history carries no extra weight.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bangumi_diagnostic: Option<BangumiSyncDiagnostic>,
    /// Optional safe media-server playback metadata for local-only timelines
    /// and click-through back to the Emby / Jellyfin item page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playback: Option<PlaybackMeta>,
}

impl SyncRecord {
    /// Whether any platform result in this record failed or partially failed.
    #[must_use]
    pub fn has_failure(&self) -> bool {
        self.results.iter().any(|r| r.outcome.is_failure_like())
    }

    /// Whether this record contains at least one actionable sync result or
    /// local playback metadata for the timeline.
    #[must_use]
    pub fn is_actionable(&self) -> bool {
        self.results.iter().any(|r| r.outcome.is_actionable())
            || self.playback.is_some()
    }

    /// Whether this record contains at least one newly marked or failed sync
    /// result. Local-only playback records always return `false` so they never
    /// emit sync desktop notifications.
    #[must_use]
    pub fn has_progress_or_failure(&self) -> bool {
        self.results
            .iter()
            .any(|r| r.outcome.is_progress_or_failure())
    }

    /// Base show/movie title without trailing season label.
    #[must_use]
    pub fn base_title(&self) -> &str {
        if !self.series_title.trim().is_empty() {
            self.series_title.trim()
        } else {
            self.title.trim()
        }
    }

    /// Highest display priority across this record's platform results.
    #[must_use]
    pub fn display_priority(&self) -> u8 {
        self.results
            .iter()
            .map(|r| r.outcome.display_priority())
            .min()
            .unwrap_or(3)
    }
}

/// Aggregated results from a single playback settlement batch (regular stop or
/// orphan session recovery). May contain multiple [`SyncRecord`] items when a
/// session spans multiple shows or seasons.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncBatchSummary {
    pub timestamp_ms: u64,
    pub items: Vec<SyncRecord>,
}

impl SyncBatchSummary {
    /// Remove any `NoOp` platform results and records that carry neither
    /// actionable sync results nor local playback metadata.
    #[must_use]
    pub fn retain_actionable(mut self) -> Self {
        for item in &mut self.items {
            item.results.retain(|r| r.outcome.is_actionable());
        }
        self.items
            .retain(|item| !item.results.is_empty() || item.playback.is_some());
        self
    }

    /// Whether this batch contains at least one failure or partial failure.
    #[must_use]
    pub fn has_failure(&self) -> bool {
        self.items.iter().any(SyncRecord::has_failure)
    }

    /// Whether this batch has any actionable result or local playback record.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.items.iter().any(SyncRecord::is_actionable)
    }

    /// Whether this batch has at least one newly marked progress or failure
    /// result (batches with only `AlreadyWatched` / `NoOp` / local-only
    /// playback return `false`).
    #[must_use]
    pub fn has_progress_or_failure(&self) -> bool {
        self.items.iter().any(SyncRecord::has_progress_or_failure)
    }
}

/// Current Overview recent-sync history file (JSONL, one batch per line).
pub const SYNC_HISTORY_FILE: &str = "sync_history.jsonl";
/// Rotated previous history file; the pair bounds total history at
/// `2 * SYNC_HISTORY_FILE_CAP_BYTES` plus at most one line.
pub const SYNC_HISTORY_ROTATED_FILE: &str = "sync_history.1.jsonl";
/// Per-file size cap for persisted sync history (5 MiB; 10 MiB total).
pub const SYNC_HISTORY_FILE_CAP_BYTES: u64 = 5 * 1024 * 1024;

/// Append-only JSONL persistence for Overview recent-sync history.
///
/// Local deviation from upstream (in-memory only): each settlement batch
/// is appended as one JSON line with a single `write_all` — no read or
/// rewrite on the append path and no fsync (a crash loses at most the
/// tail line, which load skips). The current file's byte count is tracked
/// in memory (initialised from metadata once, then accumulated), and
/// rotation is a rename, so the only data ever written is the new line.
pub struct SyncHistoryStore {
    dir: PathBuf,
    cap_bytes: u64,
    current_bytes: Option<u64>,
    /// Bumped by every successful [`Self::clear`] (Local deviation).
    /// A batch stamped at emit time with an epoch from before a
    /// clear landed is stale: [`Self::append_batch_if_epoch`] drops
    /// it instead of resurrecting cleared history in the file (and,
    /// via the GUI consumer holding the store lock across
    /// append+push, in memory). Shared with the emit side through
    /// [`Self::epoch_handle`] so the stamp is taken when the batch
    /// enters the channel, not when the host receives it.
    epoch: SyncHistoryEpoch,
}

impl SyncHistoryStore {
    #[must_use]
    pub fn new(dir: PathBuf) -> Self {
        Self::with_cap(dir, SYNC_HISTORY_FILE_CAP_BYTES)
    }

    #[must_use]
    pub fn with_cap(dir: PathBuf, cap_bytes: u64) -> Self {
        Self {
            dir,
            cap_bytes,
            current_bytes: None,
            epoch: SyncHistoryEpoch::default(),
        }
    }

    fn current_path(&self) -> PathBuf {
        self.dir.join(SYNC_HISTORY_FILE)
    }

    fn rotated_path(&self) -> PathBuf {
        self.dir.join(SYNC_HISTORY_ROTATED_FILE)
    }

    fn ensure_counter(&mut self) -> u64 {
        *self.current_bytes.get_or_insert_with(|| {
            std::fs::metadata(self.dir.join(SYNC_HISTORY_FILE))
                .map(|m| m.len())
                .unwrap_or(0)
        })
    }

    /// Append one settlement batch as a single JSON line, rotating first
    /// when the line would exceed the per-file cap. Rotation failure
    /// degrades to appending anyway (entry kept, cap retried next time);
    /// append failure is returned for the caller to log — persistence
    /// must never block settlement or the toast.
    /// Current clear epoch.
    #[must_use]
    pub fn epoch(&self) -> u64 {
        self.epoch.capture()
    }

    /// Handle sharing this store's clear epoch, for the emit side
    /// to stamp batches with (see [`SyncNotifySink`]).
    #[must_use]
    pub fn epoch_handle(&self) -> SyncHistoryEpoch {
        self.epoch.clone()
    }

    /// Append only if no successful clear landed since `epoch` was
    /// stamped at emit time. Returns `Ok(false)` when the batch was
    /// dropped as stale (cleared while it sat in the channel),
    /// `Ok(true)` when appended.
    pub fn append_batch_if_epoch(
        &mut self,
        batch: &SyncBatchSummary,
        epoch: u64,
    ) -> std::io::Result<bool> {
        if epoch != self.epoch.capture() {
            return Ok(false);
        }
        self.append_batch(batch)?;
        Ok(true)
    }

    pub fn append_batch(
        &mut self,
        batch: &SyncBatchSummary,
    ) -> std::io::Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        let mut line = serde_json::to_vec(batch).map_err(|e| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, e)
        })?;
        line.push(b'\n');
        std::fs::create_dir_all(&self.dir)?;
        let current = self.ensure_counter();
        let line_len = line.len() as u64;
        if current > 0 && current + line_len > self.cap_bytes {
            match self.rotate() {
                Ok(()) => self.current_bytes = Some(0),
                Err(e) => {
                    tracing::warn!(
                        "sync history rotation failed, appending past cap: {e}"
                    );
                }
            }
        }
        // Regular-file append: a FIFO at the history path must
        // fail fast (reported, settlement unblocked), never
        // block the store lock until a reader appears.
        let mut file =
            etlp_core::open_regular_file_append(&self.current_path())?;
        file.write_all(&line)?;
        if let Some(bytes) = self.current_bytes.as_mut() {
            *bytes += line_len;
        }
        Ok(())
    }

    fn rotate(&self) -> std::io::Result<()> {
        match std::fs::remove_file(self.rotated_path()) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        std::fs::rename(self.current_path(), self.rotated_path())
    }

    /// Load the newest `max_records` records (newest first, intra-batch
    /// order preserved — identical to the in-memory ring buffer), reading
    /// only file tails and skipping corrupt or partial lines. Missing or
    /// unreadable files yield whatever could be read, never an error.
    pub fn load_recent(&mut self, max_records: usize) -> VecDeque<SyncRecord> {
        self.ensure_counter();
        let mut batches: Vec<SyncBatchSummary> = Vec::new();
        let mut record_count = 0usize;
        for path in [self.current_path(), self.rotated_path()] {
            if record_count >= max_records {
                break;
            }
            Self::tail_batches(
                &path,
                max_records,
                &mut batches,
                &mut record_count,
            );
        }
        let mut records: VecDeque<SyncRecord> = VecDeque::new();
        for batch in batches {
            for item in batch.items {
                if records.len() >= max_records {
                    break;
                }
                records.push_back(item);
            }
            if records.len() >= max_records {
                break;
            }
        }
        // Local deviation: seed the id allocator above every loaded id
        // (newest first, so the loaded maximum is the persisted
        // maximum) — a restarted process must not reissue ids that
        // are still on screen.
        if let Some(max_id) = records.iter().map(|r| r.id).max() {
            seed_record_id_floor(max_id);
        }
        records
    }

    fn tail_batches(
        path: &Path,
        max_records: usize,
        batches: &mut Vec<SyncBatchSummary>,
        record_count: &mut usize,
    ) {
        const CHUNK: u64 = 64 * 1024;
        // Regular-file open: a FIFO history file loads as
        // empty instead of blocking startup on open.
        let Ok(mut file) = etlp_core::open_regular_file(path) else {
            return;
        };
        let Ok(mut pos) = file.metadata().map(|m| m.len()) else {
            return;
        };
        // Bytes of the not-yet-complete first line of the window read so
        // far; prepended to the next (older) chunk.
        let mut pending: Vec<u8> = Vec::new();
        while pos > 0 && *record_count < max_records {
            let start = pos.saturating_sub(CHUNK);
            let mut chunk = vec![0u8; (pos - start) as usize];
            if file.seek(SeekFrom::Start(start)).is_err()
                || file.read_exact(&mut chunk).is_err()
            {
                return;
            }
            pos = start;
            chunk.extend_from_slice(&pending);
            let segments: Vec<&[u8]> = chunk.split(|b| *b == b'\n').collect();
            let complete: &[&[u8]] = if pos > 0 {
                // First segment may continue into older bytes.
                match segments.split_first() {
                    Some((first, rest)) => {
                        pending = first.to_vec();
                        rest
                    }
                    None => &[],
                }
            } else {
                pending = Vec::new();
                &segments
            };
            for line in complete.iter().rev() {
                if *record_count >= max_records {
                    break;
                }
                let line = line.strip_suffix(b"\r").unwrap_or(line);
                if line.is_empty() {
                    continue;
                }
                // Corrupt or partial (crash-truncated) lines are skipped;
                // older lines still load.
                if let Ok(batch) =
                    serde_json::from_slice::<SyncBatchSummary>(line)
                {
                    let batch = batch.retain_actionable();
                    if !batch.is_empty() {
                        *record_count += batch.items.len();
                        batches.push(batch);
                    }
                }
            }
        }
    }

    /// Delete both history files and reset the byte counter. Missing
    /// files are success; other failures are returned (counter is
    /// dropped so the next append re-syncs from metadata).
    pub fn clear(&mut self) -> std::io::Result<()> {
        let mut first_err: Option<std::io::Error> = None;
        for path in [self.current_path(), self.rotated_path()] {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
        match first_err {
            None => {
                self.current_bytes = Some(0);
                // Invalidate appends captured before this clear. A
                // failed clear keeps the epoch (and the in-memory
                // list), so in-flight batches still land.
                self.epoch.bump();
                Ok(())
            }
            Some(e) => {
                self.current_bytes = None;
                Err(e)
            }
        }
    }
}

/// One aligned two-column row for clean native Windows Toast rendering (N3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastRow {
    /// Left muted column (`"Bangumi"`, `"Trakt"`, or `""` for consecutive
    /// Bangumi rows to avoid repeating the platform label).
    pub label: String,
    /// Right value column — concise and free of rough status symbols.
    pub value: String,
    pub is_failure: bool,
}

/// Rendered desktop notification (plain-text fallback + N3 structured fields).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormattedNotification {
    pub title: String,
    pub body: String,
    /// Clean two-column rows for native Windows WinRT `<group><subgroup>` XML.
    pub rows: Vec<ToastRow>,
    /// Muted bottom attribution footer (`placement="attribution"`).
    pub attribution: String,
    /// Stable WinRT notification group identifier for in-place replacement.
    pub dedup_group: String,
    /// Stable WinRT notification tag (≤ 16 ASCII chars) scoped to the batch's
    /// media identity so repeat notifications replace in place.
    pub dedup_tag: String,
}

/// Structured breakdown of newly watched vs. backfilled episodes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EpisodeSummaryParts {
    pub current_summary: String,
    pub backfill_summary: String,
    pub backfill_count: usize,
    pub backfill_single_segment: bool,
    pub combined_summary: String,
}

/// Build the Bangumi web page URL for a subject ID.
#[must_use]
pub fn bangumi_subject_url(subject_id: u64) -> String {
    format!("https://bgm.tv/subject/{subject_id}")
}

/// Build a Bangumi anime search fallback URL (`cat=2`, covering TV and movies)
/// when subject search fails before locking a specific `subject_id`.
///
/// Returns `None` for blank keywords or dot segments (`.` / `..`) that
/// collapse or escape `/subject_search/`.
///
/// Local deviation: tab/LF/CR inside a title are normalized to spaces
/// before segment encoding. The WHATWG URL parser strips those three
/// characters outright, so a title such as `.\t.` would otherwise
/// collapse into the `..` dot segment and escape `/subject_search/`,
/// and `a\tb` would silently search for `ab`.
#[must_use]
pub fn bangumi_search_url(keyword: &str) -> Option<String> {
    let normalized: String = keyword
        .trim()
        .chars()
        .map(|c| {
            if matches!(c, '\t' | '\n' | '\r') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let trimmed = normalized.trim();
    if trimmed.is_empty() || matches!(trimmed, "." | "..") {
        return None;
    }
    let mut url = url::Url::parse("https://bgm.tv/subject_search").ok()?;
    {
        let mut segments = url.path_segments_mut().ok()?;
        segments.push(trimmed);
    }
    // Defense in depth: the pushed segment must stay under
    // `/subject_search/` as one non-dot segment, whatever the
    // segment encoder normalized.
    let tail = url.path().strip_prefix("/subject_search/")?;
    if tail.is_empty() || matches!(tail, "." | "..") {
        return None;
    }
    url.set_query(Some("cat=2"));
    Some(url.into())
}

/// Build a direct Trakt web page URL using canonical `slug` (preferred) or
/// numeric `trakt` ID: `https://app.trakt.tv/{shows|movies}/{slug_or_id}`.
///
/// Returns `None` when neither canonical identifier is available — legacy
/// `/search/{provider}/{id}` web URLs 404 on `app.trakt.tv`.
#[must_use]
pub fn trakt_direct_url(
    ids: &etlp_sync::TraktIds,
    is_movie: bool,
) -> Option<String> {
    let section = if is_movie { "movies" } else { "shows" };
    if let Some(slug) =
        ids.slug.as_deref().map(str::trim).filter(|s| !s.is_empty())
    {
        return Some(format!("https://app.trakt.tv/{section}/{slug}"));
    }
    ids.trakt
        .map(|id| format!("https://app.trakt.tv/{section}/{id}"))
}

/// Standard concise reason when no Bangumi subject matched. The
/// wording promises an ID Mapping entry, so it may only be reported
/// where the outcome actually carries `open_mapping` (or an
/// equivalent mapping jump); see [`reason_without_unmatched`] for
/// the sites where a 404 means something else.
pub const REASON_UNMATCHED: &str = "未匹配到条目（可加 ID 映射）";

/// Standard concise reason when no Trakt item matched (distinct from
/// [`REASON_UNMATCHED`] because Trakt has no ID Mapping).
pub const REASON_TRAKT_UNMATCHED: &str = "未匹配到条目";

/// Standard concise reason when a resolved Bangumi subject consumed
/// none of the completed episodes. Distinct from
/// [`REASON_UNMATCHED`]: the subject entry itself is shown and no
/// mapping jump is offered, so the wording must not promise one.
pub const REASON_EPISODE_UNMATCHED: &str = "未匹配到对应集";

/// Standard concise reason for a failed request whose cause is not
/// an unmatched item (e.g. a 404 from a verify/auth/history
/// endpoint, or from a subject already confirmed to exist).
pub const REASON_REQUEST_FAILED: &str = "请求失败";

/// Standard concise reason when a media-server series lookup returns
/// HTTP 404 (distinct from [`REASON_UNMATCHED`] because adding a
/// Bangumi ID mapping cannot fix a missing media-server item).
pub const REASON_MEDIA_SERVER_NOT_FOUND: &str = "媒体服务器条目不存在";

/// Demote a classified reason that must not claim an unmatched item:
/// [`REASON_UNMATCHED`] becomes [`REASON_REQUEST_FAILED`], every
/// other reason passes through unchanged.
///
/// Local deviation: [`classify_sync_error`] maps every HTTP 404 to
/// [`REASON_UNMATCHED`], which is only accurate for subject/item
/// resolution and writes against a not-yet-confirmed subject. A 404
/// from token verification, Trakt auth/history, or a subject that
/// already synced in this settlement is a plain request failure —
/// reporting it as unmatched would promise a mapping entry the
/// outcome does not carry (or misroute an existing subject to
/// mapping).
#[must_use]
pub fn reason_without_unmatched(reason: &'static str) -> &'static str {
    if reason == REASON_UNMATCHED {
        REASON_REQUEST_FAILED
    } else {
        reason
    }
}

/// Classify a [`etlp_sync::SyncError`] into a concise user-facing reason.
///
/// HTTP 404 classifies as [`REASON_UNMATCHED`] (the constant itself,
/// not a copy of its text, so routing comparisons against the
/// constant cannot drift from the classifier). Callers whose 404
/// does not mean "unmatched" demote it via
/// [`reason_without_unmatched`].
#[must_use]
pub fn classify_sync_error(err: &etlp_sync::SyncError) -> &'static str {
    match err {
        etlp_sync::SyncError::Unauthorized => "认证已过期",
        etlp_sync::SyncError::Http(e) if e.is_timeout() => "请求超时",
        etlp_sync::SyncError::Http(_) => "网络错误",
        etlp_sync::SyncError::Api { status, .. }
            if *status == 401 || *status == 403 =>
        {
            "认证已过期"
        }
        etlp_sync::SyncError::Api { status, .. } if *status == 404 => {
            REASON_UNMATCHED
        }
        etlp_sync::SyncError::Api { status, .. } if *status == 408 => {
            "请求超时"
        }
        etlp_sync::SyncError::Api { status, .. } if *status >= 500 => {
            "服务端错误"
        }
        etlp_sync::SyncError::Api { .. } => REASON_REQUEST_FAILED,
        etlp_sync::SyncError::Json(_) => "响应解析失败",
        etlp_sync::SyncError::Io(_) => "本地读写失败",
        etlp_sync::SyncError::TokenNotFound { .. }
        | etlp_sync::SyncError::InvalidRefreshToken => "认证已过期",
        etlp_sync::SyncError::DeviceFlowTimeout => "请求超时",
        etlp_sync::SyncError::MissingField { .. } => "响应解析失败",
    }
}

/// Classify an upstream media-server error (e.g. Emby/Jellyfin series lookup)
/// into the same concise user-facing reason vocabulary as [`classify_sync_error`].
#[must_use]
pub fn classify_media_server_error(err: &etlp_net::NetError) -> &'static str {
    match err {
        etlp_net::NetError::Request { source, .. } if source.is_timeout() => {
            "请求超时"
        }
        etlp_net::NetError::Request { .. } => "网络错误",
        etlp_net::NetError::Decode { source, .. } if source.is_timeout() => {
            "请求超时"
        }
        etlp_net::NetError::Decode { .. } => "响应解析失败",
        etlp_net::NetError::Status { status, .. }
            if *status == 401 || *status == 403 =>
        {
            "认证已过期"
        }
        etlp_net::NetError::Status { status, .. } if *status == 404 => {
            REASON_MEDIA_SERVER_NOT_FOUND
        }
        etlp_net::NetError::Status { status, .. } if *status == 408 => {
            "请求超时"
        }
        etlp_net::NetError::Status { status, .. } if *status >= 500 => {
            "服务端错误"
        }
        etlp_net::NetError::Status { .. } | etlp_net::NetError::Build(_) => {
            REASON_REQUEST_FAILED
        }
    }
}

/// English display forms for the stored Chinese reason vocabulary produced by
/// [`classify_sync_error`], [`classify_media_server_error`], and the
/// `REASON_*` constants.
const REASON_TRANSLATIONS: &[(&str, &str)] = &[
    ("认证已过期", "Authentication expired"),
    ("请求超时", "Request timed out"),
    ("网络错误", "Network error"),
    (
        "未匹配到条目（可加 ID 映射）",
        "No matching item (add an ID mapping)",
    ),
    ("未匹配到条目", "No matching item"),
    ("媒体服务器条目不存在", "Media server item not found"),
    ("服务端错误", "Server error"),
    ("请求失败", "Request failed"),
    ("响应解析失败", "Failed to parse response"),
    ("本地读写失败", "Local read/write failed"),
    ("未匹配到对应集", "No matching episode"),
    ("账号已变更，已跳过同步", "Account changed, sync skipped"),
    ("Bangumi 条目无主线集", "Bangumi entry has no main episodes"),
];

fn translate_reason_segment(segment: &str) -> Option<&'static str> {
    let trimmed = segment.trim();
    REASON_TRANSLATIONS
        .iter()
        .find(|(zh, _)| *zh == trimmed)
        .map(|(_, en)| *en)
}

/// Render a stored failure/partial reason for display without mutating the
/// persisted record. Chinese notifications keep the original wording; English
/// notifications translate the known Chinese reason vocabulary, including
/// `" / "`-joined multi-reason strings.
fn display_reason(reason: &str, chinese: bool) -> String {
    if chinese {
        return reason.to_owned();
    }
    if let Some(en) = translate_reason_segment(reason) {
        return en.to_owned();
    }
    if reason.contains(" / ") {
        return reason
            .split(" / ")
            .map(|part| {
                translate_reason_segment(part).unwrap_or_else(|| part.trim())
            })
            .collect::<Vec<_>>()
            .join(" / ");
    }
    reason.to_owned()
}

/// Compress positive episode indices into sorted, deduplicated range segments
/// (e.g. `[1, 2, 3, 5, 6]` → `["E1–E3", "E5–E6"]`).
fn episode_range_segments(indices: &[i64]) -> (Vec<String>, usize) {
    let mut nums: Vec<i64> =
        indices.iter().copied().filter(|&n| n > 0).collect();
    if nums.is_empty() {
        return (Vec::new(), 0);
    }
    nums.sort_unstable();
    nums.dedup();
    let total = nums.len();

    let Some(&first) = nums.first() else {
        return (Vec::new(), 0);
    };
    let mut segments = Vec::new();
    let mut start = first;
    let mut end = first;
    for &n in nums.iter().skip(1) {
        if n == end.saturating_add(1) {
            end = n;
        } else {
            segments.push(format_segment(start, end));
            start = n;
            end = n;
        }
    }
    segments.push(format_segment(start, end));
    (segments, total)
}

fn format_segment(start: i64, end: i64) -> String {
    if start == end {
        format!("E{start}")
    } else {
        format!("E{start}–E{end}")
    }
}

/// Format sorted, deduplicated positive episode indices with range compression.
#[must_use]
pub fn format_episode_ranges(indices: &[i64]) -> String {
    let (segments, _) = episode_range_segments(indices);
    segments.join(", ")
}

/// Maximum length of a full backfill segment list kept in Overview details.
/// Longer lists (including long multi-episode ranges) collapse to
/// `first-segment 等 N 集` so the platform row never squeezes the left title.
const MAX_FULL_BACKFILL_CHARS: usize = 28;

/// Format the backfill segment list for Overview details, truncating when there
/// are more than 6 segments OR the full text exceeds 28 characters AND the
/// truncated form is strictly shorter.
fn format_backfill_part(backfilled: &[i64]) -> (String, usize, bool) {
    let (segments, total) = episode_range_segments(backfilled);
    if segments.is_empty() {
        return (String::new(), 0, false);
    }
    let single_segment = segments.len() == 1;
    let full = segments.join(", ");
    if (segments.len() > 6 || full.chars().count() > MAX_FULL_BACKFILL_CHARS)
        && let Some(first_seg) = segments.first()
    {
        let short = format!("{first_seg} 等 {total} 集");
        if short.chars().count() < full.chars().count() {
            return (short, total, false);
        }
    }
    (full, total, single_segment)
}

/// Build structured current/backfill episode summaries using `+` notation
/// without parenthesized "补标" labels.
#[must_use]
pub fn build_episode_summary_parts(
    current: &[i64],
    backfilled: &[i64],
    is_movie: bool,
) -> EpisodeSummaryParts {
    let mut cur_nums: Vec<i64> =
        current.iter().copied().filter(|&n| n > 0).collect();
    cur_nums.sort_unstable();
    cur_nums.dedup();

    // Ensure episodes already shown as current do not repeat inside backfill.
    let bf_filtered: Vec<i64> = backfilled
        .iter()
        .copied()
        .filter(|&n| n > 0 && cur_nums.binary_search(&n).is_err())
        .collect();

    let mut current_summary = format_episode_ranges(&cur_nums);
    let (backfill_summary, backfill_count, backfill_single_segment) =
        format_backfill_part(&bf_filtered);

    if current_summary.is_empty() && backfill_summary.is_empty() && is_movie {
        current_summary = "电影".to_owned();
    }

    let combined_summary =
        match (current_summary.is_empty(), backfill_summary.is_empty()) {
            (false, false) => format!("{current_summary} +{backfill_summary}"),
            (false, true) => current_summary.clone(),
            (true, false) => format!("+{backfill_summary}"),
            (true, true) => String::new(),
        };

    EpisodeSummaryParts {
        current_summary,
        backfill_summary,
        backfill_count,
        backfill_single_segment,
        combined_summary,
    }
}

/// Format newly watched and backfilled episodes separately using `+` notation
/// (e.g. `E5–E6 +E2, E4`).
#[must_use]
pub fn format_episode_summary(
    current: &[i64],
    backfilled: &[i64],
    is_movie: bool,
) -> String {
    build_episode_summary_parts(current, backfilled, is_movie).combined_summary
}

fn format_toast_backfill(
    backfill_count: usize,
    chinese: bool,
) -> Option<String> {
    if backfill_count == 0 {
        return None;
    }
    Some(if chinese {
        format!("· 回补 {backfill_count} 集")
    } else {
        format!(
            "· Backfill {backfill_count} {}",
            plural_word(backfill_count, "ep", "eps")
        )
    })
}

/// English singular/plural word for `count` (local deviation: upstream
/// always used the plural, rendering "1 items" / "1 subjects").
fn plural_word(
    count: usize,
    singular: &'static str,
    plural: &'static str,
) -> &'static str {
    if count == 1 { singular } else { plural }
}

/// Display form of a stored episode summary. Summaries are persisted
/// language-neutrally in the Chinese form `format_backfill_part` builds
/// (`电影`, truncated backfill `E1–E4 等 7 集`); the toast language is
/// only known here, so the English form is derived at display time
/// (local deviation) instead of baking a language into stored history.
fn format_display_summary(summary: &str, chinese: bool) -> String {
    if chinese {
        return summary.to_owned();
    }
    if summary == "电影" {
        return "Movie".to_owned();
    }
    // Truncated backfill, standalone (`E1–E4 等 7 集`) or combined
    // (`E12 +E1–E4 等 7 集`): `… 等 {total} 集` → `… etc. {total} eps`.
    if let Some((head, rest)) = summary.split_once(" 等 ")
        && let Some(total) = rest.strip_suffix(" 集")
        && !total.is_empty()
        && total.chars().all(|c| c.is_ascii_digit())
    {
        return format!("{head} etc. {total} eps");
    }
    summary.to_owned()
}

fn record_progress_segment(rec: &SyncRecord, chinese: bool) -> String {
    let watched = format_display_summary(rec.watched_summary.trim(), chinese);
    if rec.is_movie {
        return if !watched.is_empty() {
            watched
        } else if rec.has_failure() {
            String::new()
        } else if chinese {
            "电影".to_owned()
        } else {
            "Movie".to_owned()
        };
    }
    match (rec.season_label.as_deref(), watched.is_empty()) {
        (Some(season), false) => format!("{season} {watched}"),
        (Some(season), true) => {
            if rec.backfill_count > 0 && !rec.has_failure() {
                if chinese {
                    format!("{season}（历史回填）")
                } else {
                    format!("{season} (Backfill)")
                }
            } else {
                season.to_owned()
            }
        }
        (None, false) => watched,
        (None, true) => {
            if rec.backfill_count > 0 && !rec.has_failure() {
                if chinese {
                    "历史回填".to_owned()
                } else {
                    "Backfill".to_owned()
                }
            } else {
                String::new()
            }
        }
    }
}

fn outcome_visible_under_mode(
    outcome: &SyncOutcome,
    mode: SyncNotifyMode,
) -> bool {
    match mode {
        SyncNotifyMode::Off => false,
        SyncNotifyMode::FailureOnly => outcome.is_failure_like(),
        SyncNotifyMode::All => outcome.is_actionable(),
    }
}

/// Maximum body lines rendered in a Windows desktop toast without truncation.
const MAX_TOAST_BODY_LINES: usize = 4;

struct ToastLineEntry {
    line: String,
    /// Clean N3 right-column value with no `✓`/`✗`/`✕`/`⚠` symbols.
    clean_value: String,
    priority: u8,
    is_failure: bool,
    backfill_count: usize,
}

fn format_clean_collapsed_bgm_value(
    collapsed: &[ToastLineEntry],
    all_collapsed: bool,
    chinese: bool,
) -> String {
    let count = collapsed.len();
    let has_error = collapsed.iter().any(|e| e.is_failure);
    let total_eps: usize = collapsed
        .iter()
        .fold(0usize, |acc, e| acc.saturating_add(e.backfill_count));
    if has_error {
        if chinese {
            if all_collapsed {
                format!("{count} 个条目（含异常）")
            } else {
                format!("另有 {count} 个条目（含异常）")
            }
        } else if all_collapsed {
            format!("{count} subjects (with errors)")
        } else {
            format!("{count} more subjects (with errors)")
        }
    } else if total_eps > 0 {
        if chinese {
            if all_collapsed {
                format!("{count} 个条目 · 回补 {total_eps} 集")
            } else {
                format!("另有 {count} 个条目 · 回补 {total_eps} 集")
            }
        } else if all_collapsed {
            format!("{count} subjects · Backfill {total_eps} eps")
        } else {
            format!("{count} more subjects · Backfill {total_eps} eps")
        }
    } else if chinese {
        if all_collapsed {
            format!("{count} 个条目已同步")
        } else {
            format!("另有 {count} 个条目已同步")
        }
    } else if all_collapsed {
        format!("{count} subjects synced")
    } else {
        format!("{count} more subjects synced")
    }
}

fn format_clean_collapsed_trakt_value(
    collapsed: &[ToastLineEntry],
    all_collapsed: bool,
    chinese: bool,
) -> String {
    let count = collapsed.len();
    let has_error = collapsed.iter().any(|e| e.is_failure);
    if has_error {
        if chinese {
            if all_collapsed {
                format!("{count} 项（含异常）")
            } else {
                format!("另有 {count} 项（含异常）")
            }
        } else if all_collapsed {
            format!("{count} items (with errors)")
        } else {
            format!("{count} more items (with errors)")
        }
    } else if chinese {
        if all_collapsed {
            format!("{count} 项已同步")
        } else {
            format!("另有 {count} 项已同步")
        }
    } else if all_collapsed {
        format!("{count} items synced")
    } else {
        format!("{count} more items synced")
    }
}

fn push_budgeted_rows(
    out: &mut Vec<ToastRow>,
    entries: &[ToastLineEntry],
    budget: usize,
    is_bgm: bool,
    chinese: bool,
) {
    if budget == 0 || entries.is_empty() {
        return;
    }
    let platform_label = if is_bgm { "Bangumi" } else { "Trakt" };
    let mut emitted_for_platform = false;
    let mut push_one = |value: String, is_failure: bool| {
        let label = if emitted_for_platform {
            String::new()
        } else {
            emitted_for_platform = true;
            platform_label.to_owned()
        };
        out.push(ToastRow {
            label,
            value,
            is_failure,
        });
    };

    if entries.len() <= budget {
        for e in entries {
            push_one(e.clean_value.clone(), e.is_failure);
        }
        return;
    }
    if budget == 1 {
        let value = if is_bgm {
            format_clean_collapsed_bgm_value(entries, true, chinese)
        } else {
            format_clean_collapsed_trakt_value(entries, true, chinese)
        };
        let is_failure = entries.iter().any(|e| e.is_failure);
        push_one(value, is_failure);
        return;
    }
    let keep = budget - 1;
    for e in entries.iter().take(keep) {
        push_one(e.clean_value.clone(), e.is_failure);
    }
    if let Some(rest) = entries.get(keep..) {
        let value = if is_bgm {
            format_clean_collapsed_bgm_value(rest, false, chinese)
        } else {
            format_clean_collapsed_trakt_value(rest, false, chinese)
        };
        let is_failure = rest.iter().any(|e| e.is_failure);
        push_one(value, is_failure);
    }
}

/// Strip legacy plain-text platform prefix and rough status symbols (`✓`/`✗`/
/// `✕`/`⚠`) so N3 two-column rows stay clean and restrained.
fn strip_toast_prefix_and_symbols(line: &str, prefix: &str) -> String {
    let rest = line.strip_prefix(prefix).unwrap_or(line).trim_start();
    let rest = rest.trim_start_matches(['✓', '✗', '✕', '⚠']).trim_start();
    // Drop verbose parenthesized mapping hint suffix in clean Toast rows;
    // the Overview page already provides the inline mapping action.
    rest.replace("（可加 ID 映射）", "")
        .replace(" (add an ID mapping)", "")
        .trim()
        .to_owned()
}

/// Server identity for toast de-duplication: the item page URL's
/// scheme + authority + base path (query/fragment stripped, scheme and
/// authority lowercased — hostnames are case-insensitive, reverse-proxy
/// base paths are not), falling back to the sanitized `host[:port]`
/// label. Item/series ids are only unique within one media server, so
/// without this dimension the same id on two servers (or two servers
/// behind one host) would share a WinRT tag and overwrite each other's
/// notifications. Empty when the record carries no host information at
/// all; the title-based key then remains the only identity available.
fn toast_server_identity(pb: &PlaybackMeta) -> String {
    if let Some(url) = pb.web_url.as_deref() {
        let base = url.split(['#', '?']).next().unwrap_or("");
        if let Some((scheme, rest)) = base.split_once("://") {
            let (authority, path) = match rest.split_once('/') {
                Some((authority, path)) => (authority, path),
                None => (rest, ""),
            };
            if !authority.is_empty() {
                return format!(
                    "{}://{}/{path}",
                    scheme.to_ascii_lowercase(),
                    authority.to_ascii_lowercase()
                );
            }
        }
    }
    pb.host_label
        .as_deref()
        .map(str::to_ascii_lowercase)
        .unwrap_or_default()
}

/// Append one field to a toast-identity tuple as
/// `len(field) as u64 BE || field`, so field boundaries can never
/// be forged by embedding the separator in a value: the tuples
/// `("a:b", "c")` and `("a", "b:c")` encode differently, unlike a
/// `:`-joined string.
fn push_identity_field(tuple: &mut Vec<u8>, field: &[u8]) {
    tuple.extend_from_slice(&(field.len() as u64).to_be_bytes());
    tuple.extend_from_slice(field);
}

/// Identity tuple for one record in a toast batch. Every dimension
/// that makes two settlements *different* notifications is a field:
/// server kind, server identity (host/base path), account (opaque
/// key), item type / movie-vs-TV, which id the identity came from
/// (a series id, an item id, and a title that happen to spell the
/// same string are different identities), the id/title itself, and
/// the season. Records without playback metadata keep a title-based
/// tuple under its own branch tag, so they cannot collide with a
/// playback record whose server identity is empty.
fn toast_record_identity(rec: &SyncRecord) -> Vec<u8> {
    let mut tuple = Vec::new();
    match &rec.playback {
        Some(pb) => {
            push_identity_field(&mut tuple, b"playback");
            push_identity_field(
                &mut tuple,
                pb.server.to_ascii_lowercase().as_bytes(),
            );
            push_identity_field(
                &mut tuple,
                toast_server_identity(pb).as_bytes(),
            );
            push_identity_field(
                &mut tuple,
                pb.account_key.as_deref().unwrap_or("").as_bytes(),
            );
            // Movie vs TV is its own dimension even when a server
            // reuses one id space: a movie and a series with the
            // same id must not replace each other's toast. The raw
            // item type rides along so e.g. Episode vs Season
            // records for one series stay distinct too.
            push_identity_field(
                &mut tuple,
                if rec.is_movie { b"movie" } else { b"tv" },
            );
            push_identity_field(
                &mut tuple,
                pb.item_type
                    .as_deref()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase()
                    .as_bytes(),
            );
            // Identity selection preserves the pre-existing
            // semantics: the series id when the record carries
            // one, else the item id, else the title. An *empty*
            // series id means "series unknown", so it falls back
            // to the title rather than downgrading to the episode
            // item id, which would split one show's toasts per
            // episode instead of replacing in place.
            let (id_kind, item): (&[u8], &str) =
                match (pb.series_id.as_deref(), pb.item_id.as_deref()) {
                    (Some(id), _) if !id.trim().is_empty() => {
                        (b"series_id", id)
                    }
                    (None, Some(id)) if !id.trim().is_empty() => {
                        (b"item_id", id)
                    }
                    _ => (b"title", rec.base_title()),
                };
            push_identity_field(&mut tuple, id_kind);
            push_identity_field(&mut tuple, item.as_bytes());
        }
        None => {
            push_identity_field(&mut tuple, b"title-only");
            push_identity_field(&mut tuple, rec.base_title().as_bytes());
            push_identity_field(
                &mut tuple,
                if rec.is_movie { b"movie" } else { b"tv" },
            );
        }
    }
    push_identity_field(
        &mut tuple,
        rec.season_label.as_deref().unwrap_or("").as_bytes(),
    );
    tuple
}

/// Compute a short, deterministic WinRT `Tag` (≤ 16 ASCII chars) scoped to the
/// batch's media items so repeat notifications for the same show/item replace
/// in place without colliding across different shows, media servers, or
/// accounts on one server.
fn build_toast_dedup_tag(
    active_records: &[(&SyncRecord, Vec<&SyncPlatformResult>)],
) -> String {
    use sha2::{Digest as _, Sha256};

    let mut keys: Vec<Vec<u8>> = active_records
        .iter()
        .map(|(rec, _)| toast_record_identity(rec))
        .collect();
    keys.sort();
    keys.dedup();
    // SHA-256 over the domain tag and the sorted, length-prefixed
    // identity tuples -> 14 lowercase hex chars (56 bits) plus the
    // `s-` prefix, exactly the 16-char WinRT tag budget.
    let mut hasher = Sha256::new();
    hasher.update(b"kiseki-toast-dedup-v2");
    hasher.update((keys.len() as u64).to_be_bytes());
    for key in &keys {
        hasher.update((key.len() as u64).to_be_bytes());
        hasher.update(key);
    }
    let digest = hasher.finalize();
    let mut tag = String::with_capacity(16);
    tag.push_str("s-");
    for byte in digest.iter().take(7) {
        use std::fmt::Write as _;
        let _ = write!(tag, "{byte:02x}");
    }
    tag
}

fn format_collapsed_bgm_summary(
    collapsed: &[ToastLineEntry],
    all_collapsed: bool,
    chinese: bool,
) -> String {
    let count = collapsed.len();
    let has_error = collapsed.iter().any(|e| e.is_failure);
    let total_eps: usize = collapsed
        .iter()
        .fold(0usize, |acc, e| acc.saturating_add(e.backfill_count));
    if has_error {
        if chinese {
            if all_collapsed {
                format!("BGM ⚠ {count} 个条目（含异常）")
            } else {
                format!("BGM ⚠ 另有 {count} 个条目（含异常）")
            }
        } else if all_collapsed {
            format!(
                "BGM ⚠ {count} {} (with errors)",
                plural_word(count, "subject", "subjects")
            )
        } else {
            format!(
                "BGM ⚠ {count} more {} (with errors)",
                plural_word(count, "subject", "subjects")
            )
        }
    } else if total_eps > 0 {
        if chinese {
            if all_collapsed {
                format!("BGM ✓ {count} 个条目 · 回补 {total_eps} 集")
            } else {
                format!("BGM ✓ 另有 {count} 个条目 · 回补 {total_eps} 集")
            }
        } else if all_collapsed {
            format!(
                "BGM ✓ {count} {} · Backfill {total_eps} {}",
                plural_word(count, "subject", "subjects"),
                plural_word(total_eps, "ep", "eps")
            )
        } else {
            format!(
                "BGM ✓ {count} more {} · Backfill {total_eps} {}",
                plural_word(count, "subject", "subjects"),
                plural_word(total_eps, "ep", "eps")
            )
        }
    } else if chinese {
        if all_collapsed {
            format!("BGM ✓ {count} 个条目")
        } else {
            format!("BGM ✓ 另有 {count} 个条目")
        }
    } else if all_collapsed {
        format!(
            "BGM ✓ {count} {}",
            plural_word(count, "subject", "subjects")
        )
    } else {
        format!(
            "BGM ✓ {count} more {}",
            plural_word(count, "subject", "subjects")
        )
    }
}

fn format_collapsed_trakt_summary(
    collapsed: &[ToastLineEntry],
    all_collapsed: bool,
    chinese: bool,
) -> String {
    let count = collapsed.len();
    let has_error = collapsed.iter().any(|e| e.is_failure);
    if has_error {
        if chinese {
            if all_collapsed {
                format!("Trakt ⚠ {count} 项（含异常）")
            } else {
                format!("Trakt ⚠ 另有 {count} 项（含异常）")
            }
        } else if all_collapsed {
            format!(
                "Trakt ⚠ {count} {} (with errors)",
                plural_word(count, "item", "items")
            )
        } else {
            format!(
                "Trakt ⚠ {count} more {} (with errors)",
                plural_word(count, "item", "items")
            )
        }
    } else if chinese {
        if all_collapsed {
            format!("Trakt ✓ {count} 项")
        } else {
            format!("Trakt ✓ 另有 {count} 项")
        }
    } else if all_collapsed {
        format!("Trakt ✓ {count} {}", plural_word(count, "item", "items"))
    } else {
        format!(
            "Trakt ✓ {count} more {}",
            plural_word(count, "item", "items")
        )
    }
}

fn push_budgeted_lines(
    out: &mut Vec<String>,
    entries: &[ToastLineEntry],
    budget: usize,
    is_bgm: bool,
    chinese: bool,
) {
    if budget == 0 || entries.is_empty() {
        return;
    }
    if entries.len() <= budget {
        for e in entries {
            out.push(e.line.clone());
        }
        return;
    }
    if budget == 1 {
        let summary = if is_bgm {
            format_collapsed_bgm_summary(entries, true, chinese)
        } else {
            format_collapsed_trakt_summary(entries, true, chinese)
        };
        out.push(summary);
        return;
    }
    let keep = budget - 1;
    for e in entries.iter().take(keep) {
        out.push(e.line.clone());
    }
    if let Some(rest) = entries.get(keep..) {
        let summary = if is_bgm {
            format_collapsed_bgm_summary(rest, false, chinese)
        } else {
            format_collapsed_trakt_summary(rest, false, chinese)
        };
        out.push(summary);
    }
}

/// Format a concise plain-text desktop notification (title + body) for `batch`
/// under `mode`, or return `None` when no desktop notification should be emitted.
///
/// Layout rules:
/// - Batches with only `NoOp` / `AlreadyWatched` outcomes stay silent (`None`).
/// - Title highlights what was just watched (merging same-show multi-season
///   progress as `Show · S1 E25 / S2 E1`; prefixing `同步异常 · ` on errors).
/// - Body lists `BGM` lines first (always retaining subject title and current
///   episode number(s)), then `Trakt` (merging same-show multi-season success
///   into a single compact line), reporting backfill as a count only
///   (`· 回补 N 集` / `· Backfill N eps`) with no parenthesized "补标" labels
///   or inline semicolons, and strictly caps total body lines at
///   `MAX_TOAST_BODY_LINES` (4) while preserving high-priority BGM and Trakt
///   results.
#[must_use]
pub fn format_notification(
    batch: &SyncBatchSummary,
    mode: SyncNotifyMode,
    chinese: bool,
) -> Option<FormattedNotification> {
    if mode == SyncNotifyMode::Off || !batch.has_progress_or_failure() {
        return None;
    }

    let active_records: Vec<(&SyncRecord, Vec<&SyncPlatformResult>)> = batch
        .items
        .iter()
        .filter_map(|rec| {
            let visible: Vec<&SyncPlatformResult> = rec
                .results
                .iter()
                .filter(|r| outcome_visible_under_mode(&r.outcome, mode))
                .collect();
            if visible.is_empty() {
                None
            } else {
                Some((rec, visible))
            }
        })
        .collect();

    if active_records.is_empty() {
        return None;
    }

    let is_error = active_records
        .iter()
        .any(|(_, res)| res.iter().any(|r| r.outcome.is_failure_like()));

    let mut distinct_titles: Vec<&str> = Vec::new();
    for (rec, _) in &active_records {
        let base = rec.base_title();
        if !base.is_empty() && !distinct_titles.contains(&base) {
            distinct_titles.push(base);
        }
    }
    let single_show = distinct_titles.len() == 1;

    let title = if single_show {
        let show = distinct_titles.first().copied().unwrap_or_default();
        let mut progress_segments: Vec<String> = Vec::new();
        for (rec, _) in &active_records {
            let seg = record_progress_segment(rec, chinese);
            if !seg.is_empty() && !progress_segments.contains(&seg) {
                progress_segments.push(seg);
            }
        }
        let progress = progress_segments.join(" / ");
        if is_error {
            let prefix = if chinese {
                "同步异常"
            } else {
                "Sync Error"
            };
            if progress.is_empty() {
                format!("{prefix} · {show}")
            } else {
                format!("{prefix} · {show} {progress}")
            }
        } else if progress.is_empty() {
            show.to_owned()
        } else {
            format!("{show} · {progress}")
        }
    } else {
        let count = active_records.len();
        if is_error {
            if chinese {
                format!("同步异常 ({count} 项)")
            } else {
                format!(
                    "Sync Error ({count} {})",
                    plural_word(count, "item", "items")
                )
            }
        } else if chinese {
            format!("同步完成 ({count} 项)")
        } else {
            format!(
                "Sync Complete ({count} {})",
                plural_word(count, "item", "items")
            )
        }
    };

    let mut bgm_entries: Vec<ToastLineEntry> = Vec::new();
    let mut trakt_raw: Vec<(&SyncRecord, &SyncOutcome)> = Vec::new();

    for (rec, visible) in &active_records {
        let same_show_multi_season = !rec.is_movie
            && rec.season_label.is_some()
            && active_records.iter().any(|(other, _)| {
                !other.is_movie
                    && other.base_title() == rec.base_title()
                    && other.season_label != rec.season_label
            });
        for r in visible {
            match r.platform {
                SyncPlatform::Bangumi => {
                    if let Some(line) = format_bgm_toast_line(
                        rec,
                        &r.outcome,
                        single_show,
                        same_show_multi_season,
                        chinese,
                    ) {
                        let clean_value =
                            strip_toast_prefix_and_symbols(&line, "BGM");
                        bgm_entries.push(ToastLineEntry {
                            line,
                            clean_value,
                            priority: r.outcome.display_priority(),
                            is_failure: r.outcome.is_failure_like(),
                            backfill_count: r.outcome.backfill_count(),
                        });
                    }
                }
                SyncPlatform::Trakt => {
                    trakt_raw.push((rec, &r.outcome));
                }
            }
        }
    }

    bgm_entries.sort_by_key(|e| e.priority);

    let can_merge_trakt = single_show
        && !trakt_raw.is_empty()
        && trakt_raw.iter().all(|(rec, o)| {
            !rec.is_movie
                && rec.season_label.is_some()
                && matches!(o, SyncOutcome::Succeeded { .. })
        });

    let mut trakt_entries: Vec<ToastLineEntry> = Vec::new();
    if can_merge_trakt {
        let mut entries: Vec<(String, String)> = Vec::new();
        let mut min_prio = 3u8;
        for (rec, outcome) in &trakt_raw {
            min_prio = min_prio.min(outcome.display_priority());
            if let SyncOutcome::Succeeded {
                target_title,
                current_summary,
                backfill_count,
                episodes_summary,
                ..
            } = outcome
            {
                let season = rec.season_label.as_deref().unwrap_or_default();
                let mut seg = season.to_owned();
                let cur = format_display_summary(current_summary, chinese);
                if !cur.is_empty() {
                    if !seg.is_empty() {
                        seg.push(' ');
                    }
                    seg.push_str(&cur);
                } else if *backfill_count == 0 && !episodes_summary.is_empty() {
                    if !seg.is_empty() {
                        seg.push(' ');
                    }
                    seg.push_str(&format_display_summary(
                        episodes_summary,
                        chinese,
                    ));
                }
                if let Some(bf) =
                    format_toast_backfill(*backfill_count, chinese)
                {
                    if !seg.is_empty() {
                        seg.push(' ');
                    }
                    seg.push_str(&bf);
                }
                if !seg.is_empty() {
                    let show = clean_trakt_toast_target_title(
                        target_title,
                        rec.base_title(),
                        rec.season_label.as_deref(),
                    );
                    entries.push((show, seg));
                }
            }
        }
        if !entries.is_empty() {
            let joined = entries
                .iter()
                .map(|(_, seg)| seg.as_str())
                .collect::<Vec<_>>()
                .join(" · ");
            let first_show = entries
                .first()
                .map(|(show, _)| show.as_str())
                .unwrap_or_default();
            let clean_value = if !first_show.is_empty()
                && entries.iter().all(|(show, _)| show == first_show)
            {
                format!("{first_show} {joined}")
            } else {
                entries
                    .iter()
                    .map(|(show, seg)| {
                        if show.is_empty() {
                            seg.clone()
                        } else {
                            format!("{show} {seg}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" · ")
            };
            trakt_entries.push(ToastLineEntry {
                line: format!("Trakt ✓ {joined}"),
                clean_value,
                priority: min_prio,
                is_failure: false,
                backfill_count: 0,
            });
        }
    } else {
        for (rec, outcome) in trakt_raw {
            if let Some((line, clean_value)) =
                format_trakt_toast_entry(rec, outcome, single_show, chinese)
            {
                trakt_entries.push(ToastLineEntry {
                    line,
                    clean_value,
                    priority: outcome.display_priority(),
                    is_failure: outcome.is_failure_like(),
                    backfill_count: outcome.backfill_count(),
                });
            }
        }
        trakt_entries.sort_by_key(|e| e.priority);
    }

    let b = bgm_entries.len();
    let t = trakt_entries.len();
    let (bgm_budget, trakt_budget) = if b + t <= MAX_TOAST_BODY_LINES {
        (b, t)
    } else if b == 0 {
        (0, MAX_TOAST_BODY_LINES.min(t))
    } else if t == 0 {
        (MAX_TOAST_BODY_LINES.min(b), 0)
    } else {
        let tb = if b == 1 {
            t.min(MAX_TOAST_BODY_LINES - 1)
        } else {
            t.min(2)
        };
        let bb = (MAX_TOAST_BODY_LINES - tb).min(b);
        (bb, tb)
    };

    let mut lines: Vec<String> = Vec::with_capacity(MAX_TOAST_BODY_LINES);
    push_budgeted_lines(&mut lines, &bgm_entries, bgm_budget, true, chinese);
    push_budgeted_lines(
        &mut lines,
        &trakt_entries,
        trakt_budget,
        false,
        chinese,
    );

    let mut rows: Vec<ToastRow> = Vec::with_capacity(MAX_TOAST_BODY_LINES);
    push_budgeted_rows(&mut rows, &bgm_entries, bgm_budget, true, chinese);
    push_budgeted_rows(&mut rows, &trakt_entries, trakt_budget, false, chinese);

    if lines.is_empty() {
        None
    } else {
        let has_success = active_records.iter().any(|(_, res)| {
            res.iter().any(|r| {
                matches!(
                    r.outcome,
                    SyncOutcome::Succeeded { .. }
                        | SyncOutcome::AlreadyWatched { .. }
                )
            })
        });
        let has_backfill = active_records.iter().any(|(rec, res)| {
            rec.backfill_count > 0
                || res.iter().any(|r| r.outcome.backfill_count() > 0)
        });
        let attribution = if is_error {
            if has_success {
                if chinese {
                    "部分异常 · 点击查看轨迹"
                } else {
                    "Partial issue · Click to view trail"
                }
            } else if chinese {
                "同步异常 · 点击查看轨迹"
            } else {
                "Sync error · Click to view trail"
            }
        } else if has_backfill {
            if chinese {
                "同步完成 · 含历史回补"
            } else {
                "Sync complete · Includes backfill"
            }
        } else if rows.len() > 2 {
            if chinese {
                "多条目同步完成"
            } else {
                "Multi-entry sync complete"
            }
        } else if chinese {
            "同步完成"
        } else {
            "Sync complete"
        }
        .to_owned();

        let dedup_tag = build_toast_dedup_tag(&active_records);
        Some(FormattedNotification {
            title,
            body: lines.join("\n"),
            rows,
            attribution,
            dedup_group: "kiseki-sync".to_owned(),
            dedup_tag,
        })
    }
}

fn format_bgm_toast_line(
    rec: &SyncRecord,
    outcome: &SyncOutcome,
    single_show: bool,
    same_show_multi_season: bool,
    chinese: bool,
) -> Option<String> {
    let already_label = if chinese {
        "已看过"
    } else {
        "Already watched"
    };
    match outcome {
        SyncOutcome::NoOp => None,
        SyncOutcome::Succeeded {
            target_title,
            current_summary,
            backfill_count,
            episodes_summary,
            ..
        } => {
            let mut text = format!("BGM ✓ {target_title}");
            if !rec.is_movie {
                let cur = format_display_summary(current_summary, chinese);
                if !cur.is_empty() {
                    text.push(' ');
                    text.push_str(&cur);
                } else if *backfill_count == 0 && !episodes_summary.is_empty() {
                    text.push(' ');
                    text.push_str(&format_display_summary(
                        episodes_summary,
                        chinese,
                    ));
                }
                if let Some(bf) =
                    format_toast_backfill(*backfill_count, chinese)
                {
                    text.push(' ');
                    text.push_str(&bf);
                }
            }
            Some(text)
        }
        SyncOutcome::AlreadyWatched {
            target_title,
            current_summary,
            episodes_summary,
            ..
        } => {
            let cur = if rec.is_movie {
                String::new()
            } else if !current_summary.is_empty() {
                format_display_summary(current_summary, chinese)
            } else {
                format_display_summary(episodes_summary, chinese)
            };
            if cur.is_empty() {
                Some(format!("BGM ✓ {target_title} · {already_label}"))
            } else {
                Some(format!("BGM ✓ {target_title} {cur} · {already_label}"))
            }
        }
        SyncOutcome::Partial {
            target_title,
            current_summary,
            backfill_count,
            episodes_summary,
            reason,
            ..
        } => {
            let mut text = format!("BGM ⚠ {target_title}");
            if !rec.is_movie {
                let cur = format_display_summary(current_summary, chinese);
                if !cur.is_empty() {
                    text.push(' ');
                    text.push_str(&cur);
                } else if *backfill_count == 0 && !episodes_summary.is_empty() {
                    text.push(' ');
                    text.push_str(&format_display_summary(
                        episodes_summary,
                        chinese,
                    ));
                }
                if let Some(bf) =
                    format_toast_backfill(*backfill_count, chinese)
                {
                    text.push(' ');
                    text.push_str(&bf);
                }
            }
            text.push_str(" · ");
            text.push_str(&display_reason(reason, chinese));
            Some(text)
        }
        SyncOutcome::Failed {
            target_title,
            reason,
            ..
        } => {
            let reason = display_reason(reason, chinese);
            let show_target = !single_show
                || same_show_multi_season
                || (!target_title.is_empty()
                    && target_title.as_str() != rec.title.as_str()
                    && target_title.as_str() != rec.base_title());
            if show_target {
                let is_generic_title = target_title.is_empty()
                    || target_title.as_str() == rec.base_title()
                    || target_title.as_str() == rec.title.as_str();
                if is_generic_title {
                    let label = if single_show {
                        rec.season_label
                            .as_deref()
                            .filter(|_| !rec.is_movie)
                            .unwrap_or(target_title.as_str())
                    } else if !rec.title.is_empty() {
                        rec.title.as_str()
                    } else {
                        target_title.as_str()
                    };
                    if label.is_empty() {
                        Some(format!("BGM ✗ {reason}"))
                    } else {
                        Some(format!("BGM ✗ {label} · {reason}"))
                    }
                } else if same_show_multi_season
                    && let Some(season) =
                        rec.season_label.as_deref().filter(|_| !rec.is_movie)
                    && !target_title.split_whitespace().any(|t| t == season)
                {
                    Some(format!("BGM ✗ {target_title} {season} · {reason}"))
                } else {
                    Some(format!("BGM ✗ {target_title} · {reason}"))
                }
            } else {
                Some(format!("BGM ✗ {reason}"))
            }
        }
    }
}

fn normalize_trakt_char(ch: char) -> char {
    let code = u32::from(ch);
    if (0xFF01..=0xFF5E).contains(&code) {
        match char::from_u32(code - 0xFEE0) {
            Some(mapped) => mapped,
            None => ch,
        }
    } else if ch == '\u{3000}' {
        ' '
    } else {
        ch
    }
}

fn normalize_trakt_width(raw: &str) -> String {
    raw.chars().map(normalize_trakt_char).collect()
}

fn strip_outer_bracket_chars(s: &str) -> Option<&str> {
    let mut chars = s.chars();
    let first = chars.next()?;
    let last = chars.next_back()?;
    let expected = match first {
        '(' => ')',
        '[' => ']',
        '【' => '】',
        _ => return None,
    };
    if last != expected {
        return None;
    }
    let end = s.len().checked_sub(last.len_utf8())?;
    if first.len_utf8() >= end {
        return None;
    }
    s.get(first.len_utf8()..end)
}

/// Canonical season key: ASCII/fullwidth-insensitive, whitespace-insensitive,
/// case-insensitive, zero-padding-insensitive, and bracket-insensitive
/// (`S1`, `s01`, `Season 1`, `Ｓ１`, `(S1)` all normalize to `s1`).
fn canonical_trakt_season(raw: &str) -> String {
    let compact: String = normalize_trakt_width(raw)
        .chars()
        .filter(|ch| !ch.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    let compact = strip_outer_bracket_chars(&compact)
        .map(str::to_owned)
        .unwrap_or(compact);
    if compact.is_empty() {
        return String::new();
    }
    let digits = compact
        .strip_prefix("season")
        .or_else(|| compact.strip_prefix('s'))
        .map(str::to_owned);
    let Some(digits) = digits else {
        return compact;
    };
    if digits.is_empty() || !digits.chars().all(|ch| ch.is_ascii_digit()) {
        return compact;
    }
    let trimmed = digits.trim_start_matches('0');
    let normalized = if trimmed.is_empty() { "0" } else { trimmed };
    format!("s{normalized}")
}

fn closing_trakt_bracket(open: char) -> Option<char> {
    match open {
        '(' => Some(')'),
        '[' => Some(']'),
        '【' => Some('】'),
        _ => None,
    }
}

fn is_trakt_trailing_punct(ch: char) -> bool {
    matches!(
        ch,
        ':' | '：'
            | '!'
            | '！'
            | ','
            | '，'
            | '.'
            | '。'
            | ';'
            | '；'
            | '-'
            | '–'
            | '—'
    )
}

fn is_trakt_dangling_separator(token: &str) -> bool {
    !token.is_empty()
        && token.chars().all(|ch| {
            matches!(ch, '-' | '－' | '–' | '—' | ':' | '：' | '/' | '·' | '|')
        })
}

fn trim_trakt_dangling_trailing_sep(token: &str) -> &str {
    token.trim_end_matches([':', '：', '-', '－', '–', '—'])
}

/// Match a bracket-wrapped season designator starting anywhere in
/// `tokens[start]` (for example `Show(S1)`, `Show(S1`, `1)`, `Show( S1 )`,
/// `Show(Sub(S1))`, or `Show(S1):`), optionally closing in a later token.
///
/// Tracks matching bracket depth so nested brackets like `Show(Sub(S1))`
/// match only the inner `(S1)`, and preserves trailing punctuation or outer
/// closing brackets immediately after the matched closer.
/// Returns `(prefix, suffix, end_token_index)`.
fn bracket_season_match(
    tokens: &[&str],
    start: usize,
    target: &str,
) -> Option<(String, String, usize)> {
    let token = *tokens.get(start)?;
    let original_chars: Vec<char> = token.chars().collect();
    let normalized_chars: Vec<char> = original_chars
        .iter()
        .map(|&ch| normalize_trakt_char(ch))
        .collect();
    for (open_pos, open_norm) in normalized_chars.iter().copied().enumerate() {
        let Some(close) = closing_trakt_bracket(open_norm) else {
            continue;
        };
        let mut depth = 0usize;
        let mut end = start;
        let mut matched_close: Option<(usize, usize)> = None;
        while let Some(candidate) = tokens.get(end).copied() {
            let start_char = if end == start {
                open_pos.saturating_add(1)
            } else {
                0
            };
            for (pos, ch) in candidate.chars().enumerate().skip(start_char) {
                let norm = normalize_trakt_char(ch);
                if norm == open_norm {
                    depth = depth.saturating_add(1);
                } else if norm == close {
                    if depth == 0 {
                        matched_close = Some((end, pos));
                        break;
                    }
                    depth = depth.saturating_sub(1);
                }
            }
            if matched_close.is_some() {
                break;
            }
            end = end.saturating_add(1);
        }
        let Some((close_tok, close_pos)) = matched_close else {
            continue;
        };
        let close_chars: Vec<char> = tokens
            .get(close_tok)
            .copied()
            .unwrap_or_default()
            .chars()
            .collect();
        let suffix: String = close_chars
            .iter()
            .skip(close_pos.saturating_add(1))
            .copied()
            .collect();
        let valid_suffix = suffix.is_empty()
            || suffix.chars().all(|ch| {
                let norm = normalize_trakt_char(ch);
                matches!(norm, ')' | ']' | '】')
                    || is_trakt_trailing_punct(norm)
            });
        if !valid_suffix {
            continue;
        }
        let inner = if close_tok == start {
            let inner_len =
                close_pos.saturating_sub(open_pos.saturating_add(1));
            if inner_len == 0 {
                String::new()
            } else {
                original_chars
                    .iter()
                    .skip(open_pos.saturating_add(1))
                    .take(inner_len)
                    .copied()
                    .collect()
            }
        } else {
            let mut parts: Vec<String> = Vec::new();
            let first_rest: String = original_chars
                .iter()
                .skip(open_pos.saturating_add(1))
                .copied()
                .collect();
            if !first_rest.is_empty() {
                parts.push(first_rest);
            }
            let mut middle = start.saturating_add(1);
            while middle < close_tok {
                if let Some(part) = tokens.get(middle).copied()
                    && !part.is_empty()
                {
                    parts.push(part.to_owned());
                }
                middle = middle.saturating_add(1);
            }
            let last_prefix: String =
                close_chars.iter().take(close_pos).copied().collect();
            if !last_prefix.is_empty() {
                parts.push(last_prefix);
            }
            parts.join(" ")
        };
        if !inner.is_empty() && canonical_trakt_season(&inner) == target {
            let prefix: String =
                original_chars.iter().take(open_pos).copied().collect();
            return Some((prefix, suffix, close_tok));
        }
    }
    None
}

fn strip_trakt_season_designators(
    raw: &str,
    target_season: Option<&str>,
) -> (String, bool) {
    let Some(target) = target_season.filter(|target| !target.is_empty()) else {
        return (raw.trim().to_owned(), false);
    };
    let tokens: Vec<&str> = raw.split_whitespace().collect();
    let mut kept: Vec<String> = Vec::with_capacity(tokens.len());
    let mut removed = false;
    // Only clean leading separators when the designator itself was removed
    // from the start of the title (e.g. `S1 - Show` -> `Show`), never an
    // original leading separator elsewhere (`- Show S1` keeps `- Show`).
    let mut removed_leading_designator = false;
    // Whether the final kept token still abuts a trailing designator that
    // was removed, so only then should its dangling trailing punctuation be
    // trimmed (e.g. `Show: S1` -> `Show`, but `Show S1 Part:` keeps `Part:`).
    let mut trim_after_removal = false;
    let mut index = 0usize;
    while let Some(token) = tokens.get(index).copied() {
        if let Some((prefix, suffix, end)) =
            bracket_season_match(&tokens, index, target)
        {
            removed = true;
            trim_after_removal = true;
            if prefix.is_empty() && kept.is_empty() {
                removed_leading_designator = true;
            }
            if !prefix.is_empty() {
                kept.push(format!("{prefix}{suffix}"));
            } else if !suffix.is_empty() {
                // Drop any dangling separator immediately before the removed
                // group so punctuation/closing brackets never glue onto it
                // (`Show - (S1): Subtitle` -> `Show: Subtitle`,
                // `Show (Part 1 - (S1))` -> `Show (Part 1)`).
                while kept
                    .last()
                    .is_some_and(|tok| is_trakt_dangling_separator(tok))
                {
                    let _ = kept.pop();
                }
                if let Some(last) = kept.last_mut() {
                    // Outer closing brackets / trailing punctuation that sat
                    // immediately after the removed group belong to the
                    // previous kept token, e.g. `Show (Sub (S1))` -> `Show (Sub)`
                    // and `Show (S1): Subtitle` -> `Show: Subtitle`.
                    last.push_str(&suffix);
                }
            }
            index = end.saturating_add(1);
            continue;
        }
        if canonical_trakt_season(token) == target {
            removed = true;
            trim_after_removal = true;
            if kept.is_empty() {
                removed_leading_designator = true;
            }
            index = index.saturating_add(1);
            continue;
        }
        let normalized_token =
            normalize_trakt_width(token).to_ascii_lowercase();
        if (normalized_token == "season" || normalized_token == "s")
            && let Some(next) = tokens.get(index.saturating_add(1)).copied()
        {
            let combined = format!("{token} {next}");
            if canonical_trakt_season(&combined) == target {
                removed = true;
                trim_after_removal = true;
                if kept.is_empty() {
                    removed_leading_designator = true;
                }
                index = index.saturating_add(2);
                continue;
            }
        }
        if !is_trakt_dangling_separator(token) {
            trim_after_removal = false;
        }
        kept.push(token.to_owned());
        index = index.saturating_add(1);
    }
    if removed {
        if removed_leading_designator {
            let leading = kept
                .iter()
                .take_while(|tok| is_trakt_dangling_separator(tok))
                .count();
            kept.drain(..leading);
        }
        while kept
            .last()
            .is_some_and(|tok| is_trakt_dangling_separator(tok))
        {
            let _ = kept.pop();
        }
        if trim_after_removal && let Some(last) = kept.last_mut() {
            let trimmed = trim_trakt_dangling_trailing_sep(last);
            if trimmed.len() != last.len() {
                *last = trimmed.to_owned();
                if last.is_empty() {
                    let _ = kept.pop();
                }
            }
        }
    }
    (kept.join(" "), removed)
}

fn has_trakt_season_designator(raw: &str, season_label: &str) -> bool {
    let target = canonical_trakt_season(season_label);
    if target.is_empty() {
        return false;
    }
    strip_trakt_season_designators(raw, Some(&target)).1
}

fn is_single_wrapped_bracket_group(s: &str) -> bool {
    let mut chars = s.chars().map(normalize_trakt_char);
    let Some(open) = chars.next() else {
        return false;
    };
    let Some(close) = closing_trakt_bracket(open) else {
        return false;
    };
    let mut depth = 0usize;
    let mut inner_non_empty = false;
    while let Some(ch) = chars.next() {
        if ch == open {
            depth = depth.saturating_add(1);
            inner_non_empty = true;
        } else if ch == close {
            if depth == 0 {
                // True only when the matching closer is the very last char.
                return inner_non_empty && chars.next().is_none();
            }
            depth = depth.saturating_sub(1);
        } else {
            inner_non_empty = true;
        }
    }
    false
}

/// Normalize a Trakt target title for clean N3 rows, dropping a season token
/// already embedded in the title because the season is appended separately.
/// Falls back to the cleaned fallback title when the target was season-only
/// (or stripped down to a standalone parenthesized qualifier like `(2024)`).
fn clean_trakt_toast_target_title(
    target_title: &str,
    fallback_title: &str,
    season_label: Option<&str>,
) -> String {
    let target = season_label
        .map(str::trim)
        .filter(|season| !season.is_empty())
        .map(canonical_trakt_season)
        .filter(|season| !season.is_empty());
    let (cleaned, removed) =
        strip_trakt_season_designators(target_title, target.as_deref());
    let only_bracketed_qualifier =
        removed && is_single_wrapped_bracket_group(&cleaned);
    if !cleaned.is_empty() && !only_bracketed_qualifier {
        return cleaned;
    }
    let (fallback, _) =
        strip_trakt_season_designators(fallback_title, target.as_deref());
    if !fallback.is_empty() {
        fallback
    } else {
        cleaned
    }
}

fn is_generic_movie_token(token: &str) -> bool {
    matches!(token.trim(), "电影" | "Movie")
}

/// Format a non-merged Trakt toast entry returning `(plain_line, clean_value)`.
///
/// Builds `clean_value` directly from structured outcome fields rather than
/// reverse-parsing `plain_line`, avoiding title/episode collisions (e.g.
/// `Movie 43` or a show titled `E1`) and missing movie titles on empty or
/// backfill-only summaries. Failure-like outcomes keep concise stripped
/// reasons consistent with existing toast formatting.
fn format_trakt_toast_entry(
    rec: &SyncRecord,
    outcome: &SyncOutcome,
    single_show: bool,
    chinese: bool,
) -> Option<(String, String)> {
    let scope_prefix = |target_title: &str| -> String {
        if !single_show {
            let title = target_title.trim();
            if rec.is_movie || title.is_empty() {
                return title.to_owned();
            }
            // Trakt target titles are clean series names; multi-show batches
            // still need the season to distinguish records from one show.
            if let Some(season) = rec.season_label.as_deref()
                && !has_trakt_season_designator(title, season)
            {
                return format!("{title} {season}");
            }
            return title.to_owned();
        }
        if rec.is_movie {
            String::new()
        } else if let Some(season) = rec.season_label.as_deref() {
            season.to_owned()
        } else {
            String::new()
        }
    };

    let clean_non_failure = |target_title: &str,
                             cur_or_eps: &str,
                             backfill: Option<&str>,
                             already_label: Option<&str>,
                             fallback_line: &str|
     -> String {
        let show = clean_trakt_toast_target_title(
            target_title,
            rec.base_title(),
            rec.season_label.as_deref(),
        );
        let show_ref = if show.is_empty() {
            None
        } else {
            Some(show.as_str())
        };
        if rec.is_movie {
            let Some(title) = show_ref else {
                let stripped =
                    strip_toast_prefix_and_symbols(fallback_line, "Trakt");
                return if stripped.is_empty() {
                    if chinese {
                        "已同步".to_owned()
                    } else {
                        "Synced".to_owned()
                    }
                } else {
                    stripped
                };
            };
            let mut parts: Vec<&str> = vec![title];
            if !cur_or_eps.is_empty() && !is_generic_movie_token(cur_or_eps) {
                parts.push(cur_or_eps);
            }
            if let Some(bf) = backfill
                && !bf.is_empty()
            {
                parts.push(bf);
            }
            let head = parts.join(" ");
            return if let Some(already) = already_label {
                format!("{head} · {already}")
            } else {
                head
            };
        }
        let mut parts: Vec<&str> = Vec::new();
        if let Some(title) = show_ref {
            parts.push(title);
        }
        if let Some(season) = rec
            .season_label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            parts.push(season);
        }
        if !cur_or_eps.is_empty() {
            parts.push(cur_or_eps);
        }
        if let Some(bf) = backfill
            && !bf.is_empty()
        {
            parts.push(bf);
        }
        let head = parts.join(" ");
        if head.is_empty() {
            if let Some(already) = already_label {
                already.to_owned()
            } else if chinese {
                "已同步".to_owned()
            } else {
                "Synced".to_owned()
            }
        } else if let Some(already) = already_label {
            format!("{head} · {already}")
        } else {
            head
        }
    };

    match outcome {
        SyncOutcome::NoOp => None,
        SyncOutcome::Succeeded {
            target_title,
            current_summary,
            backfill_count,
            episodes_summary,
            ..
        } => {
            let mut parts: Vec<String> = Vec::new();
            let prefix = scope_prefix(target_title);
            if !prefix.is_empty() {
                parts.push(prefix);
            }
            let cur = format_display_summary(current_summary, chinese);
            let cur_or_eps = if !cur.is_empty() {
                cur
            } else if *backfill_count == 0 && !episodes_summary.is_empty() {
                format_display_summary(episodes_summary, chinese)
            } else {
                String::new()
            };
            if !cur_or_eps.is_empty() {
                parts.push(cur_or_eps.clone());
            }
            let bf = format_toast_backfill(*backfill_count, chinese);
            if let Some(bf_str) = bf.as_deref() {
                parts.push(bf_str.to_owned());
            }
            let line = if parts.is_empty() {
                "Trakt ✓".to_owned()
            } else {
                format!("Trakt ✓ {}", parts.join(" "))
            };
            let clean_value = clean_non_failure(
                target_title,
                &cur_or_eps,
                bf.as_deref(),
                None,
                &line,
            );
            Some((line, clean_value))
        }
        SyncOutcome::AlreadyWatched {
            target_title,
            current_summary,
            episodes_summary,
            ..
        } => {
            let already_label = if chinese {
                "已看过"
            } else {
                "Already watched"
            };
            let prefix = scope_prefix(target_title);
            let cur = if !current_summary.is_empty() {
                format_display_summary(current_summary, chinese)
            } else {
                format_display_summary(episodes_summary, chinese)
            };
            let mut parts = Vec::new();
            if !prefix.is_empty() {
                parts.push(prefix);
            }
            if !cur.is_empty() {
                parts.push(cur.clone());
            }
            let line = if parts.is_empty() {
                format!("Trakt ✓ {already_label}")
            } else {
                format!("Trakt ✓ {} · {already_label}", parts.join(" "))
            };
            let clean_value = clean_non_failure(
                target_title,
                &cur,
                None,
                Some(already_label),
                &line,
            );
            Some((line, clean_value))
        }
        SyncOutcome::Partial {
            target_title,
            current_summary,
            backfill_count,
            episodes_summary,
            reason,
            ..
        } => {
            let reason = display_reason(reason, chinese);
            let mut parts = Vec::new();
            let prefix = scope_prefix(target_title);
            if !prefix.is_empty() {
                parts.push(prefix);
            }
            let cur = format_display_summary(current_summary, chinese);
            if !cur.is_empty() {
                parts.push(cur);
            } else if *backfill_count == 0 && !episodes_summary.is_empty() {
                parts.push(format_display_summary(episodes_summary, chinese));
            }
            if let Some(bf) = format_toast_backfill(*backfill_count, chinese) {
                parts.push(bf);
            }
            let line = if parts.is_empty() {
                format!("Trakt ⚠ {reason}")
            } else {
                format!("Trakt ⚠ {} · {reason}", parts.join(" "))
            };
            let clean_value = strip_toast_prefix_and_symbols(&line, "Trakt");
            Some((line, clean_value))
        }
        SyncOutcome::Failed {
            target_title,
            reason,
            ..
        } => {
            let reason = display_reason(reason, chinese);
            let prefix = if !single_show && target_title.trim().is_empty() {
                rec.season_label
                    .as_deref()
                    .filter(|_| !rec.is_movie)
                    .unwrap_or_default()
                    .to_owned()
            } else {
                scope_prefix(target_title)
            };
            let line = if prefix.is_empty() {
                format!("Trakt ✗ {reason}")
            } else {
                format!("Trakt ✗ {prefix} · {reason}")
            };
            let clean_value = strip_toast_prefix_and_symbols(&line, "Trakt");
            Some((line, clean_value))
        }
    }
}

#[cfg(test)]
fn format_trakt_toast_line(
    rec: &SyncRecord,
    outcome: &SyncOutcome,
    single_show: bool,
    chinese: bool,
) -> Option<String> {
    format_trakt_toast_entry(rec, outcome, single_show, chinese)
        .map(|(line, _)| line)
}

/// Extract clean base media title without season suffix.
///
/// Prefers `series_name`; when absent, strips any `|` filename suffix carried
/// by `media_title` (aligned with movie title normalization).
#[must_use]
pub fn media_base_title(series_name: &str, media_title: &str) -> String {
    let series = series_name.trim();
    if !series.is_empty() {
        return series.to_owned();
    }
    let media = media_title.trim();
    let head = media.split('|').next().unwrap_or(media).trim();
    if head.is_empty() {
        media.to_owned()
    } else {
        head.to_owned()
    }
}

/// Format an optional season number as `"S{n}"`.
#[must_use]
pub fn format_season_tag(
    season_number: Option<i64>,
    is_movie: bool,
) -> Option<String> {
    if is_movie {
        return None;
    }
    season_number.filter(|&s| s >= 0).map(|s| format!("S{s}"))
}

/// Build a concise display title for a series/episode entry.
#[must_use]
pub fn media_entry_title(
    series_name: &str,
    media_title: &str,
    season_number: Option<i64>,
    is_movie: bool,
) -> String {
    let base = media_base_title(series_name, media_title);
    if let Some(s) = format_season_tag(season_number, is_movie) {
        format!("{base} {s}")
    } else {
        base
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_launch_outcome_notification_visible() {
        for outcome in [
            PlaybackLaunchOutcome::RefusedPipeCollision,
            PlaybackLaunchOutcome::RefusedSlotExhaustion,
            PlaybackLaunchOutcome::RefusedIdCollision,
            PlaybackLaunchOutcome::SpawnFailed("no exe".into()),
        ] {
            let (title, body) = outcome.notification("Show", true);
            assert_eq!(title, "播放启动失败");
            assert!(body.starts_with("Show · "), "{body}");
            let (title_en, _) = outcome.notification("Show", false);
            assert_eq!(title_en, "Playback failed to start");
        }
    }

    #[test]
    fn new_episode_notification_names_series_and_episode() {
        let (title, body) = HostEvent::new_episode_notification(
            "药屋少女的呢喃",
            Some(1),
            13,
            true,
        );
        assert_eq!(title, "《药屋少女的呢喃》第13集已更新");
        assert_eq!(body, "点击播放");
        let (title, body) =
            HostEvent::new_episode_notification("Show", Some(2), 5, true);
        assert_eq!(title, "《Show》第2季第5集已更新");
        assert_eq!(body, "点击播放");
        let (title, body) =
            HostEvent::new_episode_notification("Show", Some(2), 5, false);
        assert_eq!(title, "Show S2 E5 is out");
        assert_eq!(body, "Click to play");
    }

    #[test]
    fn new_episode_play_failure_notification_text() {
        // Service-not-running: plain body, no parentheses
        // around the retry hint, reason not interpolated.
        let (title, body) = new_episode_play_failure_notification(
            true,
            true,
            "bind 127.0.0.1:58000: address in use",
        );
        assert_eq!(title, "播放启动失败");
        assert_eq!(body, "服务未运行，播放失败，点击重试");
        let (title, body) =
            new_episode_play_failure_notification(false, true, "bind");
        assert_eq!(title, "Playback failed to start");
        assert_eq!(
            body,
            "Service not running, playback failed, click to retry"
        );
        // Other failures keep their reason + parenthesized hint.
        let (_, body) = new_episode_play_failure_notification(
            true,
            false,
            "播放器正在运行",
        );
        assert_eq!(body, "播放器正在运行（点击重试）");
        let (_, body) = new_episode_play_failure_notification(
            false,
            false,
            "player is running",
        );
        assert_eq!(body, "player is running (click to retry)");
    }

    fn mk_succeeded(
        target_title: &str,
        current: &[i64],
        backfill: &[i64],
        is_movie: bool,
        url: Option<&str>,
    ) -> SyncOutcome {
        let parts = build_episode_summary_parts(current, backfill, is_movie);
        SyncOutcome::Succeeded {
            target_title: target_title.to_owned(),
            current_summary: parts.current_summary,
            backfill_summary: parts.backfill_summary,
            backfill_count: parts.backfill_count,
            backfill_single_segment: parts.backfill_single_segment,
            episodes_summary: parts.combined_summary,
            url: url.map(str::to_owned),
        }
    }

    fn sample_batch(
        bangumi: SyncOutcome,
        trakt: SyncOutcome,
    ) -> SyncBatchSummary {
        SyncBatchSummary {
            timestamp_ms: 1,
            items: vec![SyncRecord {
                id: 1,
                bangumi_diagnostic: None,
                playback: None,
                timestamp_ms: 1,
                title: "药屋少女的呢喃 S1".to_owned(),
                series_title: "药屋少女的呢喃".to_owned(),
                season_label: Some("S1".to_owned()),
                watched_summary: "E5".to_owned(),
                backfill_count: bangumi
                    .backfill_count()
                    .max(trakt.backfill_count()),
                is_movie: false,
                results: vec![
                    SyncPlatformResult {
                        platform: SyncPlatform::Bangumi,
                        outcome: bangumi,
                    },
                    SyncPlatformResult {
                        platform: SyncPlatform::Trakt,
                        outcome: trakt,
                    },
                ],
            }],
        }
    }

    #[test]
    fn episode_ranges_compress_and_deduplicate() {
        assert_eq!(
            format_episode_ranges(&[6, 5, 3, 2, 1, 5, 0, -1]),
            "E1–E3, E5–E6"
        );
        assert_eq!(format_episode_ranges(&[1, 3, 5]), "E1, E3, E5");
        assert_eq!(format_episode_ranges(&[]), "");
    }

    #[test]
    fn episode_summary_separates_current_and_backfill_with_plus() {
        assert_eq!(
            format_episode_summary(&[5, 6], &[2, 4, 5], false),
            "E5–E6 +E2, E4"
        );
        assert_eq!(format_episode_summary(&[5], &[], false), "E5");
        assert_eq!(format_episode_summary(&[], &[2, 4], false), "+E2, E4");
        assert_eq!(format_episode_summary(&[], &[], true), "电影");
    }

    #[test]
    fn episode_summary_truncates_backfill_over_six_segments_or_28_chars() {
        let four = build_episode_summary_parts(&[9], &[1, 3, 5, 7], false);
        assert_eq!(four.backfill_summary, "E1, E3, E5, E7");
        assert_eq!(four.backfill_count, 4);
        assert!(!four.backfill_single_segment);
        assert_eq!(four.combined_summary, "E9 +E1, E3, E5, E7");

        let six = build_episode_summary_parts(
            &[20],
            &[1, 2, 3, 4, 6, 8, 10, 12, 14],
            false,
        );
        assert_eq!(six.backfill_summary, "E1–E4, E6, E8, E10, E12, E14");
        assert_eq!(six.backfill_count, 9);
        assert!(!six.backfill_single_segment);

        let long_four = build_episode_summary_parts(
            &[20],
            &[1, 2, 4, 5, 7, 8, 10, 11],
            false,
        );
        assert_eq!(long_four.backfill_summary, "E1–E2, E4–E5, E7–E8, E10–E11");
        assert_eq!(long_four.backfill_count, 8);
        assert!(!long_four.backfill_single_segment);

        let long_five = build_episode_summary_parts(
            &[20],
            &[1, 2, 3, 5, 6, 7, 9, 10, 11, 13, 14, 15, 17, 18, 19],
            false,
        );
        assert_eq!(long_five.backfill_summary, "E1–E3 等 15 集");
        assert_eq!(long_five.backfill_count, 15);
        assert!(!long_five.backfill_single_segment);

        let seven =
            build_episode_summary_parts(&[15], &[1, 3, 5, 7, 9, 11, 13], false);
        assert_eq!(seven.current_summary, "E15");
        assert_eq!(seven.backfill_summary, "E1 等 7 集");
        assert_eq!(seven.backfill_count, 7);
        assert!(!seven.backfill_single_segment);
        assert_eq!(seven.combined_summary, "E15 +E1 等 7 集");

        let single = build_episode_summary_parts(&[7], &[2, 3, 4, 5], false);
        assert_eq!(single.backfill_summary, "E2–E5");
        assert_eq!(single.backfill_count, 4);
        assert!(single.backfill_single_segment);
    }

    #[test]
    fn english_display_summary_and_singular_forms() {
        // Stored Chinese-form summaries render in English at display time.
        assert_eq!(
            format_display_summary("E1–E4 等 7 集", false),
            "E1–E4 etc. 7 eps"
        );
        assert_eq!(
            format_display_summary("E12 +E1–E4 等 7 集", false),
            "E12 +E1–E4 etc. 7 eps"
        );
        assert_eq!(
            format_display_summary("E1–E4 等 7 集", true),
            "E1–E4 等 7 集"
        );
        assert_eq!(format_display_summary("电影", false), "Movie");
        assert_eq!(format_display_summary("E5", false), "E5");

        // Singular backfill / collapsed counts.
        assert_eq!(
            format_toast_backfill(1, false).as_deref(),
            Some("· Backfill 1 ep")
        );
        assert_eq!(
            format_toast_backfill(2, false).as_deref(),
            Some("· Backfill 2 eps")
        );
        let one_failed = vec![ToastLineEntry {
            line: "x".to_owned(),
            clean_value: String::new(),
            priority: 0,
            is_failure: true,
            backfill_count: 0,
        }];
        assert_eq!(
            format_collapsed_trakt_summary(&one_failed, true, false),
            "Trakt ⚠ 1 item (with errors)"
        );
        assert_eq!(
            format_collapsed_bgm_summary(&one_failed, true, false),
            "BGM ⚠ 1 subject (with errors)"
        );
        let one_backfilled = vec![ToastLineEntry {
            line: "x".to_owned(),
            clean_value: String::new(),
            priority: 2,
            is_failure: false,
            backfill_count: 1,
        }];
        assert_eq!(
            format_collapsed_bgm_summary(&one_backfilled, false, false),
            "BGM ✓ 1 more subject · Backfill 1 ep"
        );
    }

    #[test]
    fn english_generic_title_singular_for_single_empty_title_record() {
        // Empty title → not `single_show`, so the generic title branch
        // renders with count == 1 and must use the singular.
        let mk_batch = |outcome: SyncOutcome| SyncBatchSummary {
            timestamp_ms: 1,
            items: vec![SyncRecord {
                id: 1,
                bangumi_diagnostic: None,
                playback: None,
                timestamp_ms: 1,
                title: String::new(),
                series_title: String::new(),
                season_label: Some("S1".to_owned()),
                watched_summary: "E1".to_owned(),
                backfill_count: 0,
                is_movie: false,
                results: vec![SyncPlatformResult {
                    platform: SyncPlatform::Trakt,
                    outcome,
                }],
            }],
        };
        let failed = format_notification(
            &mk_batch(SyncOutcome::Failed {
                target_title: String::new(),
                reason: "请求超时".to_owned(),
                url: None,
                open_mapping: false,
                mapping_hint: None,
                search_url: None,
            }),
            SyncNotifyMode::All,
            false,
        )
        .expect("notification");
        assert_eq!(failed.title, "Sync Error (1 item)");
        // No full-width colon is emitted in non-Chinese toast lines
        // (reason strings themselves stay Chinese by design).
        assert!(!failed.title.contains('：'));
        assert!(!failed.body.contains('：'), "body: {}", failed.body);

        let succeeded = format_notification(
            &mk_batch(mk_succeeded("", &[1], &[], false, None)),
            SyncNotifyMode::All,
            false,
        )
        .expect("notification");
        assert_eq!(succeeded.title, "Sync Complete (1 item)");
        assert!(!succeeded.body.contains('：'), "body: {}", succeeded.body);
    }

    #[test]
    fn trakt_direct_url_prefers_slug_then_trakt_id() {
        let both = etlp_sync::TraktIds {
            trakt: Some(202569),
            slug: Some("the-apothecary-diaries".to_owned()),
            tmdb: Some(211089),
            tvdb: Some(430000),
            imdb: Some("tt26743760".to_owned()),
        };
        assert_eq!(
            trakt_direct_url(&both, false).as_deref(),
            Some("https://app.trakt.tv/shows/the-apothecary-diaries")
        );

        let id_only = etlp_sync::TraktIds {
            trakt: Some(202569),
            slug: None,
            tmdb: Some(211089),
            tvdb: None,
            imdb: None,
        };
        assert_eq!(
            trakt_direct_url(&id_only, true).as_deref(),
            Some("https://app.trakt.tv/movies/202569")
        );

        let external_only = etlp_sync::TraktIds {
            trakt: None,
            slug: None,
            tmdb: Some(302020),
            tvdb: Some(123),
            imdb: Some("tt123".to_owned()),
        };
        assert_eq!(trakt_direct_url(&external_only, false), None);
    }

    #[test]
    fn notification_keeps_episode_number_and_formats_all_scenarios() {
        // 1. Single episode normal
        let normal = SyncBatchSummary {
            timestamp_ms: 1,
            items: vec![SyncRecord {
                id: 1,
                bangumi_diagnostic: None,
                playback: None,
                timestamp_ms: 1,
                title: "铁旅！邂逅铁道少女 S1".to_owned(),
                series_title: "铁旅！邂逅铁道少女".to_owned(),
                season_label: Some("S1".to_owned()),
                watched_summary: "E1".to_owned(),
                backfill_count: 0,
                is_movie: false,
                results: vec![
                    SyncPlatformResult {
                        platform: SyncPlatform::Bangumi,
                        outcome: mk_succeeded(
                            "铁旅！meet with 铁道少女",
                            &[1],
                            &[],
                            false,
                            Some("https://bgm.tv/subject/590553"),
                        ),
                    },
                    SyncPlatformResult {
                        platform: SyncPlatform::Trakt,
                        outcome: mk_succeeded(
                            "铁旅！邂逅铁道少女 S1",
                            &[1],
                            &[],
                            false,
                            Some("https://app.trakt.tv/shows/300891"),
                        ),
                    },
                ],
            }],
        };
        let n = format_notification(&normal, SyncNotifyMode::All, true);
        assert_eq!(
            n.map(|x| (x.title, x.body)),
            Some((
                "铁旅！邂逅铁道少女 · S1 E1".to_owned(),
                "BGM ✓ 铁旅！meet with 铁道少女 E1\nTrakt ✓ S1 E1".to_owned(),
            ))
        );

        // 2. Bangumi AlreadyWatched + Trakt Succeeded
        let already_bgm = SyncOutcome::AlreadyWatched {
            target_title: "药屋少女的呢喃".to_owned(),
            current_summary: "E7–E8".to_owned(),
            episodes_summary: "E7–E8".to_owned(),
            url: Some("https://bgm.tv/subject/420628".to_owned()),
        };
        let trakt_ok = mk_succeeded(
            "药屋少女的呢喃 S1",
            &[7, 8],
            &[],
            false,
            Some("https://app.trakt.tv/shows/the-apothecary-diaries"),
        );
        let mixed_already = SyncBatchSummary {
            timestamp_ms: 1,
            items: vec![SyncRecord {
                id: 2,
                bangumi_diagnostic: None,
                playback: None,
                timestamp_ms: 1,
                title: "药屋少女的呢喃 S1".to_owned(),
                series_title: "药屋少女的呢喃".to_owned(),
                season_label: Some("S1".to_owned()),
                watched_summary: "E7–E8".to_owned(),
                backfill_count: 0,
                is_movie: false,
                results: vec![
                    SyncPlatformResult {
                        platform: SyncPlatform::Bangumi,
                        outcome: already_bgm.clone(),
                    },
                    SyncPlatformResult {
                        platform: SyncPlatform::Trakt,
                        outcome: trakt_ok,
                    },
                ],
            }],
        };
        let n2 = format_notification(&mixed_already, SyncNotifyMode::All, true);
        assert_eq!(
            n2.map(|x| (x.title, x.body)),
            Some((
                "药屋少女的呢喃 · S1 E7–E8".to_owned(),
                "BGM ✓ 药屋少女的呢喃 E7–E8 · 已看过\nTrakt ✓ S1 E7–E8"
                    .to_owned(),
            ))
        );

        // 3. AlreadyWatched-only batch stays silent in desktop notifications
        let already_only = sample_batch(already_bgm, SyncOutcome::NoOp);
        assert!(!already_only.is_empty());
        assert!(!already_only.has_progress_or_failure());
        assert_eq!(
            format_notification(&already_only, SyncNotifyMode::All, true),
            None
        );

        // 4. Movie omits redundant trailing "电影" on the BGM line while keeping
        //    title "片名 · 电影" and Trakt "Trakt ✓ 电影".
        let movie_batch = SyncBatchSummary {
            timestamp_ms: 1,
            items: vec![SyncRecord {
                id: 3,
                bangumi_diagnostic: None,
                playback: None,
                timestamp_ms: 1,
                title: "疯狂动物城2".to_owned(),
                series_title: "疯狂动物城2".to_owned(),
                season_label: None,
                watched_summary: "电影".to_owned(),
                backfill_count: 0,
                is_movie: true,
                results: vec![
                    SyncPlatformResult {
                        platform: SyncPlatform::Bangumi,
                        outcome: mk_succeeded(
                            "疯狂动物城2",
                            &[],
                            &[],
                            true,
                            Some("https://bgm.tv/subject/1"),
                        ),
                    },
                    SyncPlatformResult {
                        platform: SyncPlatform::Trakt,
                        outcome: mk_succeeded(
                            "疯狂动物城2",
                            &[],
                            &[],
                            true,
                            Some("https://app.trakt.tv/movies/1"),
                        ),
                    },
                ],
            }],
        };
        assert_eq!(
            format_notification(&movie_batch, SyncNotifyMode::All, true)
                .map(|x| (x.title, x.body)),
            Some((
                "疯狂动物城2 · 电影".to_owned(),
                "BGM ✓ 疯狂动物城2\nTrakt ✓ 电影".to_owned(),
            ))
        );
    }

    #[test]
    fn notification_handles_multi_season_and_multi_bgm_without_semicolons() {
        let batch = SyncBatchSummary {
            timestamp_ms: 1,
            items: vec![
                SyncRecord {
                    id: 1,
                    bangumi_diagnostic: None,
                    playback: None,
                    timestamp_ms: 1,
                    title: "进击的巨人 S1".to_owned(),
                    series_title: "进击的巨人".to_owned(),
                    season_label: Some("S1".to_owned()),
                    watched_summary: "E25".to_owned(),
                    backfill_count: 4,
                    is_movie: false,
                    results: vec![
                        SyncPlatformResult {
                            platform: SyncPlatform::Bangumi,
                            outcome: mk_succeeded(
                                "进击的巨人",
                                &[25],
                                &[18, 19, 20, 22],
                                false,
                                None,
                            ),
                        },
                        SyncPlatformResult {
                            platform: SyncPlatform::Trakt,
                            outcome: mk_succeeded(
                                "进击的巨人 S1",
                                &[25],
                                &[18, 19, 20, 22],
                                false,
                                None,
                            ),
                        },
                    ],
                },
                SyncRecord {
                    id: 2,
                    bangumi_diagnostic: None,
                    playback: None,
                    timestamp_ms: 1,
                    title: "进击的巨人 S2".to_owned(),
                    series_title: "进击的巨人".to_owned(),
                    season_label: Some("S2".to_owned()),
                    watched_summary: "E1".to_owned(),
                    backfill_count: 0,
                    is_movie: false,
                    results: vec![
                        SyncPlatformResult {
                            platform: SyncPlatform::Bangumi,
                            outcome: mk_succeeded(
                                "进击的巨人 第二季",
                                &[1],
                                &[],
                                false,
                                None,
                            ),
                        },
                        SyncPlatformResult {
                            platform: SyncPlatform::Trakt,
                            outcome: mk_succeeded(
                                "进击的巨人 S2",
                                &[1],
                                &[],
                                false,
                                None,
                            ),
                        },
                    ],
                },
                SyncRecord {
                    id: 3,
                    bangumi_diagnostic: None,
                    playback: None,
                    timestamp_ms: 1,
                    title: "进击的巨人 S3".to_owned(),
                    series_title: "进击的巨人".to_owned(),
                    season_label: Some("S3".to_owned()),
                    watched_summary: "E2".to_owned(),
                    backfill_count: 1,
                    is_movie: false,
                    results: vec![
                        SyncPlatformResult {
                            platform: SyncPlatform::Bangumi,
                            outcome: mk_succeeded(
                                "进击的巨人 第三季",
                                &[2],
                                &[1],
                                false,
                                None,
                            ),
                        },
                        SyncPlatformResult {
                            platform: SyncPlatform::Trakt,
                            outcome: mk_succeeded(
                                "进击的巨人 S3",
                                &[2],
                                &[1],
                                false,
                                None,
                            ),
                        },
                    ],
                },
            ],
        };
        let n = format_notification(&batch, SyncNotifyMode::All, true)
            .expect("expected notification");
        assert_eq!(n.title, "进击的巨人 · S1 E25 / S2 E1 / S3 E2");
        assert_eq!(
            n.body,
            concat!(
                "BGM ✓ 进击的巨人 E25 · 回补 4 集\n",
                "BGM ✓ 进击的巨人 第二季 E1\n",
                "BGM ✓ 进击的巨人 第三季 E2 · 回补 1 集\n",
                "Trakt ✓ S1 E25 · 回补 4 集 · S2 E1 · S3 E2 · 回补 1 集"
            )
        );
        assert_eq!(
            n.rows.get(3).map(|row| row.value.as_str()),
            Some("进击的巨人 S1 E25 · 回补 4 集 · S2 E1 · S3 E2 · 回补 1 集"),
            "merged clean row keeps the Trakt show title once across seasons"
        );
    }

    #[test]
    fn trakt_clean_rows_show_target_title_and_season_episode() {
        let batch = SyncBatchSummary {
            timestamp_ms: 1,
            items: vec![SyncRecord {
                id: 7,
                bangumi_diagnostic: None,
                playback: None,
                timestamp_ms: 1,
                title: "冷淡的佐藤同学只对我撒娇 S1".to_owned(),
                series_title: "冷淡的佐藤同学只对我撒娇".to_owned(),
                season_label: Some("S1".to_owned()),
                watched_summary: "E6".to_owned(),
                backfill_count: 0,
                is_movie: false,
                results: vec![SyncPlatformResult {
                    platform: SyncPlatform::Trakt,
                    outcome: mk_succeeded(
                        "冷淡的佐藤同学只对我撒娇",
                        &[6],
                        &[],
                        false,
                        None,
                    ),
                }],
            }],
        };
        let zh = format_notification(&batch, SyncNotifyMode::All, true)
            .expect("expected notification");
        assert_eq!(zh.title, "冷淡的佐藤同学只对我撒娇 · S1 E6");
        assert_eq!(zh.body, "Trakt ✓ S1 E6");
        assert_eq!(zh.rows.len(), 1);
        assert_eq!(
            zh.rows.first().map(|row| row.label.as_str()),
            Some("Trakt")
        );
        assert_eq!(
            zh.rows.first().map(|row| row.value.as_str()),
            Some("冷淡的佐藤同学只对我撒娇 S1 E6")
        );
        let en = format_notification(&batch, SyncNotifyMode::All, false)
            .expect("expected notification");
        assert_eq!(
            en.rows.first().map(|row| row.value.as_str()),
            Some("冷淡的佐藤同学只对我撒娇 S1 E6")
        );

        // A Trakt target_title that already embeds the season must not repeat it.
        let embedded = SyncBatchSummary {
            timestamp_ms: 2,
            items: vec![SyncRecord {
                id: 8,
                bangumi_diagnostic: None,
                playback: None,
                timestamp_ms: 2,
                title: "冷淡的佐藤同学只对我撒娇 S1".to_owned(),
                series_title: "冷淡的佐藤同学只对我撒娇".to_owned(),
                season_label: Some("S1".to_owned()),
                watched_summary: "E6".to_owned(),
                backfill_count: 0,
                is_movie: false,
                results: vec![SyncPlatformResult {
                    platform: SyncPlatform::Trakt,
                    outcome: mk_succeeded(
                        "冷淡的佐藤同学只对我撒娇 S1",
                        &[6],
                        &[],
                        false,
                        None,
                    ),
                }],
            }],
        };
        let embedded_notif =
            format_notification(&embedded, SyncNotifyMode::All, true)
                .expect("expected notification");
        assert_eq!(
            embedded_notif.rows.first().map(|row| row.value.as_str()),
            Some("冷淡的佐藤同学只对我撒娇 S1 E6")
        );
    }

    #[test]
    fn clean_trakt_toast_target_title_normalizes_season_variants() {
        assert_eq!(
            clean_trakt_toast_target_title("Show s1", "Fallback", Some("S1")),
            "Show"
        );
        assert_eq!(
            clean_trakt_toast_target_title("Show Ｓ１", "Fallback", Some("S1")),
            "Show"
        );
        assert_eq!(
            clean_trakt_toast_target_title("Show S01", "Fallback", Some("S1")),
            "Show"
        );
        assert_eq!(
            clean_trakt_toast_target_title(
                "Show Season 1",
                "Fallback",
                Some("S1")
            ),
            "Show"
        );
        assert_eq!(
            clean_trakt_toast_target_title(
                "Show Season1",
                "Fallback",
                Some("S1")
            ),
            "Show"
        );
        assert_eq!(
            clean_trakt_toast_target_title("Show S 1", "Fallback", Some("S1")),
            "Show"
        );
        assert_eq!(
            clean_trakt_toast_target_title(
                "Show Ｓ０１",
                "Fallback",
                Some("S1")
            ),
            "Show"
        );
        assert_eq!(
            clean_trakt_toast_target_title("S1", "Show", Some("S1")),
            "Show"
        );
        assert_eq!(clean_trakt_toast_target_title("S1", "S1", Some("S1")), "");
        assert_eq!(
            clean_trakt_toast_target_title("", "Show S1", Some("S1")),
            "Show"
        );
        assert_eq!(
            clean_trakt_toast_target_title("   ", "   ", Some("S1")),
            ""
        );
        assert_eq!(clean_trakt_toast_target_title("Show", "", None), "Show");
        assert_eq!(
            clean_trakt_toast_target_title("Show (S1)", "Fallback", Some("S1")),
            "Show"
        );
        assert_eq!(
            clean_trakt_toast_target_title(
                "Show（S1）",
                "Fallback",
                Some("S1")
            ),
            "Show"
        );
        assert_eq!(
            clean_trakt_toast_target_title("Show(S1)", "Fallback", Some("S1")),
            "Show"
        );
        assert_eq!(
            clean_trakt_toast_target_title("Show [S1]", "Fallback", Some("S1")),
            "Show"
        );
        assert_eq!(
            clean_trakt_toast_target_title(
                "Show【S1】",
                "Fallback",
                Some("S1")
            ),
            "Show"
        );
        assert_eq!(
            clean_trakt_toast_target_title(
                "Show (Season 1)",
                "Fallback",
                Some("S1")
            ),
            "Show"
        );
        assert_eq!(
            clean_trakt_toast_target_title(
                "铁旅！邂逅铁道少女 S1",
                "Fallback",
                Some("S1")
            ),
            "铁旅！邂逅铁道少女"
        );
        assert_eq!(
            clean_trakt_toast_target_title(
                "铁旅！邂逅铁道少女",
                "Fallback",
                Some("S1")
            ),
            "铁旅！邂逅铁道少女"
        );
        assert!(has_trakt_season_designator("Show (S1)", "S1"));
        assert!(has_trakt_season_designator("Show（S1）", "S1"));
        assert!(has_trakt_season_designator("Show(S1)", "S1"));
        assert!(has_trakt_season_designator("Show [S1]", "S1"));
        assert!(has_trakt_season_designator("Show【S1】", "S1"));
        assert!(has_trakt_season_designator("Show(Season 1)", "S1"));
        assert!(has_trakt_season_designator("Show（Season 1）", "S1"));
        assert!(has_trakt_season_designator("Show( S1 )", "S1"));
        assert_eq!(
            clean_trakt_toast_target_title(
                "Show(Season 1)",
                "Fallback",
                Some("S1")
            ),
            "Show"
        );
        assert_eq!(
            clean_trakt_toast_target_title(
                "Show（Season 1）",
                "Fallback",
                Some("S1")
            ),
            "Show"
        );
        assert_eq!(
            clean_trakt_toast_target_title(
                "Show( S1 )",
                "Fallback",
                Some("S1")
            ),
            "Show"
        );
        assert_eq!(
            clean_trakt_toast_target_title(
                "Show: Season 1",
                "Fallback",
                Some("S1")
            ),
            "Show"
        );
        assert_eq!(
            clean_trakt_toast_target_title(
                "Show - Season 1",
                "Fallback",
                Some("S1")
            ),
            "Show"
        );
        assert_eq!(
            clean_trakt_toast_target_title(
                "Season 1 (2024)",
                "My Show",
                Some("S1")
            ),
            "My Show"
        );
        assert_eq!(
            clean_trakt_toast_target_title(
                "Season 1 （2024）",
                "My Show",
                Some("S1")
            ),
            "My Show"
        );
        assert_eq!(
            clean_trakt_toast_target_title(
                "(My Show) (2024) Season 1",
                "Other Name",
                Some("S1")
            ),
            "(My Show) (2024)"
        );
        assert_eq!(
            clean_trakt_toast_target_title(
                "Show(Sub(S1))",
                "Fallback",
                Some("S1")
            ),
            "Show(Sub)"
        );
        assert_eq!(
            clean_trakt_toast_target_title(
                "Show(S1): Subtitle",
                "Fallback",
                Some("S1")
            ),
            "Show: Subtitle"
        );
        assert_eq!(
            clean_trakt_toast_target_title("Show(S1)!", "Fallback", Some("S1")),
            "Show!"
        );
        assert_eq!(
            clean_trakt_toast_target_title(
                "Show(S1)Extra",
                "Fallback",
                Some("S1")
            ),
            "Show(S1)Extra"
        );
        assert_eq!(
            clean_trakt_toast_target_title(
                "Show (Sub (S1))",
                "Fallback",
                Some("S1")
            ),
            "Show (Sub)"
        );
        assert_eq!(
            clean_trakt_toast_target_title(
                "Show (Director's Cut (S1))",
                "Fallback",
                Some("S1")
            ),
            "Show (Director's Cut)"
        );
        assert_eq!(
            clean_trakt_toast_target_title(
                "Show (S1): Subtitle",
                "Fallback",
                Some("S1")
            ),
            "Show: Subtitle"
        );
        assert_eq!(
            clean_trakt_toast_target_title(
                "Show（S1）－",
                "Fallback",
                Some("S1")
            ),
            "Show"
        );
        assert_eq!(
            clean_trakt_toast_target_title(
                "S1 - Leading Season",
                "Fallback",
                Some("S1")
            ),
            "Leading Season"
        );
        assert_eq!(
            clean_trakt_toast_target_title("- Show S1", "Fallback", Some("S1")),
            "- Show"
        );
        assert_eq!(
            clean_trakt_toast_target_title(
                "Show - (S1): Subtitle",
                "Fallback",
                Some("S1")
            ),
            "Show: Subtitle"
        );
        assert_eq!(
            clean_trakt_toast_target_title(
                "Show (Part 1 - (S1))",
                "Fallback",
                Some("S1")
            ),
            "Show (Part 1)"
        );
        assert_eq!(
            clean_trakt_toast_target_title(
                "Show S1 Part:",
                "Fallback",
                Some("S1")
            ),
            "Show Part:"
        );
        assert!(has_trakt_season_designator("铁旅！邂逅铁道少女 S1", "S1"));
    }

    #[test]
    fn trakt_non_merged_rows_restore_target_titles() {
        let movie_batch = SyncBatchSummary {
            timestamp_ms: 3,
            items: vec![SyncRecord {
                id: 9,
                bangumi_diagnostic: None,
                playback: None,
                timestamp_ms: 3,
                title: "疯狂动物城2".to_owned(),
                series_title: "疯狂动物城2".to_owned(),
                season_label: None,
                watched_summary: "电影".to_owned(),
                backfill_count: 0,
                is_movie: true,
                results: vec![SyncPlatformResult {
                    platform: SyncPlatform::Trakt,
                    outcome: mk_succeeded("疯狂动物城2", &[], &[], true, None),
                }],
            }],
        };
        let movie =
            format_notification(&movie_batch, SyncNotifyMode::All, true)
                .expect("expected movie notification");
        assert_eq!(movie.body, "Trakt ✓ 电影");
        assert_eq!(
            movie.rows.first().map(|row| row.value.as_str()),
            Some("疯狂动物城2")
        );
        let movie_en =
            format_notification(&movie_batch, SyncNotifyMode::All, false)
                .expect("expected English movie notification");
        assert_eq!(movie_en.body, "Trakt ✓ Movie");
        assert_eq!(
            movie_en.rows.first().map(|row| row.value.as_str()),
            Some("疯狂动物城2")
        );

        let mixed_batch = SyncBatchSummary {
            timestamp_ms: 4,
            items: vec![
                SyncRecord {
                    id: 10,
                    bangumi_diagnostic: None,
                    playback: None,
                    timestamp_ms: 4,
                    title: "Show S1".to_owned(),
                    series_title: "Show".to_owned(),
                    season_label: Some("S1".to_owned()),
                    watched_summary: "E1".to_owned(),
                    backfill_count: 0,
                    is_movie: false,
                    results: vec![SyncPlatformResult {
                        platform: SyncPlatform::Trakt,
                        outcome: mk_succeeded("Show", &[1], &[], false, None),
                    }],
                },
                SyncRecord {
                    id: 11,
                    bangumi_diagnostic: None,
                    playback: None,
                    timestamp_ms: 4,
                    title: "Show S2".to_owned(),
                    series_title: "Show".to_owned(),
                    season_label: Some("S2".to_owned()),
                    watched_summary: String::new(),
                    backfill_count: 0,
                    is_movie: false,
                    results: vec![SyncPlatformResult {
                        platform: SyncPlatform::Trakt,
                        outcome: SyncOutcome::Failed {
                            target_title: "Show".to_owned(),
                            reason: "请求超时".to_owned(),
                            url: None,
                            open_mapping: false,
                            mapping_hint: None,
                            search_url: None,
                        },
                    }],
                },
                SyncRecord {
                    id: 12,
                    bangumi_diagnostic: None,
                    playback: None,
                    timestamp_ms: 4,
                    title: "Show S3".to_owned(),
                    series_title: "Show".to_owned(),
                    season_label: Some("S3".to_owned()),
                    watched_summary: "E1".to_owned(),
                    backfill_count: 0,
                    is_movie: false,
                    results: vec![SyncPlatformResult {
                        platform: SyncPlatform::Trakt,
                        outcome: SyncOutcome::AlreadyWatched {
                            target_title: "Show".to_owned(),
                            current_summary: "E1".to_owned(),
                            episodes_summary: "E1".to_owned(),
                            url: None,
                        },
                    }],
                },
            ],
        };
        let mixed =
            format_notification(&mixed_batch, SyncNotifyMode::All, true)
                .expect("expected mixed notification");
        let values: Vec<&str> =
            mixed.rows.iter().map(|row| row.value.as_str()).collect();
        assert_eq!(
            values,
            vec!["S2 · 请求超时", "Show S1 E1", "Show S3 E1 · 已看过"]
        );

        let no_season_batch = SyncBatchSummary {
            timestamp_ms: 5,
            items: vec![SyncRecord {
                id: 13,
                bangumi_diagnostic: None,
                playback: None,
                timestamp_ms: 5,
                title: "无季剧".to_owned(),
                series_title: "无季剧".to_owned(),
                season_label: None,
                watched_summary: "E6".to_owned(),
                backfill_count: 0,
                is_movie: false,
                results: vec![SyncPlatformResult {
                    platform: SyncPlatform::Trakt,
                    outcome: mk_succeeded("无季剧", &[6], &[], false, None),
                }],
            }],
        };
        let no_season =
            format_notification(&no_season_batch, SyncNotifyMode::All, true)
                .expect("expected no-season notification");
        assert_eq!(no_season.body, "Trakt ✓ E6");
        assert_eq!(
            no_season.rows.first().map(|row| row.value.as_str()),
            Some("无季剧 E6")
        );

        let fallback_batch = SyncBatchSummary {
            timestamp_ms: 6,
            items: vec![
                SyncRecord {
                    id: 14,
                    bangumi_diagnostic: None,
                    playback: None,
                    timestamp_ms: 6,
                    title: "ShowA S1".to_owned(),
                    series_title: "ShowA".to_owned(),
                    season_label: Some("S1".to_owned()),
                    watched_summary: "E6".to_owned(),
                    backfill_count: 0,
                    is_movie: false,
                    results: vec![SyncPlatformResult {
                        platform: SyncPlatform::Trakt,
                        outcome: mk_succeeded("", &[6], &[], false, None),
                    }],
                },
                SyncRecord {
                    id: 15,
                    bangumi_diagnostic: None,
                    playback: None,
                    timestamp_ms: 6,
                    title: "ShowB S2".to_owned(),
                    series_title: "ShowB".to_owned(),
                    season_label: Some("S2".to_owned()),
                    watched_summary: "E7".to_owned(),
                    backfill_count: 0,
                    is_movie: false,
                    results: vec![SyncPlatformResult {
                        platform: SyncPlatform::Trakt,
                        outcome: mk_succeeded("", &[7], &[], false, None),
                    }],
                },
            ],
        };
        let fallback =
            format_notification(&fallback_batch, SyncNotifyMode::All, true)
                .expect("expected fallback notification");
        let fallback_values: Vec<&str> =
            fallback.rows.iter().map(|row| row.value.as_str()).collect();
        assert_eq!(fallback_values, vec!["ShowA S1 E6", "ShowB S2 E7"]);
    }

    #[test]
    fn trakt_clean_rows_preserve_fullwidth_punctuation_and_parenthesized_seasons()
     {
        let fullwidth_title = "铁旅！邂逅铁道少女";
        let single_batch = SyncBatchSummary {
            timestamp_ms: 7,
            items: vec![SyncRecord {
                id: 16,
                bangumi_diagnostic: None,
                playback: None,
                timestamp_ms: 7,
                title: "铁旅！邂逅铁道少女 S1".to_owned(),
                series_title: fullwidth_title.to_owned(),
                season_label: Some("S1".to_owned()),
                watched_summary: "E1".to_owned(),
                backfill_count: 0,
                is_movie: false,
                results: vec![SyncPlatformResult {
                    platform: SyncPlatform::Trakt,
                    outcome: mk_succeeded(
                        "铁旅！邂逅铁道少女 S1",
                        &[1],
                        &[],
                        false,
                        None,
                    ),
                }],
            }],
        };
        let single =
            format_notification(&single_batch, SyncNotifyMode::All, true)
                .expect("expected single notification");
        assert_eq!(single.body, "Trakt ✓ S1 E1");
        assert_eq!(
            single.rows.first().map(|row| row.value.as_str()),
            Some("铁旅！邂逅铁道少女 S1 E1")
        );

        let multi_batch = SyncBatchSummary {
            timestamp_ms: 8,
            items: vec![
                SyncRecord {
                    id: 17,
                    bangumi_diagnostic: None,
                    playback: None,
                    timestamp_ms: 8,
                    title: "铁旅！邂逅铁道少女 S1".to_owned(),
                    series_title: fullwidth_title.to_owned(),
                    season_label: Some("S1".to_owned()),
                    watched_summary: "E1".to_owned(),
                    backfill_count: 0,
                    is_movie: false,
                    results: vec![SyncPlatformResult {
                        platform: SyncPlatform::Trakt,
                        outcome: mk_succeeded(
                            "铁旅！邂逅铁道少女 S1",
                            &[1],
                            &[],
                            false,
                            None,
                        ),
                    }],
                },
                SyncRecord {
                    id: 18,
                    bangumi_diagnostic: None,
                    playback: None,
                    timestamp_ms: 8,
                    title: "Another S1".to_owned(),
                    series_title: "Another".to_owned(),
                    season_label: Some("S1".to_owned()),
                    watched_summary: "E1".to_owned(),
                    backfill_count: 0,
                    is_movie: false,
                    results: vec![SyncPlatformResult {
                        platform: SyncPlatform::Trakt,
                        outcome: mk_succeeded(
                            "Another",
                            &[1],
                            &[],
                            false,
                            None,
                        ),
                    }],
                },
            ],
        };
        let multi =
            format_notification(&multi_batch, SyncNotifyMode::All, true)
                .expect("expected multi notification");
        assert_eq!(
            multi.body,
            "Trakt ✓ 铁旅！邂逅铁道少女 S1 E1\nTrakt ✓ Another S1 E1"
        );
        let multi_values: Vec<&str> =
            multi.rows.iter().map(|row| row.value.as_str()).collect();
        assert_eq!(
            multi_values,
            vec!["铁旅！邂逅铁道少女 S1 E1", "Another S1 E1"]
        );

        for variant in [
            "Show (S1)",
            "Show（S1）",
            "Show(S1)",
            "Show [S1]",
            "Show【S1】",
            "Show (Season 1)",
            "Show(Season 1)",
            "Show（Season 1）",
            "Show( S1 )",
        ] {
            let batch = SyncBatchSummary {
                timestamp_ms: 9,
                items: vec![
                    SyncRecord {
                        id: 19,
                        bangumi_diagnostic: None,
                        playback: None,
                        timestamp_ms: 9,
                        title: "Show S1".to_owned(),
                        series_title: "Show".to_owned(),
                        season_label: Some("S1".to_owned()),
                        watched_summary: "E1".to_owned(),
                        backfill_count: 0,
                        is_movie: false,
                        results: vec![SyncPlatformResult {
                            platform: SyncPlatform::Trakt,
                            outcome: mk_succeeded(
                                variant,
                                &[1],
                                &[],
                                false,
                                None,
                            ),
                        }],
                    },
                    SyncRecord {
                        id: 20,
                        bangumi_diagnostic: None,
                        playback: None,
                        timestamp_ms: 9,
                        title: "Other S1".to_owned(),
                        series_title: "Other".to_owned(),
                        season_label: Some("S1".to_owned()),
                        watched_summary: "E1".to_owned(),
                        backfill_count: 0,
                        is_movie: false,
                        results: vec![SyncPlatformResult {
                            platform: SyncPlatform::Trakt,
                            outcome: mk_succeeded(
                                "Other",
                                &[1],
                                &[],
                                false,
                                None,
                            ),
                        }],
                    },
                ],
            };
            let notif = format_notification(&batch, SyncNotifyMode::All, true)
                .expect("expected parenthesized-season notification");
            assert_eq!(
                notif.body,
                format!("Trakt ✓ {variant} E1\nTrakt ✓ Other S1 E1"),
                "body for variant {variant}"
            );
            let values: Vec<&str> =
                notif.rows.iter().map(|row| row.value.as_str()).collect();
            assert_eq!(
                values,
                vec!["Show S1 E1", "Other S1 E1"],
                "clean rows for variant {variant}"
            );
        }
    }

    #[test]
    fn trakt_single_show_episode_title_not_eaten() {
        let succeeded_batch = SyncBatchSummary {
            timestamp_ms: 15,
            items: vec![SyncRecord {
                id: 28,
                bangumi_diagnostic: None,
                playback: None,
                timestamp_ms: 15,
                title: "E1 S1".to_owned(),
                series_title: "E1".to_owned(),
                season_label: Some("S1".to_owned()),
                watched_summary: "E1".to_owned(),
                backfill_count: 0,
                is_movie: false,
                results: vec![
                    SyncPlatformResult {
                        platform: SyncPlatform::Trakt,
                        outcome: mk_succeeded("E1", &[1], &[], false, None),
                    },
                    SyncPlatformResult {
                        platform: SyncPlatform::Trakt,
                        outcome: SyncOutcome::Failed {
                            target_title: "E1".to_owned(),
                            reason: "请求超时".to_owned(),
                            url: None,
                            open_mapping: false,
                            mapping_hint: None,
                            search_url: None,
                        },
                    },
                ],
            }],
        };
        let succeeded =
            format_notification(&succeeded_batch, SyncNotifyMode::All, true)
                .expect("expected mixed E1 notification");
        assert!(succeeded.body.contains("Trakt ✓ S1 E1"));
        let succeeded_values: Vec<&str> = succeeded
            .rows
            .iter()
            .map(|row| row.value.as_str())
            .collect();
        assert_eq!(succeeded_values, vec!["S1 · 请求超时", "E1 S1 E1"]);

        let already_batch = SyncBatchSummary {
            timestamp_ms: 16,
            items: vec![SyncRecord {
                id: 29,
                bangumi_diagnostic: None,
                playback: None,
                timestamp_ms: 16,
                title: "E1 S1".to_owned(),
                series_title: "E1".to_owned(),
                season_label: Some("S1".to_owned()),
                watched_summary: "E1".to_owned(),
                backfill_count: 0,
                is_movie: false,
                results: vec![
                    SyncPlatformResult {
                        platform: SyncPlatform::Trakt,
                        outcome: mk_succeeded("E1", &[1], &[], false, None),
                    },
                    SyncPlatformResult {
                        platform: SyncPlatform::Trakt,
                        outcome: SyncOutcome::AlreadyWatched {
                            target_title: "E1".to_owned(),
                            current_summary: "E1".to_owned(),
                            episodes_summary: "E1".to_owned(),
                            url: None,
                        },
                    },
                ],
            }],
        };
        let already =
            format_notification(&already_batch, SyncNotifyMode::All, true)
                .expect("expected E1 already-watched notification");
        assert!(already.body.contains("Trakt ✓ S1 E1"));
        assert!(already.body.contains("Trakt ✓ S1 E1 · 已看过"));
        let already_values: Vec<&str> =
            already.rows.iter().map(|row| row.value.as_str()).collect();
        assert_eq!(already_values, vec!["E1 S1 E1", "E1 S1 E1 · 已看过"]);
    }

    #[test]
    fn trakt_movie_titles_starting_with_movie_token_are_not_stripped() {
        let movie_batch = SyncBatchSummary {
            timestamp_ms: 10,
            items: vec![SyncRecord {
                id: 21,
                bangumi_diagnostic: None,
                playback: None,
                timestamp_ms: 10,
                title: "Movie 43".to_owned(),
                series_title: "Movie 43".to_owned(),
                season_label: None,
                watched_summary: "电影".to_owned(),
                backfill_count: 0,
                is_movie: true,
                results: vec![SyncPlatformResult {
                    platform: SyncPlatform::Trakt,
                    outcome: mk_succeeded("Movie 43", &[], &[], true, None),
                }],
            }],
        };
        let movie_en =
            format_notification(&movie_batch, SyncNotifyMode::All, false)
                .expect("expected movie notification");
        assert_eq!(movie_en.body, "Trakt ✓ Movie");
        assert_eq!(
            movie_en.rows.first().map(|row| row.value.as_str()),
            Some("Movie 43")
        );
        let movie_zh =
            format_notification(&movie_batch, SyncNotifyMode::All, true)
                .expect("expected Chinese movie notification");
        assert_eq!(movie_zh.body, "Trakt ✓ 电影");
        assert_eq!(
            movie_zh.rows.first().map(|row| row.value.as_str()),
            Some("Movie 43")
        );

        let chinese_title_batch = SyncBatchSummary {
            timestamp_ms: 11,
            items: vec![SyncRecord {
                id: 22,
                bangumi_diagnostic: None,
                playback: None,
                timestamp_ms: 11,
                title: "电影 43".to_owned(),
                series_title: "电影 43".to_owned(),
                season_label: None,
                watched_summary: "电影".to_owned(),
                backfill_count: 0,
                is_movie: true,
                results: vec![SyncPlatformResult {
                    platform: SyncPlatform::Trakt,
                    outcome: mk_succeeded("电影 43", &[], &[], true, None),
                }],
            }],
        };
        let chinese_title_zh = format_notification(
            &chinese_title_batch,
            SyncNotifyMode::All,
            true,
        )
        .expect("expected Chinese-title movie notification");
        assert_eq!(chinese_title_zh.body, "Trakt ✓ 电影");
        assert_eq!(
            chinese_title_zh.rows.first().map(|row| row.value.as_str()),
            Some("电影 43")
        );

        let mixed_en = SyncBatchSummary {
            timestamp_ms: 12,
            items: vec![
                SyncRecord {
                    id: 23,
                    bangumi_diagnostic: None,
                    playback: None,
                    timestamp_ms: 12,
                    title: "Movie 43".to_owned(),
                    series_title: "Movie 43".to_owned(),
                    season_label: None,
                    watched_summary: "电影".to_owned(),
                    backfill_count: 0,
                    is_movie: true,
                    results: vec![SyncPlatformResult {
                        platform: SyncPlatform::Trakt,
                        outcome: mk_succeeded("Movie 43", &[], &[], true, None),
                    }],
                },
                SyncRecord {
                    id: 24,
                    bangumi_diagnostic: None,
                    playback: None,
                    timestamp_ms: 12,
                    title: "Other S1".to_owned(),
                    series_title: "Other".to_owned(),
                    season_label: Some("S1".to_owned()),
                    watched_summary: "E1".to_owned(),
                    backfill_count: 0,
                    is_movie: false,
                    results: vec![SyncPlatformResult {
                        platform: SyncPlatform::Trakt,
                        outcome: mk_succeeded("Other", &[1], &[], false, None),
                    }],
                },
            ],
        };
        let mixed_en_notif =
            format_notification(&mixed_en, SyncNotifyMode::All, false)
                .expect("expected mixed movie notification");
        assert!(
            mixed_en_notif.body.contains("Trakt ✓ Movie 43 Movie"),
            "unexpected mixed English body: {}",
            mixed_en_notif.body
        );
        let mixed_en_values: Vec<&str> = mixed_en_notif
            .rows
            .iter()
            .map(|row| row.value.as_str())
            .collect();
        assert_eq!(mixed_en_values, vec!["Movie 43", "Other S1 E1"]);

        let mixed_zh = SyncBatchSummary {
            timestamp_ms: 13,
            items: vec![
                SyncRecord {
                    id: 25,
                    bangumi_diagnostic: None,
                    playback: None,
                    timestamp_ms: 13,
                    title: "电影 43".to_owned(),
                    series_title: "电影 43".to_owned(),
                    season_label: None,
                    watched_summary: "电影".to_owned(),
                    backfill_count: 0,
                    is_movie: true,
                    results: vec![SyncPlatformResult {
                        platform: SyncPlatform::Trakt,
                        outcome: mk_succeeded("电影 43", &[], &[], true, None),
                    }],
                },
                SyncRecord {
                    id: 26,
                    bangumi_diagnostic: None,
                    playback: None,
                    timestamp_ms: 13,
                    title: "Other S1".to_owned(),
                    series_title: "Other".to_owned(),
                    season_label: Some("S1".to_owned()),
                    watched_summary: "E1".to_owned(),
                    backfill_count: 0,
                    is_movie: false,
                    results: vec![SyncPlatformResult {
                        platform: SyncPlatform::Trakt,
                        outcome: mk_succeeded("Other", &[1], &[], false, None),
                    }],
                },
            ],
        };
        let mixed_zh_notif =
            format_notification(&mixed_zh, SyncNotifyMode::All, true)
                .expect("expected mixed Chinese movie notification");
        assert!(
            mixed_zh_notif.body.contains("Trakt ✓ 电影 43 电影"),
            "unexpected mixed Chinese body: {}",
            mixed_zh_notif.body
        );
        let mixed_zh_values: Vec<&str> = mixed_zh_notif
            .rows
            .iter()
            .map(|row| row.value.as_str())
            .collect();
        assert_eq!(mixed_zh_values, vec!["电影 43", "Other S1 E1"]);

        let already_movie_record = SyncRecord {
            id: 27,
            bangumi_diagnostic: None,
            playback: None,
            timestamp_ms: 14,
            title: "疯狂动物城2".to_owned(),
            series_title: "疯狂动物城2".to_owned(),
            season_label: None,
            watched_summary: String::new(),
            backfill_count: 0,
            is_movie: true,
            results: Vec::new(),
        };
        let already_movie_outcome = SyncOutcome::AlreadyWatched {
            target_title: "疯狂动物城2".to_owned(),
            current_summary: String::new(),
            episodes_summary: String::new(),
            url: None,
        };
        assert_eq!(
            format_trakt_toast_entry(
                &already_movie_record,
                &already_movie_outcome,
                true,
                true,
            )
            .map(|(_, clean)| clean)
            .as_deref(),
            Some("疯狂动物城2 · 已看过")
        );
        assert_eq!(
            format_trakt_toast_entry(
                &already_movie_record,
                &already_movie_outcome,
                true,
                false,
            )
            .map(|(_, clean)| clean)
            .as_deref(),
            Some("疯狂动物城2 · Already watched")
        );
        let already_movie_generic = SyncOutcome::AlreadyWatched {
            target_title: "疯狂动物城2".to_owned(),
            current_summary: "电影".to_owned(),
            episodes_summary: "电影".to_owned(),
            url: None,
        };
        assert_eq!(
            format_trakt_toast_entry(
                &already_movie_record,
                &already_movie_generic,
                true,
                true,
            )
            .map(|(_, clean)| clean)
            .as_deref(),
            Some("疯狂动物城2 · 已看过")
        );

        let empty_movie_batch = SyncBatchSummary {
            timestamp_ms: 15,
            items: vec![SyncRecord {
                id: 25,
                bangumi_diagnostic: None,
                playback: None,
                timestamp_ms: 15,
                title: "Movie 43".to_owned(),
                series_title: "Movie 43".to_owned(),
                season_label: None,
                watched_summary: String::new(),
                backfill_count: 0,
                is_movie: true,
                results: vec![SyncPlatformResult {
                    platform: SyncPlatform::Trakt,
                    outcome: SyncOutcome::Succeeded {
                        target_title: "Movie 43".to_owned(),
                        current_summary: String::new(),
                        backfill_summary: String::new(),
                        backfill_count: 0,
                        backfill_single_segment: false,
                        episodes_summary: String::new(),
                        url: None,
                    },
                }],
            }],
        };
        let empty_movie_en =
            format_notification(&empty_movie_batch, SyncNotifyMode::All, false)
                .expect("expected empty-summary movie notification");
        assert_eq!(
            empty_movie_en.rows.first().map(|row| row.value.as_str()),
            Some("Movie 43")
        );

        let bf_movie_batch = SyncBatchSummary {
            timestamp_ms: 16,
            items: vec![SyncRecord {
                id: 26,
                bangumi_diagnostic: None,
                playback: None,
                timestamp_ms: 16,
                title: "Inception".to_owned(),
                series_title: "Inception".to_owned(),
                season_label: None,
                watched_summary: String::new(),
                backfill_count: 1,
                is_movie: true,
                results: vec![SyncPlatformResult {
                    platform: SyncPlatform::Trakt,
                    outcome: SyncOutcome::Succeeded {
                        target_title: "Inception".to_owned(),
                        current_summary: String::new(),
                        backfill_summary: String::new(),
                        backfill_count: 1,
                        backfill_single_segment: false,
                        episodes_summary: String::new(),
                        url: None,
                    },
                }],
            }],
        };
        let bf_movie_zh =
            format_notification(&bf_movie_batch, SyncNotifyMode::All, true)
                .expect("expected backfill-only movie notification");
        assert_eq!(
            bf_movie_zh.rows.first().map(|row| row.value.as_str()),
            Some("Inception · 回补 1 集")
        );

        let multi_already_movie = SyncBatchSummary {
            timestamp_ms: 17,
            items: vec![
                SyncRecord {
                    id: 27,
                    bangumi_diagnostic: None,
                    playback: None,
                    timestamp_ms: 17,
                    title: "Movie 43".to_owned(),
                    series_title: "Movie 43".to_owned(),
                    season_label: None,
                    watched_summary: "电影".to_owned(),
                    backfill_count: 0,
                    is_movie: true,
                    results: vec![SyncPlatformResult {
                        platform: SyncPlatform::Trakt,
                        outcome: SyncOutcome::AlreadyWatched {
                            target_title: "Movie 43".to_owned(),
                            current_summary: "电影".to_owned(),
                            episodes_summary: "电影".to_owned(),
                            url: None,
                        },
                    }],
                },
                SyncRecord {
                    id: 28,
                    bangumi_diagnostic: None,
                    playback: None,
                    timestamp_ms: 17,
                    title: "Other Show".to_owned(),
                    series_title: "Other Show".to_owned(),
                    season_label: Some("S1".to_owned()),
                    watched_summary: "E1".to_owned(),
                    backfill_count: 0,
                    is_movie: false,
                    results: vec![SyncPlatformResult {
                        platform: SyncPlatform::Trakt,
                        outcome: mk_succeeded(
                            "Other Show",
                            &[1],
                            &[],
                            false,
                            None,
                        ),
                    }],
                },
            ],
        };
        let multi_already_en = format_notification(
            &multi_already_movie,
            SyncNotifyMode::All,
            false,
        )
        .expect("expected multi already-watched movie notification");
        let multi_already_values: Vec<&str> = multi_already_en
            .rows
            .iter()
            .map(|row| row.value.as_str())
            .collect();
        assert!(
            multi_already_values.contains(&"Movie 43 · Already watched"),
            "unexpected rows: {multi_already_values:?}"
        );
    }

    #[test]
    fn notification_filtering_honours_all_modes_and_noop() {
        let ok = mk_succeeded(
            "药屋少女的呢喃",
            &[5],
            &[2, 4],
            false,
            Some("https://bgm.tv/subject/1"),
        );
        let fail = SyncOutcome::Failed {
            target_title: "药屋少女的呢喃 S1".to_owned(),
            reason: "请求超时".to_owned(),
            url: None,
            open_mapping: false,
            mapping_hint: None,
            search_url: None,
        };

        let mixed = sample_batch(ok.clone(), fail.clone());
        assert_eq!(
            format_notification(&mixed, SyncNotifyMode::Off, true),
            None
        );
        let fo = format_notification(&mixed, SyncNotifyMode::FailureOnly, true);
        assert_eq!(
            fo.map(|x| (x.title, x.body)),
            Some((
                "同步异常 · 药屋少女的呢喃 S1 E5".to_owned(),
                "Trakt ✗ S1 · 请求超时".to_owned(),
            ))
        );
        let all = format_notification(&mixed, SyncNotifyMode::All, true);
        assert_eq!(
            all.map(|x| (x.title, x.body)),
            Some((
                "同步异常 · 药屋少女的呢喃 S1 E5".to_owned(),
                "BGM ✓ 药屋少女的呢喃 E5 · 回补 2 集\nTrakt ✗ S1 · 请求超时"
                    .to_owned(),
            ))
        );

        let all_ok = sample_batch(ok, SyncOutcome::NoOp);
        assert_eq!(
            format_notification(&all_ok, SyncNotifyMode::FailureOnly, true),
            None
        );
        assert!(
            format_notification(&all_ok, SyncNotifyMode::All, true).is_some()
        );

        let noop_only = sample_batch(SyncOutcome::NoOp, SyncOutcome::NoOp);
        assert_eq!(
            format_notification(&noop_only, SyncNotifyMode::All, true),
            None
        );
        assert!(noop_only.is_empty());
    }

    #[test]
    fn notification_4_line_budget_keeps_current_bgm_and_trakt_over_large_backfill()
     {
        let mut results = Vec::new();
        for i in 1..=7 {
            let eps: Vec<i64> = (1..=25).collect();
            results.push(SyncPlatformResult {
                platform: SyncPlatform::Bangumi,
                outcome: mk_succeeded(
                    &format!("凡人修仙传 第{i}部"),
                    &[],
                    &eps,
                    false,
                    Some(&format!("https://bgm.tv/subject/{i}")),
                ),
            });
        }
        results.push(SyncPlatformResult {
            platform: SyncPlatform::Bangumi,
            outcome: mk_succeeded(
                "凡人修仙传 第五季",
                &[204, 205],
                &[],
                false,
                Some("https://bgm.tv/subject/999"),
            ),
        });
        results.push(SyncPlatformResult {
            platform: SyncPlatform::Trakt,
            outcome: mk_succeeded(
                "凡人修仙传 S1",
                &[204, 205],
                &(1..=175).collect::<Vec<_>>(),
                false,
                Some("https://trakt.tv/shows/fanren"),
            ),
        });
        let batch = SyncBatchSummary {
            timestamp_ms: 0,
            items: vec![SyncRecord {
                id: 1,
                bangumi_diagnostic: None,
                playback: None,
                timestamp_ms: 0,
                title: "凡人修仙传 S1".to_owned(),
                series_title: "凡人修仙传".to_owned(),
                season_label: Some("S1".to_owned()),
                watched_summary: "E204–E205".to_owned(),
                backfill_count: 175,
                is_movie: false,
                results,
            }],
        };

        let zh = format_notification(&batch, SyncNotifyMode::All, true);
        assert_eq!(
            zh.as_ref().map(|n| n.body.as_str()),
            Some(concat!(
                "BGM ✓ 凡人修仙传 第五季 E204–E205\n",
                "BGM ✓ 凡人修仙传 第1部 · 回补 25 集\n",
                "BGM ✓ 另有 6 个条目 · 回补 150 集\n",
                "Trakt ✓ S1 E204–E205 · 回补 175 集"
            ))
        );

        let en = format_notification(&batch, SyncNotifyMode::All, false);
        assert_eq!(
            en.as_ref().map(|n| n.body.as_str()),
            Some(concat!(
                "BGM ✓ 凡人修仙传 第五季 E204–E205\n",
                "BGM ✓ 凡人修仙传 第1部 · Backfill 25 eps\n",
                "BGM ✓ 6 more subjects · Backfill 150 eps\n",
                "Trakt ✓ S1 E204–E205 · Backfill 175 eps"
            ))
        );
    }

    #[test]
    fn notification_4_line_budget_handles_bgm_only_errors_and_multi_trakt() {
        let results = vec![
            SyncPlatformResult {
                platform: SyncPlatform::Bangumi,
                outcome: mk_succeeded("剧A S1", &[], &[1, 2], false, None),
            },
            SyncPlatformResult {
                platform: SyncPlatform::Bangumi,
                outcome: SyncOutcome::Failed {
                    target_title: "剧A S2".to_owned(),
                    reason: "网络异常".to_owned(),
                    url: None,
                    open_mapping: false,
                    mapping_hint: None,
                    search_url: None,
                },
            },
            SyncPlatformResult {
                platform: SyncPlatform::Bangumi,
                outcome: mk_succeeded("剧A S3", &[3], &[], false, None),
            },
            SyncPlatformResult {
                platform: SyncPlatform::Bangumi,
                outcome: SyncOutcome::Failed {
                    target_title: "剧A S4".to_owned(),
                    reason: "请求超时".to_owned(),
                    url: None,
                    open_mapping: false,
                    mapping_hint: None,
                    search_url: None,
                },
            },
            SyncPlatformResult {
                platform: SyncPlatform::Bangumi,
                outcome: SyncOutcome::Failed {
                    target_title: "剧A S5".to_owned(),
                    reason: "请求超时".to_owned(),
                    url: None,
                    open_mapping: false,
                    mapping_hint: None,
                    search_url: None,
                },
            },
            SyncPlatformResult {
                platform: SyncPlatform::Bangumi,
                outcome: SyncOutcome::Failed {
                    target_title: "剧A S6".to_owned(),
                    reason: "认证失败".to_owned(),
                    url: None,
                    open_mapping: false,
                    mapping_hint: None,
                    search_url: None,
                },
            },
        ];
        let bgm_err_batch = SyncBatchSummary {
            timestamp_ms: 0,
            items: vec![SyncRecord {
                id: 1,
                bangumi_diagnostic: None,
                playback: None,
                timestamp_ms: 0,
                title: "剧A".to_owned(),
                series_title: "剧A".to_owned(),
                season_label: None,
                watched_summary: "E3".to_owned(),
                backfill_count: 2,
                is_movie: false,
                results,
            }],
        };
        let n = format_notification(&bgm_err_batch, SyncNotifyMode::All, true);
        let lines: Vec<&str> = n
            .as_ref()
            .map(|f| f.body.lines().collect())
            .unwrap_or_default();
        assert_eq!(lines.len(), 4);
        assert_eq!(
            lines.get(3).copied(),
            Some("BGM ⚠ 另有 3 个条目（含异常）")
        );

        let multi_items: Vec<SyncRecord> = (1..=5)
            .map(|i| {
                let mut res = vec![SyncPlatformResult {
                    platform: SyncPlatform::Trakt,
                    outcome: mk_succeeded(
                        &format!("剧{i} S1"),
                        &[i],
                        &[],
                        false,
                        None,
                    ),
                }];
                if i <= 2 {
                    res.push(SyncPlatformResult {
                        platform: SyncPlatform::Bangumi,
                        outcome: mk_succeeded(
                            &format!("剧{i}"),
                            &[i],
                            &[],
                            false,
                            None,
                        ),
                    });
                }
                SyncRecord {
                    id: u64::try_from(i).unwrap_or(0),
                    bangumi_diagnostic: None,
                    playback: None,
                    timestamp_ms: 0,
                    title: format!("剧{i} S1"),
                    series_title: format!("剧{i}"),
                    season_label: Some("S1".to_owned()),
                    watched_summary: format!("E{i}"),
                    backfill_count: 0,
                    is_movie: false,
                    results: res,
                }
            })
            .collect();
        let multi_batch = SyncBatchSummary {
            timestamp_ms: 0,
            items: multi_items,
        };
        let m = format_notification(&multi_batch, SyncNotifyMode::All, true);
        let m_lines: Vec<&str> = m
            .as_ref()
            .map(|f| f.body.lines().collect())
            .unwrap_or_default();
        assert_eq!(m_lines.len(), 4);
        assert_eq!(m_lines.get(3).copied(), Some("Trakt ✓ 另有 4 项"));

        // Cross-record priority: backfill-only record 1 vs current-watched record 2 (5 BGM total).
        let cross_batch = SyncBatchSummary {
            timestamp_ms: 0,
            items: vec![
                SyncRecord {
                    id: 1,
                    bangumi_diagnostic: None,
                    playback: None,
                    timestamp_ms: 0,
                    title: "旧剧 S1".to_owned(),
                    series_title: "旧剧".to_owned(),
                    season_label: Some("S1".to_owned()),
                    watched_summary: String::new(),
                    backfill_count: 40,
                    is_movie: false,
                    results: (1..=4)
                        .map(|i| SyncPlatformResult {
                            platform: SyncPlatform::Bangumi,
                            outcome: mk_succeeded(
                                &format!("旧剧 第{i}部"),
                                &[],
                                &(1..=10).collect::<Vec<_>>(),
                                false,
                                None,
                            ),
                        })
                        .collect(),
                },
                SyncRecord {
                    id: 2,
                    bangumi_diagnostic: None,
                    playback: None,
                    timestamp_ms: 0,
                    title: "新剧 S1".to_owned(),
                    series_title: "新剧".to_owned(),
                    season_label: Some("S1".to_owned()),
                    watched_summary: "E12".to_owned(),
                    backfill_count: 0,
                    is_movie: false,
                    results: vec![SyncPlatformResult {
                        platform: SyncPlatform::Bangumi,
                        outcome: mk_succeeded("新剧", &[12], &[], false, None),
                    }],
                },
            ],
        };
        let cross =
            format_notification(&cross_batch, SyncNotifyMode::All, true);
        let cross_lines: Vec<&str> = cross
            .as_ref()
            .map(|f| f.body.lines().collect())
            .unwrap_or_default();
        assert_eq!(cross_lines.len(), 4);
        assert_eq!(cross_lines.first().copied(), Some("BGM ✓ 新剧 E12"));
    }

    #[test]
    fn movie_only_failure_omits_movie_token_and_trakt_merge_uses_episodes_fallback()
     {
        let failed_movie = SyncBatchSummary {
            timestamp_ms: 1,
            items: vec![SyncRecord {
                id: 1,
                bangumi_diagnostic: None,
                playback: None,
                timestamp_ms: 1,
                title: "某电影".to_owned(),
                series_title: "某电影".to_owned(),
                season_label: None,
                watched_summary: String::new(),
                backfill_count: 0,
                is_movie: true,
                results: vec![SyncPlatformResult {
                    platform: SyncPlatform::Bangumi,
                    outcome: SyncOutcome::Failed {
                        target_title: "某电影".to_owned(),
                        reason: "请求超时".to_owned(),
                        url: None,
                        open_mapping: false,
                        mapping_hint: None,
                        search_url: None,
                    },
                }],
            }],
        };
        let n = format_notification(
            &failed_movie,
            SyncNotifyMode::FailureOnly,
            true,
        )
        .unwrap();
        assert_eq!(n.title, "同步异常 · 某电影");

        let trakt_fallback = SyncBatchSummary {
            timestamp_ms: 2,
            items: vec![SyncRecord {
                id: 2,
                bangumi_diagnostic: None,
                playback: None,
                timestamp_ms: 2,
                title: "剧集 S1".to_owned(),
                series_title: "剧集".to_owned(),
                season_label: Some("S1".to_owned()),
                watched_summary: "E3".to_owned(),
                backfill_count: 0,
                is_movie: false,
                results: vec![SyncPlatformResult {
                    platform: SyncPlatform::Trakt,
                    outcome: SyncOutcome::Succeeded {
                        target_title: "剧集 S1".to_owned(),
                        current_summary: String::new(),
                        backfill_summary: String::new(),
                        backfill_count: 0,
                        backfill_single_segment: false,
                        episodes_summary: "E3".to_owned(),
                        url: None,
                    },
                }],
            }],
        };
        let n2 =
            format_notification(&trakt_fallback, SyncNotifyMode::All, true)
                .unwrap();
        assert_eq!(n2.body, "Trakt ✓ S1 E3");
    }

    #[test]
    fn bangumi_search_url_encodes_safely_and_rejects_traversal() {
        assert_eq!(bangumi_search_url(""), None);
        assert_eq!(bangumi_search_url("   "), None);
        assert_eq!(bangumi_search_url("."), None);
        assert_eq!(bangumi_search_url(".."), None);
        assert_eq!(
            bangumi_search_url("铁旅！邂逅铁道少女").as_deref(),
            Some(
                "https://bgm.tv/subject_search/%E9%93%81%E6%97%85%EF%BC%81%E9%82%82%E9%80%85%E9%93%81%E9%81%93%E5%B0%91%E5%A5%B3?cat=2"
            )
        );
        assert_eq!(
            bangumi_search_url("Fate/Zero #1?a=1%20+b").as_deref(),
            Some(
                "https://bgm.tv/subject_search/Fate%2FZero%20%231%3Fa=1%2520+b?cat=2"
            )
        );
        assert_eq!(
            bangumi_search_url(".hidden").as_deref(),
            Some("https://bgm.tv/subject_search/.hidden?cat=2")
        );
        // Dot segments stay rejected with surrounding whitespace, and
        // slash-bearing titles cannot traverse out of the prefix.
        assert_eq!(bangumi_search_url(" .. "), None);
        assert_eq!(
            bangumi_search_url("../x").as_deref(),
            Some("https://bgm.tv/subject_search/..%2Fx?cat=2")
        );
        // Tab/LF/CR are normalized to spaces instead of being stripped
        // by the URL parser: `.\t.` must not collapse into the `..`
        // dot segment (which escapes `/subject_search/`), and `a\tb`
        // must not silently search for `ab`.
        assert_eq!(
            bangumi_search_url(".\t.").as_deref(),
            Some("https://bgm.tv/subject_search/.%20.?cat=2")
        );
        assert_eq!(
            bangumi_search_url("a\tb").as_deref(),
            Some("https://bgm.tv/subject_search/a%20b?cat=2")
        );
        assert_eq!(
            bangumi_search_url("a\nb\rc").as_deref(),
            Some("https://bgm.tv/subject_search/a%20b%20c?cat=2")
        );
        assert_eq!(bangumi_search_url("\t..\n"), None);
    }

    #[test]
    fn classify_404_is_the_unmatched_constant_and_demotes_cleanly() {
        let err404 = etlp_sync::SyncError::Api {
            status: 404,
            body: String::new(),
        };
        // Routing code compares against REASON_UNMATCHED; the
        // classifier returns that constant (not a copy of its text),
        // so the two cannot drift apart.
        assert_eq!(classify_sync_error(&err404), REASON_UNMATCHED);
        assert_eq!(
            reason_without_unmatched(classify_sync_error(&err404)),
            REASON_REQUEST_FAILED
        );
        // Non-unmatched reasons pass through the demotion unchanged.
        assert_eq!(reason_without_unmatched("请求超时"), "请求超时");
        assert_eq!(
            reason_without_unmatched(REASON_TRAKT_UNMATCHED),
            REASON_TRAKT_UNMATCHED
        );
        let err400 = etlp_sync::SyncError::Api {
            status: 400,
            body: String::new(),
        };
        assert_eq!(classify_sync_error(&err400), REASON_REQUEST_FAILED);
    }

    #[test]
    fn failed_search_url_serde_is_backward_compatible() {
        let legacy_json = r#"{"kind":"failed","target_title":"Show","reason":"未匹配到条目（可加 ID 映射）","url":null,"open_mapping":true}"#;
        let parsed: SyncOutcome = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(
            parsed,
            SyncOutcome::Failed {
                target_title: "Show".to_owned(),
                reason: REASON_UNMATCHED.to_owned(),
                url: None,
                open_mapping: true,
                mapping_hint: None,
                search_url: None,
            }
        );
        let serialized = serde_json::to_string(&parsed).unwrap();
        assert!(!serialized.contains("search_url"));

        let with_search = SyncOutcome::Failed {
            target_title: "Show".to_owned(),
            reason: REASON_UNMATCHED.to_owned(),
            url: None,
            open_mapping: true,
            mapping_hint: None,
            search_url: Some(
                "https://bgm.tv/subject_search/Show?cat=2".to_owned(),
            ),
        };
        let serialized_with = serde_json::to_string(&with_search).unwrap();
        assert!(serialized_with.contains("search_url"));
        assert_eq!(
            serde_json::from_str::<SyncOutcome>(&serialized_with).unwrap(),
            with_search
        );
    }

    #[test]
    fn media_base_title_strips_pipe_when_series_name_missing() {
        assert_eq!(media_base_title("  MyShow  ", "ignored|noise"), "MyShow");
        assert_eq!(
            media_base_title("   ", " Show Name | Show.S01E01.mkv "),
            "Show Name"
        );
        assert_eq!(
            media_base_title("", "|Show.S01E01.mkv"),
            "|Show.S01E01.mkv"
        );
    }

    #[test]
    fn trakt_clean_target_title_keeps_season_in_multi_show_toast() {
        let rec = SyncRecord {
            id: 1,
            bangumi_diagnostic: None,
            playback: None,
            timestamp_ms: 1,
            title: "Show S1".to_owned(),
            series_title: "Show".to_owned(),
            season_label: Some("S1".to_owned()),
            watched_summary: "E1".to_owned(),
            backfill_count: 0,
            is_movie: false,
            results: Vec::new(),
        };
        let ok = mk_succeeded("Show", &[1], &[], false, None);
        assert_eq!(
            format_trakt_toast_line(&rec, &ok, false, true).as_deref(),
            Some("Trakt ✓ Show S1 E1")
        );
        let failed = SyncOutcome::Failed {
            target_title: "Show".to_owned(),
            reason: "请求超时".to_owned(),
            url: None,
            open_mapping: false,
            mapping_hint: None,
            search_url: None,
        };
        assert_eq!(
            format_trakt_toast_line(&rec, &failed, false, true).as_deref(),
            Some("Trakt ✗ Show S1 · 请求超时")
        );
    }

    #[test]
    fn toast_failure_uses_middle_dot_and_preserves_multi_show_seasons() {
        let single_locked = SyncBatchSummary {
            timestamp_ms: 1,
            items: vec![SyncRecord {
                id: 1,
                bangumi_diagnostic: None,
                playback: None,
                timestamp_ms: 1,
                title: "铁旅！邂逅铁道少女 S1".to_owned(),
                series_title: "铁旅！邂逅铁道少女".to_owned(),
                season_label: Some("S1".to_owned()),
                watched_summary: String::new(),
                backfill_count: 0,
                is_movie: false,
                results: vec![SyncPlatformResult {
                    platform: SyncPlatform::Bangumi,
                    outcome: SyncOutcome::Failed {
                        target_title: "铁旅！meet with 铁道少女".to_owned(),
                        reason: "请求超时".to_owned(),
                        url: Some("https://bgm.tv/subject/590553".to_owned()),
                        open_mapping: false,
                        mapping_hint: None,
                        search_url: None,
                    },
                }],
            }],
        };
        let n1 = format_notification(
            &single_locked,
            SyncNotifyMode::FailureOnly,
            true,
        )
        .unwrap();
        assert_eq!(n1.body, "BGM ✗ 铁旅！meet with 铁道少女 · 请求超时");

        let multi_show = SyncBatchSummary {
            timestamp_ms: 2,
            items: vec![
                SyncRecord {
                    id: 1,
                    bangumi_diagnostic: None,
                    playback: None,
                    timestamp_ms: 2,
                    title: "ShowA S1".to_owned(),
                    series_title: "ShowA".to_owned(),
                    season_label: Some("S1".to_owned()),
                    watched_summary: String::new(),
                    backfill_count: 0,
                    is_movie: false,
                    results: vec![SyncPlatformResult {
                        platform: SyncPlatform::Bangumi,
                        outcome: SyncOutcome::Failed {
                            target_title: "ShowA".to_owned(),
                            reason: "请求超时".to_owned(),
                            url: None,
                            open_mapping: false,
                            mapping_hint: None,
                            search_url: None,
                        },
                    }],
                },
                SyncRecord {
                    id: 2,
                    bangumi_diagnostic: None,
                    playback: None,
                    timestamp_ms: 2,
                    title: "ShowA S2".to_owned(),
                    series_title: "ShowA".to_owned(),
                    season_label: Some("S2".to_owned()),
                    watched_summary: String::new(),
                    backfill_count: 0,
                    is_movie: false,
                    results: vec![SyncPlatformResult {
                        platform: SyncPlatform::Bangumi,
                        outcome: SyncOutcome::Failed {
                            target_title: "ShowA".to_owned(),
                            reason: "请求超时".to_owned(),
                            url: None,
                            open_mapping: false,
                            mapping_hint: None,
                            search_url: None,
                        },
                    }],
                },
                SyncRecord {
                    id: 3,
                    bangumi_diagnostic: None,
                    playback: None,
                    timestamp_ms: 2,
                    title: "ShowB S1".to_owned(),
                    series_title: "ShowB".to_owned(),
                    season_label: Some("S1".to_owned()),
                    watched_summary: "E1".to_owned(),
                    backfill_count: 0,
                    is_movie: false,
                    results: vec![SyncPlatformResult {
                        platform: SyncPlatform::Trakt,
                        outcome: SyncOutcome::Partial {
                            target_title: "ShowB S1".to_owned(),
                            current_summary: "E1".to_owned(),
                            backfill_summary: String::new(),
                            backfill_count: 0,
                            backfill_single_segment: false,
                            episodes_summary: "E1".to_owned(),
                            url: None,
                            reason: "请求超时".to_owned(),
                        },
                    }],
                },
            ],
        };
        let n2 =
            format_notification(&multi_show, SyncNotifyMode::FailureOnly, true)
                .unwrap();
        assert!(n2.body.contains("BGM ✗ ShowA S1 · 请求超时"));
        assert!(n2.body.contains("BGM ✗ ShowA S2 · 请求超时"));
        assert!(n2.body.contains("Trakt ⚠ ShowB S1 E1 · 请求超时"));
        assert!(!n2.body.contains('：'));

        // Same-show multi-season batch (single_show=true) preserves distinct seasons.
        let single_show_multi_season = SyncBatchSummary {
            timestamp_ms: 3,
            items: vec![
                SyncRecord {
                    id: 1,
                    bangumi_diagnostic: None,
                    playback: None,
                    timestamp_ms: 3,
                    title: "ShowA S1".to_owned(),
                    series_title: "ShowA".to_owned(),
                    season_label: Some("S1".to_owned()),
                    watched_summary: String::new(),
                    backfill_count: 0,
                    is_movie: false,
                    results: vec![SyncPlatformResult {
                        platform: SyncPlatform::Bangumi,
                        outcome: SyncOutcome::Failed {
                            target_title: "ShowA".to_owned(),
                            reason: "请求超时".to_owned(),
                            url: None,
                            open_mapping: false,
                            mapping_hint: None,
                            search_url: None,
                        },
                    }],
                },
                SyncRecord {
                    id: 2,
                    bangumi_diagnostic: None,
                    playback: None,
                    timestamp_ms: 3,
                    title: "ShowA S2".to_owned(),
                    series_title: "ShowA".to_owned(),
                    season_label: Some("S2".to_owned()),
                    watched_summary: String::new(),
                    backfill_count: 0,
                    is_movie: false,
                    results: vec![SyncPlatformResult {
                        platform: SyncPlatform::Bangumi,
                        outcome: SyncOutcome::Failed {
                            target_title: "ShowA".to_owned(),
                            reason: "请求超时".to_owned(),
                            url: None,
                            open_mapping: false,
                            mapping_hint: None,
                            search_url: None,
                        },
                    }],
                },
            ],
        };
        let n3 = format_notification(
            &single_show_multi_season,
            SyncNotifyMode::FailureOnly,
            true,
        )
        .unwrap();
        assert_eq!(n3.body, "BGM ✗ S1 · 请求超时\nBGM ✗ S2 · 请求超时");

        // Same-show multi-season sharing a locked root Bangumi title still
        // distinguishes seasons in both single-show and multi-show batches.
        let mut shared_root_single = single_show_multi_season.clone();
        for item in &mut shared_root_single.items {
            if let Some(res) = item.results.first_mut()
                && let SyncOutcome::Failed { target_title, .. } =
                    &mut res.outcome
            {
                *target_title = "ShowA JP".to_owned();
            }
        }
        let n4 = format_notification(
            &shared_root_single,
            SyncNotifyMode::FailureOnly,
            true,
        )
        .unwrap();
        assert_eq!(
            n4.body,
            "BGM ✗ ShowA JP S1 · 请求超时\nBGM ✗ ShowA JP S2 · 请求超时"
        );

        let mut shared_root_multi = multi_show;
        for item in shared_root_multi.items.iter_mut().take(2) {
            if let Some(res) = item.results.first_mut()
                && let SyncOutcome::Failed { target_title, .. } =
                    &mut res.outcome
            {
                *target_title = "ShowA JP".to_owned();
            }
        }
        let n5 = format_notification(
            &shared_root_multi,
            SyncNotifyMode::FailureOnly,
            true,
        )
        .unwrap();
        assert!(n5.body.contains("BGM ✗ ShowA JP S1 · 请求超时"));
        assert!(n5.body.contains("BGM ✗ ShowA JP S2 · 请求超时"));
    }
    // Regression test retained from the former local empty-title guard:
    // upstream's generic-label branch must not render a dangling separator
    // for an empty target_title in a multi-show batch.
    #[test]
    fn notification_bgm_failed_empty_target_title_has_no_dangling_colon() {
        let mk_rec = |id: u64, title: &str, outcome: SyncOutcome| SyncRecord {
            id,
            bangumi_diagnostic: None,
            playback: None,
            timestamp_ms: 1,
            title: title.to_owned(),
            series_title: title.to_owned(),
            season_label: Some("S1".to_owned()),
            watched_summary: "E1".to_owned(),
            backfill_count: 0,
            is_movie: false,
            results: vec![SyncPlatformResult {
                platform: SyncPlatform::Bangumi,
                outcome,
            }],
        };
        let batch = SyncBatchSummary {
            timestamp_ms: 1,
            items: vec![
                mk_rec(
                    1,
                    "甲剧",
                    SyncOutcome::Failed {
                        target_title: String::new(),
                        reason: "请求超时".to_owned(),
                        url: None,
                        open_mapping: false,
                        mapping_hint: None,
                        search_url: None,
                    },
                ),
                mk_rec(
                    2,
                    "乙剧",
                    SyncOutcome::Failed {
                        target_title: "乙剧".to_owned(),
                        reason: "未匹配到条目".to_owned(),
                        url: None,
                        open_mapping: false,
                        mapping_hint: None,
                        search_url: None,
                    },
                ),
            ],
        };
        let n = format_notification(&batch, SyncNotifyMode::FailureOnly, true)
            .expect("notification");
        assert!(!n.body.contains("✗ ："), "body: {}", n.body);
        assert!(n.body.contains("请求超时"), "body: {}", n.body);
    }

    fn history_batch(ids: &[u64]) -> SyncBatchSummary {
        SyncBatchSummary {
            timestamp_ms: ids.first().copied().unwrap_or(0),
            items: ids
                .iter()
                .map(|&id| SyncRecord {
                    id,
                    bangumi_diagnostic: None,
                    playback: None,
                    timestamp_ms: id,
                    title: format!("Show {id}"),
                    series_title: format!("Show {id}"),
                    season_label: Some("S1".to_owned()),
                    watched_summary: "E1".to_owned(),
                    backfill_count: 0,
                    is_movie: false,
                    results: vec![SyncPlatformResult {
                        platform: SyncPlatform::Bangumi,
                        outcome: SyncOutcome::Succeeded {
                            target_title: format!("Show {id}"),
                            current_summary: "E1".to_owned(),
                            backfill_summary: String::new(),
                            backfill_count: 0,
                            backfill_single_segment: false,
                            episodes_summary: "E1".to_owned(),
                            url: None,
                        },
                    }],
                })
                .collect(),
        }
    }

    fn history_temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "etlp-sync-history-test-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn loaded_ids(store: &mut SyncHistoryStore, max: usize) -> Vec<u64> {
        store.load_recent(max).iter().map(|r| r.id).collect()
    }

    #[test]
    fn sync_history_append_reload_roundtrip_newest_first() {
        let dir = history_temp_dir("roundtrip");
        let mut store = SyncHistoryStore::new(dir.clone());
        // Missing files at startup load as empty, never an error.
        assert!(loaded_ids(&mut store, 20).is_empty());
        store.append_batch(&history_batch(&[1, 2])).unwrap();
        store.append_batch(&history_batch(&[3])).unwrap();
        store.append_batch(&history_batch(&[4, 5])).unwrap();
        // Fresh store (process restart): newest batch first, intra-batch
        // order preserved, display cap truncates the tail.
        let mut reopened = SyncHistoryStore::new(dir.clone());
        assert_eq!(loaded_ids(&mut reopened, 20), vec![4, 5, 3, 1, 2]);
        assert_eq!(loaded_ids(&mut reopened, 3), vec![4, 5, 3]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_history_rotation_bounds_total_size() {
        let dir = history_temp_dir("rotation");
        let line_len =
            serde_json::to_vec(&history_batch(&[1])).unwrap().len() as u64 + 1;
        // Two lines per file.
        let mut store = SyncHistoryStore::with_cap(dir.clone(), line_len * 2);
        for id in 1..=7 {
            store.append_batch(&history_batch(&[id])).unwrap();
        }
        let current = std::fs::metadata(dir.join(SYNC_HISTORY_FILE))
            .unwrap()
            .len();
        let rotated = std::fs::metadata(dir.join(SYNC_HISTORY_ROTATED_FILE))
            .unwrap()
            .len();
        assert!(current <= line_len * 2, "current {current}");
        assert!(rotated <= line_len * 2, "rotated {rotated}");
        assert!(current + rotated <= line_len * 4);
        // Newest survives, oldest rotated away.
        let ids = loaded_ids(&mut store, 100);
        assert_eq!(ids.first(), Some(&7));
        assert!(!ids.contains(&1), "ids {ids:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_history_load_skips_corrupt_and_partial_lines() {
        let dir = history_temp_dir("corrupt");
        let mut store = SyncHistoryStore::new(dir.clone());
        store.append_batch(&history_batch(&[1])).unwrap();
        // Corrupt line, then a valid line, then a crash-truncated tail.
        let path = dir.join(SYNC_HISTORY_FILE);
        let mut raw = std::fs::read(&path).unwrap();
        raw.extend_from_slice(b"not json\n");
        raw.extend_from_slice(
            &serde_json::to_vec(&history_batch(&[2])).unwrap(),
        );
        raw.push(b'\n');
        raw.extend_from_slice(b"{\"timestamp_ms\":3,\"items\":[{\"id\":3");
        std::fs::write(&path, raw).unwrap();
        let mut reopened = SyncHistoryStore::new(dir.clone());
        assert_eq!(loaded_ids(&mut reopened, 20), vec![2, 1]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_history_clear_deletes_both_files_and_resets() {
        let dir = history_temp_dir("clear");
        let line_len =
            serde_json::to_vec(&history_batch(&[1])).unwrap().len() as u64 + 1;
        let mut store = SyncHistoryStore::with_cap(dir.clone(), line_len * 2);
        for id in 1..=4 {
            store.append_batch(&history_batch(&[id])).unwrap();
        }
        assert!(dir.join(SYNC_HISTORY_ROTATED_FILE).exists());
        store.clear().unwrap();
        assert!(!dir.join(SYNC_HISTORY_FILE).exists());
        assert!(!dir.join(SYNC_HISTORY_ROTATED_FILE).exists());
        assert!(loaded_ids(&mut store, 20).is_empty());
        // Counter reset: appending after clear starts a fresh file.
        store.append_batch(&history_batch(&[9])).unwrap();
        assert_eq!(loaded_ids(&mut store, 20), vec![9]);
        // Clearing again with only one file present also succeeds.
        store.clear().unwrap();
        store.clear().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_history_load_seeds_record_id_above_persisted_max() {
        // Local deviation: after a restart, new records must not reuse
        // ids still present in the loaded history.
        let dir = history_temp_dir("id-seed");
        let mut store = SyncHistoryStore::new(dir.clone());
        store.append_batch(&history_batch(&[41, 42])).unwrap();
        let mut reopened = SyncHistoryStore::new(dir.clone());
        assert_eq!(loaded_ids(&mut reopened, 20), vec![41, 42]);
        assert!(
            next_record_id() > 42,
            "record id must be seeded above the persisted maximum"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_history_clear_epoch_drops_in_flight_append() {
        // Local deviation: a batch captured before a clear cannot
        // resurrect cleared history in the file; a batch captured
        // after the clear appends normally.
        let dir = history_temp_dir("clear-epoch");
        let mut store = SyncHistoryStore::new(dir.clone());
        store.append_batch(&history_batch(&[1])).unwrap();
        let stale_epoch = store.epoch();
        store.clear().unwrap();
        assert!(
            !store
                .append_batch_if_epoch(&history_batch(&[2]), stale_epoch)
                .unwrap(),
            "stale-epoch append must be dropped"
        );
        assert!(!dir.join(SYNC_HISTORY_FILE).exists());
        assert!(loaded_ids(&mut store, 20).is_empty());
        let fresh_epoch = store.epoch();
        assert!(
            store
                .append_batch_if_epoch(&history_batch(&[3]), fresh_epoch)
                .unwrap()
        );
        assert_eq!(loaded_ids(&mut store, 20), vec![3]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_history_append_failure_is_reported_not_panicked() {
        let dir = history_temp_dir("failure");
        std::fs::create_dir_all(&dir).unwrap();
        let blocker = dir.join("blocker");
        std::fs::write(&blocker, b"x").unwrap();
        // Data dir under a regular file: create_dir_all must fail.
        let mut store = SyncHistoryStore::new(blocker.join("data"));
        assert!(store.append_batch(&history_batch(&[1])).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Non-regular-file closure: a FIFO history file must fail
    /// the append fast (reported, never blocking the store
    /// lock) and load as absent — while a regular rotated
    /// sibling still loads. Thread + timeout so a regression
    /// fails instead of hanging the suite.
    #[cfg(unix)]
    #[test]
    fn sync_history_fifo_fails_fast_and_loads_as_absent() {
        let dir = history_temp_dir("fifo");
        std::fs::create_dir_all(&dir).unwrap();
        let fifo = dir.join(SYNC_HISTORY_FILE);
        let status = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("run mkfifo");
        assert!(status.success(), "mkfifo {}", fifo.display());
        // Regular rotated sibling with one batch.
        let mut rotated = serde_json::to_vec(&history_batch(&[7])).unwrap();
        rotated.push(b'\n');
        std::fs::write(dir.join(SYNC_HISTORY_ROTATED_FILE), rotated).unwrap();

        let store_dir = dir.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut store = SyncHistoryStore::new(store_dir);
            let append = store.append_batch(&history_batch(&[1]));
            let ids = loaded_ids(&mut store, 20);
            let _ = tx.send((append, ids));
        });
        let (append, ids) = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("history FIFO blocked (regression?)");
        assert!(append.is_err(), "FIFO append must be reported");
        assert_eq!(ids, vec![7], "rotated history still loads");
        assert!(!fifo.is_file(), "FIFO history untouched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── seed_next_record_id ──────────────────────────────────────────────────

    #[test]
    fn seed_next_record_id_only_moves_the_counter_forward() {
        // Seed far in the future, then confirm the next allocation lands past
        // it (no collision with restored history ids).
        super::seed_next_record_id(9_000_000);
        let first = super::next_record_id();
        assert!(first >= 9_000_000);
        let second = super::next_record_id();
        assert!(second > first);

        // A lower seed must never rewind the counter.
        let before = super::next_record_id();
        super::seed_next_record_id(1);
        let after = super::next_record_id();
        assert!(after > before);
    }

    // ── BangumiSyncDiagnostic ────────────────────────────────────────────────

    fn sample_diagnostic() -> super::BangumiSyncDiagnostic {
        super::BangumiSyncDiagnostic {
            series_name: "药屋少女的呢喃".to_owned(),
            original_title: Some("薬屋のひとりごと".to_owned()),
            media_type: "episode".to_owned(),
            season_number: Some(1),
            episodes: vec![5, 6],
            tmdb_id: Some("211089".to_owned()),
            emby_series_premiere: Some("2023-10-22".to_owned()),
            emby_episode_air_date: Some("2023-11-19".to_owned()),
            tmdb_series_premiere: Some("2023-10-21".to_owned()),
            tmdb_episode_air_date: Some("2023-11-18".to_owned()),
            date_preference: "emby".to_owned(),
            genres: "动画|anime".to_owned(),
            title_search_fallback: true,
            history_follow_media_server: false,
            subject_map_hit: true,
            reason: "未匹配到条目（可加 ID 映射）".to_owned(),
            timestamp_ms: 1_700_000_000_000,
        }
    }

    fn record_with_diagnostic(
        diag: Option<super::BangumiSyncDiagnostic>,
    ) -> super::SyncRecord {
        super::SyncRecord {
            id: 7,
            bangumi_diagnostic: diag,
            playback: None,
            timestamp_ms: 1_700_000_000_000,
            title: "药屋少女的呢喃 S1".to_owned(),
            series_title: "药屋少女的呢喃".to_owned(),
            season_label: Some("S1".to_owned()),
            watched_summary: String::new(),
            backfill_count: 0,
            is_movie: false,
            results: vec![super::SyncPlatformResult {
                platform: super::SyncPlatform::Bangumi,
                outcome: super::SyncOutcome::Failed {
                    target_title: "药屋少女的呢喃".to_owned(),
                    reason: "未匹配到条目（可加 ID 映射）".to_owned(),
                    url: None,
                    open_mapping: true,
                    mapping_hint: Some(
                        "tmdb:211089|type:tv|S1 -> bgm:".to_owned(),
                    ),
                    search_url: None,
                },
            }],
        }
    }

    #[test]
    fn diagnostic_round_trips_through_json()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let record = record_with_diagnostic(Some(sample_diagnostic()));
        let json = serde_json::to_string(&record)?;
        let back: super::SyncRecord = serde_json::from_str(&json)?;
        assert_eq!(back, record);
        assert_eq!(back.bangumi_diagnostic, Some(sample_diagnostic()));
        // Optional fields are omitted from the wire format when absent.
        let lean = super::BangumiSyncDiagnostic {
            series_name: "OnlyName".to_owned(),
            media_type: "movie".to_owned(),
            timestamp_ms: 1,
            ..Default::default()
        };
        let lean_json = serde_json::to_string(&lean)?;
        assert!(!lean_json.contains("original_title"));
        assert!(!lean_json.contains("tmdb_id"));
        assert!(!lean_json.contains("emby_episode_air_date"));
        Ok(())
    }

    #[test]
    fn diagnostic_is_omitted_when_none()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let record = record_with_diagnostic(None);
        let json = serde_json::to_string(&record)?;
        assert!(!json.contains("bangumi_diagnostic"));
        Ok(())
    }

    #[test]
    fn legacy_record_json_without_diagnostic_still_deserializes()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        // Exactly what an older build wrote: no `bangumi_diagnostic` key.
        let legacy = serde_json::json!({
            "id": 3,
            "timestamp_ms": 1_700_000_000_000u64,
            "title": "进击的巨人 S1",
            "series_title": "进击的巨人",
            "season_label": "S1",
            "watched_summary": "E25",
            "backfill_count": 4,
            "is_movie": false,
            "results": [{
                "platform": "bangumi",
                "outcome": {
                    "kind": "succeeded",
                    "target_title": "进击的巨人",
                    "episodes_summary": "E25"
                }
            }]
        });
        let record: super::SyncRecord = serde_json::from_value(legacy)?;
        assert_eq!(record.id, 3);
        assert_eq!(record.bangumi_diagnostic, None);
        assert_eq!(record.results.len(), 1);

        // Unknown future fields are ignored rather than fatal.
        let with_extra = serde_json::json!({
            "id": 4,
            "timestamp_ms": 1,
            "title": "t",
            "results": [],
            "some_future_field": { "nested": true }
        });
        let record: super::SyncRecord = serde_json::from_value(with_extra)?;
        assert_eq!(record.bangumi_diagnostic, None);
        Ok(())
    }

    #[test]
    fn diagnostic_defaults_fill_missing_fields()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        // A partially populated diagnostic (older/newer schema) still parses.
        let partial = serde_json::json!({
            "series_name": "Show",
            "media_type": "episode",
            "reason": "未匹配到条目（可加 ID 映射）"
        });
        let diag: super::BangumiSyncDiagnostic =
            serde_json::from_value(partial)?;
        assert_eq!(diag.series_name, "Show");
        assert_eq!(diag.media_type, "episode");
        assert!(diag.episodes.is_empty());
        assert!(!diag.subject_map_hit);
        assert!(!diag.title_search_fallback);
        assert_eq!(diag.timestamp_ms, 0);
        Ok(())
    }

    #[test]
    fn known_chinese_reasons_translate_only_when_english_requested() {
        for (zh, en) in super::REASON_TRANSLATIONS {
            let english = super::display_reason(zh, false);
            assert_eq!(english, *en);
            assert!(!english.contains(*zh));
            assert_eq!(super::display_reason(zh, true), *zh);
        }
        assert_eq!(
            super::display_reason("请求超时 / 认证已过期", false),
            "Request timed out / Authentication expired"
        );
        assert_eq!(
            super::display_reason("unknown reason", false),
            "unknown reason"
        );
        assert_eq!(
            super::display_reason("请求超时 / 认证已过期", true),
            "请求超时 / 认证已过期"
        );
    }

    #[test]
    fn english_notification_translates_failed_reasons_without_changing_record()
    {
        let record = super::SyncRecord {
            id: 1,
            bangumi_diagnostic: None,
            playback: None,
            timestamp_ms: 0,
            title: "Show S1".to_owned(),
            series_title: "Show".to_owned(),
            season_label: Some("S1".to_owned()),
            watched_summary: "E1".to_owned(),
            backfill_count: 0,
            is_movie: false,
            results: vec![
                super::SyncPlatformResult {
                    platform: super::SyncPlatform::Bangumi,
                    outcome: super::SyncOutcome::Failed {
                        target_title: "Show".to_owned(),
                        reason: "未匹配到条目（可加 ID 映射）".to_owned(),
                        url: None,
                        open_mapping: true,
                        mapping_hint: None,
                        search_url: None,
                    },
                },
                super::SyncPlatformResult {
                    platform: super::SyncPlatform::Trakt,
                    outcome: super::SyncOutcome::Failed {
                        target_title: "Show".to_owned(),
                        reason: "请求超时 / 认证已过期".to_owned(),
                        url: None,
                        open_mapping: false,
                        mapping_hint: None,
                        search_url: None,
                    },
                },
            ],
        };
        let batch = super::SyncBatchSummary {
            timestamp_ms: 0,
            items: vec![record],
        };

        let en =
            format_notification(&batch, SyncNotifyMode::FailureOnly, false)
                .unwrap();
        assert!(
            en.body.contains("No matching item (add an ID mapping)"),
            "body was: {}",
            en.body
        );
        assert_eq!(
            en.rows.first().map(|r| r.value.as_str()),
            Some("No matching item"),
            "clean English Toast row should drop the mapping hint suffix"
        );
        assert!(
            en.body
                .contains("Request timed out / Authentication expired"),
            "body was: {}",
            en.body
        );
        for zh in ["未匹配到条目", "请求超时", "认证已过期"] {
            assert!(!en.body.contains(zh), "body was: {}", en.body);
        }

        // The stored record keeps its original Chinese reason, and the Chinese
        // notification wording is unchanged.
        let stored_reason = batch
            .items
            .first()
            .and_then(|r| r.results.first())
            .and_then(|r| match &r.outcome {
                super::SyncOutcome::Failed { reason, .. } => {
                    Some(reason.as_str())
                }
                _ => None,
            });
        assert_eq!(stored_reason, Some("未匹配到条目（可加 ID 映射）"));
        let zh = format_notification(&batch, SyncNotifyMode::FailureOnly, true)
            .unwrap();
        assert!(zh.body.contains("未匹配到条目（可加 ID 映射）"));
        assert!(zh.body.contains("请求超时 / 认证已过期"));
    }

    #[test]
    fn playback_web_url_and_host_label_strip_secrets_and_validate_scheme() {
        assert_eq!(
            super::sanitize_host_label("user:secret@emby.home:8096/extra?k=1"),
            Some("emby.home:8096".to_owned())
        );
        assert_eq!(
            super::sanitize_host_label("emby.home:8096/emby?user=a@evil.com"),
            Some("emby.home:8096".to_owned())
        );
        assert_eq!(
            super::sanitize_host_label("emby.home:8096/path@attacker.com"),
            Some("emby.home:8096".to_owned())
        );
        assert_eq!(super::sanitize_host_label(r"emby.home\evil.com"), None);
        assert_eq!(
            super::build_playback_web_url(
                "emby",
                "https",
                "user:pass@emby.home:8096",
                "48219"
            ),
            Some(
                "https://emby.home:8096/web/index.html#!/item?id=48219"
                    .to_owned()
            )
        );
        assert_eq!(
            super::build_playback_web_url(
                "jellyfin",
                "https",
                "media.example.com/jellyfin",
                "abc"
            ),
            Some(
                "https://media.example.com/jellyfin/web/index.html#!/details?id=abc"
                    .to_owned()
            )
        );
        assert_eq!(
            super::build_playback_web_url(
                "emby",
                "https",
                "user:pass@media.example.com:8096/emby/",
                "48219"
            ),
            Some(
                "https://media.example.com:8096/emby/web/index.html#!/item?id=48219"
                    .to_owned()
            )
        );
        assert_eq!(
            super::build_playback_web_url(
                "jellyfin",
                "https",
                "media.example.com//jellyfin/",
                "abc"
            ),
            Some(
                "https://media.example.com/jellyfin/web/index.html#!/details?id=abc"
                    .to_owned()
            )
        );
        assert_eq!(
            super::build_playback_web_url(
                "jellyfin",
                "https",
                "media.example.com/jellyfin%20base",
                "abc"
            ),
            Some(
                "https://media.example.com/jellyfin%20base/web/index.html#!/details?id=abc"
                    .to_owned()
            )
        );
        for bad in [
            "media.example.com/jellyfin/../escape",
            "media.example.com/jellyfin/%2e%2e/escape",
            "media.example.com/jellyfin/.%2e/x",
            "media.example.com/jellyfin/%2e./x",
            "media.example.com/jellyfin/%2E%2E/x",
            r"media.example.com\jellyfin",
            "media.example.com/jelly fin",
            "media.example.com/jellyfin?x=1",
            "media.example.com/jellyfin#frag",
        ] {
            assert_eq!(
                super::build_playback_web_url("jellyfin", "https", bad, "1"),
                None,
                "unsafe base path should be rejected: {bad}"
            );
        }
        assert_eq!(
            super::build_playback_web_url(
                "jellyfin",
                "http",
                "jf.local:8096",
                "abc/123"
            ),
            Some(
                "http://jf.local:8096/web/index.html#!/details?id=abc%2F123"
                    .to_owned()
            )
        );
        assert_eq!(
            super::build_playback_web_url(
                "plex",
                "https",
                "plex.home:32400",
                "99"
            ),
            None
        );
        assert_eq!(
            super::build_playback_web_url(
                "emby",
                "file",
                "localhost",
                "C:\\secret.mkv"
            ),
            None
        );
    }

    #[test]
    fn local_only_record_is_actionable_but_never_emits_sync_toast() {
        let rec = SyncRecord {
            id: 901,
            timestamp_ms: 1_700_000_000_000,
            title: "葬送的芙莉莲 S1".to_owned(),
            series_title: "葬送的芙莉莲".to_owned(),
            season_label: Some("S1".to_owned()),
            watched_summary: "E10".to_owned(),
            backfill_count: 0,
            is_movie: false,
            results: vec![],
            bangumi_diagnostic: None,
            playback: Some(super::PlaybackMeta {
                server: "emby".to_owned(),
                item_id: Some("48219".to_owned()),
                series_id: Some("100".to_owned()),
                season_number: Some(1),
                index: Some(10),
                item_type: Some("Episode".to_owned()),
                host_label: Some("emby.home:8096".to_owned()),
                web_url: Some(
                    "http://emby.home:8096/web/index.html#!/item?id=48219"
                        .to_owned(),
                ),
                account_key: None,
            }),
        };
        assert!(rec.is_actionable());
        assert!(!rec.has_progress_or_failure());

        let batch = SyncBatchSummary {
            timestamp_ms: 1_700_000_000_000,
            items: vec![rec],
        };
        let retained = batch.retain_actionable();
        assert_eq!(retained.items.len(), 1);
        assert!(
            format_notification(&retained, SyncNotifyMode::All, true).is_none()
        );
    }

    #[test]
    fn toast_dedup_tag_includes_host_dimension()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        // Same server kind, same series/item ids, same title: only the
        // host (or scheme / reverse-proxy base path) differs. Item ids
        // are per-server, so these must not share a WinRT tag and
        // overwrite each other's notifications.
        let tag_for = |host_label: Option<&str>,
                       web_url: Option<&str>,
                       series_id: Option<&str>|
         -> std::result::Result<
            String,
            Box<dyn std::error::Error>,
        > {
            let batch = SyncBatchSummary {
                timestamp_ms: 1,
                items: vec![SyncRecord {
                    id: 1,
                    timestamp_ms: 1,
                    title: "葬送的芙莉莲 S1".to_owned(),
                    series_title: "葬送的芙莉莲".to_owned(),
                    season_label: Some("S1".to_owned()),
                    watched_summary: "E10".to_owned(),
                    backfill_count: 0,
                    is_movie: false,
                    results: vec![SyncPlatformResult {
                        platform: SyncPlatform::Bangumi,
                        outcome: mk_succeeded(
                            "葬送的芙莉莲",
                            &[10],
                            &[],
                            false,
                            None,
                        ),
                    }],
                    bangumi_diagnostic: None,
                    playback: Some(super::PlaybackMeta {
                        server: "emby".to_owned(),
                        item_id: series_id.map(|_| "10010".to_owned()),
                        series_id: series_id.map(str::to_owned),
                        season_number: Some(1),
                        index: Some(10),
                        item_type: Some("Episode".to_owned()),
                        host_label: host_label.map(str::to_owned),
                        web_url: web_url.map(str::to_owned),
                        account_key: None,
                    }),
                }],
            };
            let notif = format_notification(&batch, SyncNotifyMode::All, true)
                .ok_or("expected notification")?;
            assert!(notif.dedup_tag.len() <= 16);
            Ok(notif.dedup_tag)
        };

        let home = tag_for(
            Some("emby.home:8096"),
            Some("https://emby.home:8096/web/index.html#!/item?id=10010"),
            Some("500"),
        )?;
        // Repeat for the same server/show replaces in place, even if
        // the host casing differs between settlements.
        assert_eq!(
            home,
            tag_for(
                Some("EMBY.HOME:8096"),
                Some("https://EMBY.HOME:8096/web/index.html#!/item?id=10010"),
                Some("500"),
            )?
        );
        // Different host, same ids: no collision.
        assert_ne!(
            home,
            tag_for(
                Some("emby.other:8096"),
                Some("https://emby.other:8096/web/index.html#!/item?id=10010"),
                Some("500"),
            )?
        );
        // Same host, different scheme / base path: distinct servers.
        assert_ne!(
            home,
            tag_for(
                Some("emby.home:8096"),
                Some(
                    "https://emby.home:8096/emby/web/index.html#!/item?id=10010"
                ),
                Some("500"),
            )?
        );
        // No ids: title identity is still host-scoped (host_label
        // fallback when no web URL was built).
        assert_ne!(
            tag_for(Some("emby.home:8096"), None, None)?,
            tag_for(Some("emby.other:8096"), None, None)?
        );
        // An empty id is unknown, not an identity: it falls back to
        // the (host-scoped) title instead of colliding every show on
        // the server into one tag.
        assert_eq!(
            tag_for(Some("emby.home:8096"), None, Some(""))?,
            tag_for(Some("emby.home:8096"), None, None)?
        );
        Ok(())
    }

    #[test]
    fn toast_dedup_tag_includes_account_type_and_unambiguous_boundaries() {
        // Minimal record builder: same host/show unless a case
        // varies exactly one identity dimension.
        let record = |playback: Option<super::PlaybackMeta>,
                      title: &str,
                      season: Option<&str>,
                      is_movie: bool| SyncRecord {
            id: 1,
            timestamp_ms: 1,
            title: title.to_owned(),
            series_title: title.to_owned(),
            season_label: season.map(str::to_owned),
            watched_summary: String::new(),
            backfill_count: 0,
            is_movie,
            results: vec![],
            bangumi_diagnostic: None,
            playback,
        };
        let meta = |account: Option<&str>,
                    item_type: &str,
                    series_id: Option<&str>,
                    item_id: Option<&str>,
                    host: &str| super::PlaybackMeta {
            server: "emby".to_owned(),
            item_id: item_id.map(str::to_owned),
            series_id: series_id.map(str::to_owned),
            season_number: Some(1),
            index: Some(1),
            item_type: Some(item_type.to_owned()),
            host_label: Some(host.to_owned()),
            web_url: None,
            account_key: account.and_then(super::toast_account_key),
        };
        let tag =
            |rec: &SyncRecord| super::build_toast_dedup_tag(&[(rec, vec![])]);

        // Account dimension: same host + show, different account
        // must not replace; same account repeats replace; unknown
        // account is its own dimension, not either account.
        let alice = record(
            Some(meta(
                Some("user-alice-guid"),
                "Episode",
                Some("500"),
                Some("10010"),
                "emby.home:8096",
            )),
            "Show",
            Some("S1"),
            false,
        );
        let bob = record(
            Some(meta(
                Some("user-bob-guid"),
                "Episode",
                Some("500"),
                Some("10010"),
                "emby.home:8096",
            )),
            "Show",
            Some("S1"),
            false,
        );
        let unknown = record(
            Some(meta(
                None,
                "Episode",
                Some("500"),
                Some("10010"),
                "emby.home:8096",
            )),
            "Show",
            Some("S1"),
            false,
        );
        assert_eq!(tag(&alice), tag(&alice.clone()));
        assert_ne!(tag(&alice), tag(&bob));
        assert_ne!(tag(&alice), tag(&unknown));
        assert!(tag(&alice).len() <= 16 && tag(&alice).is_ascii());

        // The account key itself is opaque and blank means unknown.
        let key =
            super::toast_account_key("user-alice-guid").expect("account key");
        assert!(!key.contains("alice"));
        assert_eq!(key.len(), 32);
        assert_eq!(super::toast_account_key(" user-alice-guid "), Some(key));
        assert_eq!(super::toast_account_key("  "), None);

        // Movie vs TV with the same numeric id in one id space.
        let movie = record(
            Some(meta(
                Some("user-alice-guid"),
                "Movie",
                None,
                Some("500"),
                "emby.home:8096",
            )),
            "Show",
            None,
            true,
        );
        assert_ne!(tag(&alice), tag(&movie));

        // Id-kind dimension: series id "500", item id "500", and
        // a title spelled "500" are three identities.
        let by_item = record(
            Some(meta(
                Some("user-alice-guid"),
                "Episode",
                None,
                Some("500"),
                "emby.home:8096",
            )),
            "Show",
            Some("S1"),
            false,
        );
        let by_title = record(
            Some(meta(
                Some("user-alice-guid"),
                "Episode",
                None,
                None,
                "emby.home:8096",
            )),
            "500",
            Some("S1"),
            false,
        );
        assert_ne!(tag(&alice), tag(&by_item));
        assert_ne!(tag(&alice), tag(&by_title));
        assert_ne!(tag(&by_item), tag(&by_title));

        // Boundary forgery: with `:`-joined fields, host "x:y" +
        // title "z" and host "x" + title "y:z" produced the same
        // key string. Length-prefixed fields must differ.
        let forged_a = record(
            Some(meta(None, "Episode", None, None, "x:y")),
            "z",
            Some("S1"),
            false,
        );
        let forged_b = record(
            Some(meta(None, "Episode", None, None, "x")),
            "y:z",
            Some("S1"),
            false,
        );
        assert_ne!(tag(&forged_a), tag(&forged_b));

        // Same forgery in the title-only branch:
        // ("a", "b:true", false) vs ("a:b", "true", false).
        let title_a = record(None, "a", Some("b:true"), false);
        let title_b = record(None, "a:b", Some("true"), false);
        assert_ne!(tag(&title_a), tag(&title_b));

        // A title-only record never collides with a playback
        // record for the same title/season/type.
        let playback_title = record(
            Some(meta(None, "Episode", None, None, "")),
            "a",
            Some("S1"),
            false,
        );
        let title_only = record(None, "a", Some("S1"), false);
        assert_ne!(tag(&playback_title), tag(&title_only));
    }

    #[test]
    fn n3_toast_rows_omit_rough_symbols_dedup_bgm_labels_and_cap_four_rows()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let batch = SyncBatchSummary {
            timestamp_ms: 1_700_000_000_000,
            items: vec![SyncRecord {
                id: 902,
                timestamp_ms: 1_700_000_000_000,
                title: "葬送的芙莉莲 S1".to_owned(),
                series_title: "葬送的芙莉莲".to_owned(),
                season_label: Some("S1".to_owned()),
                watched_summary: "E10".to_owned(),
                backfill_count: 0,
                is_movie: false,
                results: vec![
                    SyncPlatformResult {
                        platform: SyncPlatform::Bangumi,
                        outcome: mk_succeeded(
                            "葬送的芙莉莲",
                            &[10],
                            &[],
                            false,
                            None,
                        ),
                    },
                    SyncPlatformResult {
                        platform: SyncPlatform::Bangumi,
                        outcome: mk_succeeded(
                            "葬送的芙莉莲 第二季",
                            &[],
                            &[1],
                            false,
                            None,
                        ),
                    },
                    SyncPlatformResult {
                        platform: SyncPlatform::Bangumi,
                        outcome: mk_succeeded(
                            "葬送的芙莉莲 特别篇",
                            &[],
                            &[1],
                            false,
                            None,
                        ),
                    },
                    SyncPlatformResult {
                        platform: SyncPlatform::Trakt,
                        outcome: mk_succeeded(
                            "Frieren",
                            &[10],
                            &[],
                            false,
                            None,
                        ),
                    },
                ],
                bangumi_diagnostic: None,
                playback: None,
            }],
        };

        let notif = format_notification(&batch, SyncNotifyMode::All, true)
            .ok_or("expected notification")?;
        let labels: Vec<&str> =
            notif.rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, vec!["Bangumi", "", "", "Trakt"]);
        assert_eq!(
            notif.rows.get(3).map(|r| r.value.as_str()),
            Some("Frieren S1 E10")
        );
        assert_eq!(notif.dedup_group, "kiseki-sync");
        assert!(notif.dedup_tag.len() <= 16);
        for row in &notif.rows {
            for sym in ['✓', '✗', '✕', '⚠'] {
                assert!(
                    !row.value.contains(sym),
                    "rough symbol {sym} leaked into N3 row: {}",
                    row.value
                );
            }
        }
        Ok(())
    }

    #[test]
    fn n3_unmatched_failure_has_no_cross_symbol_or_mapping_suffix()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        // Real-world unmatched failure uses the record's own `series_title`
        // (`药屋少女的呢喃` in `sample_batch`), so N3 renders only the clean
        // reason without repeating the show title or adding `✕`/`✗`.
        let batch = sample_batch(
            SyncOutcome::Failed {
                target_title: "药屋少女的呢喃".to_owned(),
                reason: "未匹配到条目（可加 ID 映射）".to_owned(),
                url: None,
                open_mapping: true,
                mapping_hint: None,
                search_url: None,
            },
            mk_succeeded("药屋少女的呢喃", &[5], &[], false, None),
        );
        let notif = format_notification(&batch, SyncNotifyMode::All, true)
            .ok_or("expected notification")?;
        assert_eq!(notif.rows.len(), 2);
        let first = notif.rows.first().ok_or("missing first row")?;
        assert_eq!(first.label, "Bangumi");
        assert_eq!(first.value, "未匹配到条目");
        assert!(first.is_failure);
        assert!(notif.attribution.contains("点击查看轨迹"));
        for sym in ['✓', '✗', '✕', '⚠'] {
            assert!(!first.value.contains(sym));
        }
        Ok(())
    }
}
