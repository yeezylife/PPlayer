//! Structured sync outcome reporting, range formatting, and desktop
//! notification text formatting for Bangumi and Trakt.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use etlp_config::SyncNotifyMode;
use serde::{Deserialize, Serialize};

/// Channel sender used by `etlp-server` to emit aggregated sync batch
/// summaries to an optional GUI host. `None` in headless CLI mode.
pub type SyncNotifySender =
    tokio::sync::mpsc::UnboundedSender<SyncBatchSummary>;

static NEXT_RECORD_ID: AtomicU64 = AtomicU64::new(1);

/// Allocate a monotonically increasing in-memory identifier for a [`SyncRecord`].
#[must_use]
pub fn next_record_id() -> u64 {
    NEXT_RECORD_ID.fetch_add(1, Ordering::Relaxed)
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
}

/// Per-platform result attached to a [`SyncRecord`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncPlatformResult {
    pub platform: SyncPlatform,
    pub outcome: SyncOutcome,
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

/// Classify a [`etlp_sync::SyncError`] into a concise user-facing reason.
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
            "未匹配到条目（可加 ID 映射）"
        }
        etlp_sync::SyncError::Api { status, .. } if *status == 408 => {
            "请求超时"
        }
        etlp_sync::SyncError::Api { status, .. } if *status >= 500 => {
            "服务端错误"
        }
        etlp_sync::SyncError::Api { .. } => "请求失败",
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
            REASON_UNMATCHED
        }
        etlp_net::NetError::Status { status, .. } if *status == 408 => {
            "请求超时"
        }
        etlp_net::NetError::Status { status, .. } if *status >= 500 => {
            "服务端错误"
        }
        etlp_net::NetError::Status { .. } | etlp_net::NetError::Build(_) => {
            "请求失败"
        }
    }
}

/// Return the standard concise reason when no Bangumi subject matched.
pub const REASON_UNMATCHED: &str = "未匹配到条目（可加 ID 映射）";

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
        return Some(format!("+{backfill_summary}"));
    }
    if backfill_count > 0 {
        return Some(if chinese {
            format!("+{backfill_count}集")
        } else {
            format!("+{backfill_count} eps")
        });
    }
    Some(format!("+{backfill_summary}"))
}

fn format_display_current(current_summary: &str, chinese: bool) -> String {
    if !chinese && current_summary == "电影" {
        "Movie".to_owned()
    } else {
        current_summary.to_owned()
    }
}

