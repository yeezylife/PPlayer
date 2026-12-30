//! Structured sync outcome reporting, range formatting, and desktop
//! notification text formatting for Bangumi and Trakt.

use std::collections::VecDeque;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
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
    SyncBatch(SyncBatchSummary),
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
}

impl SyncRecord {
    /// Whether any platform result in this record failed or partially failed.
    #[must_use]
    pub fn has_failure(&self) -> bool {
        self.results.iter().any(|r| r.outcome.is_failure_like())
    }

    /// Whether this record contains at least one actionable (non-NoOp) result.
    #[must_use]
    pub fn is_actionable(&self) -> bool {
        self.results.iter().any(|r| r.outcome.is_actionable())
    }

    /// Whether this record contains at least one newly marked or failed result.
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
    /// Remove any `NoOp` platform results and empty records.
    #[must_use]
    pub fn retain_actionable(mut self) -> Self {
        for item in &mut self.items {
            item.results.retain(|r| r.outcome.is_actionable());
        }
        self.items.retain(|item| !item.results.is_empty());
        self
    }

    /// Whether this batch contains at least one failure or partial failure.
    #[must_use]
    pub fn has_failure(&self) -> bool {
        self.items.iter().any(SyncRecord::has_failure)
    }

    /// Whether this batch has any actionable result at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.items.iter().any(SyncRecord::is_actionable)
    }

    /// Whether this batch has at least one newly marked progress or failure
    /// result (batches with only `AlreadyWatched` / `NoOp` return `false`).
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
    /// An append that captured the epoch before a clear landed is
    /// stale: [`Self::append_batch_if_epoch`] drops it instead of
    /// resurrecting cleared history in the file (and, via the GUI
    /// consumer holding the store lock across append+push, in memory).
    epoch: u64,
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
            epoch: 0,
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
    /// Current clear epoch; capture before an in-flight append and
    /// pass to [`Self::append_batch_if_epoch`].
    #[must_use]
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Append only if no successful clear landed since `epoch` was
    /// captured. Returns `Ok(false)` when the batch was dropped as
    /// stale (cleared while in flight), `Ok(true)` when appended.
    pub fn append_batch_if_epoch(
        &mut self,
        batch: &SyncBatchSummary,
        epoch: u64,
    ) -> std::io::Result<bool> {
        if epoch != self.epoch {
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
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.current_path())?;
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
        let Ok(mut file) = std::fs::File::open(path) else {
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
                self.epoch = self.epoch.wrapping_add(1);
                Ok(())
            }
            Some(e) => {
                self.current_bytes = None;
                Err(e)
            }
        }
    }
}

/// Rendered plain-text desktop notification (title + body).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormattedNotification {
    pub title: String,
    pub body: String,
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

