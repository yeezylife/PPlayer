//! Bangumi (bgm.tv) API client and watch-progress sync.
//!
//! Authentication is via a personal Bearer token (no OAuth flow required).
//! Resolution order for a sync entry:
//!
//! 1. **User mapping** (`subject_map` in config) – explicit `tmdb/tvdb/imdb`
//!    → `bangumi_subject_id` mapping; carries an episode offset for arc splits.
//! 2. **Title search** (gated behind `title_search_fallback` and genre check):
//!    a. Require a TMDB id; warn and bail if absent.
//!    b. Resolve the season-premiere date (S×E1 air date) via TMDB (LRU cached).
//!    c. Search the BGM JSON API with the series name + `series_premiere − 2 days`.
//!    d. Walk the prequel/sequel relation chain to expand the candidate pool (BFS).
//!    e. Pick the subject with an episode within ±2 days of target air date.
//!    f. Match the specific episode by `airdate` via `GET /v0/episodes`.
//!
//! `provider_ids["Bangumi"]` is intentionally ignored: users frequently
//! fill it with incorrect values, making it an unreliable signal.
//!
//! ## Read-cache design
//!
//! A process-global Moka cache (`BGM_READ_CACHE`) protects all read-only GET
//! endpoints against concurrent webhook bursts (e.g. batch-marking 12 episodes
//! triggers 12 simultaneous syncs). User-private `/users/` endpoints are
//! explicitly excluded so stale state never silences a legitimate re-mark.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use moka::future::Cache as MokaCache;
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::error::{Result, SyncError};

/// Log label for this provider's HTTP send/retry/response lines.
const DOMAIN: &str = "bangumi";

// ── BGM read-only API path constants ─────────────────────────────────────────

const PATH_SUBJECTS: &str = "subjects";
const PATH_EPISODES: &str = "episodes";
const PATH_SEARCH_SUBJECTS: &str = "search/subjects";
const PATH_ME: &str = "me";
/// Legacy (non-v0) search path: `GET /search/subject/{keyword}`.
const PATH_LEGACY_SEARCH: &str = "search/subject";
/// Legacy (non-v0) subject detail path: `GET /subject/{id}?responseGroup=large`.
const PATH_LEGACY_SUBJECT: &str = "subject";

/// Retry budget for v0 read endpoints that have an immediate legacy fallback.
/// With the 30s client timeout, `0` retries switches immediately on failure.
///
/// Local deviation (P1-2/P1-3): `verify_token` and `get_related_subjects`
/// share this budget even though neither has a legacy fallback of its own.
/// Upstream's default 5 retries made a blackholed v0 cost 6 requests and
/// ~185s (6x30s timeout + 5x1s interval) at the settlement gate / first
/// chain hop, so the legacy read fallback behind them was unreachable in
/// practice. `0` is chosen over `1` for consistency with every other v0
/// read in the legacy design: the next settlement is the retry, and
/// in-request retries only multiply requests against a struggling server.
/// New blackhole bound per call: 1 request, at most ~30s.
const V0_FALLBACK_MAX_RETRIES: usize = 0;

/// Retry budget for legacy fallback read endpoints. Kept at `0` so total
/// worst-case latency stays bounded to two request timeouts when both fail.
const LEGACY_FALLBACK_MAX_RETRIES: usize = 0;

/// Maximum items requested from legacy `GET /search/subject/{kw}` (live API
/// defaults to 10 and caps around 24-25).
const LEGACY_SEARCH_MAX_RESULTS: &str = "25";

// ── Shared read cache ─────────────────────────────────────────────────────────

/// Capacity of the in-process BGM read cache (number of distinct keys).
const BGM_CACHE_CAPACITY: u64 = 2048;

/// Minimum title score for an aired candidate without rank/rating to survive
/// API pre-screening.
const UNRANKED_AIRED_TITLE_SIMILARITY: f64 = 0.9;

fn non_empty_trimmed(opt: Option<String>) -> Option<String> {
    opt.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn current_utc_date() -> Option<String> {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs() as i64;
    days_to_date(secs / 86_400)
}

/// Shared unreleased "satellite project" filter for both v0 and legacy search.
fn passes_unreleased_filter(
    has_rank: bool,
    has_score: bool,
    air_date: Option<&str>,
    today: Option<&str>,
    sim: f64,
) -> bool {
    if has_rank || has_score {
        return true;
    }
    let is_aired = air_date.zip(today).is_some_and(|(ad, td)| ad <= td);
    is_aired && sim >= UNRANKED_AIRED_TITLE_SIMILARITY
}

/// Whether a v0 read failure warrants falling back to legacy (non-v0) APIs.
///
/// Only transient gateway/rate-limit statuses (`429`/`502`/`503`/`504`) and
/// transport timeout/connect errors trigger fallback. Client errors (`401`,
/// `403`, `404`), `500`, and malformed HTTP 200 JSON payloads do NOT fall back.
fn is_transient_v0_fallback_error(err: &SyncError) -> bool {
    match err {
        SyncError::Api { status, .. } => {
            matches!(status, 429 | 502 | 503 | 504)
        }
        SyncError::Http(e) => e.is_timeout() || e.is_connect(),
        _ => false,
    }
}

/// Rating object returned by legacy `GET /search/subject/{kw}?responseGroup=large`.
#[derive(Debug, Clone, Deserialize)]
struct LegacyRating {
    #[serde(default)]
    score: f64,
}

/// One entry in legacy search's `list` array.
#[derive(Debug, Clone, Deserialize)]
struct LegacySearchEntry {
    id: u64,
    #[serde(rename = "type", default)]
    subject_type: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_null_string")]
    name: String,
    #[serde(default, deserialize_with = "deserialize_null_string")]
    name_cn: String,
    #[serde(default)]
    air_date: Option<String>,
    #[serde(default)]
    rank: Option<u32>,
    #[serde(default)]
    rating: Option<LegacyRating>,
}

/// One episode entry in legacy `GET /subject/{id}?responseGroup=large`.
#[derive(Debug, Clone, Deserialize)]
struct LegacyEpisode {
    id: u64,
    #[serde(rename = "type")]
    ep_type: i64,
    sort: f64,
    #[serde(default)]
    airdate: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_string")]
    name: String,
    #[serde(default, deserialize_with = "deserialize_null_string")]
    name_cn: String,
}

/// Payload returned by legacy `GET /subject/{id}?responseGroup=large`.
#[derive(Debug, Clone, Deserialize)]
struct LegacySubjectLarge {
    id: u64,
    #[serde(default, deserialize_with = "deserialize_null_string")]
    name: String,
    #[serde(default, deserialize_with = "deserialize_null_string")]
    name_cn: String,
    #[serde(default)]
    air_date: Option<String>,
    eps: Vec<LegacyEpisode>,
}

impl LegacySubjectLarge {
    fn into_subject(self) -> BangumiSubject {
        BangumiSubject {
            id: self.id,
            from_legacy: true,
            name: self.name,
            name_cn: self.name_cn,
            date: non_empty_trimmed(self.air_date),
            platform: None,
        }
    }

    fn into_episode_list(self) -> BangumiEpisodeList {
        let data: Vec<BangumiEpisode> = self
            .eps
            .into_iter()
            .filter(|e| e.ep_type == 0)
            .map(|e| {
                // Legacy eps omit season-local `ep`; populate positive integer
                // `sort` into `ep` so `is_special_or_recap` does not misclassify
                // regular main episodes as specials/recaps.
                let ep = if e.sort > 0.0 && e.sort.fract() == 0.0 {
                    e.sort
                } else {
                    0.0
                };
                BangumiEpisode {
                    id: e.id,
                    sort: e.sort,
                    ep,
                    date: non_empty_trimmed(e.airdate),
                    name: e.name,
                    name_cn: e.name_cn,
                }
            })
            .collect();
        let total = data.len() as u64;
        BangumiEpisodeList {
            total,
            data,
            from_legacy: true,
        }
    }
}

/// Raw JSON cache for BGM read-only API responses.
///
/// Keyed by an opaque string (`"search:{kw}:{limit}:{from}:{to}"`,
/// `"subject:{id}"`, …).
/// Values are the raw JSON bytes already proven decodable. User-private
/// endpoints (anything containing `/users/`) must never be cached here.
pub type BgmReadCache = Arc<MokaCache<Arc<str>, serde_json::Value>>;

/// Create a new BGM read cache with the default capacity and TTL.
///
/// In production, construct once (e.g. at server startup) and clone the
/// `Arc` into each `BangumiApi`. In tests, create a fresh cache per test so
/// test runs do not interfere with each other.
pub fn new_bgm_read_cache() -> BgmReadCache {
    Arc::new(
        MokaCache::builder()
            .max_capacity(BGM_CACHE_CAPACITY)
            // 10-minute TTL: long enough to absorb bulk-mark bursts, short
            // enough to pick up BGM wiki edits within a reasonable window.
            .time_to_live(std::time::Duration::from_secs(600))
            .build(),
    )
}

// ── Domain types ──────────────────────────────────────────────────────────────

/// User's relationship to a subject (collection state).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum CollectionState {
    /// Plan to watch.
    Wish = 1,
    /// Finished watching.
    Watched = 2,
    /// Currently watching.
    Watching = 3,
    /// Paused / on hold.
    OnHold = 4,
    /// Abandoned.
    Dropped = 5,
}

/// Deserialize a string field where JSON `null` is treated as an empty string
/// (Bangumi occasionally emits `"name_cn": null` or `"name": null` instead of `""`).
fn deserialize_null_string<'de, D>(
    deserializer: D,
) -> std::result::Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

/// A Bangumi subject (anime series, movie, etc.).
#[derive(Debug, Clone, Deserialize)]
pub struct BangumiSubject {
    pub id: u64,
    /// Local deviation (P1-4): true when served by the legacy subject
    /// fallback; never serialized into the v0 read cache.
    #[serde(skip)]
    pub(crate) from_legacy: bool,
    #[serde(default, deserialize_with = "deserialize_null_string")]
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_null_string")]
    pub name_cn: String,
    /// Air date in `YYYY-MM-DD` format.
    pub date: Option<String>,
    /// Platform: `"TV"`, `"WEB"`, etc.
    pub platform: Option<String>,
}

/// A single episode entry from `GET /episodes`.
#[derive(Debug, Clone, Deserialize)]
pub struct BangumiEpisode {
    #[serde(default)]
    pub id: u64,
    /// Sort index (float because some specials use 0.5, etc.).
    pub sort: f64,
    /// Episode number within the season (0 = SP).
    #[serde(default)]
    pub ep: f64,
    /// Air date, may be absent for unreleased episodes.
    #[serde(alias = "airdate")]
    pub date: Option<String>,
    /// Japanese/original episode name.
    #[serde(default, deserialize_with = "deserialize_null_string")]
    pub name: String,
    /// Localised (Chinese) episode name.
    #[serde(default, deserialize_with = "deserialize_null_string")]
    pub name_cn: String,
}

/// Container returned by `GET /episodes`.
#[derive(Debug, Clone, Deserialize)]
pub struct BangumiEpisodeList {
    pub total: u64,
    pub data: Vec<BangumiEpisode>,
    /// True when served from the legacy `GET /subject/{id}?responseGroup=large`
    /// fallback, which truncates long-running series (~1000 main episodes) and
    /// may omit unaired main episodes.
    #[serde(skip)]
    pub(crate) from_legacy: bool,
}

/// A related-subject entry (sequel, prequel, etc.).
#[derive(Debug, Clone, Deserialize)]
pub struct BangumiRelated {
    pub id: u64,
    pub relation: String,
    #[serde(default, deserialize_with = "deserialize_null_string")]
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_null_string")]
    pub name_cn: String,
    #[serde(default, rename = "type")]
    pub subject_type: Option<u64>,
}

impl BangumiRelated {
    /// True when the related subject is an anime (`type == 2`) or when the
    /// type field was omitted (e.g. in test fixtures).
    #[must_use]
    pub fn is_anime(&self) -> bool {
        self.subject_type.is_none() || self.subject_type == Some(2)
    }
}

/// Episode collection state for a single episode.
#[derive(Debug, Clone)]
pub struct EpCollectionState {
    pub ep_id: u64,
    /// Bangumi `sort` number, kept fractional (e.g. 6.5 for a recap
    /// between episodes 6 and 7) — local deviation P1-7: the collection
    /// map is keyed by `ep_id`, not by `sort as u64`, which collapsed
    /// 6.5 onto 6.
    pub sort: f64,
    /// `true` if the episode is marked as watched (type == 2).
    pub watched: bool,
    pub airdate: Option<String>,
}

// ── Title & date helpers ──────────────────────────────────────────────────────

fn date_to_days(s: &str) -> Option<i64> {
    let d = s.get(..10)?;
    let mut parts = d.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // days-from-civil (Howard Hinnant), valid across the Gregorian calendar.
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy =
        (153 * if month > 2 { month - 3 } else { month + 9 } + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// Convert a day index back to `"YYYY-MM-DD"`.
///
/// Inverse of `date_to_days` (civil-from-days, Howard Hinnant).
fn days_to_date(z: i64) -> Option<String> {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y0 = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y0 + 1 } else { y0 };
    if !(1..=9999).contains(&y)
        || !(1..=12).contains(&m)
        || !(1..=31).contains(&d)
    {
        return None;
    }
    Some(format!("{y:04}-{m:02}-{d:02}"))
}

/// Subtract `days` from a `"YYYY-MM-DD"` string and return the new date.
pub(crate) fn date_subtract_days(date_str: &str, days: i64) -> Option<String> {
    days_to_date(date_to_days(date_str)? - days)
}

/// Add `days` to a `"YYYY-MM-DD"` string and return the new date.
pub(crate) fn date_add_days(date_str: &str, days: i64) -> Option<String> {
    days_to_date(date_to_days(date_str)? + days)
}

/// Absolute day difference between two date strings, if both parse.
fn date_diff_days(a: &str, b: &str) -> Option<i64> {
    Some((date_to_days(a)? - date_to_days(b)?).abs())
}

/// Check if an episode's float `sort` exactly matches `target_sort` as an
/// integer. Avoids `float as u32` truncation (which would cause `6.5` to match
/// `6`).
#[inline]
pub(crate) fn is_exact_sort(sort: f64, target_sort: u32) -> bool {
    (sort - target_sort as f64).abs() < 1e-4
}

/// Identify if an episode is a recap (总集篇) or special (SP/OVA/bonus),
/// rather than a regular season main episode.
pub(crate) fn is_special_or_recap(ep: &BangumiEpisode) -> bool {
    if ep.sort.fract() != 0.0 || ep.sort <= 0.0 || ep.ep <= 0.0 {
        return true;
    }
    let is_keyword = |s: &str| {
        s.contains("总集")
            || s.contains("総集")
            || s.contains("特别篇")
            || s.contains("特別編")
            || s.contains("SP")
            || s.contains("Recap")
            || s.contains("recap")
    };
    is_keyword(&ep.name) || is_keyword(&ep.name_cn)
}

/// Resolve a target episode to a Bangumi episode ID by air-date proximity.
///
/// Steps:
/// 1. Collect every episode whose `airdate` diff from `date` is ≤ `fuzzy_days`.
/// 2. Find the minimum diff among those candidates.
/// 3. Within the minimum-diff group, prefer the episode whose `sort` equals
///    `target_sort` — this handles same-day batch releases (e.g. Netflix drops
///    or premiere weeks where episodes 1-4 all carry the same airdate).
/// 4. If no sort-match exists in the group, take the first minimum-diff entry.
/// 5. Single-Episode Drift Guard: if the candidate drifts by 1 (±1.0) and the
///    exact-sort episode exists as a regular episode within 7-day weekly
///    tolerance, prevent the drift (fixes TMDB 1-week metadata shifts).
/// 6. When no air-date candidates pass, fall back to exact `sort` lookup.
#[allow(dead_code)]
fn pick_episode_id(
    episodes: &[BangumiEpisode],
    target_sort: u32,
    air_date: Option<&str>,
    fuzzy_days: i64,
) -> Option<u64> {
    pick_episode(episodes, target_sort, air_date, fuzzy_days, None)
        .map(|ep| ep.id)
}

/// Same matching logic as [`pick_episode_id`] but returns the whole episode so
/// callers that need the resolved `sort` (e.g. to check the user's watched
/// state) do not have to look it up a second time.
fn pick_episode<'a>(
    episodes: &'a [BangumiEpisode],
    target_sort: u32,
    air_date: Option<&str>,
    fuzzy_days: i64,
    same_day_rank: Option<usize>,
) -> Option<&'a BangumiEpisode> {
    if let Some(date) = air_date {
        let candidates: Vec<(i64, &BangumiEpisode)> = episodes
            .iter()
            .filter_map(|ep| {
                let diff = date_diff_days(ep.date.as_deref()?, date)?;
                (diff <= fuzzy_days).then_some((diff, ep))
            })
            .collect();

        if !candidates.is_empty() {
            let min_diff =
                candidates.iter().map(|(d, _)| *d).min().unwrap_or(i64::MAX);

            let mut group: Vec<&BangumiEpisode> = candidates
                .iter()
                .filter(|(d, _)| *d == min_diff)
                .map(|(_, ep)| *ep)
                .collect();
            group.sort_by(|a, b| a.sort.total_cmp(&b.sort));

            // Disambiguate same-day ties in priority order:
            // 1. Exact `sort` match (BGM continuous numbering).
            // 2. Exact `ep` match (season-local episode number on BGM).
            // 3. Local same-day ordinal `same_day_rank` among regular episodes.
            // 4. First episode in the tie group.
            let chosen = group
                .iter()
                .copied()
                .find(|ep| is_exact_sort(ep.sort, target_sort))
                .or_else(|| {
                    group.iter().copied().find(|ep| {
                        ep.ep > 0.0 && is_exact_sort(ep.ep, target_sort)
                    })
                })
                .or_else(|| {
                    let rank = same_day_rank?;
                    group
                        .iter()
                        .copied()
                        .filter(|ep| !is_special_or_recap(ep))
                        .nth(rank)
                })
                .or_else(|| group.first().copied());

            if let Some(ep) = chosen {
                // Tier 2: Single-Episode Drift Guard (单集跨周防漂移守护)
                // When single-episode drift step == 1.0 (i.e.
                // |ep.sort - target_sort| == 1.0), check if target_sort exists
                // in subject with date diff <= 7 days. If so, TMDB/server
                // shifted air date by 1 week (+1 or -1 week). Intercept!
                let is_step_one =
                    ((ep.sort - target_sort as f64).abs() - 1.0).abs() < 1e-4;
                if is_step_one {
                    let same_sort_ep = episodes.iter().find(|e| {
                        is_exact_sort(e.sort, target_sort)
                            && !is_special_or_recap(e)
                            && e.date
                                .as_deref()
                                .and_then(|d| date_diff_days(d, date))
                                .is_some_and(|diff| diff <= 7)
                    });
                    if let Some(same_sort_ep) = same_sort_ep {
                        let same_diff = same_sort_ep
                            .date
                            .as_deref()
                            .and_then(|d| date_diff_days(d, date))
                            .unwrap_or(0);
                        let drift_step = ep.sort - target_sort as f64;
                        debug!(
                            target_sort,
                            target_air_date = date,
                            drift_step,
                            skipped_ep_id = ep.id,
                            skipped_ep_sort = ep.sort,
                            same_sort_id = same_sort_ep.id,
                            same_sort_date =
                                same_sort_ep.date.as_deref().unwrap_or(""),
                            same_sort_diff = same_diff,
                            "bangumi: episode drift prevented — \
                             retained exact-sort episode within \
                             7-day weekly tolerance"
                        );
                        return Some(same_sort_ep);
                    }
                }

                if !is_exact_sort(ep.sort, target_sort) {
                    debug!(
                        target_sort,
                        target_air_date = date,
                        ep_id = ep.id,
                        ep_sort = ep.sort,
                        ep_air_date = ep.date.as_deref().unwrap_or(""),
                        date_diff_days = min_diff,
                        "bangumi: episode resolved by air_date \
                         (sort mismatch — nearest date used)"
                    );
                }
                return Some(ep);
            }
        } else {
            debug!(
                target_sort,
                target_air_date = date,
                fuzzy_days,
                "bangumi: no episodes within air_date window,                  fallback to sort"
            );
        }
    }
    // No air-date match: fall back to exact sort lookup.
    let ep = episodes
        .iter()
        .find(|ep| is_exact_sort(ep.sort, target_sort));
    match ep {
        Some(_) => {}
        None => {
            debug!(target_sort, "bangumi: episode not found");
        }
    }
    ep
}

/// Find the episode ID in a scraped page list whose air date is closest to
/// Normalise a title for exact comparison: trim, remove all whitespace,
/// fold fullwidth Latin punctuation (U+FF01–U+FF5E) to halfwidth ASCII,
/// and fold to lowercase. Handles both ASCII and CJK text.
///
/// The fullwidth→halfwidth step folds fullwidth punctuation (e.g. U+FF01 "!",
/// U+FF1F "?") to ASCII, so a title scraped from TMDB with fullwidth punctuation
/// compares equal to the same title scraped from bgm.tv with ASCII punctuation.
pub fn normalize_title(s: &str) -> String {
    s.trim()
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| {
            if ('\u{FF01}'..='\u{FF5E}').contains(&c) {
                char::from_u32(c as u32 - 0xFF01 + 0x0021).unwrap_or(c)
            } else {
                c
            }
        })
        .flat_map(char::to_lowercase)
        .collect()
}

// ── API client ────────────────────────────────────────────────────────────────

/// Bangumi (bgm.tv) REST API v0 client.
///
/// Constructed with a `base_url` so unit tests can point it at a mock server
/// without real network access. A `BgmReadCache` can be shared across multiple
/// `BangumiApi` instances (e.g. concurrent webhook handlers) to prevent
/// duplicate read requests. Pass `new_bgm_read_cache()` for a fresh cache.
pub struct BangumiApi {
    username: String,
    access_token: String,
    private: bool,
    base_url: String,
    http: reqwest::Client,
    /// Shared read-only JSON cache. User-private `/users/` endpoints are
    /// never stored here.
    cache: BgmReadCache,
    /// Local deviation (P1-4): how many times legacy fallback data has been
    /// served by this client (search hits, subject, episodes; cache hits
    /// included). Resolve snapshots this before/after, mirroring
    /// `TmdbClient::transient_error_count`, so a legacy intervention is
    /// detected even when the legacy-derived candidate/detail is later
    /// discarded or truncated from the pool.
    legacy_served: std::sync::atomic::AtomicUsize,
    /// Local deviation: per-instance (settlement-scoped) memo for
    /// user-episode-collection reads. Chunked backfill calls
    /// `get_user_eps_collection` once per 100-candidate chunk;
    /// without this the pagination repeated per chunk and total
    /// GETs grew quadratically in subject size (~100 GETs for a
    /// 1000-episode subject). Writes through this client update the
    /// memo in place, so later chunks and the Stage-7 check see
    /// this settlement's own marks without a refetch. A stale read
    /// here only causes an idempotent repeat PATCH. The subject
    /// collection is deliberately NOT memoized: a stale subject
    /// type could POST Watching over a Watched entry changed
    /// externally (or landed server-side despite a client-side
    /// timeout) mid-settlement, downgrading real collection state
    /// to save at most one GET per chunk.
    user_eps_memo: std::sync::Mutex<
        std::collections::HashMap<u64, HashMap<u64, EpCollectionState>>,
    >,
}

impl BangumiApi {
    /// The official bgm.tv API v0 base URL.
    pub const DEFAULT_BASE_URL: &'static str = "https://api.bgm.tv/v0";

    /// Page shown to regenerate a personal access token.
    pub const TOKEN_PAGE_URL: &'static str =
        "https://next.bgm.tv/demo/access-token";

    /// Filename for the persisted `series:season:episode → subject_id` cache.
    pub const SUBJECT_CACHE_FILE: &'static str = "bangumi_subjects.json";

    /// Filename for the persisted per-season history-backfill high-water cache.
    pub const BACKFILL_CACHE_FILE: &'static str = "bangumi_backfill.json";

    /// Create a new client with a shared `BgmReadCache`.
    ///
    /// `base_url` is normally [`Self::DEFAULT_BASE_URL`]. Pass the address of a
    /// local mock server in tests. `private` controls whether new collection
    /// entries are hidden from the user's public profile. Clone the same
    /// `BgmReadCache` across concurrent API instances to share the read cache.
    pub fn new(
        username: impl Into<String>,
        access_token: impl Into<String>,
        private: bool,
        base_url: impl Into<String>,
        cache: BgmReadCache,
        proxy: crate::SyncProxy,
    ) -> Result<Self> {
        let http = crate::build_http_client(
            std::time::Duration::from_secs(30),
            &proxy,
        )
        .map_err(SyncError::Http)?;
        Ok(Self {
            username: username.into(),
            access_token: access_token.into(),
            private,
            base_url: base_url.into(),
            http,
            cache,
            legacy_served: std::sync::atomic::AtomicUsize::new(0),
            user_eps_memo: std::sync::Mutex::new(
                std::collections::HashMap::new(),
            ),
        })
    }