fn record_progress_segment(rec: &SyncRecord, chinese: bool) -> String {
    let watched = format_display_current(rec.watched_summary.trim(), chinese);
    if rec.is_movie {
        return if watched.is_empty() {
            if chinese {
                "电影".to_owned()
            } else {
                "Movie".to_owned()
            }
        } else {
            watched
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
///   parenthesized "补标" labels or inline semicolons.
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
                format!("Sync Error ({count} items)")
            }
        } else if chinese {
            format!("同步完成 ({count} 项)")
        } else {
            format!("Sync Complete ({count} items)")
        }
    };

    let mut bgm_lines: Vec<String> = Vec::new();
    let mut trakt_entries: Vec<(&SyncRecord, &SyncOutcome)> = Vec::new();

    for (rec, visible) in &active_records {
        for r in visible {
            match r.platform {
                SyncPlatform::Bangumi => {
                    if let Some(line) = format_bgm_toast_line(
                        rec,
                        &r.outcome,
                        single_show,
                        chinese,
                    ) {
                        bgm_lines.push(line);
                    }
                }
                SyncPlatform::Trakt => {
                    trakt_entries.push((rec, &r.outcome));
                }
            }
        }
    }

    let mut lines = bgm_lines;

    let can_merge_trakt = single_show
        && !trakt_entries.is_empty()
        && trakt_entries.iter().all(|(rec, o)| {
            !rec.is_movie
                && rec.season_label.is_some()
                && matches!(o, SyncOutcome::Succeeded { .. })
        });

    if can_merge_trakt {
        let mut parts: Vec<String> = Vec::new();
        for (rec, outcome) in &trakt_entries {
            if let SyncOutcome::Succeeded {
                current_summary,
                backfill_summary,
                backfill_count,
                backfill_single_segment,
                ..
            } = outcome
            {
                let season = rec.season_label.as_deref().unwrap_or_default();
                let mut seg = season.to_owned();
                let cur = format_display_current(current_summary, chinese);
                if !cur.is_empty() {
                    if !seg.is_empty() {
                        seg.push(' ');
                    }
                    seg.push_str(&cur);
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
            lines.push(format!("Trakt ✓ {}", parts.join(" · ")));
        }
    } else {
        for (rec, outcome) in trakt_entries {
            if let Some(line) =
                format_trakt_toast_line(rec, outcome, single_show, chinese)
            {
                lines.push(line);
            }
        }
    }

    // Local deviation from upstream: cap the toast body at 8 lines so a
    // large settlement batch cannot produce a giant notification; the
    // Overview history still carries every record.
    const MAX_TOAST_BODY_LINES: usize = 8;
    if lines.len() > MAX_TOAST_BODY_LINES {
        let omitted = lines.len() - (MAX_TOAST_BODY_LINES - 1);
        lines.truncate(MAX_TOAST_BODY_LINES - 1);
        lines.push(if chinese {
            format!("…等 {omitted} 项")
        } else {
            format!("…and {omitted} more")
        });
    }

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
            let cur = format_display_current(current_summary, chinese);
            if !cur.is_empty() {
                text.push(' ');
                text.push_str(&cur);
            } else if backfill_count == &0 && !episodes_summary.is_empty() {
                text.push(' ');
                text.push_str(&format_display_current(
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
            Some(text)
        }
        SyncOutcome::AlreadyWatched {
            target_title,
            current_summary,
            episodes_summary,
            ..
        } => {
            let cur = if !current_summary.is_empty() {
                format_display_current(current_summary, chinese)
            } else {
                format_display_current(episodes_summary, chinese)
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
            let cur = format_display_current(current_summary, chinese);
            if !cur.is_empty() {
                text.push(' ');
                text.push_str(&cur);
            } else if backfill_count == &0 && !episodes_summary.is_empty() {
                text.push(' ');
                text.push_str(&format_display_current(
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
            text.push('：');
            text.push_str(reason);
            Some(text)
        }
        SyncOutcome::Failed {
            target_title,
            reason,
            ..
        } => {
            // Local deviation from upstream: guard empty target_title in the
            // multi-show branch too (mirroring the Trakt line), otherwise it
            // renders "BGM ✗ ：reason".
            let show_target = !target_title.is_empty()
                && (!single_show
                    || (target_title.as_str() != rec.title.as_str()
                        && target_title.as_str() != rec.base_title()));
            if show_target {
                Some(format!("BGM ✗ {target_title}：{reason}"))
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
            let cur = format_display_current(current_summary, chinese);
            if !cur.is_empty() {
                parts.push(cur);
            } else if *backfill_count == 0 && !episodes_summary.is_empty() {
                parts.push(format_display_current(episodes_summary, chinese));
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
                format_display_current(current_summary, chinese)
            } else {
                format_display_current(episodes_summary, chinese)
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
            let mut parts = Vec::new();
            let prefix = scope_prefix(target_title);
            if !prefix.is_empty() {
                parts.push(prefix);
            }
            let cur = format_display_current(current_summary, chinese);
            if !cur.is_empty() {
                parts.push(cur);
            } else if *backfill_count == 0 && !episodes_summary.is_empty() {
                parts.push(format_display_current(episodes_summary, chinese));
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
                Some(format!("Trakt ⚠ {}：{reason}", parts.join(" ")))
            }
        }
        SyncOutcome::Failed {
            target_title,
            reason,
            ..
        } => {
            if !single_show && !target_title.is_empty() {
                Some(format!("Trakt ✗ {target_title}：{reason}"))
            } else if let Some(season) =
                rec.season_label.as_deref().filter(|_| !rec.is_movie)
            {
                Some(format!("Trakt ✗ {season}：{reason}"))
            } else {
                Some(format!("Trakt ✗ {reason}"))
            }
        }
    }
}

/// Format only the desktop notification body in Chinese (convenience helper).
#[must_use]
pub fn format_notification_body(
    batch: &SyncBatchSummary,
    mode: SyncNotifyMode,
) -> Option<String> {
    format_notification(batch, mode, true).map(|n| n.body)
}

/// Whether `batch` should emit a desktop notification under `mode`.
#[must_use]
pub fn should_notify(batch: &SyncBatchSummary, mode: SyncNotifyMode) -> bool {
    format_notification(batch, mode, true).is_some()
}

/// Extract clean base media title without season suffix.
#[must_use]
pub fn media_base_title(series_name: &str, media_title: &str) -> String {
    if !series_name.trim().is_empty() {
        series_name.trim().to_owned()
    } else {
        media_title.trim().to_owned()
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
    }

    #[test]
    fn notification_handles_multi_season_and_multi_bgm_without_semicolons() {
        let batch = SyncBatchSummary {
            timestamp_ms: 1,
            items: vec![
                SyncRecord {
                    id: 1,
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
                body: "Trakt ✗ S1：请求超时".to_owned(),
            })
        );
        let all = format_notification(&mixed, SyncNotifyMode::All, true);
        assert_eq!(
            all,
            Some(FormattedNotification {
                title: "同步异常 · 药屋少女的呢喃 S1 E5".to_owned(),
                body: "BGM ✓ 药屋少女的呢喃 E5 +2集\nTrakt ✗ S1：请求超时"
                    .to_owned(),
            })
        );

        let all_ok = sample_batch(ok, SyncOutcome::NoOp);
        assert_eq!(
            format_notification(&all_ok, SyncNotifyMode::FailureOnly, true),
            None
        );
        assert!(should_notify(&all_ok, SyncNotifyMode::All));

        let noop_only = sample_batch(SyncOutcome::NoOp, SyncOutcome::NoOp);
        assert_eq!(
            format_notification(&noop_only, SyncNotifyMode::All, true),
            None
        );
        assert!(noop_only.is_empty());
    }

    // Local deviation from upstream: regression tests for the empty-title
    // guard and toast body line cap above.
    #[test]
    fn notification_bgm_failed_empty_target_title_has_no_dangling_colon() {
        let mk_rec = |id: u64, title: &str, outcome: SyncOutcome| SyncRecord {
            id,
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
                    },
                ),
                mk_rec(
                    2,
                    "乙剧",
                    SyncOutcome::Failed {
                        target_title: "乙剧".to_owned(),
                        reason: "未匹配到条目".to_owned(),
                        url: None,
                    },
                ),
            ],
        };
        let n = format_notification(&batch, SyncNotifyMode::FailureOnly, true)
            .expect("notification");
        assert_eq!(n.body, "BGM ✗ 请求超时\nBGM ✗ 乙剧：未匹配到条目");
    }

    #[test]
    fn notification_body_capped_at_eight_lines() {
        let items: Vec<SyncRecord> = (1..=10u64)
            .map(|id| SyncRecord {
                id,
                timestamp_ms: 1,
                title: format!("剧{id} S1"),
                series_title: format!("剧{id}"),
                season_label: Some("S1".to_owned()),
                watched_summary: "E1".to_owned(),
                backfill_count: 0,
                is_movie: false,
                results: vec![SyncPlatformResult {
                    platform: SyncPlatform::Bangumi,
                    outcome: mk_succeeded(
                        &format!("剧{id}"),
                        &[1],
                        &[],
                        false,
                        None,
                    ),
                }],
            })
            .collect();
        let batch = SyncBatchSummary {
            timestamp_ms: 1,
            items,
        };
        let zh = format_notification(&batch, SyncNotifyMode::All, true)
            .expect("notification");
        let zh_lines: Vec<&str> = zh.body.lines().collect();
        assert_eq!(zh_lines.len(), 8);
        assert_eq!(zh_lines.last(), Some(&"…等 3 项"));
        let en = format_notification(&batch, SyncNotifyMode::All, false)
            .expect("notification");
        assert_eq!(en.body.lines().last(), Some("…and 3 more"));
        assert_eq!(en.body.lines().count(), 8);
    }
}