/// Format the backfill segment list for Overview details, truncating only when
/// there are more than 3 segments AND the truncated form is strictly shorter.
fn format_backfill_part(backfilled: &[i64]) -> (String, usize, bool) {
    let (segments, total) = episode_range_segments(backfilled);
    if segments.is_empty() {
        return (String::new(), 0, false);
    }
    let single_segment = segments.len() == 1;
    let full = segments.join(", ");
    if segments.len() > 3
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
    backfill_summary: &str,
    backfill_count: usize,
    backfill_single_segment: bool,
    chinese: bool,
) -> Option<String> {
    if backfill_count == 0 && backfill_summary.is_empty() {
        return None;
    }
    if backfill_single_segment && !backfill_summary.is_empty() {
        return Some(format!(
            "+{}",
            format_display_summary(backfill_summary, chinese)
        ));
    }
    if backfill_count > 0 {
        return Some(if chinese {
            format!("+{backfill_count}集")
        } else {
            format!(
                "+{backfill_count} {}",
                plural_word(backfill_count, "ep", "eps")
            )
        });
    }
    Some(format!(
        "+{}",
        format_display_summary(backfill_summary, chinese)
    ))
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
    priority: u8,
    is_failure: bool,
    backfill_count: usize,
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
                format!("BGM ✓ {count} 个条目 +{total_eps}集")
            } else {
                format!("BGM ✓ 另有 {count} 个条目 +{total_eps}集")
            }
        } else if all_collapsed {
            format!(
                "BGM ✓ {count} {} +{total_eps} {}",
                plural_word(count, "subject", "subjects"),
                plural_word(total_eps, "ep", "eps")
            )
        } else {
            format!(
                "BGM ✓ {count} more {} +{total_eps} {}",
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
///   into a single compact line), using `+E2–E5` / `+N集` for backfill with no
///   parenthesized "补标" labels or inline semicolons, and strictly caps total
///   body lines at `MAX_TOAST_BODY_LINES` (4) while preserving high-priority
///   BGM and Trakt results.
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
                        bgm_entries.push(ToastLineEntry {
                            line,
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
        let mut parts: Vec<String> = Vec::new();
        let mut min_prio = 3u8;
        for (rec, outcome) in &trakt_raw {
            min_prio = min_prio.min(outcome.display_priority());
            if let SyncOutcome::Succeeded {
                current_summary,
                backfill_summary,
                backfill_count,
                backfill_single_segment,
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
                if let Some(bf) = format_toast_backfill(
                    backfill_summary,
                    *backfill_count,
                    *backfill_single_segment,
                    chinese,
                ) {
                    if !seg.is_empty() {
                        seg.push(' ');
                    }
                    seg.push_str(&bf);
                }
                if !seg.is_empty() {
                    parts.push(seg);
                }
            }
        }
        if !parts.is_empty() {
            trakt_entries.push(ToastLineEntry {
                line: format!("Trakt ✓ {}", parts.join(" · ")),
                priority: min_prio,
                is_failure: false,
                backfill_count: 0,
            });
        }
    } else {
        for (rec, outcome) in trakt_raw {
            if let Some(line) =
                format_trakt_toast_line(rec, outcome, single_show, chinese)
            {
                trakt_entries.push(ToastLineEntry {
                    line,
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

    if lines.is_empty() {
        None
    } else {
        Some(FormattedNotification {
            title,
            body: lines.join("\n"),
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
            backfill_summary,
            backfill_count,
            backfill_single_segment,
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
                if let Some(bf) = format_toast_backfill(
                    backfill_summary,
                    *backfill_count,
                    *backfill_single_segment,
                    chinese,
                ) {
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
            backfill_summary,
            backfill_count,
            backfill_single_segment,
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
                if let Some(bf) = format_toast_backfill(
                    backfill_summary,
                    *backfill_count,
                    *backfill_single_segment,
                    chinese,
                ) {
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

fn format_trakt_toast_line(
    rec: &SyncRecord,
    outcome: &SyncOutcome,
    single_show: bool,
    chinese: bool,
) -> Option<String> {
    let scope_prefix = |target_title: &str| -> String {
        if !single_show {
            return target_title.to_owned();
        }
        if rec.is_movie {
            String::new()
        } else if let Some(season) = rec.season_label.as_deref() {
            season.to_owned()
        } else {
            String::new()
        }
    };

    match outcome {
        SyncOutcome::NoOp => None,
        SyncOutcome::Succeeded {
            target_title,
            current_summary,
            backfill_summary,
            backfill_count,
            backfill_single_segment,
            episodes_summary,
            ..
        } => {
            let mut parts: Vec<String> = Vec::new();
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
            if let Some(bf) = format_toast_backfill(
                backfill_summary,
                *backfill_count,
                *backfill_single_segment,
                chinese,
            ) {
                parts.push(bf);
            }
            if parts.is_empty() {
                Some("Trakt ✓".to_owned())
            } else {
                Some(format!("Trakt ✓ {}", parts.join(" ")))
            }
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
                parts.push(cur);
            }
            if parts.is_empty() {
                Some(format!("Trakt ✓ {already_label}"))
            } else {
                Some(format!("Trakt ✓ {} · {already_label}", parts.join(" ")))
            }
        }
        SyncOutcome::Partial {
            target_title,
            current_summary,
            backfill_summary,
            backfill_count,
            backfill_single_segment,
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
            if let Some(bf) = format_toast_backfill(
                backfill_summary,
                *backfill_count,
                *backfill_single_segment,
                chinese,
            ) {
                parts.push(bf);
            }
            if parts.is_empty() {
                Some(format!("Trakt ⚠ {reason}"))
            } else {
                Some(format!("Trakt ⚠ {} · {reason}", parts.join(" ")))
            }
        }
        SyncOutcome::Failed {
            target_title,
            reason,
            ..
        } => {
            let reason = display_reason(reason, chinese);
            if !single_show && !target_title.is_empty() {
                Some(format!("Trakt ✗ {target_title} · {reason}"))
            } else if let Some(season) =
                rec.season_label.as_deref().filter(|_| !rec.is_movie)
            {
                Some(format!("Trakt ✗ {season} · {reason}"))
            } else {
                Some(format!("Trakt ✗ {reason}"))
            }
        }
    }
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
    fn episode_summary_truncates_backfill_only_over_three_segments() {
        let bf = vec![1, 2, 3, 4, 6, 8, 10];
        let parts = build_episode_summary_parts(&[12], &bf, false);
        assert_eq!(parts.current_summary, "E12");
        assert_eq!(parts.backfill_summary, "E1–E4 等 7 集");
        assert_eq!(parts.backfill_count, 7);
        assert!(!parts.backfill_single_segment);
        assert_eq!(parts.combined_summary, "E12 +E1–E4 等 7 集");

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
            format_toast_backfill("E2", 1, false, false).as_deref(),
            Some("+1 ep")
        );
        assert_eq!(
            format_toast_backfill("E2, E4", 2, false, false).as_deref(),
            Some("+2 eps")
        );
        let one_failed = vec![ToastLineEntry {
            line: "x".to_owned(),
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
            priority: 2,
            is_failure: false,
            backfill_count: 1,
        }];
        assert_eq!(
            format_collapsed_bgm_summary(&one_backfilled, false, false),
            "BGM ✓ 1 more subject +1 ep"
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
            n,
            Some(FormattedNotification {
                title: "铁旅！邂逅铁道少女 · S1 E1".to_owned(),
                body: "BGM ✓ 铁旅！meet with 铁道少女 E1\nTrakt ✓ S1 E1"
                    .to_owned(),
            })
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
            n2,
            Some(FormattedNotification {
                title: "药屋少女的呢喃 · S1 E7–E8".to_owned(),
                body: "BGM ✓ 药屋少女的呢喃 E7–E8 · 已看过\nTrakt ✓ S1 E7–E8"
                    .to_owned(),
            })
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
            format_notification(&movie_batch, SyncNotifyMode::All, true),
            Some(FormattedNotification {
                title: "疯狂动物城2 · 电影".to_owned(),
                body: "BGM ✓ 疯狂动物城2\nTrakt ✓ 电影".to_owned(),
            })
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
        let n = format_notification(&batch, SyncNotifyMode::All, true);
        assert_eq!(
            n,
            Some(FormattedNotification {
                title: "进击的巨人 · S1 E25 / S2 E1 / S3 E2".to_owned(),
                body: concat!(
                    "BGM ✓ 进击的巨人 E25 +4集\n",
                    "BGM ✓ 进击的巨人 第二季 E1\n",
                    "BGM ✓ 进击的巨人 第三季 E2 +E1\n",
                    "Trakt ✓ S1 E25 +4集 · S2 E1 · S3 E2 +E1"
                )
                .to_owned(),
            })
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
            fo,
            Some(FormattedNotification {
                title: "同步异常 · 药屋少女的呢喃 S1 E5".to_owned(),
                body: "Trakt ✗ S1 · 请求超时".to_owned(),
            })
        );
        let all = format_notification(&mixed, SyncNotifyMode::All, true);
        assert_eq!(
            all,
            Some(FormattedNotification {
                title: "同步异常 · 药屋少女的呢喃 S1 E5".to_owned(),
                body: "BGM ✓ 药屋少女的呢喃 E5 +2集\nTrakt ✗ S1 · 请求超时"
                    .to_owned(),
            })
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
                "BGM ✓ 凡人修仙传 第1部 +E1–E25\n",
                "BGM ✓ 另有 6 个条目 +150集\n",
                "Trakt ✓ S1 E204–E205 +E1–E175"
            ))
        );

        let en = format_notification(&batch, SyncNotifyMode::All, false);
        assert_eq!(
            en.as_ref().map(|n| n.body.as_str()),
            Some(concat!(
                "BGM ✓ 凡人修仙传 第五季 E204–E205\n",
                "BGM ✓ 凡人修仙传 第1部 +E1–E25\n",
                "BGM ✓ 6 more subjects +150 eps\n",
                "Trakt ✓ S1 E204–E205 +E1–E175"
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
    fn toast_failure_uses_middle_dot_and_preserves_multi_show_seasons() {
        let single_locked = SyncBatchSummary {
            timestamp_ms: 1,
            items: vec![SyncRecord {
                id: 1,
                bangumi_diagnostic: None,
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
}