    /// Verify the access token by calling `GET /me`, returning the
    /// account username from the response (`{"username": ...}`,
    /// `None` when the field is absent/not a non-empty string).
    ///
    /// Still called once per settlement; only the retry budget changes
    /// (local deviation P1-2, see `V0_FALLBACK_MAX_RETRIES`): a blackholed
    /// v0 now costs 1 request / at most ~30s instead of 6 / ~185s.
    /// Returning the username lets the legacy-intent gate bind the
    /// token to its actual account from this same response (local
    /// deviation v13) instead of paying a second request; the body
    /// is read via `read_status_only`, so it never reaches the log.
    pub async fn verify_token(&self) -> Result<Option<String>> {
        debug!(user = %self.username, "bangumi: GET /me (verify token)");
        let resp = crate::curl::send_logged_with_retries(
            DOMAIN,
            self.http
                .get(self.url(PATH_ME))
                .headers(self.auth_headers()),
            V0_FALLBACK_MAX_RETRIES,
        )
        .await?;
        let (status, body) =
            crate::curl::read_status_only(DOMAIN, resp).await?;
        let status = status.as_u16();
        if (200..300).contains(&status) {
            let username = serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| {
                    v.get("username")
                        .and_then(serde_json::Value::as_str)
                        .filter(|name| !name.is_empty())
                        .map(str::to_owned)
                });
            return Ok(username);
        }
        if status == 401 || status == 403 {
            return Err(SyncError::Unauthorized);
        }
        Err(SyncError::Api { status, body })
    }

    /// Local deviation (P1-4): legacy-fallback serves so far on this client.
    pub(crate) fn legacy_served_count(&self) -> usize {
        self.legacy_served
            .load(std::sync::atomic::Ordering::Acquire)
    }

    fn note_legacy_served(&self) {
        self.legacy_served
            .fetch_add(1, std::sync::atomic::Ordering::Release);
    }

    /// Verify the access token and that the authenticated account matches
    /// `expected_user` (either the bgm.tv username or numeric UID).
    ///
    /// Uses [`crate::curl::read_status_only`] so the `/me` payload (which may
    /// contain PII such as email) is never written to the log. Returns
    /// `Ok(false)` when the token is valid but belongs to a different account.
    ///
    /// Recorded residual: no production caller today (only tests).
    /// Retained as upstream shape so future ports stay a clean
    /// three-way merge; deleting it is a deliberate
    /// upstream-deviation decision, not an oversight.
    pub async fn verify_token_for_user(
        &self,
        expected_user: &str,
    ) -> Result<bool> {
        let expected = expected_user.trim();
        if expected.is_empty() {
            return Ok(false);
        }
        debug!(
            user = %self.username,
            "bangumi: GET /me (verify token owner)"
        );
        // Local deviation: zero-retry budget, like `verify_token`.
        let resp = crate::curl::send_logged_with_retries(
            DOMAIN,
            self.http
                .get(self.url(PATH_ME))
                .headers(self.auth_headers()),
            V0_FALLBACK_MAX_RETRIES,
        )
        .await?;
        let (status, body) =
            crate::curl::read_status_only(DOMAIN, resp).await?;
        let status_code = status.as_u16();
        if status_code == 401 || status_code == 403 {
            return Err(SyncError::Unauthorized);
        }
        if !(200..300).contains(&status_code) {
            return Err(SyncError::Api {
                status: status_code,
                body,
            });
        }
        let me: serde_json::Value =
            serde_json::from_str(&body).map_err(SyncError::Json)?;
        let username_matches = me
            .get("username")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|name| name.trim().eq_ignore_ascii_case(expected));
        let id_matches = match me.get("id") {
            Some(serde_json::Value::Number(n)) => {
                n.as_u64().is_some_and(|id| expected == id.to_string())
            }
            Some(serde_json::Value::String(s)) => s.trim() == expected,
            _ => false,
        };
        Ok(username_matches || id_matches)
    }

    fn url(&self, path: &str) -> String {
        format!("{}/{}", self.base_url.trim_end_matches('/'), path)
    }

    /// Base host URL without the trailing `/v0` prefix, used by legacy APIs.
    fn root_base_url(&self) -> String {
        let trimmed = self.base_url.trim_end_matches('/');
        trimmed.strip_suffix("/v0").unwrap_or(trimmed).to_owned()
    }

    fn auth_headers(&self) -> reqwest::header::HeaderMap {
        use reqwest::header::{
            ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue,
        };
        let mut map = HeaderMap::new();
        let _ =
            map.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let _ = map
            .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let val = format!("Bearer {}", self.access_token);
        if let Ok(v) = HeaderValue::from_str(&val) {
            let _ = map.insert(AUTHORIZATION, v);
        }
        map
    }

    // ── Subject & episode info ────────────────────────────────────────────────

    /// Fetch subject metadata by ID (Moka-cached).
    ///
    /// Falls back to unauthenticated legacy `GET /subject/{id}?responseGroup=large`
    /// only when the v0 request fails with a transient error.
    pub async fn get_subject(&self, subject_id: u64) -> Result<BangumiSubject> {
        let cache_key: Arc<str> = format!("subject:{subject_id}").into();
        if let Some(cached) = self.cache.get(&cache_key).await {
            return serde_json::from_value(cached).map_err(SyncError::Json);
        }
        let v0_res: Result<BangumiSubject> = async {
            let resp = crate::curl::send_logged_with_retries(
                DOMAIN,
                self.http
                    .get(self.url(&format!("{PATH_SUBJECTS}/{subject_id}")))
                    .headers(self.auth_headers()),
                V0_FALLBACK_MAX_RETRIES,
            )
            .await?;
            let val: serde_json::Value =
                crate::curl::json_logged(DOMAIN, resp).await?;
            let parsed: BangumiSubject =
                serde_json::from_value(val.clone()).map_err(SyncError::Json)?;
            self.cache.insert(cache_key, val).await;
            Ok(parsed)
        }
        .await;
        match v0_res {
            Ok(parsed) => Ok(parsed),
            Err(v0_err) if is_transient_v0_fallback_error(&v0_err) => {
                warn!(
                    subject_id,
                    "bangumi: v0 get_subject failed ({v0_err}), falling back \
                     to legacy GET /subject/{subject_id}?responseGroup=large"
                );
                match self.fetch_legacy_subject_large(subject_id).await {
                    Ok(legacy) => {
                        self.note_legacy_served();
                        Ok(legacy.into_subject())
                    }
                    Err(legacy_err) => {
                        warn!(
                            subject_id,
                            "bangumi: legacy subject fallback failed: \
                             {legacy_err}"
                        );
                        Err(v0_err)
                    }
                }
            }
            Err(e) => Err(e),
        }
    }

    /// Look up a cached subject title from the in-memory read cache without
    /// issuing any network requests.
    ///
    /// Prefers non-empty `name_cn`, falling back to non-empty `name`.
    pub async fn cached_subject_title(
        &self,
        subject_id: u64,
    ) -> Option<String> {
        let cache_key: Arc<str> = format!("subject:{subject_id}").into();
        let cached = self.cache.get(&cache_key).await?;
        let subject: BangumiSubject = serde_json::from_value(cached).ok()?;
        let name_cn = subject.name_cn.trim();
        if !name_cn.is_empty() {
            return Some(name_cn.to_owned());
        }
        let name = subject.name.trim();
        if name.is_empty() {
            None
        } else {
            Some(name.to_owned())
        }
    }

    /// Fetch all main episodes (type=0) for a subject (Moka-cached).
    ///
    /// Paginates automatically when `total > 100` so long-running series like
    /// One Piece / Detective Conan are fetched in full. Falls back to legacy
    /// `GET /subject/{id}?responseGroup=large` only on transient v0 errors
    /// (sharing the `legacy_subject_large:{id}` cache with `get_subject`).
    pub async fn get_episodes(
        &self,
        subject_id: u64,
    ) -> Result<BangumiEpisodeList> {
        let cache_key: Arc<str> = format!("episodes:{subject_id}").into();
        if let Some(cached) = self.cache.get(&cache_key).await {
            return serde_json::from_value(cached).map_err(SyncError::Json);
        }

        debug!(subject_id, "bangumi: GET /episodes");
        const LIMIT: u64 = 100;
        let v0_res: Result<BangumiEpisodeList> = async {
            let mut all_data: Vec<serde_json::Value> = Vec::new();
            let mut offset = 0u64;
            let mut total = 0u64;

            loop {
                let resp = crate::curl::send_logged_with_retries(
                    DOMAIN,
                    self.http
                        .get(self.url(PATH_EPISODES))
                        .headers(self.auth_headers())
                        .query(&[
                            ("subject_id", subject_id),
                            ("type", 0),
                            ("limit", LIMIT),
                            ("offset", offset),
                        ]),
                    V0_FALLBACK_MAX_RETRIES,
                )
                .await?;
                let page: serde_json::Value =
                    crate::curl::json_logged(DOMAIN, resp).await?;
                if offset == 0 {
                    total = page
                        .get("total")
                        .and_then(|v| v.as_u64())
                        .ok_or(SyncError::MissingField { field: "total" })?;
                }
                let items = page
                    .get("data")
                    .and_then(|d| d.as_array())
                    .ok_or(SyncError::MissingField { field: "data" })?;
                let fetched = items.len() as u64;
                all_data.extend(items.iter().cloned());
                offset += fetched;
                if offset >= total {
                    break;
                }
                if fetched == 0 {
                    return Err(SyncError::MissingField { field: "data" });
                }
            }

            let list_val =
                serde_json::json!({ "total": total, "data": all_data });
            let list: BangumiEpisodeList =
                serde_json::from_value(list_val.clone())
                    .map_err(SyncError::Json)?;
            // Local deviation: never pin an empty episode list in the
            // shared read cache. A transient HTTP 200 `total: 0` is
            // indistinguishable from a genuinely episode-less subject,
            // and caching it would serve that empty list as
            // authoritative, non-degraded data for the full TTL
            // (Stage 7 skips, NoMainEpisodes, unmatched judgments).
            // Re-fetching costs one request per settlement for truly
            // empty subjects; marking the result degraded instead
            // would need flag plumbing through every caller. Same
            // rule the v0/legacy search paths already apply.
            if !list.data.is_empty() {
                self.cache.insert(cache_key, list_val).await;
            }
            Ok(list)
        }
        .await;

        match v0_res {
            Ok(list) => Ok(list),
            Err(v0_err) if is_transient_v0_fallback_error(&v0_err) => {
                warn!(
                    subject_id,
                    "bangumi: v0 get_episodes failed ({v0_err}), falling back \
                     to legacy GET /subject/{subject_id}?responseGroup=large"
                );
                match self.fetch_legacy_subject_large(subject_id).await {
                    Ok(legacy) => {
                        self.note_legacy_served();
                        Ok(legacy.into_episode_list())
                    }
                    Err(legacy_err) => {
                        warn!(
                            subject_id,
                            "bangumi: legacy episodes fallback failed: \
                             {legacy_err}"
                        );
                        Err(v0_err)
                    }
                }
            }
            Err(e) => Err(e),
        }
    }

    /// Fetch legacy `GET /subject/{id}?responseGroup=large` (Moka-cached under
    /// `legacy_subject_large:{id}`). Shared between `get_subject` and
    /// `get_episodes` fallback without touching v0 cache keys.
    async fn fetch_legacy_subject_large(
        &self,
        subject_id: u64,
    ) -> Result<LegacySubjectLarge> {
        let cache_key: Arc<str> =
            format!("legacy_subject_large:{subject_id}").into();
        if let Some(cached) = self.cache.get(&cache_key).await {
            return serde_json::from_value(cached).map_err(SyncError::Json);
        }

        let url = format!(
            "{}/{PATH_LEGACY_SUBJECT}/{subject_id}",
            self.root_base_url()
        );
        let resp = crate::curl::send_logged_with_retries(
            DOMAIN,
            self.http
                .get(&url)
                .headers(self.anon_headers())
                .query(&[("responseGroup", "large")]),
            LEGACY_FALLBACK_MAX_RETRIES,
        )
        .await?;
        let val: serde_json::Value =
            crate::curl::json_logged(DOMAIN, resp).await?;
        // Legacy API reports missing subjects as HTTP 200 with `code: 404`.
        if val.get("code").and_then(serde_json::Value::as_u64) == Some(404) {
            return Err(SyncError::Api {
                status: 404,
                body: val.to_string(),
            });
        }
        if val.get("id").and_then(serde_json::Value::as_u64).is_none() {
            return Err(SyncError::MissingField { field: "id" });
        }
        if val
            .get("eps")
            .and_then(serde_json::Value::as_array)
            .is_none()
        {
            return Err(SyncError::MissingField { field: "eps" });
        }
        let parsed: LegacySubjectLarge =
            serde_json::from_value(val.clone()).map_err(SyncError::Json)?;
        self.cache.insert(cache_key, val).await;
        Ok(parsed)
    }

    /// Fetch subjects related to `subject_id` (sequel/prequel/alternate, Moka-cached).
    ///
    /// Local deviation (P1-3): no legacy endpoint exists for relations, but
    /// the retry budget still aligns with the other v0 reads
    /// (`V0_FALLBACK_MAX_RETRIES` = 0): a blackhole costs 1 request /
    /// at most ~30s per node instead of 6 / ~185s, and a transient failure
    /// after a legacy intervention degrades to root-only judgment in
    /// resolve instead of aborting the whole chain (see
    /// `resolve_by_web_scrape_with_context_outcome`).
    pub async fn get_related_subjects(
        &self,
        subject_id: u64,
    ) -> Result<Vec<BangumiRelated>> {
        let cache_key: Arc<str> = format!("related:{subject_id}").into();
        if let Some(cached) = self.cache.get(&cache_key).await {
            return serde_json::from_value(cached).map_err(SyncError::Json);
        }
        let resp = crate::curl::send_logged_with_retries(
            DOMAIN,
            self.http
                .get(
                    self.url(&format!("{PATH_SUBJECTS}/{subject_id}/subjects")),
                )
                .headers(self.auth_headers()),
            V0_FALLBACK_MAX_RETRIES,
        )
        .await?;
        let val: serde_json::Value =
            crate::curl::json_logged(DOMAIN, resp).await?;
        let parsed: Vec<BangumiRelated> =
            serde_json::from_value(val.clone()).map_err(SyncError::Json)?;
        // Local deviation: never pin an empty related list (see
        // `get_episodes`). A cached `[]` would truncate every sequel
        // chain to root-only while still counting as non-degraded, so
        // the wrong judgment could be negative-cached/persisted.
        if !parsed.is_empty() {
            self.cache.insert(cache_key, val).await;
        }
        Ok(parsed)
    }

    /// Fetch [`bangumi_web::SubjectDetail`] for one subject using the JSON API.
    ///
    /// Delegates to the cached `get_subject` and `get_episodes` calls so
    /// concurrent requests for the same subject are served from the Moka cache.
    /// Propagates network/API errors instead of swallowing them as missing.
    pub(crate) async fn fetch_subject_detail_api(
        &self,
        subject_id: u64,
    ) -> Result<crate::bangumi_web::SubjectDetail> {
        use crate::bangumi_web::{EpEntry, SubjectDetail};

        let subject = self.get_subject(subject_id).await?;
        let start_date = subject.date.clone();
        let (name, name_jp) = if subject.name_cn.is_empty() {
            (subject.name.clone(), None)
        } else {
            (subject.name_cn.clone(), Some(subject.name.clone()))
        };

        let ep_list = self.get_episodes(subject_id).await.inspect_err(|e| {
            debug!(subject_id, "bangumi: detail fetch episodes failed: {e}");
        })?;

        let mut episodes: Vec<EpEntry> = ep_list
            .data
            .iter()
            .map(|e| {
                let title = if !e.name_cn.is_empty() {
                    e.name_cn.clone()
                } else {
                    e.name.clone()
                };
                EpEntry {
                    sort: e.sort as u32,
                    title,
                    airdate: e.date.clone(),
                }
            })
            .collect();

        episodes.sort_by_key(|e| e.sort);
        let ep_range = crate::bangumi_web::ep_range(&episodes);

        debug!(
            subject_id,
            start_date = start_date.as_deref().unwrap_or(""),
            ep_count = episodes.len(),
            ep_range = ?ep_range,
            "bangumi: detail_fetch_api"
        );

        Ok(SubjectDetail {
            subject_id,
            // Local deviation (P1-4): either half served by legacy marks
            // the whole detail degraded.
            from_legacy: subject.from_legacy || ep_list.from_legacy,
            name,
            name_jp,
            start_date,
            episodes,
            ep_range,
        })
    }

    // ── User collection ───────────────────────────────────────────────────────

    /// Get the user's collection entry for a subject, or `None` if uncollected.
    pub async fn get_subject_collection(
        &self,
        subject_id: u64,
    ) -> Result<Option<serde_json::Value>> {
        debug!(
            subject_id,
            user = %self.username,
            "bangumi: GET subject collection"
        );
        // Local deviation (P1-3): user-collection reads/writes share
        // the 0-retry budget of v0 reads; next settlement retries.
        let resp = crate::curl::send_logged_with_retries(
            DOMAIN,
            self.http
                .get(self.url(&format!(
                    "users/{}/collections/{}",
                    self.username, subject_id
                )))
                .headers(self.auth_headers()),
            0,
        )
        .await?;
        let (status, body) = crate::curl::read_logged(DOMAIN, resp).await?;
        match status.as_u16() {
            404 => Ok(None),
            200 => {
                Ok(Some(serde_json::from_str(&body).map_err(SyncError::Json)?))
            }
            status => Err(SyncError::Api { status, body }),
        }
    }

    /// Add or update the user's collection entry for a subject.
    pub async fn add_collection_subject(
        &self,
        subject_id: u64,
        state: CollectionState,
    ) -> Result<()> {
        debug!(
            subject_id,
            state = state as u8,
            private = self.private,
            "bangumi: POST add/update collection"
        );
        let body = serde_json::json!({
            "type":    state as u8,
            "private": self.private,
        });
        let resp = crate::curl::send_logged_with_retries(
            DOMAIN,
            self.http
                .post(self.url(&format!("users/-/collections/{subject_id}")))
                .headers(self.auth_headers())
                .json(&body),
            0,
        )
        .await?;
        let (status, body) = crate::curl::read_logged(DOMAIN, resp).await?;
        if status.is_success() {
            return Ok(());
        }
        Err(SyncError::Api {
            status: status.as_u16(),
            body,
        })
    }

    /// Ensure the subject sits in the user's collection, adding it as
    /// `Watching` when absent.
    pub async fn ensure_collected_watching(
        &self,
        subject_id: u64,
    ) -> Result<()> {
        if self.get_subject_collection(subject_id).await?.is_none() {
            info!(
                "bangumi: subject {subject_id} not collected, \
                 adding as Watching"
            );
            self.add_collection_subject(subject_id, CollectionState::Watching)
                .await?;
        }
        Ok(())
    }

    /// Mark one or more episodes of a subject as watched.
    pub async fn mark_episodes_watched(
        &self,
        subject_id: u64,
        ep_ids: &[u64],
    ) -> Result<()> {
        if ep_ids.is_empty() {
            return Ok(());
        }
        debug!(
            subject_id,
            ep_ids = ?ep_ids,
            "bangumi: marking episodes watched"
        );

        // BGM's PATCH endpoint rejects payloads with more than 100 episode IDs.
        // Split into chunks and send sequentially; first error aborts the loop.
        const PATCH_CHUNK: usize = 100;
        for chunk in ep_ids.chunks(PATCH_CHUNK) {
            let body = serde_json::json!({
                "episode_id": chunk,
                "type":        CollectionState::Watched as u8,
            });
            let resp = crate::curl::send_logged_with_retries(
                DOMAIN,
                self.http
                    .patch(self.url(&format!(
                        "users/-/collections/{subject_id}/episodes"
                    )))
                    .headers(self.auth_headers())
                    .json(&body),
                0,
            )
            .await?;
            let (status, text) = crate::curl::read_logged(DOMAIN, resp).await?;
            if !status.is_success() {
                return Err(SyncError::Api {
                    status: status.as_u16(),
                    body: text,
                });
            }
            if let Some(map) = self
                .user_eps_memo
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_mut(&subject_id)
            {
                // Local deviation: episodes absent from the fetched
                // collection get a synthetic entry so Stage-7's
                // watched_count and the already-watched skip see this
                // client's own PATCH. Only `watched` is valid on a
                // synthetic entry — `sort: 0.0` / `airdate: None` are
                // placeholders, not server data; consumers must not
                // read them (pinned by
                // user_collection_reads_memoized_per_client).
                for &ep_id in chunk {
                    map.entry(ep_id)
                        .or_insert(EpCollectionState {
                            ep_id,
                            sort: 0.0,
                            watched: true,
                            airdate: None,
                        })
                        .watched = true;
                }
            }
        }
        Ok(())
    }

    /// Return a map of `ep_id → EpCollectionState` for a subject.
    ///
    /// Local deviation (P1-7): upstream made one unpaginated request
    /// (server-default page size, silently truncating long subjects)
    /// and keyed the map by `sort as u64`, collapsing fractional sorts
    /// (6.5 onto 6) so one episode's watched state overwrote the
    /// other's. This paginates with `limit`/`offset` against the
    /// response `total` (same shape as `get_episodes`), keys by the
    /// episode's own `id`, and treats a missing/non-array `data`, a
    /// missing `total`, a page that ends before `total` is reached, or
    /// exceeding the page cap as an error — never an empty/partial
    /// success, which callers would read as "nothing watched yet"
    /// (Stage 7 completion check, backfill already-watched skip).
    /// Entries with `ep == 0` (specials without a main-episode number,
    /// as before) or without a usable episode `id` (cannot be keyed or
    /// marked) are skipped; they still count toward `total`/offset.
    pub async fn get_user_eps_collection(
        &self,
        subject_id: u64,
    ) -> Result<HashMap<u64, EpCollectionState>> {
        if let Some(hit) = self
            .user_eps_memo
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&subject_id)
        {
            return Ok(hit.clone());
        }
        const LIMIT: u64 = 100;
        /// Page cap: at most 100 * 100 = 10,000 collection entries.
        /// Beyond that the result would be partial, so it errors
        /// instead (see above).
        const MAX_PAGES: u64 = 100;

        let mut map = HashMap::new();
        let mut offset = 0u64;
        let mut pages = 0u64;
        // Local deviation (P2-6): duplicate-page detection. A server
        // or proxy ignoring `offset` repeats page 1; without this the
        // loop reached `total` by counting the same page repeatedly
        // and returned a silently partial map as Ok — the exact
        // failure pagination was added to eliminate.
        let mut seen_ep_ids = std::collections::HashSet::new();
        let mut prev_first_ep_id: Option<u64> = None;
        let mut unusable_entries = 0u64;
        loop {
            pages += 1;
            let resp = crate::curl::send_logged_with_retries(
                DOMAIN,
                self.http
                    .get(self.url(&format!(
                        "users/-/collections/{subject_id}/episodes"
                    )))
                    .headers(self.auth_headers())
                    .query(&[("limit", LIMIT), ("offset", offset)]),
                0,
            )
            .await?;
            let raw: serde_json::Value =
                crate::curl::json_logged(DOMAIN, resp).await?;
            // `total` is required on every page and the latest value
            // wins, so a collection growing/shrinking mid-fetch still
            // terminates against a current bound (bounded by MAX_PAGES).
            let total = raw
                .get("total")
                .and_then(|v| v.as_u64())
                .ok_or(SyncError::MissingField { field: "total" })?;
            let arr = raw
                .get("data")
                .and_then(|d| d.as_array())
                .ok_or(SyncError::MissingField { field: "data" })?;
            let fetched = arr.len() as u64;
            let first_ep_id = arr.iter().find_map(|item| {
                item.get("episode")
                    .and_then(|e| e.get("id"))
                    .and_then(|i| i.as_u64())
                    .filter(|id| *id != 0)
            });
            let repeated_first_id = pages > 1
                && first_ep_id.is_some()
                && first_ep_id == prev_first_ep_id;
            prev_first_ep_id = first_ep_id;
            let mut new_ep_ids = 0u64;
            let mut usable_ep_ids = 0u64;
            for item in arr {
                let ep = item.get("episode");
                let ep_id = ep
                    .and_then(|e| e.get("id"))
                    .and_then(|i| i.as_u64())
                    .unwrap_or(0);
                // Count progress toward total on raw ids, including
                // specials skipped below, so a page of ep==0 entries
                // is not mistaken for a repeated page (P2-6).
                if ep_id == 0 {
                    unusable_entries += 1;
                } else {
                    usable_ep_ids += 1;
                    if seen_ep_ids.insert(ep_id) {
                        new_ep_ids += 1;
                    }
                }
                let ep_num = ep
                    .and_then(|e| e.get("ep"))
                    .and_then(|e| e.as_f64())
                    .unwrap_or(0.0);
                if ep_num == 0.0 || ep_id == 0 {
                    continue;
                }
                let sort = ep
                    .and_then(|e| e.get("sort"))
                    .and_then(|s| s.as_f64())
                    .unwrap_or(0.0);
                let watched = item
                    .get("type")
                    .and_then(|t| t.as_u64())
                    .map(|t| t == 2)
                    .unwrap_or(false);
                let airdate = ep
                    .and_then(|e| e.get("date").or_else(|| e.get("airdate")))
                    .and_then(|d| d.as_str())
                    .map(str::to_owned);
                map.insert(
                    ep_id,
                    EpCollectionState {
                        ep_id,
                        sort,
                        watched,
                        airdate,
                    },
                );
            }
            // Local deviation (P2-6 precision): repeated-page errors
            // require corroboration, not a single repeated id — a
            // legitimately duplicated ep_id at a page head (or a page
            // of unusable ids) must not hard-block the subject. Error
            // only on essentially no progress: first id repeats and
            // new ids are a small fraction, or no new usable id at
            // all while more remain. Tradeoff: >90% shifted overlap
            // caught here; smaller partial overlaps by the terminal
            // unique-count check below.
            if fetched > 0
                && usable_ep_ids > 0
                && offset + fetched < total
                && (new_ep_ids == 0
                    || (repeated_first_id && new_ep_ids * 10 <= fetched))
            {
                return Err(SyncError::Api {
                    status: 200,
                    body: format!(
                        "bangumi episode collection {subject_id} \
                         pagination repeated page at offset {offset}"
                    ),
                });
            }
            offset += fetched;
            if offset >= total {
                // Terminal unique-count check (P2-6 precision): a
                // partial overlap (tail repeating an earlier
                // non-adjacent window) reaches total by raw count
                // with too few unique ids. Allow small legit
                // duplicates (2% of total, at least 2); beyond, error.
                let accounted = seen_ep_ids.len() as u64 + unusable_entries;
                let allowance = (total / 50).max(2);
                if accounted + allowance < total {
                    return Err(SyncError::Api {
                        status: 200,
                        body: format!(
                            "bangumi episode collection {subject_id} \
                             pagination partial overlap: {accounted} unique \
                             of total {total}"
                        ),
                    });
                }
                self.user_eps_memo
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(subject_id, map.clone());
                return Ok(map);
            }
            if fetched == 0 {
                // Empty page before reaching `total`: truncated or
                // inconsistent response, not a complete collection.
                return Err(SyncError::MissingField { field: "data" });
            }
            if pages >= MAX_PAGES {
                return Err(SyncError::Api {
                    status: 200,
                    body: format!(
                        "bangumi episode collection {subject_id} exceeds {} entries (total {total})",
                        MAX_PAGES * LIMIT
                    ),
                });
            }
        }
    }

    /// Stage 7: if `auto_mark_subject_watched` is enabled, check whether every
    /// main episode (type=0) for `subject_id` is now marked Watched, and if so
    /// upgrade the subject's collection state from Watching (3) to Watched (2).
    ///
    /// Silently returns `Ok(())` when not all episodes are watched yet; only
    /// errors on actual API failures so transient mismatches never abort the
    /// surrounding sync.  Must be called **after** all PATCH requests for the
    /// current sync cycle have completed.
    /// Stage 7, suppressed for a degraded (legacy-judged) resolution:
    /// upgrading the collection to Watched solidifies a subject identity
    /// that has not been confirmed against v0, and a later v0 recovery
    /// cannot un-upgrade the wrong subject. Episode marking for this
    /// settlement still proceeds; the upgrade waits for a non-degraded
    /// settlement (Local deviation: degraded sibling guard).
    pub async fn maybe_mark_subject_watched_unless_degraded(
        &self,
        subject_id: u64,
        degraded: bool,
    ) -> Result<()> {
        if degraded {
            debug!(
                subject_id,
                "bangumi: Stage7 — degraded resolution, skip Watched upgrade"
            );
            return Ok(());
        }
        self.maybe_mark_subject_watched(subject_id).await
    }

    pub async fn maybe_mark_subject_watched(
        &self,
        subject_id: u64,
    ) -> Result<()> {
        let ep_list = self.get_episodes(subject_id).await?;
        if ep_list.from_legacy {
            debug!(
                subject_id,
                "bangumi: Stage7 — legacy episode list fallback may be \
                 incomplete, skip"
            );
            return Ok(());
        }
        let total_main = ep_list.data.len();
        if total_main == 0 {
            debug!(subject_id, "bangumi: Stage7 — no main episodes, skip");
            return Ok(());
        }

        let user_eps = self.get_user_eps_collection(subject_id).await?;
        let watched_count = user_eps.values().filter(|e| e.watched).count();

        debug!(
            subject_id,
            total_main, watched_count, "bangumi: Stage7 — checking completion"
        );

        if watched_count < total_main {
            return Ok(());
        }

        info!(
            subject_id,
            total_main,
            "bangumi: all main episodes watched — \
             upgrading subject to Watched (2)"
        );
        self.add_collection_subject(subject_id, CollectionState::Watched)
            .await
    }

    /// Build headers without the Authorization token.
    ///
    /// Required for the v0 search endpoint which rejects authenticated requests
    /// with 400 / empty results on some server-side paths.
    fn anon_headers(&self) -> reqwest::header::HeaderMap {
        use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderValue};
        let mut map = HeaderMap::new();
        let _ =
            map.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let _ = map
            .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        map
    }

    /// Search subjects via the BGM JSON v0 API (Moka-cached).
    ///
    /// Authorization header is intentionally omitted — the v0 search endpoint
    /// can return 400 or empty results when a user token is present.
    /// `air_date_from` / `air_date_to` bound the subject air date to a closed
    /// window (`air_date >= from` and `air_date <= to`) so subjects outside the
    /// premiere window are excluded up front. Either bound may be `None`.
    pub(crate) async fn search_subjects_api(
        &self,
        keyword: &str,
        all_keywords: &[&str],
        limit: u32,
        air_date_from: Option<&str>,
        air_date_to: Option<&str>,
    ) -> Result<Vec<crate::bangumi_web::SubjectCandidate>> {
        use crate::bangumi_web::{SubjectCandidate, base_match_score};

        let cache_key: Arc<str> = format!(
            "search:{}:{}:{}:{}",
            keyword.trim(),
            limit,
            air_date_from.unwrap_or("none"),
            air_date_to.unwrap_or("none")
        )
        .into();

        #[derive(serde::Deserialize)]
        struct Rating {
            #[serde(default)]
            score: f64,
        }

        #[derive(serde::Deserialize)]
        struct Entry {
            id: u64,
            #[serde(default, deserialize_with = "deserialize_null_string")]
            name: String,
            #[serde(default, deserialize_with = "deserialize_null_string")]
            name_cn: String,
            /// Subject rank — absent (`null`) on unreleased / unrated entries.
            rank: Option<u32>,
            /// BGM rating object — absent on unreleased entries.
            rating: Option<Rating>,
            /// Air date string (YYYY-MM-DD) used for the "rare new anime"
            /// exception when rank/score are both missing.
            #[serde(rename = "date")]
            air_date: Option<String>,
        }

        let entries: Vec<Entry> = if let Some(cached) =
            self.cache.get(&cache_key).await
        {
            let data_val = cached
                .get("data")
                .ok_or(SyncError::MissingField { field: "data" })?;
            serde_json::from_value(data_val.clone()).inspect_err(|e| {
                debug!(
                    keyword,
                    "bangumi: api_search cached data parse failed: {e}"
                );
            })?
        } else {
            let v0_res: Result<Vec<Entry>> = async {
                // V0 search path — url() already includes the /v0 prefix.
                let url = format!(
                    "{}/{PATH_SEARCH_SUBJECTS}?limit={limit}&offset=0",
                    self.base_url.trim_end_matches('/')
                );
                // Deliberately omit `sort` — BGM defaults to match ranking.
                let mut air_date: Vec<String> = Vec::new();
                if let Some(from) = air_date_from {
                    air_date.push(format!(">={from}"));
                }
                if let Some(to) = air_date_to {
                    air_date.push(format!("<={to}"));
                }
                let body = if air_date.is_empty() {
                    serde_json::json!({
                        "keyword": keyword.trim(),
                        "filter": { "type": [2], "nsfw": true }
                    })
                } else {
                    serde_json::json!({
                        "keyword": keyword.trim(),
                        "filter": {
                            "type": [2],
                            "nsfw": true,
                            "air_date": air_date
                        }
                    })
                };

                // No auth header: v0 search rejects tokens with 400.
                // `0` retries before switching immediately to legacy search on
                // transient v0 failures.
                let resp = crate::curl::send_logged_with_retries(
                    DOMAIN,
                    self.http
                        .post(&url)
                        .headers(self.anon_headers())
                        .json(&body),
                    V0_FALLBACK_MAX_RETRIES,
                )
                .await
                .inspect_err(|e| {
                    debug!(keyword, "bangumi: api_search failed: {e}");
                })?;
                let val: serde_json::Value =
                    crate::curl::json_logged(DOMAIN, resp).await?;
                // Validate `data` before inserting into the shared cache so a
                // malformed HTTP 200 payload is never cached as empty.
                let data_val = val
                    .get("data")
                    .ok_or(SyncError::MissingField { field: "data" })?;
                let parsed: Vec<Entry> = serde_json::from_value(
                    data_val.clone(),
                )
                .inspect_err(|e| {
                    debug!(
                        keyword,
                        "bangumi: api_search data parse failed: {e}"
                    );
                })?;
                // Skip caching valid empty results so a transient HTTP 200
                // `data: []` response cannot poison consecutive episode syncs
                // for the full 10-minute TTL of the shared cache.
                if !parsed.is_empty() {
                    self.cache.insert(cache_key, val).await;
                }
                Ok(parsed)
            }
            .await;

            match v0_res {
                Ok(parsed) => parsed,
                Err(v0_err) if is_transient_v0_fallback_error(&v0_err) => {
                    warn!(
                        keyword,
                        "bangumi: v0 search failed ({v0_err}), falling back \
                         to legacy GET /search/subject"
                    );
                    return match self
                        .search_subjects_legacy_fallback(
                            keyword,
                            all_keywords,
                            air_date_from,
                            air_date_to,
                        )
                        .await
                    {
                        Ok(hits) if !hits.is_empty() => {
                            // Local deviation (P1-4).
                            self.note_legacy_served();
                            Ok(hits)
                        }
                        Ok(_) => {
                            warn!(
                                keyword,
                                "bangumi: legacy search fallback yielded no \
                                 qualifying candidate; returning original v0 \
                                 error"
                            );
                            Err(v0_err)
                        }
                        Err(legacy_err) => {
                            warn!(
                                keyword,
                                "bangumi: legacy search fallback failed: \
                                 {legacy_err}"
                            );
                            Err(v0_err)
                        }
                    };
                }
                Err(e) => return Err(e),
            }
        };

        // Today as UNIX-days converted to a YYYY-MM-DD string; used to pass
        // the "rare new anime" exception for entries without rank or score.
        let today = current_utc_date();

        let candidates: Vec<SubjectCandidate> = entries
            .into_iter()
            .filter_map(|e| {
                let (name, name_jp) = if e.name_cn.is_empty() {
                    (e.name.clone(), None)
                } else {
                    (e.name_cn.clone(), Some(e.name.clone()))
                };
                let sim = all_keywords
                    .iter()
                    .map(|k| {
                        base_match_score(
                            k,
                            &name,
                            name_jp.as_deref().unwrap_or(""),
                        )
                    })
                    .fold(0.0_f64, f64::max);
                // Stage 2.2: filter out unreleased "satellite projects".
                let has_rank = e.rank.is_some();
                let has_score =
                    e.rating.as_ref().is_some_and(|r| r.score > 0.0);
                if !passes_unreleased_filter(
                    has_rank,
                    has_score,
                    e.air_date.as_deref(),
                    today.as_deref(),
                    sim,
                ) {
                    debug!(
                        subject_id = e.id,
                        name = %name,
                        air_date = ?e.air_date,
                        sim,
                        "bangumi: api_candidate_dropped (no rank/score)"
                    );
                    return None;
                }
                debug!(
                    subject_id = e.id,
                    name = %name,
                    score = sim,
                    "bangumi: api_candidate_kept"
                );
                Some(SubjectCandidate {
                    subject_id: e.id,
                    from_legacy: false,
                    name,
                    name_jp,
                })
            })
            .collect();

        debug!(
            keyword,
            hits = candidates.len(),
            air_date_from = air_date_from.unwrap_or("none"),
            "bangumi: api_search"
        );
        Ok(candidates)
    }

    /// Outage-only fallback search via legacy `GET /search/subject/{kw}`.
    ///
    /// Never called when v0 returns a valid empty result. Applies unreleased
    /// filtering, local closed `air_date` window filtering (when bounded),
    /// `base_match_score >= 0.5` against the current keyword only, deterministic
    /// ranking, and returns at most the single top candidate (no deferred pool).
    async fn search_subjects_legacy_fallback(
        &self,
        keyword: &str,
        all_keywords: &[&str],
        air_date_from: Option<&str>,
        air_date_to: Option<&str>,
    ) -> Result<Vec<crate::bangumi_web::SubjectCandidate>> {
        use crate::bangumi_web::{
            BANGUMI_ROOT_MIN_SCORE, SubjectCandidate, base_match_score,
            title_similarity,
        };

        let kw = keyword.trim();
        if kw.is_empty() {
            return Ok(Vec::new());
        }

        let cache_key: Arc<str> = format!("legacy_search:{kw}").into();
        let entries: Vec<LegacySearchEntry> = if let Some(cached) =
            self.cache.get(&cache_key).await
        {
            let list_val = cached
                .get("list")
                .ok_or(SyncError::MissingField { field: "list" })?;
            serde_json::from_value(list_val.clone()).map_err(SyncError::Json)?
        } else {
            let mut url = url::Url::parse(&format!(
                "{}/{PATH_LEGACY_SEARCH}",
                self.root_base_url()
            ))
            .map_err(|_| SyncError::MissingField { field: "url" })?;
            {
                let mut segs = url
                    .path_segments_mut()
                    .map_err(|()| SyncError::MissingField { field: "url" })?;
                let _ = segs.push(kw);
            }
            url.query_pairs_mut()
                .append_pair("type", "2")
                .append_pair("responseGroup", "large")
                .append_pair("max_results", LEGACY_SEARCH_MAX_RESULTS);

            let resp = crate::curl::send_logged_with_retries(
                DOMAIN,
                self.http.get(url).headers(self.anon_headers()),
                LEGACY_FALLBACK_MAX_RETRIES,
            )
            .await?;
            let val: serde_json::Value =
                crate::curl::json_logged(DOMAIN, resp).await?;
            // Live API reports zero hits (and `%2F` path segments) as
            // HTTP 200 with `{ "code": 404, "error": "Not Found" }`.
            if val.get("code").and_then(serde_json::Value::as_u64) == Some(404)
            {
                debug!(
                    keyword = kw,
                    "bangumi: legacy_search returned code=404 (no hits)"
                );
                return Ok(Vec::new());
            }
            let list_val = val
                .get("list")
                .ok_or(SyncError::MissingField { field: "list" })?;
            if !list_val.is_array() {
                return Err(SyncError::MissingField { field: "list" });
            }
            let parsed: Vec<LegacySearchEntry> =
                serde_json::from_value(list_val.clone())
                    .map_err(SyncError::Json)?;
            // Skip caching valid empty lists, matching v0 `search_subjects_api`,
            // so a transient empty response cannot poison consecutive episode
            // syncs for the full 10-minute TTL.
            if !parsed.is_empty() {
                self.cache.insert(cache_key, val).await;
            }
            parsed
        };

        let today = current_utc_date();
        let windowed = air_date_from.is_some() || air_date_to.is_some();
        let from_days = air_date_from.and_then(date_to_days);
        let to_days = air_date_to.and_then(date_to_days);
        let window_center = match (from_days, to_days) {
            (Some(f), Some(t)) => Some((f + t) / 2),
            (Some(f), None) => Some(f),
            (None, Some(t)) => Some(t),
            (None, None) => None,
        };

        struct RankedLegacy {
            kw_score: f64,
            kw_title_sim: f64,
            has_rank: bool,
            tie_days: i64,
            orig_idx: usize,
            candidate: SubjectCandidate,
        }

        let mut ranked: Vec<RankedLegacy> = Vec::new();
        for (orig_idx, e) in entries.into_iter().enumerate() {
            if e.subject_type.is_some_and(|t| t != 2) {
                continue;
            }
            let (name, name_jp) = if e.name_cn.is_empty() {
                (e.name.clone(), None)
            } else {
                (e.name_cn.clone(), Some(e.name.clone()))
            };
            let name_jp_str = name_jp.as_deref().unwrap_or("");
            let air_date = non_empty_trimmed(e.air_date);

            let all_kw_sim = all_keywords
                .iter()
                .map(|k| base_match_score(k, &name, name_jp_str))
                .fold(0.0_f64, f64::max);
            let has_rank = e.rank.is_some();
            let has_score = e.rating.as_ref().is_some_and(|r| r.score > 0.0);
            if !passes_unreleased_filter(
                has_rank,
                has_score,
                air_date.as_deref(),
                today.as_deref(),
                all_kw_sim,
            ) {
                continue;
            }

            let ad_days = air_date.as_deref().and_then(date_to_days);
            if windowed {
                let Some(d) = ad_days else {
                    continue;
                };
                if let Some(f) = from_days
                    && d < f
                {
                    continue;
                }
                if let Some(t) = to_days
                    && d > t
                {
                    continue;
                }
            }

            let kw_score = base_match_score(kw, &name, name_jp_str);
            if kw_score < BANGUMI_ROOT_MIN_SCORE {
                continue;
            }
            let kw_title_sim = title_similarity(kw, &name)
                .max(title_similarity(kw, name_jp_str));
            let tie_days = if windowed {
                match (ad_days, window_center) {
                    (Some(d), Some(c)) => (d - c).abs(),
                    _ => i64::MAX,
                }
            } else {
                ad_days.unwrap_or(i64::MAX)
            };

            ranked.push(RankedLegacy {
                kw_score,
                kw_title_sim,
                has_rank,
                tie_days,
                orig_idx,
                candidate: SubjectCandidate {
                    subject_id: e.id,
                    // Local deviation (P1-4).
                    from_legacy: true,
                    name,
                    name_jp,
                },
            });
        }

        ranked.sort_by(|a, b| {
            b.kw_score
                .total_cmp(&a.kw_score)
                .then_with(|| b.kw_title_sim.total_cmp(&a.kw_title_sim))
                .then_with(|| b.has_rank.cmp(&a.has_rank))
                .then_with(|| a.tie_days.cmp(&b.tie_days))
                .then_with(|| a.orig_idx.cmp(&b.orig_idx))
        });

        let winner: Vec<SubjectCandidate> =
            ranked.into_iter().take(1).map(|r| r.candidate).collect();
        debug!(
            keyword = kw,
            hits = winner.len(),
            windowed,
            air_date_from = air_date_from.unwrap_or("none"),
            "bangumi: legacy_search"
        );
        Ok(winner)
    }
}

// ── Web-scrape resolution algorithm ────────────────────────────────────────────

/// Bundles all parameters for [`resolve_by_web_scrape_with_chain`].
pub struct WebScrapeReq<'a> {
    pub series: &'a str,
    /// Primary search keywords (deduplicated original_title + series_name).
    pub keywords: &'a [&'a str],
    /// TMDB alternative titles — used for tie-breaking when multiple subjects
    /// share the same `start_date` distance.
    pub alt_titles: &'a [String],
    /// The series' first air date (`"YYYY-MM-DD"` or ISO timestamp).
    ///
    /// Used **only** as the centre of the search window (`± 2 days`, widened to
    /// `± 15 days` on the fuzzy retry). Anchoring the filter on the franchise's
    /// premiere — rather than the current season's premiere — keeps the
    /// franchise's earliest subject in the candidate pool, from which the
    /// relation chain expands to the other seasons. Falls back to
    /// `season_premiere_date` when `None`.
    pub search_floor_date: Option<&'a str>,
    /// Air date of the first episode of this season (`"YYYY-MM-DD"`).
    ///
    /// Used as the reference point for ranking BGM subjects by start_date
    /// proximity, and as the search floor when `search_floor_date` is `None`.
    pub season_premiere_date: Option<&'a str>,
    /// Air date of the specific episode being marked (`"YYYY-MM-DD"` or ISO
    /// timestamp). When present, subject selection validates that the chosen
    /// subject's episode list contains an episode within ±2 days of this date;
    /// candidates that don't are skipped. When `None` selection falls back to
    /// start_date / title scoring only.
    pub episode_air_date: Option<&'a str>,
}

/// Result of collecting candidates for one search stage.
struct CollectedStage {
    /// Loaded candidate details (the locked `data[0]` root subject).
    details: Vec<crate::bangumi_web::SubjectDetail>,
    /// Local deviation (P1-4): legacy search/detail data intervened while
    /// collecting this stage (including a gate-rejected legacy root).
    from_legacy: bool,
    /// Remaining candidates from the same search response whose details are
    /// deferred until after root full-chain and worldview fallbacks fail.
    deferred: Vec<crate::bangumi_web::SubjectCandidate>,
}

/// Maximum number of deferred candidates probed in Step 4c fallback so they
/// cannot blow past `MAX_CHAIN_SUBJECTS` or amplify unrelated error surfaces.
const MAX_DEFERRED_CANDIDATES: usize = 5;

/// Fetch anime-filtered `(id, relation)` edges for `subject_id`, caching them
/// in `scrape_cache.related_edges` across directional probing, full-chain
/// fallback, and worldview expansion. HTTP 404 is treated as an empty list and
/// cached so subsequent steps never re-fetch it; transient errors propagate.
async fn fetch_related_cached(
    api: &BangumiApi,
    subject_id: u64,
    scrape_cache: &mut crate::bangumi_web::ScrapeCache,
) -> Result<Vec<(u64, String)>> {
    if let Some(cached) = scrape_cache.related_edges.get(&subject_id) {
        return Ok(cached.clone());
    }
    let edges: Vec<(u64, String)> = match api
        .get_related_subjects(subject_id)
        .await
    {
        Ok(r) => r
            .into_iter()
            .filter(|rel| rel.is_anime())
            .map(|rel| (rel.id, rel.relation))
            .collect(),
        Err(SyncError::Api { status: 404, .. }) => Vec::new(),
        Err(e) => {
            debug!(subject_id, "bangumi: related subjects fetch failed: {e}");
            return Err(e);
        }
    };
    scrape_cache.related_edges.insert(subject_id, edges.clone());
    Ok(edges)
}

/// Load `SubjectDetail` for `subject_id` from `scrape_cache` or via API.
/// Propagates transient network/API errors instead of swallowing them.
async fn load_subject_detail(
    api: &BangumiApi,
    subject_id: u64,
    scrape_cache: &mut crate::bangumi_web::ScrapeCache,
) -> Result<crate::bangumi_web::SubjectDetail> {
    if let Some(d) = scrape_cache.subject_details.get(&subject_id).cloned() {
        return Ok(d);
    }
    let detail = api.fetch_subject_detail_api(subject_id).await?;
    scrape_cache
        .subject_details
        .insert(subject_id, detail.clone());
    Ok(detail)
}

/// Already-locked Bangumi root subject retained when a subsequent resolution
/// request fails (e.g. detail/episode fetch or chain expansion timeout).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedSubjectHint {
    pub subject_id: u64,
    pub title: String,
}

/// Resolution error returned by [`resolve_by_web_scrape_with_context`],
/// preserving any already-locked root subject alongside the underlying error.
#[derive(Debug)]
pub struct BangumiResolveError {
    pub error: SyncError,
    pub locked_subject: Option<LockedSubjectHint>,
}

impl BangumiResolveError {
    fn unlinked(error: SyncError) -> Self {
        Self {
            error,
            locked_subject: None,
        }
    }

    fn with_hint(
        error: SyncError,
        locked_subject: Option<LockedSubjectHint>,
    ) -> Self {
        Self {
            error,
            locked_subject,
        }
    }
}

impl std::fmt::Display for BangumiResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(f)
    }
}

impl std::error::Error for BangumiResolveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

fn subject_hint_from_detail(
    detail: Option<&crate::bangumi_web::SubjectDetail>,
) -> Option<LockedSubjectHint> {
    detail.map(|d| LockedSubjectHint {
        subject_id: d.subject_id,
        title: d.name.clone(),
    })
}

#[allow(clippy::too_many_arguments)]
async fn search_and_collect_keyword_v0(
    keyword: &str,
    all_keywords: &[&str],
    scrape_cache: &mut crate::bangumi_web::ScrapeCache,
    api: &BangumiApi,
    air_dates: (Option<&str>, Option<&str>),
    apply_root_gate: bool,
    seen: &mut std::collections::HashSet<u64>,
    collected: &mut CollectedStage,
) -> std::result::Result<(), BangumiResolveError> {
    use std::collections::hash_map::Entry;

    let (air_date_from, air_date_to) = air_dates;
    let key = format!(
        "v0:{}:{}:{}",
        keyword,
        air_date_from.unwrap_or("none"),
        air_date_to.unwrap_or("none")
    );
    if let Entry::Vacant(e) = scrape_cache.search_results.entry(key.clone()) {
        let results = api
            .search_subjects_api(
                keyword,
                all_keywords,
                50,
                air_date_from,
                air_date_to,
            )
            .await
            .map_err(BangumiResolveError::unlinked)?;
        e.insert(results);
    }
    let candidates = scrape_cache
        .search_results
        .get(&key)
        .map(|v| v.to_vec())
        .unwrap_or_default();

    let Some((first, rest)) = candidates.split_first() else {
        return Ok(());
    };
    // Local deviation (P1-4): even a gate-rejected legacy root means legacy
    // data intervened in this resolve.
    collected.from_legacy |= first.from_legacy;

    // Stage 1 / Stage 2 (date-windowed) lock the raw unreleased-filtered
    // `data[0]` directly. Only unbounded Stage 3 checks a lenient `>= 0.5`
    // score (including `title_contains`) against the current query keyword.
    let score = crate::bangumi_web::base_match_score(
        keyword,
        &first.name,
        first.name_jp.as_deref().unwrap_or(""),
    );
    if apply_root_gate && score < crate::bangumi_web::BANGUMI_ROOT_MIN_SCORE {
        debug!(
            subject_id = first.subject_id,
            name = %first.name,
            score,
            "bangumi: Stage 3 data[0] below root similarity gate, trying next keyword"
        );
        return Ok(());
    }
    if seen.insert(first.subject_id) {
        let d = load_subject_detail(api, first.subject_id, scrape_cache)
            .await
            .map_err(|error| {
                BangumiResolveError::with_hint(
                    error,
                    Some(LockedSubjectHint {
                        subject_id: first.subject_id,
                        title: first.name.clone(),
                    }),
                )
            })?;
        info!(
            subject_id = d.subject_id,
            name = %d.name,
            score,
            apply_root_gate,
            "bangumi: root subject locked via data[0]"
        );
        collected.from_legacy |= d.from_legacy;
        collected.details.push(d);
    }
    for cand in rest {
        if !seen.contains(&cand.subject_id) {
            collected.deferred.push(cand.clone());
        }
    }
    Ok(())
}

/// Collect [`SubjectDetail`]s for one search stage using tiered keyword
/// short-circuiting (primary keywords in order → TMDB `alt_titles` fallback).
///
/// Propagates transient network/API errors as `Err` so the caller aborts
/// instead of misinterpreting a timeout as zero search hits.
#[allow(clippy::too_many_arguments)]
async fn collect_details(
    keywords: &[&str],
    alt_titles: &[String],
    scrape_cache: &mut crate::bangumi_web::ScrapeCache,
    api: &BangumiApi,
    air_date_from: Option<&str>,
    air_date_to: Option<&str>,
    apply_root_gate: bool,
) -> std::result::Result<CollectedStage, BangumiResolveError> {
    let all_keywords: Vec<&str> = keywords
        .iter()
        .copied()
        .chain(alt_titles.iter().map(|s| s.as_str()))
        .collect();

    let mut seen: std::collections::HashSet<u64> =
        std::collections::HashSet::new();
    let mut collected = CollectedStage {
        details: Vec::new(),
        from_legacy: false,
        deferred: Vec::new(),
    };
    let air_dates = (air_date_from, air_date_to);

    // ── Phase 1: v0 search with primary keywords (short-circuit on first hit) ──
    for keyword in keywords.iter().filter(|k| !k.trim().is_empty()) {
        search_and_collect_keyword_v0(
            keyword.trim(),
            &all_keywords,
            scrape_cache,
            api,
            air_dates,
            apply_root_gate,
            &mut seen,
            &mut collected,
        )
        .await?;
        if !collected.details.is_empty() {
            break;
        }
    }

    // ── Phase 2: v0 search with TMDB alt_titles fallback (within same air_date window) ──
    // Triggered only when primary keywords returned 0 valid candidates.
    if collected.details.is_empty() {
        for alt in alt_titles.iter().filter(|a| !a.trim().is_empty()) {
            let alt_trimmed = alt.trim();
            if keywords.iter().any(|k| k.eq_ignore_ascii_case(alt_trimmed)) {
                continue;
            }
            search_and_collect_keyword_v0(
                alt_trimmed,
                &all_keywords,
                scrape_cache,
                api,
                air_dates,
                apply_root_gate,
                &mut seen,
                &mut collected,
            )
            .await?;
            if !collected.details.is_empty() {
                break;
            }
        }
    }

    Ok(collected)
}

/// Outcome of directional hop-by-hop chain probing.
enum DirectionalOutcome {
    Matched(u64),
    Ambiguous,
    DeadEnd,
}

/// Local deviation (P1-3): chain-expansion failure tagged by source, so
/// resolve can degrade only relation-fetch failures to root-only judgment
/// (when legacy already intervened) while detail-load failures keep
/// aborting as `Err`.
enum ChainError {
    /// `get_related_subjects` failed (no legacy endpoint exists for it).
    Related(SyncError),
    /// Any other chain step failed (e.g. subject detail load, which
    /// already had its own legacy fallback).
    Other(SyncError),
}

impl ChainError {
    fn into_sync_error(self) -> SyncError {
        match self {
            Self::Related(e) | Self::Other(e) => e,
        }
    }
}

/// Directionally expand from the locked root subject hop-by-hop along a single
/// relation (`"续集"` or `"前传"`), returning as soon as a BFS layer yields an
/// `episode_air_date` hit.
///
/// Propagates transient network/API errors as `Err` to abort resolution.
async fn probe_chain_directionally(
    req: &WebScrapeReq<'_>,
    ep_date: &str,
    root_id: u64,
    direction_relation: &str,
    api: &BangumiApi,
    details: &mut Vec<crate::bangumi_web::SubjectDetail>,
    scrape_cache: &mut crate::bangumi_web::ScrapeCache,
) -> std::result::Result<DirectionalOutcome, ChainError> {
    use std::collections::HashSet;

    const MAX_CHAIN_SUBJECTS: usize = 30;

    let mut in_result: HashSet<u64> =
        details.iter().map(|d| d.subject_id).collect();
    let mut visited: HashSet<u64> = HashSet::new();
    let mut current_layer: Vec<u64> = vec![root_id];

    while !current_layer.is_empty() && in_result.len() < MAX_CHAIN_SUBJECTS {
        let mut next_layer: Vec<u64> = Vec::new();
        let before_len = details.len();

        for id in current_layer {
            if !visited.insert(id) {
                continue;
            }
            if in_result.len() >= MAX_CHAIN_SUBJECTS {
                break;
            }
            let related = fetch_related_cached(api, id, scrape_cache)
                .await
                .map_err(ChainError::Related)?;
            for (rid, _) in
                related.iter().filter(|(_, rel)| rel == direction_relation)
            {
                if in_result.len() >= MAX_CHAIN_SUBJECTS {
                    break;
                }
                if in_result.insert(*rid) {
                    let detail = load_subject_detail(api, *rid, scrape_cache)
                        .await
                        .map_err(ChainError::Other)?;
                    details.push(detail);
                    next_layer.push(*rid);
                }
            }
        }

        if details.len() > before_len {
            let layer_details = details.get(before_len..).unwrap_or_default();
            let ranked = rank_candidates(
                req.keywords,
                req.alt_titles,
                req.season_premiere_date,
                layer_details,
            );
            let hits = collect_air_date_hits(&ranked, ep_date, scrape_cache);
            if !hits.is_empty() {
                return match select_air_date_winner(
                    req,
                    ep_date,
                    &hits,
                    scrape_cache,
                ) {
                    Some(winner) => Ok(DirectionalOutcome::Matched(winner)),
                    None => Ok(DirectionalOutcome::Ambiguous),
                };
            }
        }

        current_layer = next_layer;
    }

    Ok(DirectionalOutcome::DeadEnd)
}

/// Walk the prequel/sequel relation chain from every subject currently in `details`.
///
/// Propagates transient network/API errors as `Err` to abort resolution.
async fn enrich_with_chain(
    api: &BangumiApi,
    details: &mut Vec<crate::bangumi_web::SubjectDetail>,
    scrape_cache: &mut crate::bangumi_web::ScrapeCache,
) -> std::result::Result<(), ChainError> {
    use std::collections::{HashSet, VecDeque};

    const MAX_CHAIN_SUBJECTS: usize = 30;

    let mut in_result: HashSet<u64> =
        details.iter().map(|d| d.subject_id).collect();
    // `visited` is per call, not cached: it only guards against re-expanding a
    // node within this single BFS. The relation edges themselves are cached in
    // `scrape_cache.chain_relations`, so a later episode re-walks the graph
    // (rebuilding its own full candidate pool) without re-hitting the API —
    // the bug where a shared "walked" set collapsed every later pool to the raw
    // search hits.
    let mut visited: HashSet<u64> = HashSet::new();
    // Seed the queue in `details` order so `root` (index 0) is always expanded
    // first, and track incremental additions separately from `details.len()` so
    // a directional probe hitting its 30-node cap before a dead end cannot
    // starve Step 4a from expanding the opposite direction or alt adaptations.
    let mut queue: VecDeque<u64> =
        details.iter().map(|d| d.subject_id).collect();
    let mut added: usize = 0;

    while let Some(id) = queue.pop_front() {
        if !visited.insert(id) {
            continue;
        }
        if added >= MAX_CHAIN_SUBJECTS {
            break;
        }

        // Followed neighbours: prequels (前传) and sequels (续集) are always
        // followed so the whole linear franchise is reachable from any seed
        // node. Alternate adaptations (不同演绎) are only added when this node
        // has no sequel, covering Fate/TYPE-MOON style multi-branch IPs without
        // blindly flooding the queue with every related subject. The resolved
        // edge list is cached so each subject's relations are fetched once.
        let neighbours: Vec<u64> = match scrape_cache.chain_relations.get(&id) {
            Some(cached) => cached.clone(),
            None => {
                let related = fetch_related_cached(api, id, scrape_cache)
                    .await
                    .map_err(ChainError::Related)?;

                let has_sequel = related.iter().any(|(_, rel)| rel == "续集");
                let mut edges: Vec<u64> = related
                    .iter()
                    .filter(|(_, rel)| rel == "前传" || rel == "续集")
                    .map(|(rid, _)| *rid)
                    .collect();

                if !has_sequel {
                    let alt: Vec<u64> = related
                        .iter()
                        .filter(|(_, rel)| rel == "不同演绎")
                        .map(|(rid, _)| *rid)
                        .collect();
                    if !alt.is_empty() {
                        debug!(
                            subject_id = id,
                            count = alt.len(),
                            "bangumi: no sequel, queuing alternate adaptation \
                             as secondary"
                        );
                    }
                    edges.extend(alt);
                }

                scrape_cache.chain_relations.insert(id, edges.clone());
                edges
            }
        };

        for rid in neighbours {
            if in_result.insert(rid) {
                if added >= MAX_CHAIN_SUBJECTS {
                    break;
                }
                let detail = load_subject_detail(api, rid, scrape_cache)
                    .await
                    .map_err(ChainError::Other)?;
                details.push(detail);
                added += 1;
            }
            // Always traverse through `rid` (even when already in the pool) so
            // its neighbours are reachable; `visited` prevents re-expansion.
            queue.push_back(rid);
        }
    }

    Ok(())
}

const MAX_DIFF_WORLDVIEW_SUBJECTS: usize = 15;
const MAX_SAME_WORLDVIEW_SUBJECTS: usize = 15;
/// Pruning tolerance: allows target episode air date to precede a series
/// premiere by up to 30 days to accommodate advance pre-screenings / early
/// streams (先行上映/点映). Any series premiering > 30 days after the target
/// episode is strictly pruned along with all of its sequels.
const PRUNE_PREMIERE_LEAD_DAYS: i64 = 30;

/// Parameters for fallback traversal across a worldview relation.
struct WorldviewReq<'a> {
    relation_name: &'a str,
    seeds: &'a [u64],
    max_subjects: usize,
    ep_date: Option<&'a str>,
}

/// Collect all subject IDs from `ranked` that contain an episode airing within
/// ±2 days of `ep_date`.
fn collect_air_date_hits(
    ranked: &[u64],
    ep_date: &str,
    scrape_cache: &crate::bangumi_web::ScrapeCache,
) -> Vec<u64> {
    let mut hits = Vec::new();
    for &sid in ranked {
        let Some(d) = scrape_cache.subject_details.get(&sid) else {
            continue;
        };
        let matched = d.episodes.iter().any(|ep| {
            ep.airdate
                .as_deref()
                .and_then(|a| date_diff_days(a, ep_date))
                .is_some_and(|diff| diff <= 2)
        });
        if matched {
            hits.push(sid);
        } else {
            debug!(
                subject_id = sid,
                name = %d.name,
                target_air_date = ep_date,
                ep_count = d.episodes.len(),
                "bangumi: subject skipped — no episode matches air_date"
            );
        }
    }
    hits
}

/// Fallback BFS expansion from existing seed subjects across a specific
/// worldview relation (e.g. "不同世界观" or "相同世界观").
///
/// Limits lateral cross-worldview jumps to 1 hop, but allows longitudinal
/// traversal along sequels within the newly-reached worldview up to
/// `req.max_subjects`.
///
/// If `ep_date` is provided and a subject's `start_date` is strictly after
/// `ep_date` (+30 days tolerance for pre-screenings), both the subject and its
/// subsequent sequels are pruned from traversal and candidates because sequels
/// air even later.
async fn enrich_with_worldview_relation(
    api: &BangumiApi,
    req: &WorldviewReq<'_>,
    details: &mut Vec<crate::bangumi_web::SubjectDetail>,
    scrape_cache: &mut crate::bangumi_web::ScrapeCache,
    visited: &mut std::collections::HashSet<u64>,
) -> std::result::Result<Vec<u64>, ChainError> {
    use std::collections::VecDeque;

    let mut new_subjects: Vec<u64> = Vec::new();
    let mut sequel_queue: VecDeque<u64> = VecDeque::new();

    let is_strictly_future =
        |detail: &crate::bangumi_web::SubjectDetail| -> bool {
            let (Some(target), Some(start)) =
                (req.ep_date, detail.start_date.as_deref())
            else {
                return false;
            };
            let (Some(target_days), Some(start_days)) =
                (date_to_days(target), date_to_days(start))
            else {
                return false;
            };
            // If target episode aired more than 30 days before the series started,
            // neither this subject nor its sequels can possibly contain this episode.
            target_days + PRUNE_PREMIERE_LEAD_DAYS < start_days
        };

    // Step 1: 1-hop lateral jump across `relation_name` from seeds
    for &seed in req.seeds {
        if new_subjects.len() >= req.max_subjects {
            break;
        }
        let related = fetch_related_cached(api, seed, scrape_cache)
            .await
            .map_err(ChainError::Related)?;

        for (rid, rel) in related {
            if rel == req.relation_name && visited.insert(rid) {
                let d = load_subject_detail(api, rid, scrape_cache)
                    .await
                    .map_err(ChainError::Other)?;
                if is_strictly_future(&d) {
                    debug!(
                        subject_id = rid,
                        name = %d.name,
                        start_date = ?d.start_date,
                        target_air_date = ?req.ep_date,
                        "bangumi: subject premiered after target air_date; skipping candidate and pruning sequels"
                    );
                    continue;
                }
                sequel_queue.push_back(rid);
                details.push(d);
                new_subjects.push(rid);
                if new_subjects.len() >= req.max_subjects {
                    break;
                }
            }
        }
    }

    // Step 2: Longitudinal walk along sequels within the new worldview
    while let Some(id) = sequel_queue.pop_front() {
        if new_subjects.len() >= req.max_subjects {
            break;
        }
        let related = fetch_related_cached(api, id, scrape_cache)
            .await
            .map_err(ChainError::Related)?;

        for (rid, rel) in related {
            if rel == "续集" && visited.insert(rid) {
                let d = load_subject_detail(api, rid, scrape_cache)
                    .await
                    .map_err(ChainError::Other)?;
                if is_strictly_future(&d) {
                    debug!(
                        subject_id = rid,
                        name = %d.name,
                        start_date = ?d.start_date,
                        target_air_date = ?req.ep_date,
                        "bangumi: sequel premiered after target air_date; skipping candidate and pruning further sequels"
                    );
                    continue;
                }
                sequel_queue.push_back(rid);
                details.push(d);
                new_subjects.push(rid);
                if new_subjects.len() >= req.max_subjects {
                    break;
                }
            }
        }
    }

    Ok(new_subjects)
}

/// Select the subject whose `start_date` is closest to `anchor_date`.
///
/// Tie-breaking: when multiple subjects share the same minimum distance,
/// score them by title similarity against `keywords` + `alt_titles`.  A
/// single winner above the minimum score is returned; otherwise `None` with a
/// warning so the user knows to add an explicit mapping.
fn select_subject_by_start_date(
    series: &str,
    keywords: &[&str],
    alt_titles: &[String],
    anchor_date: &str,
    details: &[crate::bangumi_web::SubjectDetail],
) -> Option<u64> {
    // Subjects that carry a parseable start_date.
    let with_dates: Vec<(&crate::bangumi_web::SubjectDetail, i64)> = details
        .iter()
        .filter_map(|d| {
            let diff = date_diff_days(d.start_date.as_deref()?, anchor_date)?;
            Some((d, diff))
        })
        .collect();

    if with_dates.is_empty() {
        // Fall back to title-only when no start dates are available.
        return select_by_title(series, keywords, alt_titles, details);
    }

    let min_diff = with_dates.iter().map(|(_, d)| *d).min()?;
    let closest: Vec<&crate::bangumi_web::SubjectDetail> = with_dates
        .iter()
        .filter(|(_, d)| *d == min_diff)
        .map(|(s, _)| *s)
        .collect();

    match closest.as_slice() {
        [single] => {
            info!(
                subject_id = single.subject_id,
                name = %single.name,
                start_date = single.start_date.as_deref().unwrap_or(""),
                date_diff_days = min_diff,
                "bangumi: subject selected by date proximity"
            );
            Some(single.subject_id)
        }
        tied => {
            // Tie-break with TMDB alt titles + series name similarity.
            let all_kws: Vec<&str> = keywords
                .iter()
                .copied()
                .chain(alt_titles.iter().map(|s| s.as_str()))
                .collect();

            let mut scored: Vec<(f64, u64, &str)> = tied
                .iter()
                .map(|d| {
                    let score = all_kws
                        .iter()
                        .map(|k| {
                            crate::bangumi_web::base_match_score(
                                k,
                                &d.name,
                                d.name_jp.as_deref().unwrap_or(""),
                            )
                        })
                        .fold(0.0_f64, f64::max);
                    debug!(
                        subject_id = d.subject_id,
                        name = %d.name,
                        score,
                        "bangumi: tie_break_score"
                    );
                    (score, d.subject_id, d.name.as_str())
                })
                .collect();

            scored.sort_by(|(a, _, _), (b, _, _)| {
                b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal)
            });

            let best = scored.first().map(|(s, _, _)| *s).unwrap_or(0.0);
            let top: Vec<(u64, &str)> = scored
                .iter()
                .filter(|(s, _, _)| (s - best).abs() < 1e-9)
                .map(|(_, id, name)| (*id, *name))
                .collect();

            match top.as_slice() {
                [(id, name)] => {
                    info!(
                        subject_id = id,
                        name = name,
                        score = best,
                        date_diff_days = min_diff,
                        "bangumi: subject selected by title similarity (date tie)"
                    );
                    Some(*id)
                }
                _ => {
                    warn!(
                        series,
                        tied = ?top.iter().map(|(id, _)| id).collect::<Vec<_>>(),
                        "bangumi: subjects tied on date and title — \
                         add an ID mapping in Settings → Bangumi"
                    );
                    None
                }
            }
        }
    }
}

/// Return subject IDs ordered by `(date_diff_days ASC, title_score DESC)`.
///
/// Subjects without a parseable `start_date` are sorted last. Used as the
/// traversal order for episode-air-date–based subject validation.
fn rank_candidates(
    keywords: &[&str],
    alt_titles: &[String],
    anchor_date: Option<&str>,
    details: &[crate::bangumi_web::SubjectDetail],
) -> Vec<u64> {
    let all_kws: Vec<&str> = keywords
        .iter()
        .copied()
        .chain(alt_titles.iter().map(|s| s.as_str()))
        .collect();

    let mut scored: Vec<(i64, f64, u64)> = details
        .iter()
        .map(|d| {
            let date_diff = anchor_date
                .and_then(|anchor| {
                    d.start_date
                        .as_deref()
                        .and_then(|sd| date_diff_days(sd, anchor))
                })
                .unwrap_or(i64::MAX);

            let title_score = all_kws
                .iter()
                .map(|k| {
                    crate::bangumi_web::base_match_score(
                        k,
                        &d.name,
                        d.name_jp.as_deref().unwrap_or(""),
                    )
                })
                .fold(0.0_f64, f64::max);

            (date_diff, title_score, d.subject_id)
        })
        .collect();

    scored.sort_by(|(da, sa, _), (db, sb, _)| {
        da.cmp(db).then_with(|| {
            sb.partial_cmp(sa).unwrap_or(std::cmp::Ordering::Equal)
        })
    });

    scored.into_iter().map(|(_, _, id)| id).collect()
}

/// Title-similarity-only fallback when no subject carries a usable start date.
fn select_by_title(
    series: &str,
    keywords: &[&str],
    alt_titles: &[String],
    details: &[crate::bangumi_web::SubjectDetail],
) -> Option<u64> {
    let all_kws: Vec<&str> = keywords
        .iter()
        .copied()
        .chain(alt_titles.iter().map(|s| s.as_str()))
        .collect();

    let mut scored: Vec<(f64, u64)> = details
        .iter()
        .map(|d| {
            let score = all_kws
                .iter()
                .map(|k| {
                    crate::bangumi_web::base_match_score(
                        k,
                        &d.name,
                        d.name_jp.as_deref().unwrap_or(""),
                    )
                })
                .fold(0.0_f64, f64::max);
            (score, d.subject_id)
        })
        .collect();

    scored.sort_by(|(a, _), (b, _)| {
        b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal)
    });

    let &(best, _) = scored.first()?;
    if best < crate::bangumi_web::BANGUMI_TITLE_MIN_SCORE {
        warn!(
            series,
            score = best,
            "bangumi: no subject matched title threshold — \
             add an ID mapping in Settings → Bangumi"
        );
        return None;
    }

    let top: Vec<u64> = scored
        .iter()
        .filter(|(s, _)| (s - best).abs() < 1e-9)
        .map(|(_, id)| *id)
        .collect();

    // Find the name of the winning subject for logging.
    let winner_name = top
        .first()
        .and_then(|id| details.iter().find(|d| d.subject_id == *id))
        .map(|d| d.name.as_str())
        .unwrap_or("");

    match top.as_slice() {
        [id] => {
            info!(
                subject_id = id,
                name = winner_name,
                score = best,
                "bangumi: subject selected by title similarity"
            );
            Some(*id)
        }
        _ => {
            warn!(
                series,
                tied = ?top,
                "bangumi: subjects tied on title — \
                 add an ID mapping in Settings → Bangumi"
            );
            None
        }
    }
}

/// Fuzzy variant of [`select_subject_by_start_date`] used in Stage 2.4.
/// Pick the winning subject from non-empty `hits` that matched `ep_date`.
fn select_air_date_winner(
    req: &WebScrapeReq<'_>,
    ep_date: &str,
    hits: &[u64],
    scrape_cache: &crate::bangumi_web::ScrapeCache,
) -> Option<u64> {
    match hits {
        [] => None,
        [single] => {
            let name = scrape_cache
                .subject_details
                .get(single)
                .map(|d| d.name.as_str())
                .unwrap_or("");
            info!(
                subject_id = single,
                name,
                episode_air_date = ep_date,
                "bangumi: subject selected — episode air_date matched"
            );
            Some(*single)
        }
        tied => {
            // Multiple subjects share an episode on this date → break tie
            // by subject-title similarity against series name + alt titles.
            let all_kws: Vec<&str> = req
                .keywords
                .iter()
                .copied()
                .chain(req.alt_titles.iter().map(|s| s.as_str()))
                .collect();

            let mut scored: Vec<(f64, u64)> = tied
                .iter()
                .filter_map(|&sid| {
                    let d = scrape_cache.subject_details.get(&sid)?;
                    let score = all_kws
                        .iter()
                        .map(|k| {
                            crate::bangumi_web::base_match_score(
                                k,
                                &d.name,
                                d.name_jp.as_deref().unwrap_or(""),
                            )
                        })
                        .fold(0.0_f64, f64::max);
                    debug!(
                        subject_id = sid,
                        name = %d.name,
                        score,
                        "bangumi: ep_date_tie_score"
                    );
                    Some((score, sid))
                })
                .collect();

            scored.sort_by(|(a, _), (b, _)| {
                b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal)
            });

            let &(best_score, best_id) = scored.first()?;

            // Reject if similarity is below threshold.
            if best_score < crate::bangumi_web::BANGUMI_TITLE_MIN_SCORE {
                warn!(
                    series = req.series,
                    best_score,
                    "bangumi: episode-date tie, title similarity too low — \
                     add an ID mapping in Settings → Bangumi"
                );
                return None;
            }

            // Reject if levenshtein distance > 5 for every keyword.
            let best_detail = scrape_cache.subject_details.get(&best_id)?;
            let nm_chars: Vec<char> =
                best_detail.name.to_lowercase().chars().collect();
            let min_lev = all_kws
                .iter()
                .map(|k| {
                    let kw_chars: Vec<char> =
                        k.to_lowercase().chars().collect();
                    crate::bangumi_web::levenshtein(&kw_chars, &nm_chars)
                })
                .min()
                .unwrap_or(usize::MAX);

            if min_lev > 5 {
                warn!(
                    series = req.series,
                    subject_id = best_id,
                    name = %best_detail.name,
                    min_lev,
                    "bangumi: episode-date tie, title deviation too large \
                     (>{} chars) — \
                     add an ID mapping in Settings → Bangumi",
                    5
                );
                return None;
            }

            // Ensure a unique winner (not tied on score too).
            let top: Vec<u64> = scored
                .iter()
                .filter(|(s, _)| (s - best_score).abs() < 1e-9)
                .map(|(_, id)| *id)
                .collect();

            match top.as_slice() {
                [id] => {
                    info!(
                        subject_id = id,
                        name = %best_detail.name,
                        score = best_score,
                        target_air_date = ep_date,
                        "bangumi: subject selected — \
                         episode-date tie broken by title"
                    );
                    Some(*id)
                }
                _ => {
                    warn!(
                        series = req.series,
                        tied = ?top,
                        "bangumi: subjects still tied on episode-date \
                         and title — \
                         add an ID mapping in Settings → Bangumi"
                    );
                    None
                }
            }
        }
    }
}

/// Steps:
/// 1. Compute the search window: `search_floor_date ± 2 days` (the series'
///    first air date; falls back to `season_premiere_date`).
/// 2. Search the BGM v0 JSON API with tiered keyword short-circuiting
///    (Stage 1 `±2 days` → Stage 2 `±15 days` → Stage 3 unbounded pure-text v0).
///    Transient network/API errors abort immediately instead of escalating.
/// 3. For TV episodes with `episode_air_date`, lock `data[0]` (passing the
///    similarity gate) as the root subject, check it directly first, then probe
///    directionally hop-by-hop along `续集` or `前传`, falling back to full-chain
///    and worldview expansion only on a dead end.
/// 4. When `episode_air_date` is absent, select the subject with `start_date`
///    closest to `season_premiere_date`; break ties by title similarity.
///
/// Returns the Bangumi subject ID, or `None` when resolution fails or aborts.
pub async fn resolve_by_web_scrape_with_chain(
    req: &WebScrapeReq<'_>,
    scrape_cache: &mut crate::bangumi_web::ScrapeCache,
    api: &BangumiApi,
) -> Option<u64> {
    match resolve_by_web_scrape_with_chain_result(req, scrape_cache, api).await
    {
        Ok(id) => id,
        Err(e) => {
            warn!(
                series = req.series,
                "bangumi: aborting subject resolution due to transient API \
                 error: {e}"
            );
            None
        }
    }
}

/// Resolve a Bangumi subject ID for the given [`WebScrapeReq`], distinguishing
/// a transient network/API/parse error (`Err`) from a normal not-found result
/// (`Ok(None)`). Callers such as `play.rs` MUST skip alternate-date retries on
/// `Err`.
pub async fn resolve_by_web_scrape_with_chain_result(
    req: &WebScrapeReq<'_>,
    scrape_cache: &mut crate::bangumi_web::ScrapeCache,
    api: &BangumiApi,
) -> Result<Option<u64>> {
    resolve_by_web_scrape_with_context(req, scrape_cache, api)
        .await
        .map_err(|e| e.error)
}

/// Local deviation (P1-4): resolve result carrying whether legacy fallback
/// data intervened in the judgment (`degraded`). A degraded outcome is
/// usable for this settlement's marking, but must not be solidified: no
/// negative-cache entry for a degraded unmatched, no `bangumi_subjects.json`
/// persist for a degraded matched (enforced by the caller in `play.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BangumiResolveOutcome {
    pub subject_id: Option<u64>,
    pub degraded: bool,
}

/// Local deviation (P1-3/P1-4): whether legacy data has intervened in this
/// resolve so far — served during it (`legacy_served_count` moved), seen in
/// a discarded/truncated stage (`seen`), or present in a consulted detail
/// (including one reused from the in-pass scrape cache).
fn legacy_intervened(
    api: &BangumiApi,
    baseline: usize,
    seen: bool,
    details: &[crate::bangumi_web::SubjectDetail],
) -> bool {
    seen || api.legacy_served_count() != baseline
        || details.iter().any(|d| d.from_legacy)
}

/// Local deviation (P1-3): root-only degradation for a relation-fetch
/// failure. Only when legacy already intervened in this resolve and the
/// failure is transient: judge solely the already-locked root subject —
/// matched iff the root itself has an episode within ±2 days of `ep_date`,
/// otherwise a degraded unmatched (the chain beyond the root is unknown, so
/// this must not be negative-cached). Partially expanded pool members are
/// deliberately not judged. In the current flow the root-hit case is
/// normally already returned by Step 2 before any relation fetch, so this
/// yields a degraded unmatched in practice; the root-hit branch keeps the
/// semantics complete if step order changes.
///
/// Still `Err`: no legacy intervention (pure-v0 resolve keeps upstream
/// abort semantics), non-transient failures (401/403/404/500/malformed),
/// and detail-load failures (tagged `ChainError::Other` by callers, which
/// never reach this helper).
fn root_only_or_err(
    error: SyncError,
    root_hint: Option<LockedSubjectHint>,
    ep_date: &str,
    details: &[crate::bangumi_web::SubjectDetail],
    legacy_intervened: bool,
) -> std::result::Result<BangumiResolveOutcome, BangumiResolveError> {
    let Some(root) = details.first() else {
        return Err(BangumiResolveError::with_hint(error, root_hint));
    };
    if !legacy_intervened || !is_transient_v0_fallback_error(&error) {
        return Err(BangumiResolveError::with_hint(error, root_hint));
    }
    let root_hit = root.episodes.iter().any(|ep| {
        ep.airdate
            .as_deref()
            .and_then(|a| date_diff_days(a, ep_date))
            .is_some_and(|diff| diff <= 2)
    });
    warn!(
        subject_id = root.subject_id,
        root_hit,
        "bangumi: relation fetch failed after legacy intervention ({error});          degrading to root-only judgment"
    );
    Ok(BangumiResolveOutcome {
        subject_id: root_hit.then_some(root.subject_id),
        degraded: true,
    })
}

/// Resolve a Bangumi subject ID for the given [`WebScrapeReq`], returning a
/// [`BangumiResolveError`] that retains any already-locked root subject when a
/// post-lock request fails (detail/episode fetch, chain probe, worldview, or
/// deferred candidate lookup).
pub async fn resolve_by_web_scrape_with_context(
    req: &WebScrapeReq<'_>,
    scrape_cache: &mut crate::bangumi_web::ScrapeCache,
    api: &BangumiApi,
) -> std::result::Result<Option<u64>, BangumiResolveError> {
    resolve_by_web_scrape_with_context_outcome(req, scrape_cache, api)
        .await
        .map(|outcome| outcome.subject_id)
}

/// Local deviation (P1-4): like [`resolve_by_web_scrape_with_context`], but
/// also reports whether the judgment is degraded by legacy fallback data
/// (see [`BangumiResolveOutcome`]). Callers that solidify the result
/// (negative cache, subject-cache persist) must use this entry point.
pub async fn resolve_by_web_scrape_with_context_outcome(
    req: &WebScrapeReq<'_>,
    scrape_cache: &mut crate::bangumi_web::ScrapeCache,
    api: &BangumiApi,
) -> std::result::Result<BangumiResolveOutcome, BangumiResolveError> {
    // Local deviation (P1-4): snapshot legacy serves; `legacy_seen`
    // accumulates interventions from stages/pool slices that get discarded.
    let legacy_baseline = api.legacy_served_count();
    let mut legacy_seen = false;
    // Search window: the series' first air date when available, else the
    // current season's premiere, widened to `floor ± 2 days`. Anchoring on the
    // franchise premiere keeps the franchise's earliest subject as the root;
    // directional probing then expands to later/earlier seasons on demand.
    let floor = req.search_floor_date.or(req.season_premiere_date);
    let air_date_from: Option<String> =
        floor.and_then(|d| date_subtract_days(d, 2));
    let air_date_to: Option<String> = floor.and_then(|d| date_add_days(d, 2));

    info!(
        series = req.series,
        keywords = ?req.keywords,
        search_from = air_date_from.as_deref().unwrap_or("none"),
        search_to = air_date_to.as_deref().unwrap_or("none"),
        episode_air_date = req.episode_air_date.unwrap_or("none"),
        "bangumi: searching subjects"
    );

    // Stage 1: Windowed v0 search (floor ± 2 days) — directly trust `data[0]`
    // when a date window is present. If `floor` is missing or unparseable,
    // Stage 1 degenerates into an unbounded pure-text search and MUST apply
    // the lenient `>= 0.5` root similarity gate just like Stage 3.
    let stage1_unbounded = air_date_from.is_none() && air_date_to.is_none();
    let mut collected = collect_details(
        req.keywords,
        req.alt_titles,
        scrape_cache,
        api,
        air_date_from.as_deref(),
        air_date_to.as_deref(),
        stage1_unbounded,
    )
    .await?;
    legacy_seen |= collected.from_legacy;

    // Stage 2: Fuzzy date retry (floor ± 15 days) if normal window returned nothing.
    if collected.details.is_empty() {
        let fuzzy_window = floor.and_then(|d| {
            Some((date_subtract_days(d, 15)?, date_add_days(d, 15)?))
        });
        if let Some((fuzzy_from, fuzzy_to)) = fuzzy_window {
            warn!(
                series = req.series,
                fuzzy_from = %fuzzy_from,
                fuzzy_to = %fuzzy_to,
                "bangumi: no subjects found with normal window; \
                 retrying with ±15 day fuzzy window"
            );
            collected = collect_details(
                req.keywords,
                req.alt_titles,
                scrape_cache,
                api,
                Some(&fuzzy_from),
                Some(&fuzzy_to),
                false,
            )
            .await?;
            legacy_seen |= collected.from_legacy;
        }
    }

    // Stage 3: Unbounded pure-text v0 search fallback — apply lenient `>= 0.5`
    // root similarity gate (including `title_contains`) against current keyword.
    if collected.details.is_empty() && !stage1_unbounded {
        warn!(
            series = req.series,
            "bangumi: no subjects found within date windows; \
             falling back to unbounded pure-text v0 search"
        );
        collected = collect_details(
            req.keywords,
            req.alt_titles,
            scrape_cache,
            api,
            None,
            None,
            true,
        )
        .await?;
        legacy_seen |= collected.from_legacy;
    }

    let mut details = collected.details;
    let deferred = collected.deferred;

    if details.is_empty() {
        warn!(
            series = req.series,
            "bangumi: no subjects found — \
             add an ID mapping in Settings → Bangumi"
        );
        return Ok(BangumiResolveOutcome {
            subject_id: None,
            degraded: legacy_intervened(
                api,
                legacy_baseline,
                legacy_seen,
                &details,
            ),
        });
    }

    // Movies and TV entries without an episode air_date use the exact same
    // `data[0]` lock rule and return directly without relation-chain expansion.
    let Some(ep_date) = req.episode_air_date else {
        let id = details.first().map(|d| d.subject_id);
        if let Some(sid) = id {
            let name =
                details.first().map(|d| d.name.as_str()).unwrap_or_default();
            info!(
                subject_id = sid,
                name,
                "bangumi: subject locked directly without episode_air_date"
            );
        }
        return Ok(BangumiResolveOutcome {
            subject_id: id,
            degraded: legacy_intervened(
                api,
                legacy_baseline,
                legacy_seen,
                &details,
            ),
        });
    };

    // Step 2: Check locked root subject directly (0 relation-chain requests).
    let ranked_root = rank_candidates(
        req.keywords,
        req.alt_titles,
        req.season_premiere_date,
        &details,
    );
    let root_hits = collect_air_date_hits(&ranked_root, ep_date, scrape_cache);
    if !root_hits.is_empty() {
        return Ok(BangumiResolveOutcome {
            subject_id: select_air_date_winner(
                req,
                ep_date,
                &root_hits,
                scrape_cache,
            ),
            degraded: legacy_intervened(
                api,
                legacy_baseline,
                legacy_seen,
                &details,
            ),
        });
    }

    // Step 3: Directional hop-by-hop probe along `续集` or `前传` based on
    // whether `ep_date` is later or earlier than the root subject's start.
    let root_hint = subject_hint_from_detail(details.first());
    if let Some(root) = details.first().cloned() {
        let direction = match (
            date_to_days(ep_date),
            root.start_date.as_deref().and_then(date_to_days),
        ) {
            (Some(ep_days), Some(root_days)) if ep_days < root_days => "前传",
            _ => "续集",
        };
        debug!(
            subject_id = root.subject_id,
            direction,
            episode_air_date = ep_date,
            "bangumi: root missed air_date; probing relation chain \
             directionally"
        );
        match probe_chain_directionally(
            req,
            ep_date,
            root.subject_id,
            direction,
            api,
            &mut details,
            scrape_cache,
        )
        .await
        {
            Ok(DirectionalOutcome::Matched(id)) => {
                return Ok(BangumiResolveOutcome {
                    subject_id: Some(id),
                    degraded: legacy_intervened(
                        api,
                        legacy_baseline,
                        legacy_seen,
                        &details,
                    ),
                });
            }
            Ok(DirectionalOutcome::Ambiguous) => {
                return Ok(BangumiResolveOutcome {
                    subject_id: None,
                    degraded: legacy_intervened(
                        api,
                        legacy_baseline,
                        legacy_seen,
                        &details,
                    ),
                });
            }
            Ok(DirectionalOutcome::DeadEnd) => {}
            // Local deviation (P1-3): relation failure after a legacy
            // intervention degrades to root-only; anything else aborts.
            Err(ChainError::Related(e)) => {
                return root_only_or_err(
                    e,
                    root_hint.clone(),
                    ep_date,
                    &details,
                    legacy_intervened(
                        api,
                        legacy_baseline,
                        legacy_seen,
                        &details,
                    ),
                );
            }
            Err(e) => {
                return Err(BangumiResolveError::with_hint(
                    e.into_sync_error(),
                    root_hint.clone(),
                ));
            }
        }
    }

    // Step 4a: Dead-end fallback — expand the locked root's full prequel/sequel/
    // alt-adaptation chain FIRST (before touching deferred candidates) so
    // deferred entries can never exhaust `MAX_CHAIN_SUBJECTS` (30).
    match enrich_with_chain(api, &mut details, scrape_cache).await {
        Ok(()) => {}
        // Local deviation (P1-3): see directional probe above.
        Err(ChainError::Related(e)) => {
            return root_only_or_err(
                e,
                root_hint.clone(),
                ep_date,
                &details,
                legacy_intervened(api, legacy_baseline, legacy_seen, &details),
            );
        }
        Err(e) => {
            return Err(BangumiResolveError::with_hint(
                e.into_sync_error(),
                root_hint.clone(),
            ));
        }
    }

    info!(
        series = req.series,
        count = details.len(),
        "bangumi: candidate pool after full-chain fallback"
    );

    let ranked = rank_candidates(
        req.keywords,
        req.alt_titles,
        req.season_premiere_date,
        &details,
    );
    let mut hits = collect_air_date_hits(&ranked, ep_date, scrape_cache);

    // Step 4b: When the full prequel/sequel chain fails to match, fall back to
    // alternate worldviews (不同世界观) and then same worldviews (相同世界观).
    if hits.is_empty() {
        let seeds: Vec<u64> = details.iter().map(|d| d.subject_id).collect();
        let mut visited: std::collections::HashSet<u64> =
            seeds.iter().copied().collect();

        let before_diff_len = details.len();

        // Fallback stage 1: Different Worldview (不同世界观, e.g. JoJo Part 7 SBR)
        let diff_req = WorldviewReq {
            relation_name: "不同世界观",
            seeds: &seeds,
            max_subjects: MAX_DIFF_WORLDVIEW_SUBJECTS,
            ep_date: Some(ep_date),
        };
        let diff_wv = match enrich_with_worldview_relation(
            api,
            &diff_req,
            &mut details,
            scrape_cache,
            &mut visited,
        )
        .await
        {
            Ok(v) => v,
            // Local deviation (P1-3): see directional probe above.
            Err(ChainError::Related(e)) => {
                return root_only_or_err(
                    e,
                    root_hint.clone(),
                    ep_date,
                    &details,
                    legacy_intervened(
                        api,
                        legacy_baseline,
                        legacy_seen,
                        &details,
                    ),
                );
            }
            Err(e) => {
                return Err(BangumiResolveError::with_hint(
                    e.into_sync_error(),
                    root_hint.clone(),
                ));
            }
        };

        if !diff_wv.is_empty() {
            info!(
                series = req.series,
                count = diff_wv.len(),
                "bangumi: candidate pool expanded via different worldview"
            );
            let new_details =
                details.get(before_diff_len..).unwrap_or_default();
            let ranked_diff = rank_candidates(
                req.keywords,
                req.alt_titles,
                req.season_premiere_date,
                new_details,
            );
            hits = collect_air_date_hits(&ranked_diff, ep_date, scrape_cache);
            // Drop missed different-worldview entries so dateless OVAs cannot
            // flip `all_candidates_have_dates` to `false` or linger in fallback.
            if hits.is_empty() {
                // Local deviation (P1-4): truncated legacy details still
                // intervened in this judgment.
                legacy_seen |= details
                    .get(before_diff_len..)
                    .unwrap_or_default()
                    .iter()
                    .any(|d| d.from_legacy);
                details.truncate(before_diff_len);
            }
        }

        // Fallback stage 2: Same Worldview (相同世界观, e.g. Toaru / Railgun)
        if hits.is_empty() {
            let before_same_len = details.len();
            let same_req = WorldviewReq {
                relation_name: "相同世界观",
                seeds: &seeds,
                max_subjects: MAX_SAME_WORLDVIEW_SUBJECTS,
                ep_date: Some(ep_date),
            };
            let same_wv = match enrich_with_worldview_relation(
                api,
                &same_req,
                &mut details,
                scrape_cache,
                &mut visited,
            )
            .await
            {
                Ok(v) => v,
                // Local deviation (P1-3): see directional probe above.
                Err(ChainError::Related(e)) => {
                    return root_only_or_err(
                        e,
                        root_hint.clone(),
                        ep_date,
                        &details,
                        legacy_intervened(
                            api,
                            legacy_baseline,
                            legacy_seen,
                            &details,
                        ),
                    );
                }
                Err(e) => {
                    return Err(BangumiResolveError::with_hint(
                        e.into_sync_error(),
                        root_hint.clone(),
                    ));
                }
            };

            if !same_wv.is_empty() {
                info!(
                    series = req.series,
                    count = same_wv.len(),
                    "bangumi: candidate pool expanded via same worldview"
                );
                let new_details =
                    details.get(before_same_len..).unwrap_or_default();
                let ranked_same = rank_candidates(
                    req.keywords,
                    req.alt_titles,
                    req.season_premiere_date,
                    new_details,
                );
                hits =
                    collect_air_date_hits(&ranked_same, ep_date, scrape_cache);
                if hits.is_empty() {
                    // Local deviation (P1-4): truncated legacy details still
                    // intervened in this judgment.
                    legacy_seen |= details
                        .get(before_same_len..)
                        .unwrap_or_default()
                        .iter()
                        .any(|d| d.from_legacy);
                    details.truncate(before_same_len);
                }
            }
        }
    }

    // Step 4c: Bounded deferred fallback — only probed after root full-chain
    // and worldview fallbacks both miss.
    if hits.is_empty() && !deferred.is_empty() {
        let before_deferred_len = details.len();
        let all_kws: Vec<&str> = req
            .keywords
            .iter()
            .copied()
            .chain(req.alt_titles.iter().map(|s| s.as_str()))
            .collect();
        let mut existing_ids: std::collections::HashSet<u64> =
            details.iter().map(|d| d.subject_id).collect();
        let eligible: Vec<_> = deferred
            .into_iter()
            .filter(|cand| existing_ids.insert(cand.subject_id))
            .filter(|cand| {
                let score = all_kws
                    .iter()
                    .map(|k| {
                        crate::bangumi_web::base_match_score(
                            k,
                            &cand.name,
                            cand.name_jp.as_deref().unwrap_or(""),
                        )
                    })
                    .fold(0.0_f64, f64::max);
                score >= crate::bangumi_web::BANGUMI_CANDIDATE_PRESCREEN_SCORE
            })
            .take(MAX_DEFERRED_CANDIDATES)
            .collect();

        for cand in eligible {
            // Local deviation (P1-4): a legacy deferred candidate marks the
            // judgment degraded even if its detail loads cleanly over v0
            // (the search itself may be reused from the scrape cache, so
            // the served counter alone would miss it).
            legacy_seen |= cand.from_legacy;
            let d = load_subject_detail(api, cand.subject_id, scrape_cache)
                .await
                .map_err(|e| {
                    BangumiResolveError::with_hint(e, root_hint.clone())
                })?;
            details.push(d);
        }

        if details.len() > before_deferred_len {
            let deferred_details =
                details.get(before_deferred_len..).unwrap_or_default();
            info!(
                series = req.series,
                count = deferred_details.len(),
                "bangumi: probing bounded deferred fallback candidates"
            );
            let ranked_deferred = rank_candidates(
                req.keywords,
                req.alt_titles,
                req.season_premiere_date,
                deferred_details,
            );
            hits =
                collect_air_date_hits(&ranked_deferred, ep_date, scrape_cache);
            // Keep deferred details only when one matches `ep_date`; otherwise
            // truncate so a dateless OVA/spinoff cannot flip
            // `all_candidates_have_dates` to `false` and leak into fallback
            // selection.
            if hits.is_empty() {
                // Local deviation (P1-4): truncated legacy details still
                // intervened in this judgment.
                legacy_seen |= details
                    .get(before_deferred_len..)
                    .unwrap_or_default()
                    .iter()
                    .any(|d| d.from_legacy);
                details.truncate(before_deferred_len);
            }
        }
    }

    if hits.is_empty() {
        let all_candidates_have_dates = !details.is_empty()
            && details.iter().all(|d| {
                !d.episodes.is_empty()
                    && d.episodes.iter().any(|ep| {
                        ep.airdate
                            .as_deref()
                            .is_some_and(|a| !a.trim().is_empty())
                    })
            });

        if all_candidates_have_dates {
            warn!(
                series = req.series,
                episode_air_date = ep_date,
                "bangumi: no subject contains an episode matching \
                 target air_date — \
                 add an ID mapping in Settings → Bangumi"
            );
            return Ok(BangumiResolveOutcome {
                subject_id: None,
                degraded: legacy_intervened(
                    api,
                    legacy_baseline,
                    legacy_seen,
                    &details,
                ),
            });
        }

        debug!(
            series = req.series,
            episode_air_date = ep_date,
            "bangumi: candidate episodes lack air dates; \
             falling back to season premiere date / title"
        );
    } else {
        return Ok(BangumiResolveOutcome {
            subject_id: select_air_date_winner(
                req,
                ep_date,
                &hits,
                scrape_cache,
            ),
            degraded: legacy_intervened(
                api,
                legacy_baseline,
                legacy_seen,
                &details,
            ),
        });
    }

    // Fallback when candidate episodes lack air dates: select by start_date
    // proximity, then by title similarity.
    if let Some(anchor) = req.season_premiere_date {
        let id = select_subject_by_start_date(
            req.series,
            req.keywords,
            req.alt_titles,
            anchor,
            &details,
        );
        if id.is_some() {
            return Ok(BangumiResolveOutcome {
                subject_id: id,
                degraded: legacy_intervened(
                    api,
                    legacy_baseline,
                    legacy_seen,
                    &details,
                ),
            });
        }
    }

    Ok(BangumiResolveOutcome {
        subject_id: select_by_title(
            req.series,
            req.keywords,
            req.alt_titles,
            &details,
        ),
        degraded: legacy_intervened(
            api,
            legacy_baseline,
            legacy_seen,
            &details,
        ),
    })
}

// ── Subject ID cache ────────────────────────────────────────────────────────────

/// On-disk cache mapping a media-server series episode to a resolved
/// Bangumi subject ID.
///
/// Local deviation (P1-5): the persisted key carries the full
/// media-server identity — server kind, scheme, netloc, user id and
/// series id — not `series_id` alone. Series ids are small integers on
/// many servers, so two servers (or two accounts, or Emby vs Jellyfin
/// on one host) sharing a `series_id` would otherwise reuse each
/// other's subject mapping across restarts. Keys are
/// `v2:<json [server, scheme, netloc, user, series]>:<season>:<episode>`
/// (JSON encoding keeps components containing `:` — netloc ports —
/// unambiguous).
///
/// Old-format (`series:season:episode`) keys are **dropped on load, not
/// migrated**: which server/account they belonged to is unknowable, and
/// trusting them for whichever server asks first is exactly the bug.
/// The cost is one re-resolution per series after upgrade; the first
/// scoped insert rewrites the file without the dropped keys.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SubjectCache {
    #[serde(flatten)]
    map: std::collections::BTreeMap<String, u64>,
}

impl SubjectCache {
    fn scoped_key(
        server: &str,
        scheme: &str,
        netloc: &str,
        user_id: &str,
        series_id: &str,
        season: i64,
        episode: i64,
    ) -> String {
        // Serializing a fixed array of strings cannot fail.
        let identity = serde_json::to_string(&[
            server, scheme, netloc, user_id, series_id,
        ])
        .unwrap_or_default();
        format!("v2:{identity}:{season}:{episode}")
    }

    fn is_scoped_key(key: &str) -> bool {
        key.strip_prefix("v2:")
            .and_then(|rest| rest.rsplit_once(':'))
            .and_then(|(head, _episode)| head.rsplit_once(':'))
            .is_some_and(|(identity, _season)| {
                serde_json::from_str::<[String; 5]>(identity).is_ok()
            })
    }

    /// Load the cache from `path`, returning an empty cache on any error.
    /// Old-format unscoped keys are dropped (see type docs).
    #[must_use]
    pub fn load(path: &Path) -> Self {
        let mut cache: Self = etlp_core::read_regular_file_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        cache.map.retain(|k, _| Self::is_scoped_key(k));
        cache
    }

    /// Look up a cached subject ID for one media-server identity.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn get_scoped(
        &self,
        server: &str,
        scheme: &str,
        netloc: &str,
        user_id: &str,
        series_id: &str,
        season: i64,
        episode: i64,
    ) -> Option<u64> {
        self.map
            .get(&Self::scoped_key(
                server, scheme, netloc, user_id, series_id, season, episode,
            ))
            .copied()
    }

    /// Insert a mapping for one media-server identity and persist the
    /// cache to `path`.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_scoped(
        &mut self,
        server: &str,
        scheme: &str,
        netloc: &str,
        user_id: &str,
        series_id: &str,
        season: i64,
        episode: i64,
        subject_id: u64,
        path: &Path,
    ) -> Result<()> {
        let _ = self.map.insert(
            Self::scoped_key(
                server, scheme, netloc, user_id, series_id, season, episode,
            ),
            subject_id,
        );
        let json = serde_json::to_string_pretty(self)?;
        etlp_core::write_regular_file(path, json.as_bytes())?;
        Ok(())
    }

    /// Legacy unscoped lookup, kept only so unmigrated callers compile.
    ///
    /// Always misses: an unscoped `series_id` cannot be trusted to name
    /// the same series on the caller's server (see type docs). Callers
    /// must move to [`Self::get_scoped`] to regain cache hits; until
    /// then resolution simply re-runs, which is safe but costs requests.
    #[must_use]
    pub fn get(
        &self,
        _series_id: &str,
        _season: i64,
        _episode: i64,
    ) -> Option<u64> {
        None
    }

    /// Legacy unscoped insert, kept only so unmigrated callers compile.
    /// Persists nothing, for the same reason [`Self::get`] always misses.
    pub fn insert(
        &mut self,
        _series_id: &str,
        _season: i64,
        _episode: i64,
        _subject_id: u64,
        _path: &Path,
    ) -> Result<()> {
        Ok(())
    }
}

// ── History-backfill high-water cache ───────────────────────────────────────────

/// One persisted high-water entry for a `(series_id, season)` pair.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct BackfillMark {
    /// Highest media-server episode index already processed by the backfill.
    high_water: i64,
    /// The `follow_media_server` scope in effect when this mark was written.
    /// A later pass with a different scope must ignore the mark and re-scan,
    /// because the two scopes mark a different set of collections.
    follow: bool,
}

/// On-disk cache recording, per `(series_id, season)`, the highest episode
/// index the history backfill has already processed.
///
/// A long-watched season would otherwise have its entire watched history
/// re-matched against Bangumi on every single playback. Gating the backfill on
/// the recorded high-water mark makes each subsequent pass touch only the
/// genuinely new episodes. The stored `follow` scope guards correctness: when
/// the user flips `history_follow_media_server`, the set of collections that
/// should be marked changes, so a mismatched mark is treated as absent and the
/// season is fully re-scanned once under the new scope.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct BackfillCache {
    #[serde(flatten)]
    map: std::collections::BTreeMap<String, BackfillMark>,
}

impl BackfillCache {
    fn key(series_id: &str, season: i64) -> String {
        format!("{series_id}:{season}")
    }

    /// Load the cache from `path`, returning an empty cache on any error.
    #[must_use]
    pub fn load(path: &Path) -> Self {
        etlp_core::read_regular_file_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    /// Highest already-processed episode index for `(series_id, season)`.
    ///
    /// Returns `0` (process everything) when no mark exists or when the stored
    /// scope differs from the requested `follow`, forcing a full re-scan after
    /// a scope change.
    #[must_use]
    pub fn high_water(
        &self,
        series_id: &str,
        season: i64,
        follow: bool,
    ) -> i64 {
        match self.map.get(&Self::key(series_id, season)) {
            Some(m) if m.follow == follow => m.high_water,
            _ => 0,
        }
    }

    /// Record a high-water mark and persist the cache to `path`.
    ///
    /// The mark is only advanced; a lower `high_water` for the same scope never
    /// overwrites a higher one, so an out-of-order replay cannot shrink it.
    pub fn record(
        &mut self,
        series_id: &str,
        season: i64,
        high_water: i64,
        follow: bool,
        path: &Path,
    ) -> Result<()> {
        let key = Self::key(series_id, season);
        let next = match self.map.get(&key) {
            Some(m) if m.follow == follow && m.high_water >= high_water => {
                m.high_water
            }
            _ => high_water,
        };
        let _ = self.map.insert(
            key,
            BackfillMark {
                high_water: next,
                follow,
            },
        );
        let json = serde_json::to_string_pretty(self)?;
        etlp_core::write_regular_file(path, json.as_bytes())?;
        Ok(())
    }
}

// ── Sync orchestration ────────────────────────────────────────────────────────

/// Sync episode watch status to Bangumi using a subject ID obtained directly
/// from a user mapping (Gate 1 path).
///
/// Thin wrapper over [`sync_episodes`] that matches purely by `sort` number
/// (no air-date hints), preserving the behaviour of the direct-mapping path.
pub async fn sync_episode_by_bangumi_id(
    api: &BangumiApi,
    subject_id: u64,
    ep_sorts: &[u32],
) -> Result<Vec<u64>> {
    let eps: Vec<(u32, Option<String>)> =
        ep_sorts.iter().map(|&sort| (sort, None)).collect();
    sync_episodes(api, subject_id, &eps).await
}

/// Detailed outcome of [`sync_movie_subject_outcome`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MovieSyncOutcome {
    /// Freshly marked these Bangumi main episode IDs as watched.
    Marked(Vec<u64>),
    /// The movie subject was already marked Watched (`type == 2`).
    AlreadyWatched,
    /// The subject had no main episodes to mark.
    NoMainEpisodes,
}

/// Sync a movie subject to Bangumi by marking all its main episodes as watched.
///
/// Implements the Stage 2.5 movie short-circuit path:
/// 1. If the subject is already `Watched (2)`, return early to avoid redundant
///    API calls (BGM silently ignores re-marks on completed subjects anyway).
/// 2. Mark the subject as `Watching (3)` so it surfaces on the user's BGM
///    timeline — the spec calls this the "first-screen activity wake-up".
/// 3. Fetch all main episodes (`type=0`, paginated for long films) and mark
///    them all as `Watched` in one batched call.
///
/// Stage 7 (`auto_mark_subject_watched`) must be triggered by the **caller**
/// after this function returns, not here, to keep the movie and TV paths
/// symmetrical at the call site.
pub async fn sync_movie_subject(
    api: &BangumiApi,
    subject_id: u64,
) -> Result<Vec<u64>> {
    match sync_movie_subject_outcome(api, subject_id).await? {
        MovieSyncOutcome::Marked(ids) => Ok(ids),
        MovieSyncOutcome::AlreadyWatched | MovieSyncOutcome::NoMainEpisodes => {
            Ok(Vec::new())
        }
    }
}

/// Like [`sync_movie_subject`], while distinguishing an already-watched movie
/// from a subject that has no main episodes.
pub async fn sync_movie_subject_outcome(
    api: &BangumiApi,
    subject_id: u64,
) -> Result<MovieSyncOutcome> {
    sync_movie_subject_outcome_with_wake_up(api, subject_id, true).await
}

/// Like [`sync_movie_subject_outcome`], with the Stage 2.5 Watching
/// wake-up optional. Pass `wake_up = false` for a degraded
/// (legacy-judged) resolution: creating/upgrading a collection entry
/// solidifies an unconfirmed subject identity, mirroring the TV
/// watching-only suppression. Episode marking still proceeds (and
/// still errors if Bangumi rejects it for an uncollected subject, in
/// which case nothing was solidified and a later v0 settlement
/// retries). Local deviation: degraded sibling guard.
pub async fn sync_movie_subject_outcome_with_wake_up(
    api: &BangumiApi,
    subject_id: u64,
    wake_up: bool,
) -> Result<MovieSyncOutcome> {
    debug!(subject_id, "bangumi: sync_movie_subject start");

    // Stage 5.1: if already Watched (2), skip to avoid redundant marking.
    match api.get_subject_collection(subject_id).await? {
        Some(ref c) if c.get("type").and_then(|t| t.as_u64()) == Some(2) => {
            info!(subject_id, "bangumi: movie subject already Watched, skip");
            return Ok(MovieSyncOutcome::AlreadyWatched);
        }
        _ => {}
    }

    // Stage 2.5 "first-screen activity wake-up": mark Watching so the entry
    // shows on the user's BGM timeline before the episodes are marked.
    if wake_up {
        api.add_collection_subject(subject_id, CollectionState::Watching)
            .await?;
    } else {
        debug!(
            subject_id,
            "bangumi: degraded movie resolution, skip Watching wake-up"
        );
    }

    let ep_list = api.get_episodes(subject_id).await?;
    debug!(
        subject_id,
        ep_count = ep_list.data.len(),
        "bangumi: movie fetched episode list"
    );

    let ep_ids: Vec<u64> = ep_list.data.iter().map(|e| e.id).collect();
    if ep_ids.is_empty() {
        info!(subject_id, "bangumi: movie subject has no main episodes");
        return Ok(MovieSyncOutcome::NoMainEpisodes);
    }

    api.mark_episodes_watched(subject_id, &ep_ids).await?;
    info!(
        subject_id,
        count = ep_ids.len(),
        "bangumi: movie marked all episodes watched"
    );
    Ok(MovieSyncOutcome::Marked(ep_ids))
}

/// Mark episodes of a known subject as watched.
///
/// 1. Ensures the subject is in the user's collection.
/// 2. Resolves each `(sort, air_date)` pair to a Bangumi episode ID.
///    - **Primary**: scrapes `bangumi.tv/subject/{id}` and matches by air date.
///      Episode *names* are intentionally ignored because media-server episode
///      titles rarely match bgm.tv's naming.
///    - **Fallback**: queries `GET /v0/episodes` and uses the closest air-date
///      or, when no date is available, the `sort` number directly.
/// 3. Marks the resolved episodes as watched.
///
/// Returns the list of Bangumi episode IDs that were marked.
pub async fn sync_episodes(
    api: &BangumiApi,
    subject_id: u64,
    eps: &[(u32, Option<String>)],
) -> Result<Vec<u64>> {
    if eps.is_empty() {
        return Ok(Vec::new());
    }
    debug!(
        subject_id,
        count = eps.len(),
        "bangumi: sync_episodes start"
    );

    // Ensure the subject is collected.
    match api.get_subject_collection(subject_id).await? {
        None => {
            info!(
                "bangumi: subject {subject_id} not collected, adding as Watching"
            );
            api.add_collection_subject(subject_id, CollectionState::Watching)
                .await?;
        }
        Some(ref c) => match c.get("type").and_then(|t| t.as_u64()) {
            Some(2) => {
                info!(
                    "bangumi: subject {subject_id} already marked Watched, skip"
                );
                return Ok(Vec::new());
            }
            Some(1) | Some(4) => {
                info!(
                    "bangumi: subject {subject_id} marked as Wish or OnHold, \
                     upgrading to Watching"
                );
                api.add_collection_subject(
                    subject_id,
                    CollectionState::Watching,
                )
                .await?;
            }
            _ => {}
        },
    }

    // Local deviation (P2-7): upstream fetched the whole user
    // episode collection here only to log already-watched sorts at
    // debug level. With pagination that is ceil(total/100) requests
    // per sync_episodes call for a log line, serially delaying
    // marking (settlement paths fetch the collection where consumed,
    // so settlement-level saving is smaller than the per-call
    // figure; a standalone/CLI call saves the full ceil(total/100)).
    // Removed; the marking
    // path below does not need it (already-watched state is checked
    // where it is actually consumed).

    // Fetch the episode list from the BGM JSON API.
    // `GET /v0/episodes?subject_id={id}` returns each episode's `id` and
    // `airdate`, so we match by air-date proximity (≤ 2 days) and fall back to
    // the `sort` number when no air date is available.
    let ep_list = api.get_episodes(subject_id).await?;
    debug!(
        subject_id,
        ep_count = ep_list.data.len(),
        "bangumi: fetched episode list"
    );

    let batch_targets: std::collections::HashSet<u32> =
        eps.iter().map(|(sort, _)| *sort).collect();
    let mut claimed_ids: std::collections::HashSet<u64> =
        std::collections::HashSet::new();

    let ep_ids: Vec<u64> = eps
        .iter()
        .filter_map(|(sort, air_date)| {
            let mut ep = pick_episode(
                &ep_list.data,
                *sort,
                air_date.as_deref(),
                2,
                None,
            )?;
            // Tier 1 Preemptive Target Claim Prohibition (前车不准抢后车的坑):
            if !is_exact_sort(ep.sort, *sort) && ep.sort > *sort as f64 {
                let cand_int = ep.sort.round() as u32;
                let is_preempted = is_exact_sort(ep.sort, cand_int)
                    && batch_targets.contains(&cand_int);
                let fallback = if is_preempted {
                    ep_list.data.iter().find(|e| is_exact_sort(e.sort, *sort))
                } else {
                    None
                };
                if let Some(same) = fallback {
                    debug!(
                        subject_id,
                        target_sort = sort,
                        stolen_sort = ep.sort,
                        fallback_id = same.id,
                        "bangumi: preempted forward theft of \
                         subsequent batch target — reverted to exact sort"
                    );
                    ep = same;
                }
            }
            if claimed_ids.contains(&ep.id) {
                if let Some(alt) = resolve_claimed_collision(
                    &ep_list.data,
                    &claimed_ids,
                    ep,
                    *sort,
                ) {
                    debug!(
                        subject_id,
                        target_sort = sort,
                        stolen_id = ep.id,
                        fallback_id = alt.id,
                        "bangumi: candidate already claimed in batch — \
                         reassigned to unclaimed fallback"
                    );
                    ep = alt;
                } else {
                    debug!(
                        subject_id,
                        target_sort = sort,
                        ep_id = ep.id,
                        "bangumi: episode already claimed in this batch, \
                         skipping duplicate"
                    );
                    return None;
                }
            }
            claimed_ids.insert(ep.id);
            Some(ep.id)
        })
        .collect();

    debug!(
        subject_id,
        resolved = ?ep_ids,
        "bangumi: resolved episodes to ids"
    );

    if ep_ids.is_empty() {
        info!(
            "bangumi: no matching episodes found in subject {subject_id} \
             for {eps:?}"
        );
        return Ok(Vec::new());
    }

    api.mark_episodes_watched(subject_id, &ep_ids).await?;
    let ep_ids_display = if let [single] = ep_ids.as_slice() {
        single.to_string()
    } else {
        format!(
            "[{}]",
            ep_ids
                .iter()
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    info!(
        subject_id,
        ep_ids = ep_ids_display,
        count = ep_ids.len(),
        "bangumi: marked episodes watched"
    );
    Ok(ep_ids)
}

/// Resolve a batch duplicate claim when `claimed_ids` already contains `ep.id`.
///
/// 1. Prefer an unclaimed episode matching `target_sort` exactly (preserves
///    retrospective collision revert when a server mis-dates an episode).
/// 2. Otherwise, if `ep` has a non-empty `date`, pick the next unclaimed
///    regular episode in `episodes` sharing that exact air date (sorted by
///    `sort` ascending) — handles same-day multi-episode releases when both
///    `sort` and `ep` are offset and no `same_day_rank` is available.
fn resolve_claimed_collision<'a>(
    episodes: &'a [BangumiEpisode],
    claimed_ids: &std::collections::HashSet<u64>,
    ep: &'a BangumiEpisode,
    target_sort: u32,
) -> Option<&'a BangumiEpisode> {
    if let Some(same_sort) = episodes.iter().find(|e| {
        is_exact_sort(e.sort, target_sort) && !claimed_ids.contains(&e.id)
    }) {
        return Some(same_sort);
    }
    let ep_date = ep.date.as_deref().filter(|d| !d.is_empty())?;
    let mut same_day: Vec<&BangumiEpisode> = episodes
        .iter()
        .filter(|e| {
            !claimed_ids.contains(&e.id)
                && !is_special_or_recap(e)
                && e.date.as_deref() == Some(ep_date)
        })
        .collect();
    same_day.sort_by(|a, b| a.sort.total_cmp(&b.sort));
    same_day.into_iter().next()
}

/// A pending history episode to match against a Bangumi subject during backfill.
#[derive(Debug, Clone)]
pub struct BackfillEpisode {
    /// Episode number within the media-server season (`IndexNumber`).
    pub index: i64,
    /// Air date reported by the media server or TMDB.
    pub air_date: Option<String>,
    /// 0-based ordinal among episodes in the same media-server season that
    /// share the same air date. Used to disambiguate same-day releases when
    /// both `sort` and `ep` differ from the media-server index.
    pub same_day_rank: Option<usize>,
}

/// Outcome of [`mark_backfill_in_subject`].
#[derive(Debug, Default, Clone)]
pub struct BackfillMarkOutcome {
    /// Media-server episode indices this subject accounted for — freshly
    /// marked *or* already watched on Bangumi. The caller removes these from
    /// its pending set so the per-collection loop is guaranteed to terminate.
    pub consumed: Vec<i64>,
    /// Bangumi episode IDs freshly marked watched in this call (excludes
    /// episodes that were already watched).
    pub marked: Vec<u64>,
    /// Media-server episode indices freshly marked watched in this call
    /// (excludes episodes that were already watched on Bangumi).
    pub marked_indices: Vec<i64>,
}

/// Local deviation: a failed [`mark_backfill_in_subject_ctx`] call
/// plus the confirmed-existence evidence gathered before the
/// failure. A chunk can prove the subject exists (already-watched
/// episodes in the user collection, an existing subject
/// collection, or a successful add) and then fail on a later
/// write; discarding that evidence made the report layer route
/// the write 404 to ID Mapping as if the subject did not exist.
#[derive(Debug)]
pub struct BackfillMarkError {
    pub error: SyncError,
    /// Media-server indices already watched on Bangumi in this chunk.
    pub already_watched_indices: Vec<i64>,
    /// The subject collection existed, or was added successfully,
    /// before the failure.
    pub collection_confirmed: bool,
}

impl BackfillMarkError {
    fn bare(error: SyncError) -> Self {
        Self {
            error,
            already_watched_indices: Vec::new(),
            collection_confirmed: false,
        }
    }
}

/// Local deviation: precomputed backfill match plus the episode
/// list snapshot it was computed from. Passing the snapshot into
/// the marking chunks means the episode list is fetched once per
/// pass: a v0 list is read-cached either way, but a legacy-served
/// list is not in the v0 cache, so re-fetching per chunk retried
/// the (possibly blackholed) v0 episodes endpoint once per chunk
/// before falling back to the cached legacy payload.
pub struct BackfillPrecompute {
    pub matched_indices: Vec<i64>,
    pub ep_list: BangumiEpisodeList,
}

/// Mark a batch of history episodes that belong to one already-resolved subject.
///
/// Unlike [`sync_episodes`], the input is keyed by the media server's episode
/// *index* (not the Bangumi `sort`) and every episode is matched against this
/// single subject's episode list in one shot:
///
/// 1. Ensure the subject is collected (added as *Watching* when absent).
/// 2. Fetch the subject's episode list and the user's per-episode watched
///    state — one request each, regardless of how many episodes are pending.
/// 3. For each pending [`BackfillEpisode`], resolve it to a Bangumi episode by
///    air-date proximity (≤ 2 days) with a `sort = index + ep_offset` fallback.
///    An episode that resolves is *consumed*; one already watched on Bangumi is
///    skipped (not re-marked) but still consumed.
/// 4. PATCH the remaining freshly-resolved episodes in a single batch.
///
/// Pending entries that resolve to no episode in this subject are left
/// untouched, so the caller can route them to the next collection.
/// Local deviation: claim arbitration state shared across the
/// 100-candidate chunks of one backfill pass. Without it, an
/// episode at a chunk boundary could claim the next chunk's first
/// sort (date ambiguity) and the next chunk would then re-claim or
/// double-consume it. `batch_targets` holds every candidate's
/// target sort for the whole pass; `claimed_ids` accumulates across
/// chunks.
#[derive(Default)]
pub struct BackfillBatchContext {
    pub batch_targets: std::collections::HashSet<u32>,
    pub claimed_ids: std::collections::HashSet<u64>,
}

impl BackfillBatchContext {
    pub fn for_candidates(
        candidates: &[BackfillEpisode],
        ep_offset: i64,
    ) -> Self {
        Self {
            batch_targets: candidates
                .iter()
                .filter_map(|item| {
                    item.index
                        .checked_add(ep_offset)
                        .and_then(|s| u32::try_from(s).ok())
                        .filter(|&s| s > 0)
                })
                .collect(),
            claimed_ids: std::collections::HashSet::new(),
        }
    }
}

pub async fn mark_backfill_in_subject(
    api: &BangumiApi,
    subject_id: u64,
    pending: &[BackfillEpisode],
    ep_offset: i64,
) -> std::result::Result<BackfillMarkOutcome, BackfillMarkError> {
    let mut ctx = BackfillBatchContext::for_candidates(pending, ep_offset);
    mark_backfill_in_subject_ctx(api, subject_id, pending, ep_offset, &mut ctx)
        .await
}

/// Local deviation: pure matching half of
/// [`mark_backfill_in_subject_ctx`], extracted so callers can learn
/// which candidate indices belong to a subject without writing.
/// Claim arbitration mutates `ctx` exactly as the marking pass does.
fn match_backfill_episodes(
    subject_id: u64,
    ep_list: &BangumiEpisodeList,
    pending: &[BackfillEpisode],
    ep_offset: i64,
    ctx: &mut BackfillBatchContext,
) -> Vec<(i64, u64)> {
    let batch_targets = &ctx.batch_targets;
    let claimed_ids = &mut ctx.claimed_ids;
    let mut matched: Vec<(i64, u64)> = Vec::new();

    for item in pending {
        let index = item.index;
        // The sort fallback only applies when index + offset is a valid sort.
        let Some(target_sort) = index
            .checked_add(ep_offset)
            .and_then(|s| u32::try_from(s).ok())
            .filter(|&s| s > 0)
        else {
            continue;
        };
        let Some(mut ep) = pick_episode(
            &ep_list.data,
            target_sort,
            item.air_date.as_deref(),
            2,
            item.same_day_rank,
        ) else {
            continue;
        };

        // Tier 1 Preemptive Target Claim Prohibition (前车不准抢后车的坑):
        // If pick_episode chose an episode whose sort is strictly greater than
        // target_sort, and that sort is also one of the target sorts in this
        // batch, the earlier episode must not steal the slot from the
        // subsequent episode. Fall back to exact sort!
        if !is_exact_sort(ep.sort, target_sort) && ep.sort > target_sort as f64
        {
            let cand_int_sort = ep.sort.round() as u32;
            let is_preempted = is_exact_sort(ep.sort, cand_int_sort)
                && batch_targets.contains(&cand_int_sort);
            let fallback = if is_preempted {
                ep_list
                    .data
                    .iter()
                    .find(|e| is_exact_sort(e.sort, target_sort))
            } else {
                None
            };
            if let Some(same_sort_ep) = fallback {
                debug!(
                    subject_id,
                    index,
                    target_sort,
                    stolen_sort = ep.sort,
                    fallback_id = same_sort_ep.id,
                    "bangumi: preempted forward theft of \
                     subsequent batch target — reverted to exact sort"
                );
                ep = same_sort_ep;
            }
        }

        // Tier 1 Retrospective Claim Tracking (后向独占检查):
        if claimed_ids.contains(&ep.id) {
            if let Some(alt) = resolve_claimed_collision(
                &ep_list.data,
                claimed_ids,
                ep,
                target_sort,
            ) {
                debug!(
                    subject_id,
                    index,
                    target_sort,
                    stolen_id = ep.id,
                    fallback_id = alt.id,
                    "bangumi: candidate already claimed in backfill batch — \
                     reassigned to unclaimed fallback"
                );
                ep = alt;
            } else {
                debug!(
                    subject_id,
                    index,
                    ep_id = ep.id,
                    "bangumi: episode already claimed in this batch, \
                     skipping duplicate"
                );
                continue;
            }
        }
        claimed_ids.insert(ep.id);
        matched.push((index, ep.id));
    }

    matched
}

/// Local deviation: indices of `candidates` that belong to
/// `subject_id`, computed with the same matching (including claim
/// arbitration over the whole candidate set) the marking pass
/// uses, but without any write, plus the episode-list snapshot
/// for the marking chunks to reuse (see [`BackfillPrecompute`]).
/// Callers use the indices to pre-skip a failed subject's
/// remaining anchors before re-resolving them.
pub async fn precompute_backfill(
    api: &BangumiApi,
    subject_id: u64,
    candidates: &[BackfillEpisode],
    ep_offset: i64,
) -> Result<BackfillPrecompute> {
    if candidates.is_empty() {
        return Ok(BackfillPrecompute {
            matched_indices: Vec::new(),
            ep_list: BangumiEpisodeList {
                total: 0,
                data: Vec::new(),
                from_legacy: false,
            },
        });
    }
    let ep_list = api.get_episodes(subject_id).await?;
    let mut ctx = BackfillBatchContext::for_candidates(candidates, ep_offset);
    let matched_indices = match_backfill_episodes(
        subject_id, &ep_list, candidates, ep_offset, &mut ctx,
    )
    .into_iter()
    .map(|(index, _)| index)
    .collect();
    Ok(BackfillPrecompute {
        matched_indices,
        ep_list,
    })
}

pub async fn mark_backfill_in_subject_ctx(
    api: &BangumiApi,
    subject_id: u64,
    pending: &[BackfillEpisode],
    ep_offset: i64,
    ctx: &mut BackfillBatchContext,
) -> std::result::Result<BackfillMarkOutcome, BackfillMarkError> {
    if pending.is_empty() {
        return Ok(BackfillMarkOutcome::default());
    }
    let ep_list = api
        .get_episodes(subject_id)
        .await
        .map_err(BackfillMarkError::bare)?;
    mark_backfill_in_subject_ctx_episodes(
        api, subject_id, pending, ep_offset, ctx, &ep_list,
    )
    .await
}

/// Local deviation: [`mark_backfill_in_subject_ctx`] over a
/// caller-supplied episode-list snapshot (from
/// [`precompute_backfill`]), so chunked marking fetches the list
/// once per pass instead of retrying a failing v0 episodes
/// endpoint per chunk before the legacy fallback.
pub async fn mark_backfill_in_subject_ctx_episodes(
    api: &BangumiApi,
    subject_id: u64,
    pending: &[BackfillEpisode],
    ep_offset: i64,
    ctx: &mut BackfillBatchContext,
    ep_list: &BangumiEpisodeList,
) -> std::result::Result<BackfillMarkOutcome, BackfillMarkError> {
    let mut outcome = BackfillMarkOutcome::default();
    if pending.is_empty() {
        return Ok(outcome);
    }
    // Confirmed-existence evidence gathered before any failure;
    // carried out on the error (see `BackfillMarkError`).
    let mut already_watched_indices: Vec<i64> = Vec::new();
    let mut collection_confirmed = false;
    macro_rules! fail {
        ($e:expr) => {
            return Err(BackfillMarkError {
                error: $e,
                already_watched_indices,
                collection_confirmed,
            })
        };
    }

    let matched =
        match_backfill_episodes(subject_id, ep_list, pending, ep_offset, ctx);

    // Nothing in `pending` belongs to this subject: return without touching
    // the user's collection so an unrelated subject is never added as Watching.
    if matched.is_empty() {
        return Ok(outcome);
    }

    // Local deviation (P1-7): propagate collection errors instead of
    // `unwrap_or_default()` — an empty map here reads as "nothing
    // watched" and re-marks episodes, which is exactly the silent
    // partial/truncated-collection failure pagination now errors on.
    let user_eps = match api.get_user_eps_collection(subject_id).await {
        Ok(v) => v,
        Err(e) => fail!(e),
    };

    let mut to_mark: Vec<u64> = Vec::new();
    let mut marked_indices: Vec<i64> = Vec::new();
    for (index, ep_id) in matched {
        outcome.consumed.push(index);
        // Keyed by ep_id (local deviation P1-7): the already-watched
        // check now addresses the exact episode matched above, not
        // whatever episode shared its truncated sort number.
        let already = user_eps.get(&ep_id).map(|s| s.watched).unwrap_or(false);
        if already {
            debug!(
                subject_id,
                index, ep_id, "bangumi: backfill already watched, skip"
            );
            already_watched_indices.push(index);
        } else {
            to_mark.push(ep_id);
            marked_indices.push(index);
        }
    }

    to_mark.sort_unstable();
    to_mark.dedup();
    marked_indices.sort_unstable();
    marked_indices.dedup();
    if !to_mark.is_empty() {
        // Ensure the subject is collected only when we actually have episodes
        // to mark. A subject already marked Watched (2) is left as-is.
        let collection = match api.get_subject_collection(subject_id).await {
            Ok(v) => v,
            Err(e) => fail!(e),
        };
        // An existing collection proves the subject exists even if
        // the upgrade add or the PATCH below then fails.
        collection_confirmed = collection.is_some();
        match collection {
            None => {
                info!(
                    "bangumi: subject {subject_id} not collected, adding as Watching"
                );
                if let Err(e) = api
                    .add_collection_subject(
                        subject_id,
                        CollectionState::Watching,
                    )
                    .await
                {
                    fail!(e);
                }
                collection_confirmed = true;
            }
            Some(ref c) => match c.get("type").and_then(|t| t.as_u64()) {
                Some(1) | Some(4) => {
                    info!(
                        "bangumi: subject {subject_id} marked as Wish or OnHold, \
                         upgrading to Watching"
                    );
                    if let Err(e) = api
                        .add_collection_subject(
                            subject_id,
                            CollectionState::Watching,
                        )
                        .await
                    {
                        fail!(e);
                    }
                }
                _ => {}
            },
        }
        if let Err(e) = api.mark_episodes_watched(subject_id, &to_mark).await {
            fail!(e);
        }
        info!(
            subject_id,
            count = to_mark.len(),
            "bangumi: backfill marked episodes watched"
        );
        outcome.marked = to_mark;
        outcome.marked_indices = marked_indices;
    }
    Ok(outcome)
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    async fn make_api(server: &MockServer) -> BangumiApi {
        BangumiApi::new(
            "testuser",
            "tok123",
            true,
            server.uri(),
            new_bgm_read_cache(),
            crate::SyncProxy::default(),
        )
        .unwrap()
    }

    // ── get_subject ───────────────────────────────────────────────────────────

    #[tokio::test]
    async fn get_subject_parses_response() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/subjects/42"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "id": 42,
                    "name": "進撃の巨人",
                    "name_cn": "进击的巨人",
                    "date": "2013-04-07",
                    "platform": "TV",
                }),
            ))
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let sub = api.get_subject(42).await.unwrap();
        assert_eq!(sub.id, 42);
        assert_eq!(sub.name_cn, "进击的巨人");
    }

    #[tokio::test]
    async fn bangumi_null_name_and_name_cn_deserialize_as_empty() {
        let sub: BangumiSubject = serde_json::from_value(serde_json::json!({
            "id": 1,
            "name": null,
            "name_cn": null,
        }))
        .unwrap();
        assert_eq!(sub.name, "");
        assert_eq!(sub.name_cn, "");

        let ep: BangumiEpisode = serde_json::from_value(serde_json::json!({
            "id": 2,
            "sort": 1.0,
            "name": null,
            "name_cn": null,
        }))
        .unwrap();
        assert_eq!(ep.name, "");
        assert_eq!(ep.name_cn, "");

        let rel: BangumiRelated = serde_json::from_value(serde_json::json!({
            "id": 3,
            "relation": "续集",
            "name": null,
            "name_cn": null,
        }))
        .unwrap();
        assert_eq!(rel.name, "");
        assert_eq!(rel.name_cn, "");

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 1,
                    "data": [{
                        "id": 4,
                        "name": null,
                        "name_cn": null,
                        "rank": 10,
                        "date": "2024-01-01"
                    }],
                }),
            ))
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let hits = api
            .search_subjects_api("null-name", &["null-name"], 10, None, None)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(
            hits.first().map(|h| (
                h.subject_id,
                h.name.as_str(),
                h.name_jp.as_deref()
            )),
            Some((4, "", None))
        );
    }

    // ── get_episodes ──────────────────────────────────────────────────────────

    #[tokio::test]
    async fn get_episodes_parses_list() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 2,
                    "data": [
                        { "id": 1001, "sort": 1.0, "ep": 1.0,
                          "date": "2024-01-07" },
                        { "id": 1002, "sort": 2.0, "ep": 2.0,
                          "date": "2024-01-14" },
                    ],
                }),
            ))
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let eps = api.get_episodes(42).await.unwrap();
        assert_eq!(eps.total, 2);
        assert_eq!(eps.data.len(), 2);
        assert_eq!(eps.data.first().map(|e| e.id), Some(1001));
    }

    #[tokio::test]
    async fn get_episodes_rejects_malformed_payload_without_caching() {
        let server = MockServer::start().await;
        // Missing `data` on first attempt must fail and must not poison cache.
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .and(wiremock::matchers::query_param("subject_id", "77"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "total": 2 })),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .and(wiremock::matchers::query_param("subject_id", "77"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 1,
                    "data": [
                        { "id": 2001, "sort": 1.0, "ep": 1.0,
                          "date": "2024-02-01" },
                    ],
                }),
            ))
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let err = api.get_episodes(77).await.unwrap_err();
        assert!(matches!(err, SyncError::MissingField { field: "data" }));
        // Cache was not poisoned: the retry hits the server and succeeds.
        let eps = api.get_episodes(77).await.unwrap();
        assert_eq!(eps.data.len(), 1);
        assert_eq!(eps.data.first().map(|e| e.id), Some(2001));

        // Missing `total` on the first page must also fail.
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .and(wiremock::matchers::query_param("subject_id", "78"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "data": [] })),
            )
            .mount(&server)
            .await;
        let err = api.get_episodes(78).await.unwrap_err();
        assert!(matches!(err, SyncError::MissingField { field: "total" }));

        // Malformed follow-up page must abort rather than caching truncated data.
        let page1: Vec<serde_json::Value> = (1..=100u64)
            .map(|i| {
                serde_json::json!({
                    "id": 3000 + i, "sort": i as f64, "ep": i as f64,
                    "date": "2024-03-01"
                })
            })
            .collect();
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .and(wiremock::matchers::query_param("subject_id", "79"))
            .and(wiremock::matchers::query_param("offset", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "total": 101, "data": page1 }),
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .and(wiremock::matchers::query_param("subject_id", "79"))
            .and(wiremock::matchers::query_param("offset", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "total": 101, "data": null }),
            ))
            .mount(&server)
            .await;
        let err = api.get_episodes(79).await.unwrap_err();
        assert!(matches!(err, SyncError::MissingField { field: "data" }));
        assert!(
            api.cache
                .get(&Arc::<str>::from("episodes:79"))
                .await
                .is_none()
        );
    }

    // ── get_related_subjects ──────────────────────────────────────────────────

    #[tokio::test]
    async fn get_related_subjects_returns_sequels() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/subjects/42/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([
                    { "id": 43, "relation": "续集",
                      "name": "S2", "name_cn": "第2季" }
                ]),
            ))
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let related = api.get_related_subjects(42).await.unwrap();
        assert_eq!(related.len(), 1);
        assert_eq!(related.first().map(|r| r.id), Some(43));
        assert_eq!(related.first().map(|r| r.relation.as_str()), Some("续集"));
    }

    // ── search_subjects_api ───────────────────────────────────────────────────

    #[tokio::test]
    async fn search_subjects_api_uses_correct_path() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "total": 0, "data": [] }),
                ),
            )
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let results = api
            .search_subjects_api("AnimeA", &["AnimeA"], 50, None, None)
            .await
            .unwrap();
        assert!(results.is_empty());
    }

    #[tokio::test]
    async fn search_subjects_api_returns_candidates() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 1,
                    "data": [{
                        "id": 516416,
                        "name": "AnimeA 年番2",
                        "name_cn": "",
                        "date": "2025-06-05"
                    }]
                }),
            ))
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let results = api
            .search_subjects_api(
                "AnimeA",
                &["AnimeA"],
                50,
                Some("2025-01-01"),
                None,
            )
            .await
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results.first().map(|c| c.subject_id), Some(516416));
    }

    #[tokio::test]
    async fn search_subjects_api_sends_closed_air_date_window() {
        use wiremock::matchers::body_string_contains;

        // A bounded ± window must serialise to BOTH a `>=` lower bound and a
        // `<=` upper bound in the `air_date` filter array.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .and(body_string_contains(">=2020-07-01"))
            .and(body_string_contains("<=2020-07-05"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "total": 0, "data": [] }),
                ),
            )
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let results = api
            .search_subjects_api(
                "AnimeA",
                &["AnimeA"],
                50,
                Some("2020-07-01"),
                Some("2020-07-05"),
            )
            .await
            .unwrap();
        assert!(results.is_empty());
    }

    // ── fetch_subject_detail_api ──────────────────────────────────────────────

    #[tokio::test]
    async fn fetch_subject_detail_api_builds_detail_from_json() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/subjects/516416"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "id": 516416,
                    "name": "师兔啊师兔 年番2",
                    "name_cn": "",
                    "date": "2025-06-05",
                    "platform": "WEB"
                }),
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .and(wiremock::matchers::query_param("subject_id", "516416"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 2,
                    "data": [
                        { "sort": 92.0, "name": "Ep92", "name_cn": "",
                          "airdate": "2025-06-05" },
                        { "sort": 93.0, "name": "Ep93", "name_cn": "第93集",
                          "airdate": "2025-06-12" }
                    ]
                }),
            ))
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let detail = api.fetch_subject_detail_api(516416).await.unwrap();
        assert_eq!(detail.subject_id, 516416);
        assert_eq!(detail.name, "师兔啊师兔 年番2");
        assert!(detail.name_jp.is_none());
        assert_eq!(detail.start_date.as_deref(), Some("2025-06-05"));
        assert_eq!(detail.episodes.len(), 2);
        assert_eq!(detail.ep_range, Some((92, 93)));
        assert_eq!(
            detail.episodes.get(1).map(|e| e.title.as_str()),
            Some("第93集")
        );
        assert_eq!(
            detail.episodes.first().map(|e| e.title.as_str()),
            Some("Ep92")
        );
    }

    // ── get_subject_collection ────────────────────────────────────────────────

    #[tokio::test]
    async fn get_subject_collection_returns_none_on_404() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/testuser/collections/42"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let res = api.get_subject_collection(42).await.unwrap();
        assert!(res.is_none());
    }

    #[tokio::test]
    async fn get_subject_collection_returns_some_on_200() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/testuser/collections/42"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "type": 3, "subject_id": 42 }),
            ))
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let res = api.get_subject_collection(42).await.unwrap();
        assert!(res.is_some());
        assert_eq!(res.as_ref().and_then(|v| v["type"].as_u64()), Some(3));
    }

    // ── add_collection_subject ────────────────────────────────────────────────

    #[tokio::test]
    async fn user_collection_reads_memoized_per_client() {
        let server = MockServer::start().await;
        // The episode-collection pagination is hit exactly once
        // despite repeated calls: chunked backfill must not
        // re-paginate per chunk (quadratic GET growth on long
        // subjects). The subject collection is deliberately not
        // memoized (stale type could downgrade Watched), so two
        // calls cost two GETs.
        Mock::given(method("GET"))
            .and(path("/users/-/collections/42/episodes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 1,
                    "data": [{
                        "type": 0,
                        "episode": { "id": 4201, "ep": 1.0, "sort": 1.0 }
                    }]
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/users/testuser/collections/42"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "type": 3 })),
            )
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/users/-/collections/42/episodes"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let first = api.get_user_eps_collection(42).await.unwrap();
        assert!(!first.get(&4201).unwrap().watched);
        // 4299 is absent from the fetched collection: its memo entry
        // is synthetic (see mark_episodes_watched).
        api.mark_episodes_watched(42, &[4201, 4299]).await.unwrap();
        // Memo reflects this client's own PATCH without a refetch.
        let second = api.get_user_eps_collection(42).await.unwrap();
        assert!(second.get(&4201).unwrap().watched);
        // Existing entries keep their server sort; synthetic entries
        // carry only `watched` (sort 0.0 / airdate None placeholders).
        assert_eq!(second.get(&4201).unwrap().sort, 1.0);
        let synthetic = second.get(&4299).unwrap();
        assert!(synthetic.watched);
        assert_eq!(synthetic.sort, 0.0);
        assert_eq!(synthetic.airdate, None);
        assert!(api.get_subject_collection(42).await.unwrap().is_some());
        assert!(api.get_subject_collection(42).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn add_collection_subject_posts_correct_state() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/users/-/collections/42"))
            .respond_with(ResponseTemplate::new(202))
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        api.add_collection_subject(42, CollectionState::Watching)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn add_collection_subject_sends_private_flag() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/users/-/collections/42"))
            .and(wiremock::matchers::body_partial_json(
                serde_json::json!({ "private": true }),
            ))
            .respond_with(ResponseTemplate::new(202))
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        api.add_collection_subject(42, CollectionState::Watching)
            .await
            .unwrap();
    }

    // ── ensure_collected_watching ─────────────────────────────────────────────

    #[tokio::test]
    async fn ensure_watching_adds_when_not_collected() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/testuser/collections/42"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/users/-/collections/42"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "type": 3,
            })))
            .respond_with(ResponseTemplate::new(202))
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        api.ensure_collected_watching(42).await.unwrap();
    }

    #[tokio::test]
    async fn ensure_watching_leaves_existing_collection_untouched() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/testuser/collections/42"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "type": 2, "subject_id": 42 }),
            ))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/users/-/collections/42"))
            .respond_with(ResponseTemplate::new(202))
            .expect(0)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        api.ensure_collected_watching(42).await.unwrap();
    }

    // ── verify_token ──────────────────────────────────────────────────────────

    #[tokio::test]
    async fn verify_token_ok_on_200() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/me"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "username": "testuser" }),
                ),
            )
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        assert_eq!(
            api.verify_token().await.unwrap().as_deref(),
            Some("testuser")
        );
    }

    /// Local deviation (v13): an unknown `/me` shape yields `None`
    /// (the legacy-intent identity check then fails closed) rather
    /// than an error — token validity itself is already proven.
    #[tokio::test]
    async fn verify_token_unknown_shape_returns_none() {
        for body in [
            serde_json::json!({}),
            serde_json::json!({ "username": "" }),
            serde_json::json!({ "username": 42 }),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/me"))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .mount(&server)
                .await;
            let api = make_api(&server).await;
            assert_eq!(api.verify_token().await.unwrap(), None);
        }
    }

    #[tokio::test]
    async fn requests_use_unified_user_agent() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/me"))
            .and(wiremock::matchers::header(
                "user-agent",
                etlp_core::UA_KISEKI,
            ))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        assert!(api.verify_token().await.is_ok());
    }

    #[tokio::test]
    async fn verify_token_maps_401_to_unauthorized() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/me"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let err = api.verify_token().await.unwrap_err();
        assert!(matches!(err, SyncError::Unauthorized));
    }

    #[tokio::test]
    async fn verify_token_for_user_matches_username_or_uid() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/me"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "id": 123456,
                    "username": "TestUser",
                    "nickname": "Display Name",
                }),
            ))
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        assert!(api.verify_token_for_user("testuser").await.unwrap());
        assert!(api.verify_token_for_user("123456").await.unwrap());
        assert!(!api.verify_token_for_user("other").await.unwrap());
        assert!(!api.verify_token_for_user("  ").await.unwrap());
    }

    #[tokio::test]
    async fn verify_token_for_user_maps_401_to_unauthorized() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/me"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let err = api.verify_token_for_user("testuser").await.unwrap_err();
        assert!(matches!(err, SyncError::Unauthorized));
    }

    // ── mark_episodes_watched ─────────────────────────────────────────────────

    #[tokio::test]
    async fn mark_single_episode_watched_uses_patch() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/users/-/collections/42/episodes"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        api.mark_episodes_watched(42, &[1001]).await.unwrap();
    }

    #[tokio::test]
    async fn mark_multiple_episodes_watched_uses_patch() {
        let server = MockServer::start().await;
        Mock::given(method("PATCH"))
            .and(path("/users/-/collections/42/episodes"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        api.mark_episodes_watched(42, &[1001, 1002]).await.unwrap();
    }

    // ── sync_episode_by_bangumi_id ────────────────────────────────────────────

    #[tokio::test]
    async fn sync_episode_by_bangumi_id_full_flow() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/users/testuser/collections/42"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/users/-/collections/42"))
            .respond_with(ResponseTemplate::new(202))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 2,
                    "data": [
                        { "id": 1001, "sort": 1.0, "ep": 1.0,
                          "date": "2024-01-07" },
                        { "id": 1002, "sort": 2.0, "ep": 2.0,
                          "date": "2024-01-14" },
                    ],
                }),
            ))
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/users/-/collections/42/episodes"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let marked =
            sync_episode_by_bangumi_id(&api, 42, &[1, 2]).await.unwrap();
        assert_eq!(marked.len(), 2);
        assert!(marked.contains(&1001));
        assert!(marked.contains(&1002));
    }

    #[tokio::test]
    async fn sync_episode_skips_already_watched_subject() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/testuser/collections/42"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "type": 2, "subject_id": 42 }),
            ))
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let marked = sync_episode_by_bangumi_id(&api, 42, &[1]).await.unwrap();
        assert!(marked.is_empty());
    }

    #[tokio::test]
    async fn sync_episode_returns_empty_for_empty_sorts() {
        let server = MockServer::start().await;
        let api = make_api(&server).await;
        let marked = sync_episode_by_bangumi_id(&api, 42, &[]).await.unwrap();
        assert!(marked.is_empty());
    }

    // ── sync_movie_subject ────────────────────────────────────────────────────

    #[tokio::test]
    async fn sync_movie_subject_marks_all_episodes_watched() {
        let server = MockServer::start().await;

        // Not yet collected.
        Mock::given(method("GET"))
            .and(path("/users/testuser/collections/99"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        // Mark as Watching.
        Mock::given(method("POST"))
            .and(path("/users/-/collections/99"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "type": 3,
            })))
            .respond_with(ResponseTemplate::new(202))
            .expect(1)
            .mount(&server)
            .await;
        // Two main episodes.
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 2,
                    "data": [
                        { "id": 5001, "sort": 1.0, "ep": 1.0,
                          "date": "2024-06-01" },
                        { "id": 5002, "sort": 2.0, "ep": 2.0,
                          "date": "2024-06-01" },
                    ],
                }),
            ))
            .mount(&server)
            .await;
        // PATCH batch (>1 ep).
        Mock::given(method("PATCH"))
            .and(path("/users/-/collections/99/episodes"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let ids = sync_movie_subject(&api, 99).await.unwrap();
        assert_eq!(ids, vec![5001, 5002]);
    }

    #[tokio::test]
    async fn sync_movie_subject_skips_already_watched() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/users/testuser/collections/99"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "type": 2, "subject_id": 99 }),
            ))
            .mount(&server)
            .await;
        // Must not POST or PATCH anything.
        Mock::given(method("POST"))
            .and(path("/users/-/collections/99"))
            .respond_with(ResponseTemplate::new(202))
            .expect(0)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let outcome = sync_movie_subject_outcome(&api, 99).await.unwrap();
        assert_eq!(outcome, MovieSyncOutcome::AlreadyWatched);
        let ids = sync_movie_subject(&api, 99).await.unwrap();
        assert!(ids.is_empty());
    }

    #[tokio::test]
    async fn sync_movie_subject_handles_empty_episode_list() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/users/testuser/collections/99"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/users/-/collections/99"))
            .respond_with(ResponseTemplate::new(202))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "total": 0, "data": [] }),
                ),
            )
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let outcome = sync_movie_subject_outcome(&api, 99).await.unwrap();
        assert_eq!(outcome, MovieSyncOutcome::NoMainEpisodes);
        let ids = sync_movie_subject(&api, 99).await.unwrap();
        assert!(ids.is_empty());
    }

    #[tokio::test]
    async fn sync_movie_degraded_skips_watching_wake_up_but_marks() {
        // Local deviation (degraded sibling guard): wake_up=false must
        // not POST the Watching collection entry, while episode marking
        // for this settlement still proceeds.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/testuser/collections/99"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "type": 3, "subject_id": 99 }),
            ))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/users/-/collections/99"))
            .respond_with(ResponseTemplate::new(202))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 1,
                    "data": [{ "id": 5001, "sort": 1.0, "ep": 1.0,
                               "date": "2024-06-01" }]
                }),
            ))
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/users/-/collections/99/episodes"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let outcome = sync_movie_subject_outcome_with_wake_up(&api, 99, false)
            .await
            .unwrap();
        assert_eq!(outcome, MovieSyncOutcome::Marked(vec![5001]));
    }

    // ── sync_episodes with API date matching ──────────────────────────────────

    #[tokio::test]
    async fn sync_episodes_matches_episode_by_air_date() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/users/testuser/collections/300"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/users/-/collections/300"))
            .respond_with(ResponseTemplate::new(202))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 2,
                    "data": [
                        { "id": 3001, "sort": 1.0, "ep": 1.0,
                          "date": "2024-10-02" },
                        { "id": 3002, "sort": 2.0, "ep": 2.0,
                          "date": "2024-10-09" },
                    ],
                }),
            ))
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/users/-/collections/300/episodes"))
            .respond_with(ResponseTemplate::new(204))
            .mount(&server)
            .await;
        // Local deviation (P2-7): no debug-only user-episodes fetch.
        Mock::given(method("GET"))
            .and(path("/users/-/collections/300/episodes"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let eps = vec![(99u32, Some("2024-10-09T00:00:00Z".to_owned()))];
        let marked = sync_episodes(&api, 300, &eps).await.unwrap();
        assert_eq!(marked, vec![3002]);
    }

    // ── mark_backfill_in_subject ──────────────────────────────────────────────

    fn bf(
        index: i64,
        air_date: Option<&str>,
        same_day_rank: Option<usize>,
    ) -> BackfillEpisode {
        BackfillEpisode {
            index,
            air_date: air_date.map(str::to_owned),
            same_day_rank,
        }
    }

    #[tokio::test]
    async fn mark_backfill_matches_air_date_and_skips_already_watched() {
        let server = MockServer::start().await;

        // Already collected (Watching), so no POST add is issued.
        Mock::given(method("GET"))
            .and(path("/users/testuser/collections/400"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "type": 3, "subject_id": 400 }),
            ))
            .mount(&server)
            .await;
        // Subject episode list: two arcs-worth of episodes.
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 2,
                    "data": [
                        { "id": 8701, "sort": 87.0, "ep": 87.0,
                          "date": "2026-05-25" },
                        { "id": 8801, "sort": 88.0, "ep": 88.0,
                          "date": "2026-06-01" },
                    ],
                }),
            ))
            .mount(&server)
            .await;
        // User episode state: ep 87 already watched (type 2), ep 88 not.
        Mock::given(method("GET"))
            .and(path("/users/-/collections/400/episodes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 2,
                    "data": [
                        { "type": 2, "episode": { "id": 8701, "sort": 87.0,
                          "ep": 87.0, "date": "2026-05-25" } },
                        { "type": 0, "episode": { "id": 8801, "sort": 88.0,
                          "ep": 88.0, "date": "2026-06-01" } },
                    ],
                }),
            ))
            .mount(&server)
            .await;
        // Only the single unwatched episode (88) is freshly marked → PATCH.
        Mock::given(method("PATCH"))
            .and(path("/users/-/collections/400/episodes"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let pending = vec![
            bf(87, Some("2026-05-25"), None),
            bf(88, Some("2026-06-01"), None),
            // Belongs to another collection; matches no episode here.
            bf(10, Some("2010-01-01"), None),
        ];
        let out = mark_backfill_in_subject(&api, 400, &pending, 0)
            .await
            .unwrap();

        let mut consumed = out.consumed.clone();
        consumed.sort_unstable();
        // Episodes 87 and 88 are accounted for; 10 is left for another subject.
        assert_eq!(consumed, vec![87, 88]);
        // Only 88 is freshly marked; 87 was already watched.
        assert_eq!(out.marked, vec![8801]);
    }

    #[tokio::test]
    async fn mark_backfill_batch_marks_unwatched_and_adds_when_uncollected() {
        let server = MockServer::start().await;

        // Not collected yet → triggers a POST add as Watching.
        Mock::given(method("GET"))
            .and(path("/users/testuser/collections/401"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/users/-/collections/401"))
            .respond_with(ResponseTemplate::new(202))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 2,
                    "data": [
                        { "id": 11, "sort": 1.0, "ep": 1.0,
                          "date": "2026-01-01" },
                        { "id": 12, "sort": 2.0, "ep": 2.0,
                          "date": "2026-01-08" },
                    ],
                }),
            ))
            .mount(&server)
            .await;
        // No user episode state yet (nothing watched).
        Mock::given(method("GET"))
            .and(path("/users/-/collections/401/episodes"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "total": 0, "data": [] }),
                ),
            )
            .mount(&server)
            .await;
        // Two unwatched episodes → one PATCH batch.
        Mock::given(method("PATCH"))
            .and(path("/users/-/collections/401/episodes"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let pending = vec![
            bf(1, Some("2026-01-01"), None),
            bf(2, Some("2026-01-08"), None),
        ];
        let out = mark_backfill_in_subject(&api, 401, &pending, 0)
            .await
            .unwrap();

        let mut consumed = out.consumed.clone();
        consumed.sort_unstable();
        assert_eq!(consumed, vec![1, 2]);
        let mut marked = out.marked.clone();
        marked.sort_unstable();
        assert_eq!(marked, vec![11, 12]);
    }

    #[tokio::test]
    async fn mark_backfill_empty_pending_is_noop() {
        let server = MockServer::start().await;
        let api = make_api(&server).await;
        let out = mark_backfill_in_subject(&api, 402, &[], 0).await.unwrap();
        assert!(out.consumed.is_empty());
        assert!(out.marked.is_empty());
    }

    #[tokio::test]
    async fn mark_backfill_unmatched_pending_does_not_collect_subject() {
        let server = MockServer::start().await;

        // Subject 403 holds episodes 22..23 only.
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 2,
                    "data": [
                        { "id": 2201, "sort": 22.0, "ep": 22.0,
                          "date": "2021-11-14" },
                        { "id": 2301, "sort": 23.0, "ep": 23.0,
                          "date": "2021-11-21" },
                    ],
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;
        // Must NOT touch user collection or mark episodes when nothing matches.
        Mock::given(method("POST"))
            .and(path("/users/-/collections/403"))
            .respond_with(ResponseTemplate::new(202))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/users/-/collections/403/episodes"))
            .respond_with(ResponseTemplate::new(204))
            .expect(0)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let pending = vec![
            bf(9, Some("2020-08-29"), None),
            bf(10, Some("2020-09-05"), None),
        ];
        let out = mark_backfill_in_subject(&api, 403, &pending, 0)
            .await
            .unwrap();
        assert!(out.consumed.is_empty());
        assert!(out.marked.is_empty());
    }

    #[tokio::test]
    async fn mark_backfill_fanren_metadata_shift_preempts_theft_and_marks_all()
    {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/users/testuser/collections/313634"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "type": 3, "subject_id": 313634 }),
            ))
            .mount(&server)
            .await;
        // Bangumi episodes for Fanren: 9 and 10 on 2020-10-11, 11 on 2020-10-18.
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 3,
                    "data": [
                        { "id": 962321, "sort": 9.0, "ep": 1.0,
                          "date": "2020-10-11" },
                        { "id": 962322, "sort": 10.0, "ep": 2.0,
                          "date": "2020-10-11" },
                        { "id": 962323, "sort": 11.0, "ep": 3.0,
                          "date": "2020-10-18" },
                    ],
                }),
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/users/-/collections/313634/episodes"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "total": 0, "data": [] }),
                ),
            )
            .mount(&server)
            .await;
        // Must batch mark all 3 episodes: 962321, 962322, 962323.
        Mock::given(method("PATCH"))
            .and(path("/users/-/collections/313634/episodes"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        // Emby/TMDB metadata with Ep 10 mistakenly entered as 2020-10-18.
        let pending = vec![
            bf(9, Some("2020-10-11"), None),
            bf(10, Some("2020-10-18"), None),
            bf(11, Some("2020-10-18"), None),
        ];
        let out = mark_backfill_in_subject(&api, 313634, &pending, 0)
            .await
            .unwrap();

        let mut consumed = out.consumed.clone();
        consumed.sort_unstable();
        assert_eq!(consumed, vec![9, 10, 11]);
        assert_eq!(out.marked, vec![962321, 962322, 962323]);
    }

    #[tokio::test]
    async fn mark_backfill_retrospective_claim_collision_reverts_to_exact_sort()
    {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/users/testuser/collections/500"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "type": 3, "subject_id": 500 }),
            ))
            .mount(&server)
            .await;

        // Two episodes: sort 1 (id 101), sort 2 (id 102).
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 2,
                    "data": [
                        {
                            "id": 101,
                            "sort": 1.0,
                            "ep": 1.0,
                            "date": "2024-10-01"
                        },
                        {
                            "id": 102,
                            "sort": 2.0,
                            "ep": 2.0,
                            "date": "2024-10-08"
                        }
                    ]
                }),
            ))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/users/-/collections/500/episodes"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "total": 0, "data": [] }),
                ),
            )
            .mount(&server)
            .await;

        Mock::given(method("PATCH"))
            .and(path("/users/-/collections/500/episodes"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        // Target 2 erroneously dated as target 1 ("2024-10-01").
        let pending = vec![
            bf(1, Some("2024-10-01"), None),
            bf(2, Some("2024-10-01"), None),
        ];
        let out = mark_backfill_in_subject(&api, 500, &pending, 0)
            .await
            .unwrap();

        let mut consumed = out.consumed.clone();
        consumed.sort_unstable();
        assert_eq!(consumed, vec![1, 2]);
        assert_eq!(out.marked, vec![101, 102]);
    }

    #[tokio::test]
    async fn mark_backfill_cross_season_same_day_marks_all_with_ep_and_rank() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/users/testuser/collections/345810"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "type": 3, "subject_id": 345810 }),
            ))
            .mount(&server)
            .await;
        // BGM subject 345810: continuous sort 16..20, season-local ep 1..5,
        // with 16 and 17 sharing the same airdate 2024-06-01.
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 5,
                    "data": [
                        { "id": 1600, "sort": 16.0, "ep": 1.0,
                          "date": "2024-06-01" },
                        { "id": 1700, "sort": 17.0, "ep": 2.0,
                          "date": "2024-06-01" },
                        { "id": 1800, "sort": 18.0, "ep": 3.0,
                          "date": "2024-06-05" },
                        { "id": 1900, "sort": 19.0, "ep": 4.0,
                          "date": "2024-06-12" },
                        { "id": 2000, "sort": 20.0, "ep": 5.0,
                          "date": "2024-06-19" },
                    ],
                }),
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/users/-/collections/345810/episodes"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "total": 0, "data": [] }),
                ),
            )
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/users/-/collections/345810/episodes"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let pending = vec![
            bf(1, Some("2024-06-01"), Some(0)),
            bf(2, Some("2024-06-01"), Some(1)),
            bf(3, Some("2024-06-05"), Some(0)),
            bf(4, Some("2024-06-12"), Some(0)),
            bf(5, Some("2024-06-19"), Some(0)),
        ];
        let out = mark_backfill_in_subject(&api, 345810, &pending, 0)
            .await
            .unwrap();

        let mut consumed = out.consumed.clone();
        consumed.sort_unstable();
        assert_eq!(consumed, vec![1, 2, 3, 4, 5]);
        assert_eq!(out.marked, vec![1600, 1700, 1800, 1900, 2000]);
    }

    #[tokio::test]
    async fn mark_backfill_same_day_collision_fallback_without_ep_or_rank() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/users/testuser/collections/501"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "type": 3, "subject_id": 501 }),
            ))
            .mount(&server)
            .await;
        // Both `sort` and `ep` are continuous (16, 17), and caller has no
        // `same_day_rank` (e.g. non-Emby source).
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 2,
                    "data": [
                        { "id": 1601, "sort": 16.0, "ep": 16.0,
                          "date": "2024-06-01" },
                        { "id": 1701, "sort": 17.0, "ep": 17.0,
                          "date": "2024-06-01" },
                    ],
                }),
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/users/-/collections/501/episodes"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "total": 0, "data": [] }),
                ),
            )
            .mount(&server)
            .await;
        Mock::given(method("PATCH"))
            .and(path("/users/-/collections/501/episodes"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let pending = vec![
            bf(1, Some("2024-06-01"), None),
            bf(2, Some("2024-06-01"), None),
        ];
        let out = mark_backfill_in_subject(&api, 501, &pending, 0)
            .await
            .unwrap();

        let mut consumed = out.consumed.clone();
        consumed.sort_unstable();
        assert_eq!(consumed, vec![1, 2]);
        assert_eq!(out.marked, vec![1601, 1701]);
    }

    #[test]
    fn pick_episode_single_ep_cross_season_same_day_by_ep_and_rank() {
        // Case A: BGM `ep` is season-local (1, 2) while `sort` is continuous (16, 17).
        let eps_with_local_ep = vec![
            BangumiEpisode {
                id: 1600,
                sort: 16.0,
                ep: 1.0,
                date: Some("2024-06-01".to_owned()),
                name: String::new(),
                name_cn: String::new(),
            },
            BangumiEpisode {
                id: 1700,
                sort: 17.0,
                ep: 2.0,
                date: Some("2024-06-01".to_owned()),
                name: String::new(),
                name_cn: String::new(),
            },
        ];
        let picked =
            pick_episode(&eps_with_local_ep, 2, Some("2024-06-01"), 2, None);
        assert_eq!(picked.map(|e| e.id), Some(1700));

        // Case B: BGM `ep` is also continuous (16, 17); local `same_day_rank` resolves it.
        let eps_nonstandard_ep = vec![
            BangumiEpisode {
                id: 1600,
                sort: 16.0,
                ep: 16.0,
                date: Some("2024-06-01".to_owned()),
                name: String::new(),
                name_cn: String::new(),
            },
            BangumiEpisode {
                id: 1700,
                sort: 17.0,
                ep: 17.0,
                date: Some("2024-06-01".to_owned()),
                name: String::new(),
                name_cn: String::new(),
            },
        ];
        let picked = pick_episode(
            &eps_nonstandard_ep,
            2,
            Some("2024-06-01"),
            2,
            Some(1),
        );
        assert_eq!(picked.map(|e| e.id), Some(1700));
    }

    #[test]
    fn pick_episode_same_day_three_eps_skip_middle_with_rank() {
        let eps = vec![
            BangumiEpisode {
                id: 1600,
                sort: 16.0,
                ep: 16.0,
                date: Some("2024-06-01".to_owned()),
                name: String::new(),
                name_cn: String::new(),
            },
            BangumiEpisode {
                id: 1700,
                sort: 17.0,
                ep: 17.0,
                date: Some("2024-06-01".to_owned()),
                name: String::new(),
                name_cn: String::new(),
            },
            BangumiEpisode {
                id: 1800,
                sort: 18.0,
                ep: 18.0,
                date: Some("2024-06-01".to_owned()),
                name: String::new(),
                name_cn: String::new(),
            },
        ];
        assert_eq!(
            pick_episode(&eps, 1, Some("2024-06-01"), 2, Some(0)).map(|e| e.id),
            Some(1600)
        );
        assert_eq!(
            pick_episode(&eps, 3, Some("2024-06-01"), 2, Some(2)).map(|e| e.id),
            Some(1800)
        );
    }

    // ── pick_episode_id: same-day batch tie-breaking ──────────────────────────

    /// Episodes 1-4 all share the same airdate (premiere week batch release,
    /// e.g. Frieren E01-E04 all airing on 2023-09-29).
    /// Emby reports the target episode as S1E2, whose UTC premiere date is
    /// 2023-09-28T16:00:00Z (= 2023-09-29 in JST).
    /// `pick_episode_id` must resolve to episode 2 (sort=2), NOT episode 1.
    #[tokio::test]
    async fn sync_episodes_picks_correct_sort_when_same_day_batch() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/users/testuser/collections/400602"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/users/-/collections/400602"))
            .respond_with(ResponseTemplate::new(202))
            .mount(&server)
            .await;
        // Episodes 1-4 all share the same airdate.
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 4,
                    "data": [
                        { "id": 1227087, "sort": 1.0, "ep": 1.0,
                          "date": "2023-09-29" },
                        { "id": 1227088, "sort": 2.0, "ep": 2.0,
                          "date": "2023-09-29" },
                        { "id": 1227089, "sort": 3.0, "ep": 3.0,
                          "date": "2023-09-29" },
                        { "id": 1227090, "sort": 4.0, "ep": 4.0,
                          "date": "2023-09-29" },
                    ],
                }),
            ))
            .mount(&server)
            .await;
        // The correct episode is E02 (id 1227088), not E01.
        Mock::given(method("PATCH"))
            .and(path("/users/-/collections/400602/episodes"))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        // Emby reports S1E2; UTC premiere "2023-09-28T16:00:00Z" = 2023-09-29 JST.
        // target_sort=2, diff to "2023-09-29" = 1 day (within fuzzy_days=2).
        let eps = vec![(2u32, Some("2023-09-28T16:00:00.0000000Z".to_owned()))];
        let marked = sync_episodes(&api, 400602, &eps).await.unwrap();
        assert_eq!(marked, vec![1227088]);
    }

    // ── normalize_title ───────────────────────────────────────────────────────

    #[test]
    fn normalize_title_strips_whitespace_and_lowercases() {
        assert_eq!(
            normalize_title("  魔法姐妹露露特莉莉  "),
            "魔法姐妹露露特莉莉"
        );
        assert_eq!(normalize_title("Re:Zero"), "re:zero");
        assert_eq!(normalize_title("A B C"), "abc");
        assert_eq!(normalize_title("魔法　姐妹"), "魔法姐妹");
    }

    #[test]
    fn normalize_title_equalizes_fullwidth_and_halfwidth_punctuation() {
        let bgm = normalize_title("没有辣妹会对阿宅温柔!?");
        let tmdb = normalize_title("没有辣妹会对阿宅温柔！？");
        assert_eq!(bgm, tmdb);
        assert_eq!(normalize_title("ＡＢＣＤ"), "abcd");
        assert_eq!(normalize_title("１２３"), "123");
        assert_eq!(normalize_title("（test）"), "(test)");
    }

    // ── date helpers ──────────────────────────────────────────────────────────

    #[test]
    fn date_diff_handles_iso_prefix_and_gap() {
        assert_eq!(
            date_diff_days("2024-10-09T00:00:00Z", "2024-10-09"),
            Some(0)
        );
        assert_eq!(date_diff_days("2024-10-16", "2024-10-09"), Some(7));
        assert_eq!(date_diff_days("2024-11-01", "2024-10-30"), Some(2));
        assert_eq!(date_diff_days("not-a-date", "2024-10-09"), None);
    }

    #[test]
    fn date_subtract_days_basic() {
        assert_eq!(
            date_subtract_days("2024-04-07", 2),
            Some("2024-04-05".to_owned())
        );
    }

    #[test]
    fn date_subtract_days_crosses_month_boundary() {
        assert_eq!(
            date_subtract_days("2024-03-01", 2),
            Some("2024-02-28".to_owned())
        );
    }

    #[test]
    fn date_subtract_days_crosses_year_boundary() {
        assert_eq!(
            date_subtract_days("2024-01-01", 2),
            Some("2023-12-30".to_owned())
        );
    }

    #[test]
    fn date_add_days_basic_and_boundaries() {
        assert_eq!(
            date_add_days("2020-07-03", 2),
            Some("2020-07-05".to_owned())
        );
        // Crosses month boundary.
        assert_eq!(
            date_add_days("2024-02-28", 2),
            Some("2024-03-01".to_owned())
        );
        // Crosses year boundary.
        assert_eq!(
            date_add_days("2023-12-30", 2),
            Some("2024-01-01".to_owned())
        );
    }

    #[test]
    fn days_to_date_roundtrips() {
        for date in ["2024-04-07", "2023-12-31", "2000-02-29", "1999-01-01"] {
            let d = date_to_days(date).expect("parse");
            let back = days_to_date(d).expect("roundtrip");
            assert_eq!(back, date, "roundtrip failed for {date}");
        }
    }

    // ── pick_episode_id ───────────────────────────────────────────────────────

    fn ep(id: u64, sort: f64, date: Option<&str>) -> BangumiEpisode {
        BangumiEpisode {
            id,
            sort,
            ep: sort,
            date: date.map(str::to_owned),
            name: String::new(),
            name_cn: String::new(),
        }
    }

    #[test]
    fn pick_episode_prefers_air_date_over_sort() {
        let eps = vec![
            ep(10, 1.0, Some("2024-10-02")),
            ep(11, 2.0, Some("2024-10-09")),
            ep(12, 3.0, Some("2024-10-16")),
        ];
        let id = pick_episode_id(&eps, 99, Some("2024-10-16T00:00:00Z"), 2);
        assert_eq!(id, Some(12));
    }

    #[test]
    fn pick_episode_falls_back_to_sort() {
        let eps = vec![ep(10, 1.0, None), ep(11, 2.0, None)];
        assert_eq!(pick_episode_id(&eps, 2, None, 2), Some(11));
        assert_eq!(pick_episode_id(&eps, 1, Some("2024-10-09"), 2), Some(10));
    }

    #[test]
    fn pick_episode_returns_none_when_unmatched() {
        let eps = vec![ep(10, 1.0, Some("2020-01-01"))];
        assert_eq!(pick_episode_id(&eps, 5, Some("2024-10-09"), 2), None);
    }

    #[test]
    fn pick_episode_fanren_metadata_error_picks_correct_sort() {
        // Reproduces the exact Fanren (凡人修仙传) bug:
        // Bangumi has Ep 9 and Ep 10 airing on 2020-10-11, and Ep 11 on 2020-10-18.
        // TMDB erroneously recorded Ep 10 as 2020-10-18 (shifted by 1 week).
        // Forward jump guard must prevent Ep 10 from jumping to Ep 11.
        let eps = vec![
            ep(962321, 9.0, Some("2020-10-11")),
            ep(962322, 10.0, Some("2020-10-11")),
            ep(962323, 11.0, Some("2020-10-18")),
        ];
        // For target_sort 10 with air_date 2020-10-18:
        let id_10 = pick_episode_id(&eps, 10, Some("2020-10-18"), 2);
        assert_eq!(
            id_10,
            Some(962322),
            "Target 10 must resolve to Ep 10, not 11"
        );

        // For target_sort 11 with air_date 2020-10-18:
        let id_11 = pick_episode_id(&eps, 11, Some("2020-10-18"), 2);
        assert_eq!(id_11, Some(962323), "Target 11 must resolve to Ep 11");
    }

    #[test]
    fn pick_episode_backward_metadata_error_picks_correct_sort() {
        // Ep 1 is 2024-10-01, Ep 2 is 2024-10-08.
        // Target 2 air_date is erroneously entered as 2024-10-01 (-1 week).
        let eps = vec![
            ep(101, 1.0, Some("2024-10-01")),
            ep(102, 2.0, Some("2024-10-08")),
        ];
        let id_2 = pick_episode_id(&eps, 2, Some("2024-10-01"), 2);
        assert_eq!(id_2, Some(102), "Target 2 must resolve to Ep 2, not 1");
    }

    #[test]
    fn pick_episode_monogatari_special_allows_jump() {
        // Reproduces Monogatari Off & Monster Season:
        // Bangumi Ep 1 is 2024-07-06, Ep 6 is 2024-08-10, Ep 6.5 is 2024-08-17.
        // Emby plays S17E01 (target_sort 1) with air date 2024-08-17.
        // Step is 5.5 (not 1) and diff to Ep 1 is 42 days (not <= 7).
        // Must allow jump and pick Ep 6.5!
        let eps = vec![
            ep(1319027, 1.0, Some("2024-07-06")),
            ep(1364718, 6.0, Some("2024-08-10")),
            ep(1364719, 6.5, Some("2024-08-17")),
            ep(1364720, 7.0, Some("2024-08-24")),
        ];
        let id = pick_episode_id(&eps, 1, Some("2024-08-17"), 2);
        assert_eq!(
            id,
            Some(1364719),
            "Target 1 on 2024-08-17 must resolve to Ep 6.5"
        );
    }

    #[test]
    fn pick_episode_recap_same_sort_allows_forward_jump() {
        // Anime has a recap at Sort 7, while regular Ep 7 is Sort 8.
        // Emby plays S01E07 (target_sort 7) with air date 2024-10-15.
        let mut ep7 = ep(107, 7.0, Some("2024-10-08"));
        ep7.name_cn = "总集篇".to_owned();
        let eps = vec![
            ep(106, 6.0, Some("2024-10-01")),
            ep7,
            ep(108, 8.0, Some("2024-10-15")),
        ];
        let id = pick_episode_id(&eps, 7, Some("2024-10-15"), 2);
        assert_eq!(id, Some(108), "Must jump over recap to regular Ep 8");
    }

    #[test]
    fn pick_episode_exact_float_sort_does_not_match_decimal() {
        let eps = vec![ep(200, 10.5, None)];
        assert_eq!(pick_episode_id(&eps, 10, None, 2), None);
    }

    // ── SubjectCache ──────────────────────────────────────────────────────────

    #[test]
    fn subject_cache_roundtrips_through_disk() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let path = tmp.path();
        let id = ("emby", "https", "host:8096", "user-1", "series-1");

        let mut cache = SubjectCache::load(path);
        assert_eq!(cache.get_scoped(id.0, id.1, id.2, id.3, id.4, 4, 1), None);

        cache
            .insert_scoped(id.0, id.1, id.2, id.3, id.4, 4, 1, 12345, path)
            .unwrap();
        cache
            .insert_scoped(id.0, id.1, id.2, id.3, id.4, 1, 5, 678, path)
            .unwrap();

        let reloaded = SubjectCache::load(path);
        assert_eq!(
            reloaded.get_scoped(id.0, id.1, id.2, id.3, id.4, 4, 1),
            Some(12345)
        );
        assert_eq!(
            reloaded.get_scoped(id.0, id.1, id.2, id.3, id.4, 1, 5),
            Some(678)
        );
        assert_eq!(
            reloaded.get_scoped(id.0, id.1, id.2, id.3, id.4, 4, 2),
            None
        );
        assert_eq!(
            reloaded.get_scoped(id.0, id.1, id.2, id.3, id.4, 2, 1),
            None
        );
    }

    #[test]
    fn subject_cache_isolates_same_series_id_across_identities() {
        // Local deviation (P1-5): every identity dimension must isolate.
        // Same small-integer series_id "99" on each variant.
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let path = tmp.path();
        let mut cache = SubjectCache::load(path);
        cache
            .insert_scoped(
                "emby",
                "https",
                "a.example:8096",
                "user-1",
                "99",
                1,
                1,
                111,
                path,
            )
            .unwrap();
        // Persisted + reloaded, so isolation is a property of the
        // on-disk key, not just the in-memory map.
        let reloaded = SubjectCache::load(path);
        assert_eq!(
            reloaded.get_scoped(
                "emby",
                "https",
                "a.example:8096",
                "user-1",
                "99",
                1,
                1
            ),
            Some(111)
        );
        for (server, scheme, netloc, user) in [
            ("jellyfin", "https", "a.example:8096", "user-1"),
            ("emby", "http", "a.example:8096", "user-1"),
            ("emby", "https", "b.example:8096", "user-1"),
            ("emby", "https", "a.example:8096", "user-2"),
        ] {
            assert_eq!(
                reloaded.get_scoped(server, scheme, netloc, user, "99", 1, 1),
                None,
                "identity {server}/{scheme}/{netloc}/{user} must not                  reuse another server's mapping"
            );
        }
        // Legacy unscoped access never trusts/persists anything.
        assert_eq!(reloaded.get("99", 1, 1), None);
    }

    #[test]
    fn subject_cache_drops_old_format_keys_on_load() {
        // Local deviation (P1-5): pre-scoping files keyed by
        // `series:season:episode` are dropped, not migrated — their
        // owning server/account is unknowable.
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let path = tmp.path();
        std::fs::write(path, r#"{"99:1:1": 111, "series-1:4:1": 12345}"#)
            .unwrap();
        let mut cache = SubjectCache::load(path);
        assert_eq!(
            cache.get_scoped(
                "emby",
                "https",
                "a.example:8096",
                "user-1",
                "99",
                1,
                1
            ),
            None
        );
        assert_eq!(cache.get("99", 1, 1), None);
        // First scoped insert rewrites the file without the old keys.
        cache
            .insert_scoped(
                "emby",
                "https",
                "a.example:8096",
                "user-1",
                "99",
                1,
                1,
                222,
                path,
            )
            .unwrap();
        let raw = std::fs::read_to_string(path).unwrap();
        assert!(!raw.contains("\"99:1:1\""), "old key survived: {raw}");
        assert!(!raw.contains("series-1"), "old key survived: {raw}");
        assert_eq!(
            SubjectCache::load(path).get_scoped(
                "emby",
                "https",
                "a.example:8096",
                "user-1",
                "99",
                1,
                1
            ),
            Some(222)
        );
    }

    #[test]
    fn subject_cache_load_missing_file_is_empty() {
        let path = std::path::Path::new("/nonexistent/etlp/bgm_cache.json");
        let cache = SubjectCache::load(path);
        assert_eq!(
            cache.get_scoped("emby", "https", "h", "u", "x", 1, 1),
            None
        );
    }

    // ── BackfillCache ─────────────────────────────────────────────────────────

    #[test]
    fn backfill_cache_roundtrips_and_only_advances() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let path = tmp.path();

        let mut cache = BackfillCache::load(path);
        assert_eq!(cache.high_water("s1", 1, false), 0);

        cache.record("s1", 1, 88, false, path).unwrap();
        let reloaded = BackfillCache::load(path);
        assert_eq!(reloaded.high_water("s1", 1, false), 88);

        // A lower mark for the same scope never shrinks the recorded one.
        let mut cache = BackfillCache::load(path);
        cache.record("s1", 1, 40, false, path).unwrap();
        assert_eq!(BackfillCache::load(path).high_water("s1", 1, false), 88);

        // A higher mark advances it.
        cache.record("s1", 1, 120, false, path).unwrap();
        assert_eq!(BackfillCache::load(path).high_water("s1", 1, false), 120);
    }

    #[test]
    fn backfill_cache_scope_change_invalidates_mark() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let path = tmp.path();

        let mut cache = BackfillCache::load(path);
        cache.record("s1", 1, 88, false, path).unwrap();

        // Reading with the opposite scope ignores the mark (full re-scan).
        assert_eq!(cache.high_water("s1", 1, true), 0);
        // Reading with the matching scope still sees it.
        assert_eq!(cache.high_water("s1", 1, false), 88);

        // Recording under the new scope overwrites with the new high-water.
        cache.record("s1", 1, 50, true, path).unwrap();
        assert_eq!(BackfillCache::load(path).high_water("s1", 1, true), 50);
        assert_eq!(BackfillCache::load(path).high_water("s1", 1, false), 0);
    }

    // ── resolve_by_web_scrape_with_chain (new algorithm) ─────────────────────

    /// Mount POST /search/subjects returning `candidates` as search hits.
    async fn mount_api_search(
        server: &MockServer,
        candidates: Vec<(u64, &str)>,
    ) {
        let data: Vec<serde_json::Value> = candidates
            .iter()
            .map(|(id, name)| {
                // Include rank and rating so the Stage 2.2 rank/score filter
                // does not drop test candidates.
                serde_json::json!({
                    "id": id, "name": name, "name_cn": "",
                    "rank": 100,
                    "rating": { "score": 7.0 }
                })
            })
            .collect();
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "total": data.len(), "data": data }),
            ))
            .mount(server)
            .await;
    }

    /// Mount GET /subjects/{id} returning subject metadata.
    async fn mount_api_subject(
        server: &MockServer,
        id: u64,
        name: &str,
        start_date: Option<&str>,
    ) {
        Mock::given(method("GET"))
            .and(path(format!("/subjects/{id}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "id": id, "name": name, "name_cn": "",
                    "date": start_date,
                }),
            ))
            .mount(server)
            .await;
    }

    /// Mount GET /episodes?subject_id={id} returning episodes by sort.
    async fn mount_api_episodes(
        server: &MockServer,
        id: u64,
        episodes: Vec<u32>,
    ) {
        let data: Vec<serde_json::Value> = episodes
            .iter()
            .map(|sort| {
                serde_json::json!({ "sort": *sort as f64, "name": "", "name_cn": "" })
            })
            .collect();
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .and(wiremock::matchers::query_param(
                "subject_id",
                id.to_string().as_str(),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "total": data.len(), "data": data }),
            ))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn resolve_selects_subject_with_closest_start_date() {
        let server = MockServer::start().await;
        // Under unified `data[0]` locking (no episode_air_date), the top
        // Bangumi match (100) is locked directly without fetching subject 200.
        mount_api_search(&server, vec![(100, "AnimeA"), (200, "AnimeA")]).await;
        mount_api_subject(&server, 100, "AnimeA", Some("2024-01-07")).await;
        mount_api_episodes(&server, 100, (1..=12).collect()).await;
        Mock::given(method("GET"))
            .and(path("/subjects/200"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["AnimeA"];
        let req = WebScrapeReq {
            series: "AnimeA",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: None,
            season_premiere_date: Some("2024-04-07"),
            episode_air_date: None,
        };
        let id = resolve_by_web_scrape_with_chain(&req, &mut cache, &api).await;
        assert_eq!(id, Some(100));
    }

    #[tokio::test]
    async fn resolve_preserves_candidate_matching_alt_titles_when_primary_keyword_differs()
     {
        let server = MockServer::start().await;
        // Search API returns Fate/Zero when searching for "命运之夜 前传".
        // Subject 10639 has name "Fate/Zero", name_cn "".
        mount_api_search(&server, vec![(10639, "Fate/Zero")]).await;
        mount_api_subject(&server, 10639, "Fate/Zero", Some("2011-10-02"))
            .await;
        mount_api_episodes(&server, 10639, (1..=13).collect()).await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["命运之夜 前传"];
        let alt: Vec<String> =
            vec!["Fate/Zero".to_string(), "命运守护之夜前传".to_string()];
        let req = WebScrapeReq {
            series: "命运之夜 前传",
            keywords: kws,
            alt_titles: &alt,
            search_floor_date: Some("2011-10-02"),
            season_premiere_date: Some("2011-10-02"),
            episode_air_date: None,
        };
        let id = resolve_by_web_scrape_with_chain(&req, &mut cache, &api).await;
        assert_eq!(id, Some(10639));
    }

    #[tokio::test]
    async fn resolve_falls_back_to_alt_titles_in_v0_when_primary_title_returns_no_candidates()
     {
        let server = MockServer::start().await;
        // Primary keyword returns total: 0
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "keyword": "终物语 第二季"
            })))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "total": 0, "data": [] }),
                ),
            )
            .mount(&server)
            .await;

        // Fallback alt_title returns subject 1671
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "keyword": "化物语"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 1,
                    "data": [{
                        "id": 1671,
                        "name": "化物語",
                        "name_cn": "化物语",
                        "rank": 50,
                        "rating": { "score": 8.2 }
                    }]
                }),
            ))
            .mount(&server)
            .await;

        mount_api_subject(&server, 1671, "化物語", Some("2009-07-03")).await;
        mount_api_episodes(&server, 1671, (1..=15).collect()).await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["终物语 第二季"];
        let alt: Vec<String> = vec!["化物语".to_string()];
        let req = WebScrapeReq {
            series: "终物语 第二季",
            keywords: kws,
            alt_titles: &alt,
            search_floor_date: Some("2009-07-03"),
            season_premiere_date: Some("2009-07-03"),
            episode_air_date: None,
        };
        let id = resolve_by_web_scrape_with_chain(&req, &mut cache, &api).await;
        assert_eq!(id, Some(1671));
    }

    #[tokio::test]
    async fn search_floor_date_overrides_season_premiere_for_filter() {
        let server = MockServer::start().await;
        // The search filter must use search_floor_date − 2 days (2019-12-30),
        // NOT season_premiere_date − 2 days (2024-04-05). The body matcher
        // fails the mock (→ no candidates → None) if the wrong floor is used.
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "filter": { "air_date": [">=2019-12-30"] }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 1,
                    "data": [{
                        "id": 300, "name": "AnimeA", "name_cn": "",
                        "rank": 100, "rating": { "score": 7.0 }
                    }]
                }),
            ))
            .mount(&server)
            .await;
        mount_api_subject(&server, 300, "AnimeA", Some("2020-01-01")).await;
        mount_api_episodes(&server, 300, (1..=12).collect()).await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["AnimeA"];
        let req = WebScrapeReq {
            series: "AnimeA",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: Some("2020-01-01"),
            season_premiere_date: Some("2024-04-07"),
            episode_air_date: None,
        };
        let id = resolve_by_web_scrape_with_chain(&req, &mut cache, &api).await;
        assert_eq!(id, Some(300));
    }

    #[tokio::test]
    async fn resolve_tie_broken_by_title_similarity() {
        let server = MockServer::start().await;
        // Both subjects start on same date; keyword = "AnimeABC" → 100 wins.
        mount_api_search(&server, vec![(100, "AnimeABC"), (200, "AnimeXYZ")])
            .await;
        mount_api_subject(&server, 100, "AnimeABC", Some("2024-04-07")).await;
        mount_api_episodes(&server, 100, (1..=12).collect()).await;
        mount_api_subject(&server, 200, "AnimeXYZ", Some("2024-04-07")).await;
        mount_api_episodes(&server, 200, (1..=12).collect()).await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["AnimeABC"];
        let req = WebScrapeReq {
            series: "AnimeABC",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: None,
            season_premiere_date: Some("2024-04-07"),
            episode_air_date: None,
        };
        let id = resolve_by_web_scrape_with_chain(&req, &mut cache, &api).await;
        assert_eq!(id, Some(100));
    }

    #[tokio::test]
    async fn resolve_returns_none_when_still_tied_after_title() {
        let server = MockServer::start().await;
        // Under unified `data[0]` locking (no episode_air_date), the top match
        // (100) wins directly without tie-breaking against `data[1]` (200).
        mount_api_search(&server, vec![(100, "AnimeA"), (200, "AnimeA")]).await;
        mount_api_subject(&server, 100, "AnimeA", Some("2024-04-07")).await;
        mount_api_episodes(&server, 100, (1..=12).collect()).await;
        Mock::given(method("GET"))
            .and(path("/subjects/200"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["AnimeA"];
        let req = WebScrapeReq {
            series: "AnimeA",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: None,
            season_premiere_date: Some("2024-04-07"),
            episode_air_date: None,
        };
        let id = resolve_by_web_scrape_with_chain(&req, &mut cache, &api).await;
        assert_eq!(id, Some(100));
    }

    #[tokio::test]
    async fn resolve_uses_title_only_when_no_premiere_date() {
        let server = MockServer::start().await;
        mount_api_search(&server, vec![(100, "AnimeABC"), (200, "AnimeXYZ")])
            .await;
        // No start dates provided.
        mount_api_subject(&server, 100, "AnimeABC", None).await;
        mount_api_episodes(&server, 100, (1..=12).collect()).await;
        mount_api_subject(&server, 200, "AnimeXYZ", None).await;
        mount_api_episodes(&server, 200, (1..=12).collect()).await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["AnimeABC"];
        let req = WebScrapeReq {
            series: "AnimeABC",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: None,
            season_premiere_date: None,
            episode_air_date: None,
        };
        let id = resolve_by_web_scrape_with_chain(&req, &mut cache, &api).await;
        assert_eq!(id, Some(100));
    }

    #[tokio::test]
    async fn search_lower_bound_uses_premiere_minus_2_days() {
        // Verifies that the search filter sent to the API is E1 − 2 days,
        // not the first day of the month (the old behaviour).
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "filter": { "air_date": [">=2024-04-05"] }
            })))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "total": 0, "data": [] }),
                ),
            )
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["AnimeA"];
        let req = WebScrapeReq {
            series: "AnimeA",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: None,
            season_premiere_date: Some("2024-04-07"),
            episode_air_date: None,
        };
        // No subjects returned → None, but the mock verifies the filter value.
        let _ = resolve_by_web_scrape_with_chain(&req, &mut cache, &api).await;
    }

    // ── episode_air_date subject validation ───────────────────────────────────

    /// Helper: mount episodes with explicit air_dates for subject `id`.
    async fn mount_api_episodes_with_dates(
        server: &MockServer,
        id: u64,
        entries: Vec<(u32, &str)>,
    ) {
        let data: Vec<serde_json::Value> = entries
            .iter()
            .map(|(sort, date)| {
                serde_json::json!({
                    "sort": *sort as f64,
                    "name": "",
                    "name_cn": "",
                    "airdate": date,
                })
            })
            .collect();
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .and(wiremock::matchers::query_param(
                "subject_id",
                id.to_string().as_str(),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "total": data.len(), "data": data }),
            ))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn resolve_validates_subject_by_episode_air_date() {
        // Subject 100 starts closer (2024-10-01) but its only episode aired
        // 2024-10-02, which does NOT match the target date 2024-10-09.
        // Subject 200 starts on 2024-10-07 and HAS an episode on 2024-10-09
        // → 200 should win despite being further from season_premiere_date.
        let server = MockServer::start().await;
        mount_api_search(&server, vec![(100, "AnimeA"), (200, "AnimeA")]).await;
        mount_api_subject(&server, 100, "AnimeA", Some("2024-10-01")).await;
        mount_api_episodes_with_dates(&server, 100, vec![(1, "2024-10-02")])
            .await;
        mount_api_subject(&server, 200, "AnimeA", Some("2024-10-07")).await;
        mount_api_episodes_with_dates(&server, 200, vec![(1, "2024-10-09")])
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["AnimeA"];
        let req = WebScrapeReq {
            series: "AnimeA",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: None,
            season_premiere_date: Some("2024-10-01"),
            episode_air_date: Some("2024-10-09"),
        };
        let id = resolve_by_web_scrape_with_chain(&req, &mut cache, &api).await;
        assert_eq!(id, Some(200));
    }

    #[tokio::test]
    async fn resolve_returns_none_when_no_subject_contains_episode_air_date() {
        let server = MockServer::start().await;
        mount_api_search(&server, vec![(100, "AnimeA")]).await;
        mount_api_subject(&server, 100, "AnimeA", Some("2024-10-01")).await;
        mount_api_episodes_with_dates(&server, 100, vec![(1, "2024-10-02")])
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["AnimeA"];
        let req = WebScrapeReq {
            series: "AnimeA",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: None,
            season_premiere_date: Some("2024-10-01"),
            episode_air_date: Some("2024-12-25"),
        };
        let id = resolve_by_web_scrape_with_chain(&req, &mut cache, &api).await;
        assert_eq!(id, None);
    }

    // ── v0 search: no Authorization header ───────────────────────────────────

    /// Custom wiremock matcher: request must NOT contain an Authorization header.
    struct NoAuthHeader;
    impl wiremock::Match for NoAuthHeader {
        fn matches(&self, req: &wiremock::Request) -> bool {
            !req.headers.contains_key("authorization")
        }
    }

    #[tokio::test]
    async fn search_subjects_api_omits_auth_header() {
        // The v0 search endpoint must not carry an Authorization header.
        // The mock only fires when the custom NoAuthHeader matcher passes.
        // .expect(1) verifies it was called exactly once without that header.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .and(NoAuthHeader)
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "total": 0, "data": [] }),
                ),
            )
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let results = api
            .search_subjects_api("AnimeA", &["AnimeA"], 10, None, None)
            .await
            .unwrap();
        assert!(results.is_empty());
    }

    // ── pure-text v0 fallback (Stage 3) ──────────────────────────────────────

    #[tokio::test]
    async fn pure_text_v0_fallback_fires_when_windowed_search_empty() {
        let server = MockServer::start().await;

        // Stage 3 unbounded search (no air_date in filter) returns subject 999.
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "keyword": "AnimeA",
                "filter": { "type": [2] }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 1,
                    "data": [{ "id": 999, "name": "AnimeA", "name_cn": "",
                               "rank": 100, "rating": { "score": 8.0 } }]
                }),
            ))
            .mount(&server)
            .await;

        // Normal window (premiere ± 2 days = 2024-04-05) returns nothing.
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "filter": { "air_date": [">=2024-04-05"] }
            })))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "total": 0, "data": [] }),
                ),
            )
            .mount(&server)
            .await;

        // Fuzzy window (premiere ± 15 days = 2024-03-23) also returns nothing.
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "filter": { "air_date": [">=2024-03-23"] }
            })))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "total": 0, "data": [] }),
                ),
            )
            .mount(&server)
            .await;

        // Subject / episode details needed by collect_details.
        mount_api_subject(&server, 999, "AnimeA", Some("2024-04-07")).await;
        mount_api_episodes(&server, 999, (1..=12).collect()).await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["AnimeA"];
        let req = WebScrapeReq {
            series: "AnimeA",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: None,
            season_premiere_date: Some("2024-04-07"),
            episode_air_date: None,
        };
        let id = resolve_by_web_scrape_with_chain(&req, &mut cache, &api).await;
        assert_eq!(id, Some(999));
    }

    // ── fuzzy date retry (Stage 2) ───────────────────────────────────────────

    #[tokio::test]
    async fn fuzzy_retry_fires_when_normal_window_empty() {
        let server = MockServer::start().await;

        // Second v0 call (fuzzy window, 15 days): returns subject 777.
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "filter": { "air_date": [">=2024-03-23"] }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 1,
                    "data": [{ "id": 777, "name": "RareFuzzyAnime",
                               "name_cn": "",
                               "rank": 500,
                               "rating": { "score": 7.5 } }]
                }),
            ))
            .mount(&server)
            .await;

        // First v0 call (normal window, premiere − 2 days = 2024-04-05) returns nothing.
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "filter": { "air_date": [">=2024-04-05"] }
            })))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "total": 0, "data": [] }),
                ),
            )
            .mount(&server)
            .await;

        // Subject/episode details for the fuzzy-found subject.
        mock_subject_and_episodes(&server, 777, "RareFuzzyAnime", "2024-04-07")
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["RareFuzzyAnime"];
        let req = WebScrapeReq {
            series: "RareFuzzyAnime",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: None,
            season_premiere_date: Some("2024-04-07"),
            episode_air_date: None,
        };
        let id = resolve_by_web_scrape_with_chain(&req, &mut cache, &api).await;
        assert_eq!(id, Some(777));
    }

    // ── BFS: alternate adaptations queued when no sequels ─────────────────────

    #[tokio::test]
    async fn bfs_queues_alt_adaptations_when_no_sequels() {
        let server = MockServer::start().await;

        // Search returns root subject 500.
        mount_api_search(&server, vec![(500, "FateAnime")]).await;
        // Root subject starts in 2006, episode aired 2024-10-07.
        mount_api_subject(&server, 500, "FateAnime", Some("2006-01-01")).await;
        mount_api_episodes_with_dates(&server, 500, vec![(1, "2006-01-07")])
            .await;

        // Root has no sequel but one alternate adaptation: subject 501.
        Mock::given(method("GET"))
            .and(path("/subjects/500/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([
                    { "id": 501, "name": "FateAnime UBW",
                      "name_cn": "", "relation": "不同演绎" }
                ]),
            ))
            .mount(&server)
            .await;

        // Subject 501 started 2024-10-01, episode aired 2024-10-07 → match.
        mount_api_subject(&server, 501, "FateAnime UBW", Some("2024-10-01"))
            .await;
        mount_api_episodes_with_dates(&server, 501, vec![(1, "2024-10-07")])
            .await;
        // Subject 501 has no further relations.
        Mock::given(method("GET"))
            .and(path("/subjects/501/subjects"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([])),
            )
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["FateAnime"];
        let req = WebScrapeReq {
            series: "FateAnime",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: None,
            season_premiere_date: Some("2024-10-01"),
            episode_air_date: Some("2024-10-07"),
        };
        let id = resolve_by_web_scrape_with_chain(&req, &mut cache, &api).await;
        // The alternate-adaptation subject 501 should be found via BFS.
        assert_eq!(id, Some(501));
    }

    // ── BFS: prequel relation is followed ─────────────────────────────────────

    #[tokio::test]
    async fn bfs_follows_prequel_relation() {
        let server = MockServer::start().await;

        // Keyword search only finds the later season (seed 600, premiere 2020).
        mount_api_search(&server, vec![(600, "ShowS2")]).await;
        mount_api_subject(&server, 600, "ShowS2", Some("2020-01-01")).await;
        mount_api_episodes_with_dates(&server, 600, vec![(1, "2020-01-07")])
            .await;

        // Seed 600 has a prequel (前传): the earlier season, subject 601.
        Mock::given(method("GET"))
            .and(path("/subjects/600/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([
                    { "id": 601, "name": "ShowS1",
                      "name_cn": "", "relation": "前传" }
                ]),
            ))
            .mount(&server)
            .await;
        mount_api_subject(&server, 601, "ShowS1", Some("2019-01-01")).await;
        mount_api_episodes_with_dates(&server, 601, vec![(1, "2019-01-07")])
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/601/subjects"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([])),
            )
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["ShowS2"];
        let req = WebScrapeReq {
            series: "ShowS2",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: None,
            season_premiere_date: Some("2020-01-01"),
            // The episode aired during the prequel season → only subject 601
            // contains a matching episode, so the prequel must be walked.
            episode_air_date: Some("2019-01-07"),
        };
        let id = resolve_by_web_scrape_with_chain(&req, &mut cache, &api).await;
        assert_eq!(id, Some(601));
    }

    // ── BFS: candidate pool survives multi-episode backfill ───────────────────

    /// A backfill resolves many episodes against one shared `ScrapeCache`.
    /// Regression: a long franchise where the keyword search only ever returns
    /// the earliest season (anchored on the franchise premiere), and a later
    /// season is reachable only through the relation chain. The first episode
    /// walks the full chain; a later-season episode resolved afterwards must
    /// still rebuild the complete candidate pool — it previously collapsed to
    /// the raw search hit because a shared "walked" set blocked re-expansion,
    /// so the later season's subject was never a candidate. The relation API
    /// must also be hit only once per subject across the whole backfill.
    #[tokio::test]
    async fn bfs_pool_survives_across_episodes_sharing_cache() {
        let server = MockServer::start().await;

        // Keyword search always returns only the franchise's first season (700,
        // premiere 2017), because the search window is anchored on the premiere.
        mount_api_search(&server, vec![(700, "Franchise")]).await;
        mount_api_subject(&server, 700, "Franchise", Some("2017-01-01")).await;
        mount_api_episodes_with_dates(&server, 700, vec![(1, "2017-01-07")])
            .await;
        // Season 1 → sequel season 2 (701). The relation endpoint is expected
        // to be queried exactly once even though two episodes are resolved.
        Mock::given(method("GET"))
            .and(path("/subjects/700/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([
                    { "id": 701, "name": "Franchise S2",
                      "name_cn": "", "relation": "续集" }
                ]),
            ))
            .expect(1)
            .mount(&server)
            .await;

        // Season 2 (701) airs years later; its episode aired 2026-06-21 while
        // the media server reports 2026-06-20 — a one-day skew within tolerance.
        mount_api_subject(&server, 701, "Franchise S2", Some("2026-01-01"))
            .await;
        mount_api_episodes_with_dates(&server, 701, vec![(204, "2026-06-21")])
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/701/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([
                    { "id": 700, "name": "Franchise",
                      "name_cn": "", "relation": "前传" }
                ]),
            ))
            .expect(0)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["Franchise"];

        // First episode belongs to season 1 → walks the full chain, selects 700.
        let s1 = WebScrapeReq {
            series: "Franchise",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: Some("2017-01-01"),
            season_premiere_date: Some("2017-01-01"),
            episode_air_date: Some("2017-01-07"),
        };
        let first =
            resolve_by_web_scrape_with_chain(&s1, &mut cache, &api).await;
        assert_eq!(
            first,
            Some(700),
            "season 1 episode resolves to subject 700"
        );

        // Later season-2 episode, resolved against the SAME cache. The pool must
        // be rebuilt to include 701 even though its relations are now cached.
        let s2 = WebScrapeReq {
            series: "Franchise",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: Some("2017-01-01"),
            season_premiere_date: Some("2017-01-01"),
            episode_air_date: Some("2026-06-20"),
        };
        let second =
            resolve_by_web_scrape_with_chain(&s2, &mut cache, &api).await;
        assert_eq!(
            second,
            Some(701),
            "season 2 episode still resolves after the cache was warmed"
        );
    }

    // ── mark_episodes_watched PATCH chunking ──────────────────────────────────

    #[tokio::test]
    async fn mark_episodes_watched_chunks_to_100() {
        let server = MockServer::start().await;
        // The endpoint is called twice for 150 episode IDs (100 + 50).
        Mock::given(method("PATCH"))
            .and(path("/users/-/collections/42/episodes"))
            .respond_with(ResponseTemplate::new(204))
            .expect(2)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let ep_ids: Vec<u64> = (1..=150).collect();
        api.mark_episodes_watched(42, &ep_ids).await.unwrap();
    }

    // ── get_user_eps_collection (local deviation P1-7) ────────────────────

    fn user_eps_page(first_id: u64, count: u64) -> Vec<serde_json::Value> {
        (0..count)
            .map(|i| {
                serde_json::json!({
                    "type": 2,
                    "episode": {
                        "id": first_id + i,
                        "sort": (first_id + i) as f64,
                        "ep": (first_id + i) as f64,
                    }
                })
            })
            .collect()
    }

    #[tokio::test]
    async fn get_user_eps_collection_paginates_and_keys_by_ep_id() {
        // total 101 at limit 100: page 2 must be fetched. The last
        // entry is sort 6.5 with its own ep_id, distinct from sort 6
        // (id 6) on page 1 — keying by `sort as u64` collapsed them.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/-/collections/42/episodes"))
            .and(query_param("limit", "100"))
            .and(query_param("offset", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 101,
                    "data": user_eps_page(1, 100),
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/users/-/collections/42/episodes"))
            .and(query_param("limit", "100"))
            .and(query_param("offset", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 101,
                    "data": [{
                        "type": 0,
                        "episode": { "id": 6501, "sort": 6.5, "ep": 6.5 }
                    }],
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let map = api.get_user_eps_collection(42).await.unwrap();
        assert_eq!(map.len(), 101);
        assert!(map.get(&6).is_some_and(|e| e.watched && e.sort == 6.0));
        assert!(
            map.get(&6501).is_some_and(|e| !e.watched && e.sort == 6.5),
            "6.5 must keep its own entry and fractional sort"
        );
    }

    #[tokio::test]
    async fn get_user_eps_collection_missing_data_or_total_errors() {
        // Missing `data`/`total` is an error, not an empty success that
        // reads as "nothing watched".
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/-/collections/1/episodes"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "total": 3 })),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/users/-/collections/2/episodes"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "data": [] })),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/users/-/collections/3/episodes"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "total": 1, "data": null }),
                ),
            )
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        for (subject, field) in [(1, "data"), (2, "total"), (3, "data")] {
            let err = api.get_user_eps_collection(subject).await.unwrap_err();
            assert!(
                matches!(err, SyncError::MissingField { field: f } if f == field),
                "subject {subject}: expected MissingField {field}, got {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn get_user_eps_collection_short_of_total_errors() {
        // Page 1 returns 2 of total 5, page 2 is empty: truncated
        // collection must error, not return the partial 2.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/-/collections/42/episodes"))
            .and(query_param("offset", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 5,
                    "data": user_eps_page(1, 2),
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/users/-/collections/42/episodes"))
            .and(query_param("offset", "2"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "total": 5, "data": [] }),
                ),
            )
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let err = api.get_user_eps_collection(42).await.unwrap_err();
        assert!(
            matches!(err, SyncError::MissingField { field: "data" }),
            "short-of-total must error, got {err:?}"
        );
    }

    #[tokio::test]
    async fn get_user_eps_collection_repeated_page_errors_not_partial() {
        // Local deviation (P2-6): a server/proxy ignoring `offset`
        // repeats page 1 (total 250). Counting it three times would
        // reach total with only 100 unique entries; must error on
        // the second page instead of returning a silent partial.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/-/collections/42/episodes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 250,
                    "data": user_eps_page(1, 100),
                }),
            ))
            .expect(2)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let err = api.get_user_eps_collection(42).await.unwrap_err();
        assert!(
            matches!(&err, SyncError::Api { body, .. } if body.contains("repeated page")),
            "repeated page must error, got {err:?}"
        );
    }

    #[tokio::test]
    async fn get_user_eps_collection_legit_duplicate_head_ok() {
        // P2-6 precision: page 2 head repeats page 1 head id but the
        // rest is new — legit duplicate, must not hard-block.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/-/collections/42/episodes"))
            .and(query_param("offset", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"total": 150, "data": user_eps_page(1, 100)}),
            )).expect(1).mount(&server).await;
        let mut page2 = vec![
            serde_json::json!({"type":2,"episode":{"id":1,"sort":1.0,"ep":1.0}}),
        ];
        page2.extend(user_eps_page(101, 49));
        Mock::given(method("GET"))
            .and(path("/users/-/collections/42/episodes"))
            .and(query_param("offset", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({"total": 150, "data": page2}),
            ))
            .expect(1)
            .mount(&server)
            .await;
        let api = make_api(&server).await;
        let map = api.get_user_eps_collection(42).await.unwrap();
        assert_eq!(map.len(), 149);
    }

    #[tokio::test]
    async fn get_user_eps_collection_partial_overlap_errors() {
        // Tail page repeats an earlier non-adjacent window: raw count
        // reaches total 250 with only 200 unique — terminal check.
        let server = MockServer::start().await;
        for (offset, first, count) in
            [(0u64, 1u64, 100u64), (100, 101, 100), (200, 1, 50)]
        {
            Mock::given(method("GET"))
                .and(path("/users/-/collections/42/episodes"))
                .and(query_param("offset", offset.to_string().as_str()))
                .respond_with(ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({"total": 250, "data": user_eps_page(first, count)}),
                )).expect(1).mount(&server).await;
        }
        let api = make_api(&server).await;
        let err = api.get_user_eps_collection(42).await.unwrap_err();
        assert!(
            matches!(&err, SyncError::Api{body,..} if body.contains("partial overlap")),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn get_user_eps_collection_page_cap_errors_not_partial() {
        // total beyond the 100-page cap: exactly 100 requests, then an
        // error instead of a partial collection.
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;
        let server = MockServer::start().await;
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = hits.clone();
        Mock::given(method("GET"))
            .and(path("/users/-/collections/42/episodes"))
            .respond_with(move |req: &wiremock::Request| {
                hits_clone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let offset: u64 = req
                    .url
                    .query_pairs()
                    .find(|(k, _)| k == "offset")
                    .and_then(|(_, v)| v.parse().ok())
                    .unwrap_or(0);
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "total": 10_001,
                    "data": user_eps_page(offset + 1, 100),
                }))
            })
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let err = api.get_user_eps_collection(42).await.unwrap_err();
        assert!(
            matches!(err, SyncError::Api { status: 200, .. }),
            "page cap must error, got {err:?}"
        );
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 100);
    }

    // ── maybe_mark_subject_watched (Stage 7) ─────────────────────────────────

    /// Mount subject + episodes + user collection on a single server.
    async fn mock_subject_and_episodes(
        server: &MockServer,
        id: u64,
        name: &str,
        start_date: &str,
    ) {
        mock_subject_only(server, id, name, start_date).await;
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .and(wiremock::matchers::query_param(
                "subject_id",
                id.to_string().as_str(),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 1,
                    "data": [{ "sort": 1.0, "name": "", "name_cn": "" }]
                }),
            ))
            .mount(server)
            .await;
    }

    async fn mock_subject_only(
        server: &MockServer,
        id: u64,
        name: &str,
        start_date: &str,
    ) {
        Mock::given(method("GET"))
            .and(path(format!("/subjects/{id}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "id": id, "name": name, "name_cn": "",
                    "date": start_date,
                }),
            ))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn maybe_mark_subject_watched_upgrades_when_all_done() {
        let server = MockServer::start().await;

        // Episode list: 1 main episode.
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 1,
                    "data": [{ "sort": 1.0, "ep": 1.0, "id": 101 }]
                }),
            ))
            .mount(&server)
            .await;

        // User collection: episode 1 is watched.
        Mock::given(method("GET"))
            .and(path("/users/-/collections/10/episodes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 1,
                    "data": [
                        {
                            "episode": {
                                "id": 101, "sort": 1.0, "ep": 1.0
                            },
                            "type": 2
                        }
                    ]
                }),
            ))
            .mount(&server)
            .await;

        // The function should POST Watched (2) for the subject.
        Mock::given(method("POST"))
            .and(path("/users/-/collections/10"))
            .respond_with(ResponseTemplate::new(202))
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        api.maybe_mark_subject_watched(10).await.unwrap();
    }

    #[tokio::test]
    async fn maybe_mark_subject_watched_skips_when_incomplete() {
        let server = MockServer::start().await;

        // Episode list: 2 main episodes.
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 2,
                    "data": [
                        { "sort": 1.0, "ep": 1.0, "id": 101 },
                        { "sort": 2.0, "ep": 2.0, "id": 102 }
                    ]
                }),
            ))
            .mount(&server)
            .await;

        // User collection: only episode 1 is watched; episode 2 is not.
        Mock::given(method("GET"))
            .and(path("/users/-/collections/10/episodes"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 2,
                    "data": [
                        {
                            "episode": { "id": 101, "sort": 1.0, "ep": 1.0 },
                            "type": 2
                        },
                        {
                            "episode": { "id": 102, "sort": 2.0, "ep": 2.0 },
                            "type": 1
                        }
                    ]
                }),
            ))
            .mount(&server)
            .await;

        // POST must NOT be called.
        Mock::given(method("POST"))
            .and(path("/users/-/collections/10"))
            .respond_with(ResponseTemplate::new(202))
            .expect(0)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        api.maybe_mark_subject_watched(10).await.unwrap();
        // Verification: if the mock's .expect(0) fires a POST, it panics at drop.
    }

    #[tokio::test]
    async fn resolve_falls_back_to_season_premiere_when_episodes_lack_air_dates()
     {
        let server = MockServer::start().await;
        mount_api_search(&server, vec![(400, "Family Guy")]).await;
        mount_api_subject(&server, 400, "Family Guy", Some("1999-01-31")).await;
        mount_api_episodes_with_dates(&server, 400, vec![(1, "")]).await;

        Mock::given(method("GET"))
            .and(path("/subjects/400/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([
                    { "id": 401, "name": "Family Guy (Season 15)",
                      "name_cn": "恶搞之家 第十五季", "relation": "续集" }
                ]),
            ))
            .mount(&server)
            .await;
        mount_api_subject(
            &server,
            401,
            "Family Guy (Season 15)",
            Some("2016-09-25"),
        )
        .await;
        mount_api_episodes_with_dates(&server, 401, vec![(1, ""), (2, "")])
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/401/subjects"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([])),
            )
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["Family Guy"];
        let req = WebScrapeReq {
            series: "Family Guy",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: Some("1999-01-31"),
            season_premiere_date: Some("2016-09-25"),
            episode_air_date: Some("2016-10-02"),
        };

        let id = resolve_by_web_scrape_with_chain(&req, &mut cache, &api).await;
        assert_eq!(id, Some(401));
    }

    // ── BFS: different worldview fallback and sequel traversal ────────────────

    #[tokio::test]
    async fn bfs_falls_back_to_different_worldview_and_sequels() {
        let server = MockServer::start().await;

        // Search returns root subject 1000 ("JoJo Root").
        mount_api_search(&server, vec![(1000, "JoJoAnime")]).await;
        mount_api_subject(&server, 1000, "JoJoAnime", Some("2012-10-06")).await;
        mount_api_episodes_with_dates(&server, 1000, vec![(1, "2012-10-06")])
            .await;

        // Root subject has sequel 1001, a non-anime book 1002, and different worldview anime 2000.
        Mock::given(method("GET"))
            .and(path("/subjects/1000/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([
                    { "id": 1001, "name": "JoJo Part 2", "relation": "续集", "type": 2 },
                    { "id": 1002, "name": "JoJo Manga", "relation": "不同世界观", "type": 1 },
                    { "id": 2000, "name": "JoJo SBR 1st", "relation": "不同世界观", "type": 2 }
                ]),
            ))
            .mount(&server)
            .await;

        // Main chain sequel 1001 (airs 2014, no match for 2026-09-25).
        mount_api_subject(&server, 1001, "JoJo Part 2", Some("2014-04-04"))
            .await;
        mount_api_episodes_with_dates(&server, 1001, vec![(1, "2014-04-04")])
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/1001/subjects"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([])),
            )
            .mount(&server)
            .await;

        // Different worldview node 2000 (SBR 1st STAGE) airs spring 2026.
        mount_api_subject(&server, 2000, "JoJo SBR 1st", Some("2026-03-19"))
            .await;
        mount_api_episodes_with_dates(&server, 2000, vec![(1, "2026-03-19")])
            .await;

        // Node 2000 has sequel 2001 (SBR 2nd STAGE).
        Mock::given(method("GET"))
            .and(path("/subjects/2000/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([
                    { "id": 2001, "name": "JoJo SBR 2nd", "relation": "续集", "type": 2 }
                ]),
            ))
            .mount(&server)
            .await;

        // Sequel 2001 contains the matching episode airing on 2026-09-25!
        mount_api_subject(&server, 2001, "JoJo SBR 2nd", Some("2026-09-25"))
            .await;
        mount_api_episodes_with_dates(
            &server,
            2001,
            vec![(1, "2026-09-18"), (2, "2026-09-25")],
        )
        .await;
        Mock::given(method("GET"))
            .and(path("/subjects/2001/subjects"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([])),
            )
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["JoJoAnime"];
        let req = WebScrapeReq {
            series: "JoJoAnime",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: Some("2012-10-06"),
            season_premiere_date: Some("2026-09-25"),
            episode_air_date: Some("2026-09-25"),
        };

        let id = resolve_by_web_scrape_with_chain(&req, &mut cache, &api).await;
        // Node 2001 should be resolved via different worldview -> sequel traversal.
        assert_eq!(id, Some(2001));
    }

    // ── BFS: same worldview fallback ──────────────────────────────────────────

    #[tokio::test]
    async fn bfs_falls_back_to_same_worldview_when_different_worldview_empty() {
        let server = MockServer::start().await;

        // Search returns root subject 3000 ("Index").
        mount_api_search(&server, vec![(3000, "IndexAnime")]).await;
        mount_api_subject(&server, 3000, "IndexAnime", Some("2008-10-04"))
            .await;
        mount_api_episodes_with_dates(&server, 3000, vec![(1, "2008-10-04")])
            .await;

        // Root subject has same worldview node 4000 ("Railgun").
        Mock::given(method("GET"))
            .and(path("/subjects/3000/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([
                    { "id": 4000, "name": "RailgunAnime", "relation": "相同世界观", "type": 2 }
                ]),
            ))
            .mount(&server)
            .await;

        // Node 4000 airs on 2020-01-10.
        mount_api_subject(&server, 4000, "RailgunAnime", Some("2020-01-10"))
            .await;
        mount_api_episodes_with_dates(&server, 4000, vec![(1, "2020-01-10")])
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/4000/subjects"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([])),
            )
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["IndexAnime"];
        let req = WebScrapeReq {
            series: "IndexAnime",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: Some("2008-10-04"),
            season_premiere_date: Some("2020-01-10"),
            episode_air_date: Some("2020-01-10"),
        };

        let id = resolve_by_web_scrape_with_chain(&req, &mut cache, &api).await;
        // Node 4000 should be resolved via same worldview fallback.
        assert_eq!(id, Some(4000));
    }

    // ── BFS: causality pruning when subject premiered after target air_date ───

    #[tokio::test]
    async fn bfs_prunes_sequels_when_subject_premiered_after_target_air_date() {
        let server = MockServer::start().await;

        // Search returns root subject 7000 (premiered 2010).
        mount_api_search(&server, vec![(7000, "OldAnime")]).await;
        mount_api_subject(&server, 7000, "OldAnime", Some("2010-01-01")).await;
        mount_api_episodes_with_dates(&server, 7000, vec![(1, "2010-01-08")])
            .await;

        // Root subject has a different worldview reboot 8000 that premiered in 2024.
        Mock::given(method("GET"))
            .and(path("/subjects/7000/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([
                    { "id": 8000, "name": "RebootAnime", "relation": "不同世界观", "type": 2 }
                ]),
            ))
            .mount(&server)
            .await;

        // Reboot 8000 premiered in 2024.
        mount_api_subject(&server, 8000, "RebootAnime", Some("2024-01-01"))
            .await;
        mount_api_episodes_with_dates(&server, 8000, vec![(1, "2024-01-08")])
            .await;

        // Expect 0 requests to /subjects/8000/subjects because 8000 started in 2024
        // and target episode is from 2010! Sequels must be pruned before making an API call.
        Mock::given(method("GET"))
            .and(path("/subjects/8000/subjects"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([])),
            )
            .expect(0)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["OldAnime"];
        let req = WebScrapeReq {
            series: "OldAnime",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: Some("2010-01-01"),
            season_premiere_date: Some("2010-01-01"),
            episode_air_date: Some("2010-01-15"),
        };

        let id = resolve_by_web_scrape_with_chain(&req, &mut cache, &api).await;
        assert_eq!(id, None);
    }

    #[tokio::test]
    async fn bfs_allows_early_stream_within_30_days_tolerance() {
        let server = MockServer::start().await;

        // Search returns root subject 8100 (2020).
        mount_api_search(&server, vec![(8100, "BaseAnime")]).await;
        mount_api_subject(&server, 8100, "BaseAnime", Some("2020-01-01")).await;
        mount_api_episodes_with_dates(&server, 8100, vec![(1, "2020-01-08")])
            .await;

        // 8100 links to a different worldview spinoff 8200 whose TV premiere
        // is recorded as 2024-10-06 on Bangumi.
        Mock::given(method("GET"))
            .and(path("/subjects/8100/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([
                    { "id": 8200, "name": "SpinoffAnime", "relation": "不同世界观", "type": 2 }
                ]),
            ))
            .mount(&server)
            .await;

        // Spinoff 8200 officially premiered 2024-10-06, but had an advance stream
        // on 2024-09-20 (16 days earlier).
        mount_api_subject(&server, 8200, "SpinoffAnime", Some("2024-10-06"))
            .await;
        mount_api_episodes_with_dates(&server, 8200, vec![(1, "2024-09-20")])
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["BaseAnime"];
        let req = WebScrapeReq {
            series: "BaseAnime",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: Some("2020-01-01"),
            season_premiere_date: Some("2020-01-01"),
            episode_air_date: Some("2024-09-20"),
        };

        let id = resolve_by_web_scrape_with_chain(&req, &mut cache, &api).await;
        // Must NOT be pruned by 30-day tolerance, and should successfully resolve 8200.
        assert_eq!(id, Some(8200));
    }

    #[tokio::test]
    async fn stage1_detail_fetch_error_aborts_without_stage2_or_stage3_fallback()
     {
        let server = MockServer::start().await;

        // Stage 1 windowed search returns main series 420628.
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "filter": { "air_date": [">=2023-10-20"] }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 1,
                    "data": [{
                        "id": 420628,
                        "name": "薬屋のひとりごと",
                        "name_cn": "药屋少女的呢喃",
                        "rank": 50,
                        "rating": { "score": 8.2 }
                    }]
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        // Stage 2 / Stage 3 must NEVER be invoked when Stage 1 fails on detail fetch.
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "filter": { "air_date": [">=2023-10-07"] }
            })))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "total": 0, "data": [] }),
                ),
            )
            .expect(0)
            .mount(&server)
            .await;

        mount_api_subject(
            &server,
            420628,
            "药屋少女的呢喃",
            Some("2023-10-21"),
        )
        .await;
        // /episodes returns 500 error → must abort resolution cleanly.
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .and(wiremock::matchers::query_param("subject_id", "420628"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["药屋少女的呢喃", "薬屋のひとりごと"];
        let req = WebScrapeReq {
            series: "药屋少女的呢喃",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: Some("2023-10-22"),
            season_premiere_date: Some("2023-10-22"),
            episode_air_date: Some("2023-10-22"),
        };

        let id = resolve_by_web_scrape_with_chain(&req, &mut cache, &api).await;
        assert_eq!(id, None);
    }

    #[tokio::test]
    async fn stage1_search_error_aborts_without_fallback() {
        let server = MockServer::start().await;

        // Stage 1 search returns HTTP 500 → must abort without calling Stage 2/3.
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(ResponseTemplate::new(500))
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["药屋少女的呢喃"];
        let req = WebScrapeReq {
            series: "药屋少女的呢喃",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: Some("2023-10-22"),
            season_premiere_date: Some("2023-10-22"),
            episode_air_date: Some("2023-10-22"),
        };

        let id = resolve_by_web_scrape_with_chain(&req, &mut cache, &api).await;
        assert_eq!(id, None);
    }

    #[tokio::test]
    async fn root_hit_short_circuits_second_keyword_and_skips_chain_fetch() {
        let server = MockServer::start().await;

        // First keyword ("药屋少女的呢喃") returns 420628.
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "keyword": "药屋少女的呢喃"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 1,
                    "data": [{
                        "id": 420628,
                        "name": "薬屋のひとりごと",
                        "name_cn": "药屋少女的呢喃",
                        "rank": 50,
                        "rating": { "score": 8.2 }
                    }]
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        // Second keyword ("薬屋のひとりごと") MUST NOT be queried once first hits.
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "keyword": "薬屋のひとりごと"
            })))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "total": 0, "data": [] }),
                ),
            )
            .expect(0)
            .mount(&server)
            .await;

        mount_api_subject(
            &server,
            420628,
            "药屋少女的呢喃",
            Some("2023-10-21"),
        )
        .await;
        mount_api_episodes_with_dates(&server, 420628, vec![(1, "2023-10-21")])
            .await;

        // Relation chain MUST NOT be fetched when root directly matches ep_date.
        Mock::given(method("GET"))
            .and(path("/subjects/420628/subjects"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([])),
            )
            .expect(0)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["药屋少女的呢喃", "薬屋のひとりごと"];
        let req = WebScrapeReq {
            series: "药屋少女的呢喃",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: Some("2023-10-22"),
            season_premiere_date: Some("2023-10-22"),
            episode_air_date: Some("2023-10-22"),
        };

        let id = resolve_by_web_scrape_with_chain(&req, &mut cache, &api).await;
        assert_eq!(id, Some(420628));
    }

    #[tokio::test]
    async fn directional_sequel_probe_stops_at_season2_without_fetching_season3_or_prequel()
     {
        let server = MockServer::start().await;

        // Root is Season 1 (420628, started 2023-10-21).
        mount_api_search(&server, vec![(420628, "药屋少女的呢喃")]).await;
        mount_api_subject(
            &server,
            420628,
            "药屋少女的呢喃",
            Some("2023-10-21"),
        )
        .await;
        mount_api_episodes_with_dates(&server, 420628, vec![(1, "2023-10-21")])
            .await;

        // Season 1 links to Season 2 (续集) and an old prequel (前传).
        Mock::given(method("GET"))
            .and(path("/subjects/420628/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([
                    { "id": 486347, "name": "薬屋のひとりごと 第2期", "name_cn": "药屋少女的呢喃 第二季", "relation": "续集", "type": 2 },
                    { "id": 9005, "name": "OldPrequel", "relation": "前传", "type": 2 }
                ]),
            ))
            .mount(&server)
            .await;

        // Prequel 9005 MUST NOT be fetched when target episode is later than S1.
        Mock::given(method("GET"))
            .and(path("/subjects/9005"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "id": 9005, "name": "OldPrequel" }),
            ))
            .expect(0)
            .mount(&server)
            .await;

        // Season 2 matches target air_date 2025-01-10.
        mount_api_subject(
            &server,
            486347,
            "药屋少女的呢喃 第二季",
            Some("2025-01-10"),
        )
        .await;
        mount_api_episodes_with_dates(
            &server,
            486347,
            vec![(25, "2025-01-10")],
        )
        .await;

        // Season 2's relations (Season 3) MUST NOT be fetched once S2 matches.
        Mock::given(method("GET"))
            .and(path("/subjects/486347/subjects"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([])),
            )
            .expect(0)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["药屋少女的呢喃"];
        let req = WebScrapeReq {
            series: "药屋少女的呢喃",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: Some("2023-10-22"),
            season_premiere_date: Some("2025-01-10"),
            episode_air_date: Some("2025-01-10"),
        };

        let id = resolve_by_web_scrape_with_chain(&req, &mut cache, &api).await;
        assert_eq!(id, Some(486347));
    }

    #[tokio::test]
    async fn directional_dead_end_falls_back_to_full_chain() {
        let server = MockServer::start().await;

        // Root 500 started 2020-01-01; target episode aired 2024-01-10 (later),
        // so directional probe checks `续集` first, finds none (dead end),
        // then falls back to full chain which follows `不同演绎` to 600.
        mount_api_search(&server, vec![(500, "BranchAnime")]).await;
        mount_api_subject(&server, 500, "BranchAnime", Some("2020-01-01"))
            .await;
        mount_api_episodes_with_dates(&server, 500, vec![(1, "2020-01-01")])
            .await;

        Mock::given(method("GET"))
            .and(path("/subjects/500/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([
                    { "id": 600, "name": "BranchAnime Remake", "relation": "不同演绎", "type": 2 }
                ]),
            ))
            .mount(&server)
            .await;

        mount_api_subject(
            &server,
            600,
            "BranchAnime Remake",
            Some("2024-01-10"),
        )
        .await;
        mount_api_episodes_with_dates(&server, 600, vec![(1, "2024-01-10")])
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["BranchAnime"];
        let req = WebScrapeReq {
            series: "BranchAnime",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: Some("2020-01-01"),
            season_premiere_date: Some("2024-01-10"),
            episode_air_date: Some("2024-01-10"),
        };

        let id = resolve_by_web_scrape_with_chain(&req, &mut cache, &api).await;
        assert_eq!(id, Some(600));
    }

    #[tokio::test]
    async fn search_subjects_api_malformed_data_aborts_without_stage2_fallback()
    {
        let server = MockServer::start().await;

        // Stage 1 returns HTTP 200 with malformed `data` (not an array).
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "filter": { "air_date": [">=2023-10-20"] }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "total": 1, "data": "not-an-array" }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        // Stage 2 / Stage 3 must NEVER run when Stage 1 payload is malformed.
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "filter": { "air_date": [">=2023-10-07"] }
            })))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "total": 0, "data": [] }),
                ),
            )
            .expect(0)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["药屋少女的呢喃"];
        let req = WebScrapeReq {
            series: "药屋少女的呢喃",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: Some("2023-10-22"),
            season_premiere_date: Some("2023-10-22"),
            episode_air_date: Some("2023-10-22"),
        };

        let res =
            resolve_by_web_scrape_with_chain_result(&req, &mut cache, &api)
                .await;
        assert!(res.is_err());
    }

    #[tokio::test]
    async fn search_subjects_api_switches_to_legacy_immediately_on_503() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let server = MockServer::start().await;
        let v0_attempts = std::sync::Arc::new(AtomicUsize::new(0));
        let v0_clone = v0_attempts.clone();

        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(move |_req: &wiremock::Request| {
                v0_clone.fetch_add(1, Ordering::SeqCst);
                ResponseTemplate::new(503)
            })
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/search/subject/%E8%8D%AF%E5%B1%8B%E5%B0%91%E5%A5%B3%E7%9A%84%E5%91%A2%E5%96%83"))
            .and(query_param("type", "2"))
            .and(query_param("responseGroup", "large"))
            .and(query_param("max_results", "25"))
            .and(NoAuthHeader)
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "results": 1,
                    "list": [{
                        "id": 420628,
                        "type": 2,
                        "name": "薬屋のひとりごと",
                        "name_cn": "药屋少女的呢喃",
                        "air_date": "2023-10-21",
                        "rank": 979,
                        "rating": { "score": 7.5 }
                    }]
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let results = api
            .search_subjects_api(
                "药屋少女的呢喃",
                &["药屋少女的呢喃"],
                50,
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results.first().map(|c| c.subject_id), Some(420628));
        assert_eq!(v0_attempts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn movie_locks_data0_directly_without_chain_fetch() {
        let server = MockServer::start().await;

        mount_api_search(&server, vec![(100, "MovieA"), (200, "MovieB")]).await;
        mount_api_subject(&server, 100, "MovieA", Some("2024-05-01")).await;
        mount_api_episodes(&server, 100, vec![1]).await;
        // Second candidate and relation chain must NOT be fetched.
        Mock::given(method("GET"))
            .and(path("/subjects/200"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/100/subjects"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([])),
            )
            .expect(0)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["MovieA", "MovieAlt"];
        let req = WebScrapeReq {
            series: "MovieA",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: None,
            season_premiere_date: Some("2024-05-01"),
            episode_air_date: None,
        };
        let id = resolve_by_web_scrape_with_chain(&req, &mut cache, &api).await;
        assert_eq!(id, Some(100));
    }

    #[tokio::test]
    async fn stage1_blindly_locks_data0_for_noisy_and_spinoff_titles() {
        let server = MockServer::start().await;

        // Noisy query (`"斗破苍穹 啊手动阀手动阀"`) has edit similarity < 0.5
        // against `"斗破苍穹"`, yet Stage 1 must still blindly lock `data[0]`.
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "keyword": "斗破苍穹 啊手动阀手动阀"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 1,
                    "data": [{
                        "id": 2001,
                        "name": "斗破苍穹",
                        "name_cn": "斗破苍穹",
                        "rank": 100,
                        "rating": { "score": 6.8 }
                    }]
                }),
            ))
            .mount(&server)
            .await;
        mount_api_subject(&server, 2001, "斗破苍穹", Some("2017-01-07")).await;
        mount_api_episodes_with_dates(&server, 2001, vec![(1, "2017-01-07")])
            .await;

        // Spinoff query (`"斗破苍穹 Q版小剧场"`) must lock the spinoff directly.
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "keyword": "斗破苍穹 Q版小剧场"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 2,
                    "data": [
                        { "id": 2002, "name": "斗破苍穹 Q版小剧场", "name_cn": "斗破苍穹 Q版小剧场", "rank": 200, "rating": { "score": 6.0 } },
                        { "id": 2001, "name": "斗破苍穹", "name_cn": "斗破苍穹", "rank": 100, "rating": { "score": 6.8 } }
                    ]
                }),
            ))
            .mount(&server)
            .await;
        mount_api_subject(
            &server,
            2002,
            "斗破苍穹 Q版小剧场",
            Some("2017-01-07"),
        )
        .await;
        mount_api_episodes_with_dates(&server, 2002, vec![(1, "2017-01-07")])
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();

        let kws_noisy: &[&str] = &["斗破苍穹 啊手动阀手动阀"];
        let req_noisy = WebScrapeReq {
            series: "斗破苍穹",
            keywords: kws_noisy,
            alt_titles: &[],
            search_floor_date: Some("2017-01-07"),
            season_premiere_date: Some("2017-01-07"),
            episode_air_date: Some("2017-01-07"),
        };
        assert_eq!(
            resolve_by_web_scrape_with_chain(&req_noisy, &mut cache, &api)
                .await,
            Some(2001)
        );

        let kws_spinoff: &[&str] = &["斗破苍穹 Q版小剧场"];
        let req_spinoff = WebScrapeReq {
            series: "斗破苍穹 Q版小剧场",
            keywords: kws_spinoff,
            alt_titles: &[],
            search_floor_date: Some("2017-01-07"),
            season_premiere_date: Some("2017-01-07"),
            episode_air_date: Some("2017-01-07"),
        };
        assert_eq!(
            resolve_by_web_scrape_with_chain(&req_spinoff, &mut cache, &api)
                .await,
            Some(2002)
        );
    }

    #[tokio::test]
    async fn stage3_low_score_data0_does_not_promote_data1() {
        let server = MockServer::start().await;

        // Stage 1 and Stage 2 return empty.
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "filter": { "air_date": [">=2024-03-30"] }
            })))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "total": 0, "data": [] }),
                ),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({
                "filter": { "air_date": [">=2024-03-17"] }
            })))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "total": 0, "data": [] }),
                ),
            )
            .mount(&server)
            .await;

        // Stage 3 unbounded search has an unrelated `data[0]` (< 0.3) and a
        // matching `data[1]`. Must NOT drop `data[0]` and promote `data[1]`.
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 2,
                    "data": [
                        { "id": 10, "name": "zzzzzzzzzz", "name_cn": "", "rank": 10, "rating": { "score": 7.0 } },
                        { "id": 20, "name": "TargetTitle", "name_cn": "", "rank": 11, "rating": { "score": 8.0 } }
                    ]
                }),
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/20"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["TargetTitle"];
        let req = WebScrapeReq {
            series: "TargetTitle",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: Some("2024-04-01"),
            season_premiere_date: Some("2024-04-01"),
            episode_air_date: Some("2024-04-01"),
        };

        let res =
            resolve_by_web_scrape_with_chain_result(&req, &mut cache, &api)
                .await
                .unwrap();
        assert_eq!(res, None);
    }

    #[tokio::test]
    async fn deferred_over_30_does_not_starve_root_full_chain() {
        let server = MockServer::start().await;

        // Build 1 root (1) + 35 deferred candidates (1000..1035).
        let mut data = vec![serde_json::json!({
            "id": 1, "name": "ChainRoot", "name_cn": "", "rank": 1, "rating": { "score": 8.0 }
        })];
        for i in 1000u64..1035 {
            data.push(serde_json::json!({
                "id": i, "name": format!("ChainRoot Extra {i}"), "name_cn": "", "rank": 500, "rating": { "score": 5.0 }
            }));
        }
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "total": data.len(), "data": data }),
            ))
            .mount(&server)
            .await;

        mount_api_subject(&server, 1, "ChainRoot", Some("2020-01-01")).await;
        mount_api_episodes_with_dates(&server, 1, vec![(1, "2020-01-01")])
            .await;
        // Root has only `不同演绎` (no `续集`), so Step 3 hits DeadEnd and Step 4a
        // must expand `root` FIRST (finding 2) before touching any deferred item.
        Mock::given(method("GET"))
            .and(path("/subjects/1/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([
                    { "id": 2, "name": "ChainRoot Alt", "relation": "不同演绎", "type": 2 }
                ]),
            ))
            .expect(1)
            .mount(&server)
            .await;
        mount_api_subject(&server, 2, "ChainRoot Alt", Some("2024-02-01"))
            .await;
        mount_api_episodes_with_dates(&server, 2, vec![(1, "2024-02-01")])
            .await;

        // None of the deferred entries should be fetched since Step 4a hits.
        Mock::given(method("GET"))
            .and(path("/subjects/1000"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["ChainRoot"];
        let req = WebScrapeReq {
            series: "ChainRoot",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: Some("2020-01-01"),
            season_premiere_date: Some("2024-02-01"),
            episode_air_date: Some("2024-02-01"),
        };

        assert_eq!(
            resolve_by_web_scrape_with_chain(&req, &mut cache, &api).await,
            Some(2)
        );
    }

    #[tokio::test]
    async fn related_404_is_cached_across_steps() {
        let server = MockServer::start().await;

        mount_api_search(&server, vec![(3001, "SoloAnime")]).await;
        mount_api_subject(&server, 3001, "SoloAnime", Some("2023-01-01")).await;
        mount_api_episodes_with_dates(&server, 3001, vec![(1, "2023-01-01")])
            .await;

        // HTTP 404 on /subjects/3001/subjects must be queried ONLY once across
        // Step 3 (directional probe) and Step 4a/4b (full chain + worldview).
        Mock::given(method("GET"))
            .and(path("/subjects/3001/subjects"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["SoloAnime"];
        let req = WebScrapeReq {
            series: "SoloAnime",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: Some("2023-01-01"),
            season_premiere_date: Some("2023-01-01"),
            episode_air_date: Some("2024-06-01"),
        };

        assert_eq!(
            resolve_by_web_scrape_with_chain_result(&req, &mut cache, &api)
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn resolve_result_distinguishes_transient_error_from_not_found() {
        let server_err = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server_err)
            .await;
        let api_err = make_api(&server_err).await;
        let mut cache_err = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["SomeAnime"];
        let req = WebScrapeReq {
            series: "SomeAnime",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: Some("2024-01-01"),
            season_premiere_date: Some("2024-01-01"),
            episode_air_date: Some("2024-01-01"),
        };
        assert!(
            resolve_by_web_scrape_with_chain_result(
                &req,
                &mut cache_err,
                &api_err
            )
            .await
            .is_err()
        );

        let server_ok = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "total": 0, "data": [] }),
                ),
            )
            .mount(&server_ok)
            .await;
        let api_ok = make_api(&server_ok).await;
        let mut cache_ok = crate::bangumi_web::ScrapeCache::default();
        assert_eq!(
            resolve_by_web_scrape_with_chain_result(
                &req,
                &mut cache_ok,
                &api_ok
            )
            .await
            .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn unbounded_stage1_applies_root_similarity_gate() {
        let server = MockServer::start().await;

        // No floor / premiere date → Stage 1 itself is an unbounded pure-text
        // search. An unrelated `data[0]` must be rejected by the lenient 0.5
        // gate instead of being blindly locked (and must not promote `data[1]`).
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 2,
                    "data": [
                        { "id": 10, "name": "zzzzzzzzzz", "name_cn": "", "rank": 10, "rating": { "score": 7.0 } },
                        { "id": 20, "name": "TargetMovie", "name_cn": "", "rank": 11, "rating": { "score": 8.0 } }
                    ]
                }),
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/10"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/20"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["TargetMovie"];
        let req = WebScrapeReq {
            series: "TargetMovie",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: None,
            season_premiere_date: None,
            episode_air_date: None,
        };

        assert_eq!(
            resolve_by_web_scrape_with_chain_result(&req, &mut cache, &api)
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn deferred_without_episode_dates_does_not_bypass_all_candidates_have_dates()
     {
        let server = MockServer::start().await;

        // `data[0]` (root) has dated episodes that do NOT match target air_date.
        // `data[1]` (deferred OVA) matches title score >= 0.3 but has NO
        // episode air dates. It must be truncated after missing in Step 4c so
        // `all_candidates_have_dates` stays `true` and resolution returns None
        // instead of falling back to `select_subject_by_start_date`.
        mount_api_search(
            &server,
            vec![(4001, "DatedRoot"), (4002, "DatedRoot OVA")],
        )
        .await;
        mount_api_subject(&server, 4001, "DatedRoot", Some("2024-01-01")).await;
        mount_api_episodes_with_dates(&server, 4001, vec![(1, "2024-01-01")])
            .await;
        mount_api_subject(&server, 4002, "DatedRoot OVA", Some("2024-01-01"))
            .await;
        mount_api_episodes(&server, 4002, vec![]).await;
        Mock::given(method("GET"))
            .and(path("/subjects/4001/subjects"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([])),
            )
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["DatedRoot"];
        let req = WebScrapeReq {
            series: "DatedRoot",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: Some("2024-01-01"),
            season_premiere_date: Some("2024-01-01"),
            episode_air_date: Some("2024-06-01"),
        };

        let res =
            resolve_by_web_scrape_with_chain_result(&req, &mut cache, &api)
                .await
                .unwrap();
        assert_eq!(res, None);
    }

    #[tokio::test]
    async fn directional_dead_end_at_30_nodes_still_expands_opposite_direction()
    {
        let server = MockServer::start().await;

        // Root 100 starts 2020-01-01 and target episode is 2024-01-01, while
        // `续集` has a 32-node dead-end chain (101..=132) that exhausts Step 3's
        // 30-node cap, and the real matching episode sits on `前传` (99).
        mount_api_search(&server, vec![(100, "LongChain")]).await;
        mount_api_subject(&server, 100, "LongChain", Some("2020-01-01")).await;
        mount_api_episodes_with_dates(&server, 100, vec![(1, "2020-01-01")])
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/100/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([
                    { "id": 101, "name": "Seq 101", "relation": "续集", "type": 2 },
                    { "id": 99, "name": "Prev 99", "relation": "前传", "type": 2 }
                ]),
            ))
            .expect(1)
            .mount(&server)
            .await;

        for id in 101u64..=132 {
            mount_api_subject(
                &server,
                id,
                &format!("Seq {id}"),
                Some("2021-01-01"),
            )
            .await;
            mount_api_episodes_with_dates(&server, id, vec![(1, "2021-01-01")])
                .await;
            let body = if id < 132 {
                serde_json::json!([
                    { "id": id + 1, "name": format!("Seq {}", id + 1), "relation": "续集", "type": 2 }
                ])
            } else {
                serde_json::json!([])
            };
            Mock::given(method("GET"))
                .and(path(format!("/subjects/{id}/subjects")))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .mount(&server)
                .await;
        }

        mount_api_subject(&server, 99, "Prev 99", Some("2024-01-01")).await;
        mount_api_episodes_with_dates(&server, 99, vec![(1, "2024-01-01")])
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/99/subjects"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!([])),
            )
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["LongChain"];
        let req = WebScrapeReq {
            series: "LongChain",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: Some("2020-01-01"),
            season_premiere_date: Some("2024-01-01"),
            episode_air_date: Some("2024-01-01"),
        };

        let res =
            resolve_by_web_scrape_with_chain_result(&req, &mut cache, &api)
                .await
                .unwrap();
        assert_eq!(res, Some(99));
    }

    #[tokio::test]
    async fn get_subject_malformed_payload_is_not_cached() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let server = MockServer::start().await;
        let attempts = std::sync::Arc::new(AtomicUsize::new(0));
        let attempts_clone = attempts.clone();

        Mock::given(method("GET"))
            .and(path("/subjects/12345"))
            .respond_with(move |_req: &wiremock::Request| {
                let n = attempts_clone.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    ResponseTemplate::new(200).set_body_json(
                        serde_json::json!({ "unexpected": true }),
                    )
                } else {
                    ResponseTemplate::new(200).set_body_json(
                        serde_json::json!({
                            "id": 12345,
                            "name": "Original Title",
                            "name_cn": "中文标题",
                            "date": "2024-04-01",
                            "platform": "TV"
                        }),
                    )
                }
            })
            .expect(2)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let err = api.get_subject(12345).await.unwrap_err();
        assert!(matches!(err, SyncError::Json(_)));
        let cache_key: Arc<str> = "subject:12345".into();
        assert!(api.cache.get(&cache_key).await.is_none());

        let subj = api.get_subject(12345).await.unwrap();
        assert_eq!(subj.id, 12345);
        assert_eq!(subj.name_cn, "中文标题");
        assert!(api.cache.get(&cache_key).await.is_some());
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn get_related_subjects_malformed_payload_is_not_cached() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let server = MockServer::start().await;
        let attempts = std::sync::Arc::new(AtomicUsize::new(0));
        let attempts_clone = attempts.clone();

        Mock::given(method("GET"))
            .and(path("/subjects/23456/subjects"))
            .respond_with(move |_req: &wiremock::Request| {
                let n = attempts_clone.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!({ "error": "bad" }))
                } else {
                    ResponseTemplate::new(200).set_body_json(
                        serde_json::json!([
                            {
                                "id": 23457,
                                "type": 2,
                                "name": "Sequel",
                                "name_cn": "续篇",
                                "relation": "续集"
                            }
                        ]),
                    )
                }
            })
            .expect(2)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let err = api.get_related_subjects(23456).await.unwrap_err();
        assert!(matches!(err, SyncError::Json(_)));
        let cache_key: Arc<str> = "related:23456".into();
        assert!(api.cache.get(&cache_key).await.is_none());

        let rels = api.get_related_subjects(23456).await.unwrap();
        assert_eq!(rels.len(), 1);
        assert_eq!(rels.first().map(|r| r.id), Some(23457));
        assert!(api.cache.get(&cache_key).await.is_some());
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn get_related_subjects_empty_result_is_not_cached() {
        // Local deviation: a transient 200 `[]` must not pin an empty
        // relation list as authoritative non-degraded data for the TTL;
        // the next call re-fetches and sees the recovered chain.
        use std::sync::atomic::{AtomicUsize, Ordering};
        let server = MockServer::start().await;
        let attempts = std::sync::Arc::new(AtomicUsize::new(0));
        let attempts_clone = attempts.clone();
        Mock::given(method("GET"))
            .and(path("/subjects/23456/subjects"))
            .respond_with(move |_req: &wiremock::Request| {
                if attempts_clone.fetch_add(1, Ordering::SeqCst) == 0 {
                    ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!([]))
                } else {
                    ResponseTemplate::new(200).set_body_json(
                        serde_json::json!([{
                            "id": 23457, "type": 2, "name": "Sequel",
                            "name_cn": "续篇", "relation": "续集"
                        }]),
                    )
                }
            })
            .expect(2)
            .mount(&server)
            .await;
        let api = make_api(&server).await;
        assert!(api.get_related_subjects(23456).await.unwrap().is_empty());
        let cache_key: Arc<str> = "related:23456".into();
        assert!(api.cache.get(&cache_key).await.is_none());
        assert_eq!(api.get_related_subjects(23456).await.unwrap().len(), 1);
        assert!(api.cache.get(&cache_key).await.is_some());
    }

    #[tokio::test]
    async fn get_episodes_empty_result_is_not_cached() {
        // Local deviation: same rule for episodes (Stage 7 /
        // NoMainEpisodes must re-check after a transient empty list).
        use std::sync::atomic::{AtomicUsize, Ordering};
        let server = MockServer::start().await;
        let attempts = std::sync::Arc::new(AtomicUsize::new(0));
        let attempts_clone = attempts.clone();
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .respond_with(move |_req: &wiremock::Request| {
                if attempts_clone.fetch_add(1, Ordering::SeqCst) == 0 {
                    ResponseTemplate::new(200).set_body_json(
                        serde_json::json!({ "total": 0, "data": [] }),
                    )
                } else {
                    ResponseTemplate::new(200).set_body_json(
                        serde_json::json!({
                            "total": 1,
                            "data": [{ "id": 7001, "sort": 1.0, "ep": 1.0,
                                       "date": "2024-06-01" }]
                        }),
                    )
                }
            })
            .expect(2)
            .mount(&server)
            .await;
        let api = make_api(&server).await;
        assert!(api.get_episodes(34567).await.unwrap().data.is_empty());
        let cache_key: Arc<str> = "episodes:34567".into();
        assert!(api.cache.get(&cache_key).await.is_none());
        assert_eq!(api.get_episodes(34567).await.unwrap().data.len(), 1);
        assert!(api.cache.get(&cache_key).await.is_some());
    }

    #[tokio::test]
    async fn get_episodes_truncated_empty_page_errors_without_caching() {
        use wiremock::matchers::query_param;
        let server = MockServer::start().await;

        let first_page: Vec<serde_json::Value> = (1..=100)
            .map(|i| {
                serde_json::json!({
                    "id": 1000 + i,
                    "sort": i as f64,
                    "ep": i,
                    "type": 0,
                    "name": format!("Ep {i}"),
                    "name_cn": "",
                    "airdate": "2024-01-01"
                })
            })
            .collect();

        Mock::given(method("GET"))
            .and(path("/episodes"))
            .and(query_param("subject_id", "34567"))
            .and(query_param("offset", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 101,
                    "data": first_page
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/episodes"))
            .and(query_param("subject_id", "34567"))
            .and(query_param("offset", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 101,
                    "data": []
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let err = api.get_episodes(34567).await.unwrap_err();
        assert!(matches!(err, SyncError::MissingField { field: "data" }));
        let cache_key: Arc<str> = "episodes:34567".into();
        assert!(api.cache.get(&cache_key).await.is_none());
    }

    #[tokio::test]
    async fn cached_subject_title_reads_memory_only_and_prefers_name_cn() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/subjects/45678"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        assert_eq!(api.cached_subject_title(45678).await, None);

        api.cache
            .insert(
                Arc::from("subject:45678"),
                serde_json::json!({
                    "id": 45678,
                    "name": "Original",
                    "name_cn": "中文名"
                }),
            )
            .await;
        assert_eq!(
            api.cached_subject_title(45678).await,
            Some("中文名".to_string())
        );

        api.cache
            .insert(
                Arc::from("subject:45679"),
                serde_json::json!({
                    "id": 45679,
                    "name": "Original Only",
                    "name_cn": ""
                }),
            )
            .await;
        assert_eq!(
            api.cached_subject_title(45679).await,
            Some("Original Only".to_string())
        );

        api.cache
            .insert(
                Arc::from("subject:45680"),
                serde_json::json!({
                    "id": 45680,
                    "name": "",
                    "name_cn": ""
                }),
            )
            .await;
        assert_eq!(api.cached_subject_title(45680).await, None);

        // Whitespace-only names must not mask the other field or produce a
        // blank title.
        api.cache
            .insert(
                Arc::from("subject:45681"),
                serde_json::json!({
                    "id": 45681,
                    "name": " Original Trimmed ",
                    "name_cn": "   "
                }),
            )
            .await;
        assert_eq!(
            api.cached_subject_title(45681).await,
            Some("Original Trimmed".to_string())
        );

        api.cache
            .insert(
                Arc::from("subject:45682"),
                serde_json::json!({
                    "id": 45682,
                    "name": "   ",
                    "name_cn": "  "
                }),
            )
            .await;
        assert_eq!(api.cached_subject_title(45682).await, None);
    }

    #[tokio::test]
    async fn unparseable_floor_date_does_not_repeat_stage3_search() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 0,
                    "data": []
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["UnparseableDateShow"];
        let req = WebScrapeReq {
            series: "UnparseableDateShow",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: Some("invalid-date"),
            season_premiere_date: None,
            episode_air_date: Some("2024-01-01"),
        };

        let res =
            resolve_by_web_scrape_with_chain_result(&req, &mut cache, &api)
                .await
                .unwrap();
        assert_eq!(res, None);
    }

    #[tokio::test]
    async fn search_subjects_and_subject_accept_null_name_cn() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 1,
                    "data": [{
                        "id": 901,
                        "name": "NullCnShow",
                        "name_cn": null,
                        "rank": 10,
                        "rating": { "score": 7.5 }
                    }]
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/901"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "id": 901,
                    "name": "NullCnShow",
                    "name_cn": null,
                    "date": "2024-04-01",
                    "platform": "TV"
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let cands = api
            .search_subjects_api("NullCnShow", &["NullCnShow"], 10, None, None)
            .await
            .unwrap();
        assert_eq!(cands.len(), 1);
        assert_eq!(cands.first().map(|c| c.name.as_str()), Some("NullCnShow"));

        let subj = api.get_subject(901).await.unwrap();
        assert_eq!(subj.name_cn, "");
    }

    #[tokio::test]
    async fn missed_worldview_without_dates_does_not_bypass_all_candidates_have_dates()
     {
        let server = MockServer::start().await;

        // Root 5001 has dated episodes that do NOT match target air_date.
        // Its `不同世界观` entry 5002 has NO episode air dates and must be
        // truncated after missing so `all_candidates_have_dates` remains true.
        mount_api_search(&server, vec![(5001, "DatedMain")]).await;
        mount_api_subject(&server, 5001, "DatedMain", Some("2024-01-01")).await;
        mount_api_episodes_with_dates(&server, 5001, vec![(1, "2024-01-01")])
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/5001/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([
                    {
                        "id": 5002,
                        "name": "DatedMain OVA",
                        "relation": "不同世界观",
                        "type": 2
                    }
                ]),
            ))
            .mount(&server)
            .await;
        mount_api_subject(&server, 5002, "DatedMain OVA", Some("2024-01-01"))
            .await;
        mount_api_episodes(&server, 5002, vec![]).await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let kws: &[&str] = &["DatedMain"];
        let req = WebScrapeReq {
            series: "DatedMain",
            keywords: kws,
            alt_titles: &[],
            search_floor_date: Some("2024-01-01"),
            season_premiere_date: Some("2024-01-01"),
            episode_air_date: Some("2024-06-01"),
        };

        let res =
            resolve_by_web_scrape_with_chain_result(&req, &mut cache, &api)
                .await
                .unwrap();
        assert_eq!(res, None);
    }

    // ── Legacy outage-only read fallback ──────────────────────────────────────

    #[test]
    fn legacy_fallback_error_classification_and_root_base_url() {
        assert!(is_transient_v0_fallback_error(&SyncError::Api {
            status: 429,
            body: String::new(),
        }));
        for status in [502, 503, 504] {
            assert!(is_transient_v0_fallback_error(&SyncError::Api {
                status,
                body: String::new(),
            }));
        }
        for status in [401, 403, 404, 500] {
            assert!(!is_transient_v0_fallback_error(&SyncError::Api {
                status,
                body: String::new(),
            }));
        }
        assert!(!is_transient_v0_fallback_error(&SyncError::Unauthorized));
        assert!(!is_transient_v0_fallback_error(&SyncError::MissingField {
            field: "data",
        }));

        let cache = new_bgm_read_cache();
        let api_v0 = BangumiApi::new(
            "u",
            "t",
            false,
            "https://api.bgm.tv/v0/",
            cache.clone(),
            crate::SyncProxy::default(),
        )
        .unwrap();
        assert_eq!(api_v0.root_base_url(), "https://api.bgm.tv");

        let api_mock = BangumiApi::new(
            "u",
            "t",
            false,
            "http://127.0.0.1:9999",
            cache,
            crate::SyncProxy::default(),
        )
        .unwrap();
        assert_eq!(api_mock.root_base_url(), "http://127.0.0.1:9999");
    }

    #[tokio::test]
    async fn v0_empty_or_non_transient_errors_never_call_legacy_search() {
        let server = MockServer::start().await;
        // Legacy endpoint MUST never be touched.
        Mock::given(method("GET"))
            .and(path("/search/subject/EmptyShow"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;

        // 1. Valid empty HTTP 200 -> Ok([])
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "total": 0, "data": [] }),
                ),
            )
            .mount(&server)
            .await;
        let api = make_api(&server).await;
        let res = api
            .search_subjects_api("EmptyShow", &["EmptyShow"], 50, None, None)
            .await
            .unwrap();
        assert!(res.is_empty());

        // 2. Non-transient statuses (401/403/404/500) -> Err without legacy
        for status in [401u16, 403, 404, 500] {
            let s = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/search/subject/ErrShow"))
                .respond_with(ResponseTemplate::new(200))
                .expect(0)
                .mount(&s)
                .await;
            Mock::given(method("POST"))
                .and(path("/search/subjects"))
                .respond_with(ResponseTemplate::new(status))
                .mount(&s)
                .await;
            let a = make_api(&s).await;
            let err = a
                .search_subjects_api("ErrShow", &["ErrShow"], 50, None, None)
                .await
                .unwrap_err();
            assert!(
                matches!(err, SyncError::Api { status: st, .. } if st == status)
            );
        }

        // 3. Malformed HTTP 200 -> Err without legacy
        let s = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search/subject/BadJson"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&s)
            .await;
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "total": 1, "data": "not-an-array" }),
            ))
            .mount(&s)
            .await;
        let a = make_api(&s).await;
        assert!(
            a.search_subjects_api("BadJson", &["BadJson"], 50, None, None)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn legacy_search_windowed_filters_ranks_and_returns_single_root() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(ResponseTemplate::new(503))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/search/subject/%E6%96%97%E7%A0%B4%E8%8B%8D%E7%A9%B9"))
            .and(query_param("type", "2"))
            .and(query_param("responseGroup", "large"))
            .and(query_param("max_results", "25"))
            .and(NoAuthHeader)
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "results": 5,
                    "list": [
                        // Unrelated noise (score < 0.5)
                        {
                            "id": 9001, "type": 2, "name": "哈皮父子", "name_cn": "哈皮父子",
                            "air_date": "2017-01-07", "rank": 100, "rating": { "score": 6.0 }
                        },
                        // Out of window
                        {
                            "id": 9002, "type": 2, "name": "斗破苍穹 第二季", "name_cn": "斗破苍穹 第二季",
                            "air_date": "2018-03-03", "rank": 5000, "rating": { "score": 6.0 }
                        },
                        // Missing air_date in windowed stage -> dropped
                        {
                            "id": 9003, "type": 2, "name": "斗破苍穹", "name_cn": "斗破苍穹",
                            "air_date": "", "rank": 1000, "rating": { "score": 7.0 }
                        },
                        // Unreleased (no rank/score) future date -> dropped
                        {
                            "id": 9004, "type": 2, "name": "斗破苍穹 OVA", "name_cn": "斗破苍穹 OVA",
                            "air_date": "2099-01-07"
                        },
                        // Substring match (`base_match_score = 0.9`) placed before exact match
                        {
                            "id": 205176, "type": 2, "name": "斗破苍穹 Q版小剧场", "name_cn": "斗破苍穹 Q版小剧场",
                            "air_date": "2017-01-07", "rating": { "score": 4.8 }
                        },
                        // Exact match (`base_match_score = 1.0`, `title_similarity = 1.0`)
                        {
                            "id": 153197, "type": 2, "name": "斗破苍穹", "name_cn": "斗破苍穹",
                            "air_date": "2017-01-07", "rank": 10343, "rating": { "score": 4.2 }
                        }
                    ]
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let hits = api
            .search_subjects_api(
                "斗破苍穹",
                &["斗破苍穹"],
                50,
                Some("2017-01-05"),
                Some("2017-01-09"),
            )
            .await
            .unwrap();
        assert_eq!(hits.len(), 1, "legacy fallback must return at most 1 root");
        assert_eq!(hits.first().map(|c| c.subject_id), Some(153197));
    }

    #[tokio::test]
    async fn legacy_search_unbounded_prefers_earliest_air_date_and_single_root()
    {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(ResponseTemplate::new(502))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/search/subject/Sample%20Show"))
            .and(query_param("type", "2"))
            .and(query_param("responseGroup", "large"))
            .and(query_param("max_results", "25"))
            .and(NoAuthHeader)
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "results": 3,
                    "list": [
                        {
                            "id": 30, "type": 2, "name": "Sample Show S2", "name_cn": "Sample Show S2",
                            "air_date": "2025-01-10", "rank": 500, "rating": { "score": 7.5 }
                        },
                        {
                            "id": 10, "type": 2, "name": "Sample Show S1", "name_cn": "Sample Show S1",
                            "air_date": "2023-10-21", "rank": 600, "rating": { "score": 7.6 }
                        },
                        {
                            "id": 20, "type": 2, "name": "Sample Show SP", "name_cn": "Sample Show SP",
                            "air_date": "", "rank": 900, "rating": { "score": 6.2 }
                        }
                    ]
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let hits = api
            .search_subjects_api(
                "Sample Show",
                &["Sample Show"],
                50,
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits.first().map(|c| c.subject_id), Some(10));
    }

    #[tokio::test]
    async fn stage1_v0_503_with_legacy_no_qualifying_hit_aborts_without_stage2()
    {
        let server = MockServer::start().await;
        let post_hits =
            std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let post_clone = post_hits.clone();

        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(move |_req: &wiremock::Request| {
                post_clone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                ResponseTemplate::new(503)
            })
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/search/subject/UnindexedShow"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "results": 1,
                    "list": [{
                        "id": 777, "type": 2, "name": "Completely Different",
                        "name_cn": "完全无关", "air_date": "2024-01-01",
                        "rank": 100, "rating": { "score": 7.0 }
                    }]
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let req = WebScrapeReq {
            series: "UnindexedShow",
            keywords: &["UnindexedShow"],
            alt_titles: &[],
            search_floor_date: Some("2024-01-01"),
            season_premiere_date: Some("2024-01-01"),
            episode_air_date: Some("2024-01-01"),
        };
        let err =
            resolve_by_web_scrape_with_chain_result(&req, &mut cache, &api)
                .await
                .unwrap_err();
        assert!(matches!(err, SyncError::Api { status: 503, .. }));
        assert_eq!(post_hits.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn legacy_search_code_404_and_malformed_are_not_cached() {
        // 1. HTTP 200 with code: 404 (live API zero-hit / `%2F` behavior)
        let s1 = MockServer::start().await;
        let legacy_hits =
            std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let legacy_clone = legacy_hits.clone();
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&s1)
            .await;
        Mock::given(method("GET"))
            .and(path("/search/subject/Fate%2Fstay%20night"))
            .respond_with(move |_req: &wiremock::Request| {
                legacy_clone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "request": "/search/subject/Fate%2Fstay%20night",
                    "code": 404,
                    "error": "Not Found"
                }))
            })
            .expect(2)
            .mount(&s1)
            .await;
        let api1 = make_api(&s1).await;
        assert!(matches!(
            api1.search_subjects_api(
                "Fate/stay night",
                &["Fate/stay night"],
                50,
                None,
                None,
            )
            .await
            .unwrap_err(),
            SyncError::Api { status: 503, .. }
        ));
        assert!(
            api1.search_subjects_api(
                "Fate/stay night",
                &["Fate/stay night"],
                50,
                None,
                None,
            )
            .await
            .is_err()
        );
        assert_eq!(legacy_hits.load(std::sync::atomic::Ordering::SeqCst), 2);

        // 2. Malformed HTTP 200 (`list` is not an array) is not cached
        let s2 = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&s2)
            .await;
        Mock::given(method("GET"))
            .and(path("/search/subject/MalformedLegacy"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "results": 1, "list": "broken" }),
            ))
            .expect(2)
            .mount(&s2)
            .await;
        let api2 = make_api(&s2).await;
        assert!(
            api2.search_subjects_api(
                "MalformedLegacy",
                &["MalformedLegacy"],
                50,
                None,
                None,
            )
            .await
            .is_err()
        );
        assert!(
            api2.search_subjects_api(
                "MalformedLegacy",
                &["MalformedLegacy"],
                50,
                None,
                None,
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn legacy_search_does_not_cache_empty_list() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/search/subject/EmptyLegacy"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "results": 0, "list": [] }),
                ),
            )
            .expect(2)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        assert!(matches!(
            api.search_subjects_api(
                "EmptyLegacy",
                &["EmptyLegacy"],
                50,
                None,
                None,
            )
            .await
            .unwrap_err(),
            SyncError::Api { status: 503, .. }
        ));
        assert!(
            api.search_subjects_api(
                "EmptyLegacy",
                &["EmptyLegacy"],
                50,
                None,
                None,
            )
            .await
            .is_err()
        );
    }

    #[tokio::test]
    async fn legacy_subject_large_serves_both_subject_and_episodes_with_shared_cache()
     {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/subjects/486347"))
            .respond_with(ResponseTemplate::new(503))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .respond_with(ResponseTemplate::new(504))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/subject/486347"))
            .and(query_param("responseGroup", "large"))
            .and(NoAuthHeader)
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "id": 486347,
                    "name": "薬屋のひとりごと 第2期",
                    "name_cn": null,
                    "air_date": "2025-01-10",
                    "eps": [
                        {
                            "id": 1415053, "type": 0, "sort": 25,
                            "name": "猫猫と毛毛", "name_cn": null,
                            "airdate": "2025-01-10"
                        },
                        {
                            "id": 1415054, "type": 0, "sort": 25.5,
                            "name": "SP", "name_cn": "特别篇",
                            "airdate": ""
                        },
                        {
                            "id": 999, "type": 2, "sort": 1,
                            "name": "OP", "name_cn": "",
                            "airdate": "2025-01-10"
                        }
                    ]
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let sub = api.get_subject(486347).await.unwrap();
        assert_eq!(sub.id, 486347);
        assert_eq!(sub.name_cn, "");
        assert_eq!(sub.date.as_deref(), Some("2025-01-10"));

        // Second fallback (`get_episodes`) must hit shared legacy cache.
        let eps = api.get_episodes(486347).await.unwrap();
        assert!(eps.from_legacy);
        assert_eq!(eps.total, 2);
        let main_ep = eps.data.first().unwrap();
        assert_eq!(main_ep.id, 1415053);
        assert_eq!(main_ep.sort, 25.0);
        assert_eq!(main_ep.ep, 25.0);
        assert_eq!(main_ep.name_cn, "");
        assert_eq!(main_ep.date.as_deref(), Some("2025-01-10"));
        assert!(
            !is_special_or_recap(main_ep),
            "regular integer legacy main episode must not be flagged as special"
        );
        let frac_ep = eps.data.get(1).unwrap();
        assert_eq!(frac_ep.ep, 0.0);
        assert_eq!(frac_ep.date, None);
        assert!(is_special_or_recap(frac_ep));
    }

    #[tokio::test]
    async fn maybe_mark_subject_watched_unless_degraded_skips_without_requests()
    {
        // Local deviation (degraded sibling guard): degraded Stage 7
        // must not even read episodes/collection, let alone upgrade.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(202))
            .expect(0)
            .mount(&server)
            .await;
        let api = make_api(&server).await;
        api.maybe_mark_subject_watched_unless_degraded(975, true)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn maybe_mark_subject_watched_skips_on_legacy_fallback() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .respond_with(ResponseTemplate::new(503))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/subject/975"))
            .and(query_param("responseGroup", "large"))
            .and(NoAuthHeader)
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "id": 975,
                    "name": "ONE PIECE",
                    "name_cn": "航海王",
                    "air_date": "1999-10-20",
                    "eps": [
                        {
                            "id": 1001, "type": 0, "sort": 1,
                            "name": "ep1", "name_cn": "第1话",
                            "airdate": "1999-10-20"
                        }
                    ]
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;
        // Must exit before querying user eps or marking the subject Watched.
        Mock::given(method("GET"))
            .and(path("/users/-/collections/975/episodes"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/users/-/collections/975"))
            .respond_with(ResponseTemplate::new(202))
            .expect(0)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        api.maybe_mark_subject_watched(975).await.unwrap();
    }

    #[tokio::test]
    async fn legacy_episode_fallback_preserves_same_day_rank_and_tier2_guard() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/subject/6001"))
            .and(query_param("responseGroup", "large"))
            .and(NoAuthHeader)
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "id": 6001,
                    "name": "SameDay",
                    "name_cn": "同日番",
                    "air_date": "2025-01-10",
                    "eps": [
                        {
                            "id": 2001, "type": 0, "sort": 25,
                            "name": "ep25", "name_cn": "",
                            "airdate": "2025-01-10"
                        },
                        {
                            "id": 2002, "type": 0, "sort": 25.5,
                            "name": "SP", "name_cn": "",
                            "airdate": "2025-01-10"
                        },
                        {
                            "id": 2003, "type": 0, "sort": 26,
                            "name": "ep26", "name_cn": "",
                            "airdate": "2025-01-10"
                        }
                    ]
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/subject/6002"))
            .and(query_param("responseGroup", "large"))
            .and(NoAuthHeader)
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "id": 6002,
                    "name": "DriftGuard",
                    "name_cn": "防漂移",
                    "air_date": "2025-02-01",
                    "eps": [
                        {
                            "id": 3001, "type": 0, "sort": 1,
                            "name": "ep1", "name_cn": "",
                            "airdate": "2025-02-01"
                        },
                        {
                            "id": 3002, "type": 0, "sort": 2,
                            "name": "ep2", "name_cn": "",
                            "airdate": "2025-02-08"
                        }
                    ]
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;

        // same_day_rank=Some(1) must skip the fractional special (25.5) and
        // select the second regular episode (id=2003, sort=26).
        let same_day = api.get_episodes(6001).await.unwrap();
        let picked_rank =
            pick_episode(&same_day.data, 2, Some("2025-01-10"), 2, Some(1))
                .unwrap();
        assert_eq!(picked_rank.id, 2003);

        // Tier 2 drift guard must keep exact sort=1 (id=3001) when the shifted
        // air date hits sort=2 (id=3002) within the 7-day weekly tolerance.
        let drift = api.get_episodes(6002).await.unwrap();
        let picked_drift =
            pick_episode(&drift.data, 1, Some("2025-02-08"), 2, None).unwrap();
        assert_eq!(picked_drift.id, 3001);
    }

    #[tokio::test]
    async fn legacy_subject_large_code_404_and_malformed_are_not_cached() {
        // 1. Both v0 and legacy fail transiently -> original v0 error, 0 legacy retries
        let s0 = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .respond_with(ResponseTemplate::new(503))
            .expect(1)
            .mount(&s0)
            .await;
        Mock::given(method("GET"))
            .and(path("/subject/12345"))
            .and(query_param("responseGroup", "large"))
            .respond_with(ResponseTemplate::new(502))
            .expect(1)
            .mount(&s0)
            .await;
        let a0 = make_api(&s0).await;
        assert!(matches!(
            a0.get_episodes(12345).await.unwrap_err(),
            SyncError::Api { status: 503, .. }
        ));

        // 2. Legacy HTTP 200 `{ code: 404 }` is not cached
        let s1 = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/subjects/999999999"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&s1)
            .await;
        Mock::given(method("GET"))
            .and(path("/subject/999999999"))
            .and(query_param("responseGroup", "large"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "request": "/subject/999999999?responseGroup=large",
                    "code": 404,
                    "error": "Not Found"
                }),
            ))
            .expect(2)
            .mount(&s1)
            .await;
        let a1 = make_api(&s1).await;
        assert!(matches!(
            a1.get_subject(999999999).await.unwrap_err(),
            SyncError::Api { status: 503, .. }
        ));
        assert!(a1.get_subject(999999999).await.is_err());

        // 3. Malformed legacy payload (missing `eps`) is not cached
        let s2 = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/subjects/555"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&s2)
            .await;
        Mock::given(method("GET"))
            .and(path("/subject/555"))
            .and(query_param("responseGroup", "large"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "id": 555, "name": "NoEps", "eps": 12 }),
            ))
            .expect(2)
            .mount(&s2)
            .await;
        let a2 = make_api(&s2).await;
        assert!(a2.get_subject(555).await.is_err());
        assert!(a2.get_subject(555).await.is_err());

        // 4. v0 HTTP 404 must NOT trigger legacy fallback
        let s3 = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/subjects/404"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&s3)
            .await;
        Mock::given(method("GET"))
            .and(path("/subject/404"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&s3)
            .await;
        let a3 = make_api(&s3).await;
        assert!(matches!(
            a3.get_subject(404).await.unwrap_err(),
            SyncError::Api { status: 404, .. }
        ));
    }

    #[tokio::test]
    async fn search_subjects_api_cache_key_includes_limit_and_trims_keyword() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .and(query_param("limit", "10"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 1,
                    "data": [{ "id": 10, "name": "TrimShow", "name_cn": "", "rank": 100 }]
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .and(query_param("limit", "50"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 1,
                    "data": [{ "id": 50, "name": "TrimShow", "name_cn": "", "rank": 100 }]
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let first = api
            .search_subjects_api("TrimShow", &["TrimShow"], 10, None, None)
            .await
            .unwrap();
        let trimmed = api
            .search_subjects_api("  TrimShow  ", &["TrimShow"], 10, None, None)
            .await
            .unwrap();
        let larger = api
            .search_subjects_api("TrimShow", &["TrimShow"], 50, None, None)
            .await
            .unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first.first().map(|c| c.subject_id), Some(10));
        assert_eq!(trimmed.len(), 1);
        assert_eq!(trimmed.first().map(|c| c.subject_id), Some(10));
        assert_eq!(larger.len(), 1);
        assert_eq!(larger.first().map(|c| c.subject_id), Some(50));
    }

    #[tokio::test]
    async fn search_subjects_api_does_not_cache_empty_results() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "total": 0, "data": [] }),
                ),
            )
            .expect(2)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let first = api
            .search_subjects_api("NoHitShow", &["NoHitShow"], 50, None, None)
            .await
            .unwrap();
        let second = api
            .search_subjects_api("NoHitShow", &["NoHitShow"], 50, None, None)
            .await
            .unwrap();
        assert!(first.is_empty());
        assert!(second.is_empty());
    }

    #[tokio::test]
    async fn resolve_with_context_keeps_low_score_stage1_root_on_detail_error()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 1,
                    "data": [{
                        "id": 590553,
                        "name": "てつりょー！meet with 鉄道むすめ",
                        "name_cn": "铁旅！meet with 铁道少女",
                        "air_date": "2026-10-09",
                        "rank": 100
                    }]
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;
        // HTTP 400 fails immediately without retries or legacy fallback.
        Mock::given(method("GET"))
            .and(path("/subjects/590553"))
            .respond_with(ResponseTemplate::new(400))
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let req = WebScrapeReq {
            series: "铁旅！邂逅铁道少女",
            keywords: &["铁旅！邂逅铁道少女"],
            alt_titles: &[],
            search_floor_date: Some("2026-10-09"),
            season_premiere_date: Some("2026-10-09"),
            episode_air_date: Some("2026-12-04"),
        };

        let Err(err) =
            resolve_by_web_scrape_with_context(&req, &mut cache, &api).await
        else {
            return Err("expected BangumiResolveError".into());
        };
        assert_eq!(
            err.locked_subject,
            Some(LockedSubjectHint {
                subject_id: 590553,
                title: "铁旅！meet with 铁道少女".to_owned(),
            })
        );
        Ok(())
    }

    #[tokio::test]
    async fn resolve_with_context_returns_no_hint_on_search_error()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(ResponseTemplate::new(400))
            .expect(1)
            .mount(&server)
            .await;

        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let req = WebScrapeReq {
            series: "SearchFail",
            keywords: &["SearchFail"],
            alt_titles: &[],
            search_floor_date: Some("2024-05-01"),
            season_premiere_date: Some("2024-05-01"),
            episode_air_date: Some("2024-05-01"),
        };

        let Err(err) =
            resolve_by_web_scrape_with_context(&req, &mut cache, &api).await
        else {
            return Err("expected BangumiResolveError".into());
        };
        assert_eq!(err.locked_subject, None);
        Ok(())
    }

    #[tokio::test]
    async fn resolve_with_context_keeps_root_on_step3_and_step4_errors()
    -> std::result::Result<(), Box<dyn std::error::Error>> {
        let expected_hint = Some(LockedSubjectHint {
            subject_id: 100,
            title: "RootShow".to_owned(),
        });
        let req = WebScrapeReq {
            series: "RootShow",
            keywords: &["RootShow"],
            alt_titles: &[],
            search_floor_date: Some("2024-01-01"),
            season_premiere_date: Some("2025-01-01"),
            episode_air_date: Some("2025-01-01"),
        };

        // Helper closure-free setup per case:
        // Case 1: Step 3 probe_chain_directionally fails on related endpoint
        let s1 = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 1,
                    "data": [{ "id": 100, "name": "RootShow", "name_cn": "RootShow", "air_date": "2024-01-01", "rank": 10 }]
                }),
            ))
            .mount(&s1)
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "id": 100, "name": "RootShow", "name_cn": "RootShow", "date": "2024-01-01" }),
            ))
            .mount(&s1)
            .await;
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .and(query_param("subject_id", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "total": 1, "data": [{ "id": 1, "sort": 1.0, "ep": 1.0, "name": "E1", "name_cn": "", "airdate": "2024-01-01" }] }),
            ))
            .mount(&s1)
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/100/subjects"))
            .respond_with(ResponseTemplate::new(400))
            .mount(&s1)
            .await;
        let a1 = make_api(&s1).await;
        let mut c1 = crate::bangumi_web::ScrapeCache::default();
        let Err(e1) =
            resolve_by_web_scrape_with_context(&req, &mut c1, &a1).await
        else {
            return Err("case 1 expected err".into());
        };
        assert_eq!(e1.locked_subject, expected_hint);

        // Case 2: Step 4a enrich_with_chain fails loading a prequel detail
        let s2 = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 1,
                    "data": [{ "id": 100, "name": "RootShow", "name_cn": "RootShow", "air_date": "2024-01-01", "rank": 10 }]
                }),
            ))
            .mount(&s2)
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "id": 100, "name": "RootShow", "name_cn": "RootShow", "date": "2024-01-01" }),
            ))
            .mount(&s2)
            .await;
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .and(query_param("subject_id", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "total": 1, "data": [{ "id": 1, "sort": 1.0, "ep": 1.0, "name": "E1", "name_cn": "", "airdate": "2024-01-01" }] }),
            ))
            .mount(&s2)
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/100/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([{ "id": 200, "type": 2, "relation": "前传" }]),
            ))
            .mount(&s2)
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/200"))
            .respond_with(ResponseTemplate::new(400))
            .mount(&s2)
            .await;
        let a2 = make_api(&s2).await;
        let mut c2 = crate::bangumi_web::ScrapeCache::default();
        let Err(e2) =
            resolve_by_web_scrape_with_context(&req, &mut c2, &a2).await
        else {
            return Err("case 2 expected err".into());
        };
        assert_eq!(e2.locked_subject, expected_hint);

        // Case 3: Step 4b worldview expansion fails loading a different-worldview detail
        let s3 = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 1,
                    "data": [{ "id": 100, "name": "RootShow", "name_cn": "RootShow", "air_date": "2024-01-01", "rank": 10 }]
                }),
            ))
            .mount(&s3)
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "id": 100, "name": "RootShow", "name_cn": "RootShow", "date": "2024-01-01" }),
            ))
            .mount(&s3)
            .await;
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .and(query_param("subject_id", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "total": 1, "data": [{ "id": 1, "sort": 1.0, "ep": 1.0, "name": "E1", "name_cn": "", "airdate": "2024-01-01" }] }),
            ))
            .mount(&s3)
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/100/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([{ "id": 300, "type": 2, "relation": "不同世界观" }]),
            ))
            .mount(&s3)
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/300"))
            .respond_with(ResponseTemplate::new(400))
            .mount(&s3)
            .await;
        let a3 = make_api(&s3).await;
        let mut c3 = crate::bangumi_web::ScrapeCache::default();
        let Err(e3) =
            resolve_by_web_scrape_with_context(&req, &mut c3, &a3).await
        else {
            return Err("case 3 expected err".into());
        };
        assert_eq!(e3.locked_subject, expected_hint);

        // Case 3b: Step 4b worldview expansion fails loading a same-worldview detail
        let s3b = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 1,
                    "data": [{ "id": 100, "name": "RootShow", "name_cn": "RootShow", "air_date": "2024-01-01", "rank": 10 }]
                }),
            ))
            .mount(&s3b)
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "id": 100, "name": "RootShow", "name_cn": "RootShow", "date": "2024-01-01" }),
            ))
            .mount(&s3b)
            .await;
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .and(query_param("subject_id", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "total": 1, "data": [{ "id": 1, "sort": 1.0, "ep": 1.0, "name": "E1", "name_cn": "", "airdate": "2024-01-01" }] }),
            ))
            .mount(&s3b)
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/100/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!([{ "id": 350, "type": 2, "relation": "相同世界观" }]),
            ))
            .mount(&s3b)
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/350"))
            .respond_with(ResponseTemplate::new(400))
            .mount(&s3b)
            .await;
        let a3b = make_api(&s3b).await;
        let mut c3b = crate::bangumi_web::ScrapeCache::default();
        let Err(e3b) =
            resolve_by_web_scrape_with_context(&req, &mut c3b, &a3b).await
        else {
            return Err("case 3b expected err".into());
        };
        assert_eq!(e3b.locked_subject, expected_hint);

        // Case 4: Step 4c deferred candidate lookup fails
        let s4 = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/search/subjects"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 2,
                    "data": [
                        { "id": 100, "name": "RootShow", "name_cn": "RootShow", "air_date": "2024-01-01", "rank": 10 },
                        { "id": 400, "name": "RootShow 2", "name_cn": "RootShow 2", "air_date": "2024-01-02", "rank": 11 }
                    ]
                }),
            ))
            .mount(&s4)
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "id": 100, "name": "RootShow", "name_cn": "RootShow", "date": "2024-01-01" }),
            ))
            .mount(&s4)
            .await;
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .and(query_param("subject_id", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "total": 1, "data": [{ "id": 1, "sort": 1.0, "ep": 1.0, "name": "E1", "name_cn": "", "airdate": "2024-01-01" }] }),
            ))
            .mount(&s4)
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/100/subjects"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&s4)
            .await;
        Mock::given(method("GET"))
            .and(path("/subjects/400"))
            .respond_with(ResponseTemplate::new(400))
            .mount(&s4)
            .await;
        let a4 = make_api(&s4).await;
        let mut c4 = crate::bangumi_web::ScrapeCache::default();
        let Err(e4) =
            resolve_by_web_scrape_with_context(&req, &mut c4, &a4).await
        else {
            return Err("case 4 expected err".into());
        };
        assert_eq!(e4.locked_subject, expected_hint);

        Ok(())
    }
    // ── Local deviation P1-2/P1-3/P1-4 regression tests ────────────────────

    #[tokio::test]
    async fn verify_token_sends_once_on_503() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let server = MockServer::start().await;
        let hits = std::sync::Arc::new(AtomicUsize::new(0));
        let hits_clone = hits.clone();
        Mock::given(method("GET"))
            .and(path("/me"))
            .respond_with(move |_req: &wiremock::Request| {
                hits_clone.fetch_add(1, Ordering::SeqCst);
                ResponseTemplate::new(503)
            })
            .expect(1)
            .mount(&server)
            .await;
        let api = make_api(&server).await;
        let err = api.verify_token().await.unwrap_err();
        assert!(matches!(err, SyncError::Api { status: 503, .. }));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn get_related_subjects_sends_once_on_503() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let server = MockServer::start().await;
        let hits = std::sync::Arc::new(AtomicUsize::new(0));
        let hits_clone = hits.clone();
        Mock::given(method("GET"))
            .and(path("/subjects/42/subjects"))
            .respond_with(move |_req: &wiremock::Request| {
                hits_clone.fetch_add(1, Ordering::SeqCst);
                ResponseTemplate::new(503)
            })
            .expect(1)
            .mount(&server)
            .await;
        let api = make_api(&server).await;
        let err = api.get_related_subjects(42).await.unwrap_err();
        assert!(matches!(err, SyncError::Api { status: 503, .. }));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    /// Root subject 100 (episode airdate 2024-01-01) found via legacy search
    /// (`legacy = true`, v0 search 503) or v0 search; relation fetch answers
    /// `related_status` and counts its hits.
    async fn root_server(
        legacy: bool,
        related_status: u16,
    ) -> (MockServer, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let server = MockServer::start().await;
        if legacy {
            Mock::given(method("POST"))
                .and(path("/search/subjects"))
                .respond_with(ResponseTemplate::new(503))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/search/subject/RootShow"))
                .respond_with(ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({
                        "results": 1,
                        "list": [{
                            "id": 100, "type": 2, "name": "RootShow",
                            "name_cn": "RootShow", "air_date": "2024-01-01",
                            "rank": 10, "rating": { "score": 7.0 }
                        }]
                    }),
                ))
                .mount(&server)
                .await;
        } else {
            Mock::given(method("POST"))
                .and(path("/search/subjects"))
                .respond_with(ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({
                        "total": 1,
                        "data": [{
                            "id": 100, "name": "RootShow",
                            "name_cn": "RootShow", "date": "2024-01-01",
                            "rank": 10, "rating": { "score": 7.0 }
                        }]
                    }),
                ))
                .mount(&server)
                .await;
        }
        Mock::given(method("GET"))
            .and(path("/subjects/100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "id": 100, "name": "RootShow", "name_cn": "RootShow",
                    "date": "2024-01-01", "platform": "TV"
                }),
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/episodes"))
            .and(query_param("subject_id", "100"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "total": 1,
                    "data": [{
                        "id": 1001, "sort": 1.0, "ep": 1.0, "name": "E1",
                        "name_cn": "", "airdate": "2024-01-01"
                    }]
                }),
            ))
            .mount(&server)
            .await;
        let related_hits = std::sync::Arc::new(AtomicUsize::new(0));
        let related_clone = related_hits.clone();
        Mock::given(method("GET"))
            .and(path("/subjects/100/subjects"))
            .respond_with(move |_req: &wiremock::Request| {
                related_clone.fetch_add(1, Ordering::SeqCst);
                if related_status == 200 {
                    ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!([]))
                } else {
                    ResponseTemplate::new(related_status)
                }
            })
            .mount(&server)
            .await;
        (server, related_hits)
    }

    fn root_req(episode_air_date: &'static str) -> WebScrapeReq<'static> {
        WebScrapeReq {
            series: "RootShow",
            keywords: &["RootShow"],
            alt_titles: &[],
            search_floor_date: Some("2024-01-01"),
            season_premiere_date: Some("2024-01-01"),
            episode_air_date: Some(episode_air_date),
        }
    }

    #[tokio::test]
    async fn related_failure_after_legacy_degrades_to_root_only() {
        use std::sync::atomic::Ordering;
        // Root misses the April episode; the sequel probe's relation fetch
        // 503s after legacy search intervened -> degraded root-only
        // unmatched instead of Err, with a single relation request.
        let (server, related_hits) = root_server(true, 503).await;
        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let outcome = resolve_by_web_scrape_with_context_outcome(
            &root_req("2024-04-01"),
            &mut cache,
            &api,
        )
        .await
        .unwrap();
        assert_eq!(outcome.subject_id, None);
        assert!(outcome.degraded);
        assert_eq!(related_hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn related_failure_without_legacy_still_errs() {
        // Pure-v0 resolve keeps upstream abort semantics.
        let (server, _hits) = root_server(false, 503).await;
        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let err = resolve_by_web_scrape_with_context_outcome(
            &root_req("2024-04-01"),
            &mut cache,
            &api,
        )
        .await
        .unwrap_err();
        assert!(matches!(err.error, SyncError::Api { status: 503, .. }));
    }

    #[tokio::test]
    async fn related_non_transient_after_legacy_still_errs() {
        // HTTP 500 is not a transient fallback status; legacy intervention
        // does not excuse it.
        let (server, _hits) = root_server(true, 500).await;
        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let err = resolve_by_web_scrape_with_context_outcome(
            &root_req("2024-04-01"),
            &mut cache,
            &api,
        )
        .await
        .unwrap_err();
        assert!(matches!(err.error, SyncError::Api { status: 500, .. }));
    }

    #[tokio::test]
    async fn degraded_flag_marks_legacy_match_not_v0_match() {
        // Legacy-searched root matching the episode: matched but degraded.
        let (server, _hits) = root_server(true, 200).await;
        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let outcome = resolve_by_web_scrape_with_context_outcome(
            &root_req("2024-01-01"),
            &mut cache,
            &api,
        )
        .await
        .unwrap();
        assert_eq!(outcome.subject_id, Some(100));
        assert!(outcome.degraded);

        // Same shape over pure v0: matched and not degraded.
        let (server, _hits) = root_server(false, 200).await;
        let api = make_api(&server).await;
        let mut cache = crate::bangumi_web::ScrapeCache::default();
        let outcome = resolve_by_web_scrape_with_context_outcome(
            &root_req("2024-01-01"),
            &mut cache,
            &api,
        )
        .await
        .unwrap();
        assert_eq!(outcome.subject_id, Some(100));
        assert!(!outcome.degraded);
    }

    #[cfg(unix)]
    #[test]
    fn subject_cache_fifo_path_loads_empty_and_insert_errors_fast() {
        // Settlement runs serially: a FIFO at the cache path
        // must neither wedge load nor insert.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bangumi_subjects.json");
        let status = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut cache = SubjectCache::load(&path);
            let inserted = cache.insert_scoped(
                "emby",
                "https",
                "a.example:8096",
                "user-1",
                "99",
                1,
                1,
                222,
                &path,
            );
            let _ = tx.send(inserted.is_err());
        });
        let insert_failed = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("cache load/insert blocked on FIFO");
        assert!(insert_failed, "insert to FIFO must error");
    }
}
