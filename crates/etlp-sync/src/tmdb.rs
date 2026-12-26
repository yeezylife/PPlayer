//! Lightweight TMDB API client for air-date lookups.
//!
//! Used by the Bangumi sync path as a fallback when the media server carries
//! no `PremiereDate` for a given episode or movie. Responses are cached in an
//! in-process LRU cache to avoid redundant network requests.

use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use lru::LruCache;
use serde::Deserialize;
use tokio::sync::Mutex;
use tracing::{debug, warn};

use crate::curl;
use crate::error::{Result, SyncError};

const DOMAIN: &str = "tmdb";

/// Alt-titles cache value: titles plus whether the pinned result
/// was degraded data (per-id, P2-1 precision).
type AltTitlesCache = LruCache<(bool, u64), (Vec<String>, bool)>;

/// Date/title cache value: the value plus whether the pinned result
/// was degraded data (per-entry, recorded at insert time like
/// `AltTitlesCache`). A deterministic `None` (e.g. HTTP 404, or an
/// empty field in a 200 response) stays deterministic even if a
/// later call elsewhere hits an auth failure; only a `None` pinned
/// by that entry's own 401/403 is degraded.
type StringCache = LruCache<TmdbCacheKey, (Option<String>, bool)>;

/// Genre cache value: genres plus the same per-entry degraded flag
/// as `StringCache` (an empty vec pinned by a 401/403 is degraded;
/// an empty vec from a 404/200 is deterministic).
type GenreCache = LruCache<(bool, u64), (Vec<String>, bool)>;

/// Retry budget for TMDB read endpoints.
///
/// Local deviation (P1-2): aligned with the Bangumi read budget (`0`).
/// TMDB is enrichment-only (air dates / alt titles / genres) and the next
/// settlement is the retry, so in-request retries only multiply requests
/// against a struggling server. Upstream's default 5 retries made one
/// blackholed lookup cost 6 requests and ~95s (6x15s client timeout +
/// 5x1s interval); an N-episode backfill whose season fetch kept failing
/// transiently (never cached) paid that twice per episode — 12N requests,
/// ~190N seconds. New bound: 1 request / at most ~15s per lookup, and the
/// episode-date path additionally short-circuits the rest of the pass
/// after its first transient failure (see `episode_date_degraded`).
const READ_MAX_RETRIES: usize = 0;

/// Set once the first TMDB auth failure (HTTP 401/403) has been surfaced, so
/// the actionable "invalid API key" warning is logged a single time per process
/// rather than once per failed request.
static TMDB_AUTH_WARNED: AtomicBool = AtomicBool::new(false);

/// Log a failed TMDB enrichment call at the appropriate level.
///
/// HTTP 401/403 means the configured API key is invalid or unauthorised: every
/// TMDB call will fail identically, so a single clear, actionable warning is
/// emitted the first time and later occurrences are demoted to `debug`. All
/// other errors (network blips, 404 misses, parse errors) are routine
/// best-effort failures and are logged at `debug` to avoid alarming users.
fn note_tmdb_error(context: &str, err: &SyncError) {
    if let SyncError::Api { status, .. } = err
        && (*status == 401 || *status == 403)
    {
        if !TMDB_AUTH_WARNED.swap(true, Ordering::Relaxed) {
            warn!(
                status = *status,
                "tmdb: API key invalid or unauthorised — title/date \
                 enrichment is disabled; check the TMDB API key in Settings"
            );
        } else {
            debug!(status = *status, context, "tmdb: request unauthorised");
        }
        return;
    }
    debug!(context, "tmdb: request failed: {err}");
}

// ── Cache key ────────────────────────────────────────────────────────────────

#[derive(Hash, Eq, PartialEq, Clone, Debug)]
pub enum TmdbCacheKey {
    Movie {
        tmdb_id: u64,
    },
    MovieOriginalTitle {
        tmdb_id: u64,
    },
    Series {
        tmdb_id: u64,
    },
    SeriesOriginalName {
        tmdb_id: u64,
    },
    Season {
        tmdb_id: u64,
        season: u32,
    },
    Episode {
        tmdb_id: u64,
        season: u32,
        episode: u32,
    },
}

// ── Response types ────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct TmdbGenre {
    id: u64,
    #[serde(default)]
    name: String,
}

#[derive(Debug, Deserialize)]
struct TmdbMovieDetail {
    release_date: Option<String>,
    #[serde(default)]
    original_title: Option<String>,
    #[serde(default)]
    genres: Vec<TmdbGenre>,
}

#[derive(Debug, Deserialize)]
struct TmdbSeriesDetail {
    first_air_date: Option<String>,
    #[serde(default)]
    original_name: Option<String>,
    #[serde(default)]
    genres: Vec<TmdbGenre>,
}

#[derive(Debug, Deserialize)]
struct TmdbSeasonEpisodeItem {
    #[serde(default)]
    episode_number: Option<u32>,
    air_date: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TmdbSeasonDetail {
    #[serde(default)]
    episodes: Vec<TmdbSeasonEpisodeItem>,
}

#[derive(Debug, Deserialize)]
struct TmdbEpisodeDetail {
    air_date: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TmdbAltTitle {
    #[serde(rename = "iso_3166_1")]
    country: String,
    title: String,
}

#[derive(Debug, Deserialize)]
struct TmdbAltTitlesResponse {
    results: Vec<TmdbAltTitle>,
}

/// Movie alternative titles use `"titles"` instead of `"results"`.
#[derive(Debug, Deserialize)]
struct TmdbMovieAltTitlesResponse {
    titles: Vec<TmdbAltTitle>,
}

// ── Client ────────────────────────────────────────────────────────────────────

/// TMDB REST API client for air-date lookups, backed by an LRU cache.
///
/// `None` results are also cached so a failing lookup is not retried on every
/// playback event. Construct with [`TmdbClient::new`] and share across the
/// lifetime of a sync pass.
pub struct TmdbClient {
    api_key: String,
    base_url: String,
    http: reqwest::Client,
    cache: Mutex<StringCache>,
    genre_cache: Mutex<GenreCache>,
    /// Per-pass alternative-titles cache, keyed by `(is_movie, tmdb_id)`
    /// like `genre_cache`. Local deviation (P1-2): alt titles were the one
    /// uncached TMDB read, so an N-episode backfill re-fetched the same
    /// series' titles N times. The client is constructed once per sync
    /// pass, so this bounds alt titles to 1 request per id per pass; no
    /// cross-settlement TTL cache is added (the existing TMDB caches are
    /// all per-pass LRU, and a fresh client next settlement is the retry).
    alt_titles_cache: Mutex<AltTitlesCache>,
    /// Set after the first transient (or 401/403 auth) failure on the
    /// season/episode-date path: later episode-date lookups in this pass
    /// return `None` without touching the network. Local deviation
    /// (P1-2): without it, a blackholed TMDB multiplied per episode
    /// (season fetch + episode fetch, neither transient result cached).
    /// Already-cached dates still serve; other endpoints (detail, alt
    /// titles) are bounded by their own per-id caches and keep working.
    episode_date_degraded: AtomicBool,
    /// Set once any TMDB call answers 401/403 (invalid API key): every
    /// later call fails identically, so the episode-date path treats it
    /// like a transient failure and degrades instead of paying one
    /// request per episode. `transient_errors` deliberately excludes
    /// 401/403, hence the separate flag.
    auth_failed: AtomicBool,
    /// Counts times degraded TMDB data was *consumed* without a new
    /// error being recorded (local deviation P2-1 precision): an
    /// episode-date lookup short-circuited by an earlier failure, a
    /// pinned-empty alt-titles cache hit for that specific id, or a
    /// cache hit on a detail/date/genre entry whose own insert was
    /// degraded (per-entry flag; a deterministic 404/empty entry is
    /// never re-marked by a later auth failure elsewhere). Included
    /// in `degraded_error_count` so snapshot-diff around one resolution judges exactly the entries that consumed
    /// degraded data — unrelated entries and clean cache hits in the
    /// same pass are not tainted (no whole-pass连坐), and entries not
    /// depending on TMDB converge even under permanent auth failure.
    degraded_consumptions: AtomicUsize,
    /// Counts transient TMDB failures (excluding HTTP 401/403 config auth
    /// errors and HTTP 404 misses) so callers can snapshot before/after one
    /// resolution without cross-entry leakage, and avoid caching transient
    /// `None` / empty-genre results in the per-pass LRU cache.
    transient_errors: AtomicUsize,
    /// Counts auth failures (HTTP 401/403, invalid API key). Local
    /// deviation (P1-3): kept separate from `transient_errors` — whose
    /// semantics drive per-pass cache pinning (an auth `None` may pin
    /// for the pass, since every later call fails identically) — but
    /// exposed through `degraded_error_count` so a resolution judged
    /// while TMDB auth was failing is not treated as a deterministic
    /// unmatched and negative-cached.
    auth_errors: AtomicUsize,
}

impl TmdbClient {
    /// The official TMDB API v3 base URL.
    pub const DEFAULT_BASE_URL: &'static str = "https://api.themoviedb.org/3";

    /// In-process LRU capacity (entries). Keeps memory cost negligible.
    const CACHE_CAPACITY: usize = 512;

    /// Build a new client.
    ///
    /// `base_url` is normally [`Self::DEFAULT_BASE_URL`]. Pass a local mock
    /// server address in tests.
    pub fn new(
        api_key: impl Into<String>,
        base_url: impl Into<String>,
        proxy: crate::SyncProxy,
    ) -> Result<Self> {
        let http = crate::build_http_client(
            std::time::Duration::from_secs(15),
            &proxy,
        )
        .map_err(SyncError::Http)?;
        let capacity = NonZeroUsize::new(Self::CACHE_CAPACITY)
            .unwrap_or(NonZeroUsize::MIN);
        Ok(Self {
            api_key: api_key.into(),
            base_url: base_url.into(),
            http,
            cache: Mutex::new(LruCache::new(capacity)),
            genre_cache: Mutex::new(LruCache::new(capacity)),
            alt_titles_cache: Mutex::new(LruCache::new(capacity)),
            episode_date_degraded: AtomicBool::new(false),
            auth_failed: AtomicBool::new(false),
            degraded_consumptions: AtomicUsize::new(0),
            transient_errors: AtomicUsize::new(0),
            auth_errors: AtomicUsize::new(0),
        })
    }

    /// Number of transient TMDB failures observed on this client so far
    /// (network/timeout/5xx/429/parse error, excluding 401/403/404).
    ///
    /// This counter's semantics are unchanged (local deviation P1-3):
    /// it drives per-pass cache pinning inside this client. Callers
    /// snapshotting around a whole resolution to decide whether its
    /// judgment was degraded (e.g. whether an unmatched may be
    /// negative-cached) must use [`Self::degraded_error_count`]
    /// instead, which also moves on auth failures.
    #[must_use]
    pub fn transient_error_count(&self) -> usize {
        self.transient_errors.load(Ordering::Acquire)
    }

    /// Number of auth failures (HTTP 401/403) observed on this client
    /// so far (local deviation P1-3).
    #[must_use]
    pub fn auth_error_count(&self) -> usize {
        self.auth_errors.load(Ordering::Acquire)
    }

    /// Transient + auth failures: snapshot before/after one resolution;
    /// any movement means TMDB data feeding that judgment was degraded
    /// (network/5xx *or* a rejected API key), so e.g. an unmatched
    /// result must not be negative-cached as deterministic. HTTP 404
    /// misses move neither counter (local deviation P1-3).
    #[must_use]
    pub fn degraded_error_count(&self) -> usize {
        self.transient_error_count()
            + self.auth_error_count()
            + self.degraded_consumptions.load(Ordering::Acquire)
    }

    /// Whether this pass has entered a degraded TMDB state whose
    /// effect outlives the call that observed the failure (local
    /// deviation P2-1): the episode-date short-circuit, an auth
    /// rejection (every later call fails identically, and auth
    /// `None`/empty results pin in the per-pass caches), or a pinned
    /// empty alternative-titles result. A resolution judged while
    /// this is set may have been served short-circuited/pinned data
    /// without recording any new error, so snapshot-diffing
    /// `degraded_error_count` around it is not enough — callers
    /// deciding solidification must OR this in. Judgment must use the consumption-inclusive
    /// `degraded_error_count` snapshot-diff, not this flag alone:
    /// OR-ing the flag taints unrelated/cache-hit entries in the
    /// same pass (local deviation P2-1 precision).
    #[must_use]
    pub fn pass_degraded(&self) -> bool {
        self.episode_date_degraded.load(Ordering::Acquire)
            || self.auth_failed.load(Ordering::Acquire)
    }

    fn note_degraded_consumption(&self) {
        self.degraded_consumptions.fetch_add(1, Ordering::Release);
    }

    fn note_error(&self, context: &str, err: &SyncError) {
        if matches!(
            err,
            SyncError::Api {
                status: 401 | 403,
                ..
            }
        ) {
            self.auth_failed.store(true, Ordering::Release);
            self.auth_errors.fetch_add(1, Ordering::Release);
        }
        if !matches!(
            err,
            SyncError::Api {
                status: 401 | 403 | 404,
                ..
            }
        ) {
            self.transient_errors.fetch_add(1, Ordering::Release);
        }
        note_tmdb_error(context, err);
    }

    fn url(&self, path: &str) -> String {
        format!("{}/{}", self.base_url.trim_end_matches('/'), path)
    }

    // ── Public lookup methods ─────────────────────────────────────────────────

    /// Return the original title of a movie (TMDB `original_title`), or `None`.
    pub async fn movie_original_title(&self, tmdb_id: u64) -> Option<String> {
        let key = TmdbCacheKey::MovieOriginalTitle { tmdb_id };
        if let Some(cached) = self.cache.lock().await.get(&key).cloned() {
            debug!(tmdb_id, "tmdb: movie original title cache hit");
            if cached.1 {
                self.note_degraded_consumption();
            }
            return cached.0;
        }
        let (_, orig, _) = self.fetch_movie_detail(tmdb_id).await;
        orig
    }

    /// Return the original name of a TV series (TMDB `original_name`), or `None`.
    pub async fn series_original_name(&self, tmdb_id: u64) -> Option<String> {
        let key = TmdbCacheKey::SeriesOriginalName { tmdb_id };
        if let Some(cached) = self.cache.lock().await.get(&key).cloned() {
            debug!(tmdb_id, "tmdb: series original name cache hit");
            if cached.1 {
                self.note_degraded_consumption();
            }
            return cached.0;
        }
        let (_, orig, _) = self.fetch_series_detail(tmdb_id).await;
        orig
    }

    /// Return the release date of a movie as `"YYYY-MM-DD"`, or `None`.
    ///
    /// Results are cached; a `None` result is cached too so repeated misses
    /// do not cause repeated network requests.
    pub async fn movie_release_date(&self, tmdb_id: u64) -> Option<String> {
        let key = TmdbCacheKey::Movie { tmdb_id };
        if let Some(cached) = self.cache.lock().await.get(&key).cloned() {
            debug!(tmdb_id, "tmdb: movie date cache hit");
            if cached.1 {
                self.note_degraded_consumption();
            }
            return cached.0;
        }
        // `fetch_movie_detail` pins all three detail entry kinds
        // (date / original title / genres) on success and on a
        // stable error (local deviation P2-6).
        self.fetch_movie_detail(tmdb_id).await.0
    }

    /// Return the first air date of a TV series as `"YYYY-MM-DD"`, or `None`.
    ///
    /// This is the whole show's premiere (TMDB `first_air_date`), used as the
    /// search floor for non-Emby servers (Emby/Jellyfin read it from the series
    /// item instead). Anchoring on the franchise premiere keeps earlier
    /// subjects in the Bangumi candidate pool for later seasons.
    ///
    /// `tmdb_id` must be the **series-level** TMDB id. Results (including a
    /// `None` miss) are cached.
    pub async fn series_first_air_date(&self, tmdb_id: u64) -> Option<String> {
        let key = TmdbCacheKey::Series { tmdb_id };
        if let Some(cached) = self.cache.lock().await.get(&key).cloned() {
            debug!(tmdb_id, "tmdb: series date cache hit");
            if cached.1 {
                self.note_degraded_consumption();
            }
            return cached.0;
        }
        // See `movie_release_date` (local deviation P2-6).
        self.fetch_series_detail(tmdb_id).await.0
    }

    /// Return the air date of a TV episode as `"YYYY-MM-DD"`, or `None`.
    ///
    /// `tmdb_id` must be the **series-level** TMDB id, not an episode id.
    pub async fn episode_air_date(
        &self,
        tmdb_id: u64,
        season: u32,
        episode: u32,
    ) -> Option<String> {
        let key = TmdbCacheKey::Episode {
            tmdb_id,
            season,
            episode,
        };
        if let Some(cached) = self.cache.lock().await.get(&key).cloned() {
            debug!(tmdb_id, season, episode, "tmdb: episode date cache hit");
            if cached.1 {
                self.note_degraded_consumption();
            }
            return cached.0;
        }

        // Local deviation (P1-2): a prior transient/auth failure on this
        // path degrades the rest of the pass — no per-episode retry
        // multiplication against a blackholed TMDB. The next settlement
        // builds a fresh client and retries.
        if self.episode_date_degraded.load(Ordering::Acquire)
            || self.auth_failed.load(Ordering::Acquire)
        {
            debug!(
                tmdb_id,
                season,
                episode,
                "tmdb: episode date lookup skipped (pass degraded)"
            );
            self.note_degraded_consumption();
            return None;
        }

        // Try season-level fetch first so an entire season's air dates are populated in one request.
        let season_key = TmdbCacheKey::Season { tmdb_id, season };
        let season_attempted =
            self.cache.lock().await.get(&season_key).is_some();

        if !season_attempted {
            let errs_before = self.transient_error_count();
            let auth_before = self.auth_error_count();
            let episodes = self.fetch_season_episodes(tmdb_id, season).await;
            // A transient failure (network/timeout/5xx/429/parse) must not pin
            // the season key to `None`: that would make every later episode of
            // this season skip the prefetch and never recover mid-pass.
            let stable = self.transient_error_count() == errs_before;
            match (stable, episodes) {
                (true, Some(eps)) => {
                    let mut cache = self.cache.lock().await;
                    cache.put(season_key, (Some("loaded".into()), false));
                    for ep in eps {
                        if let (Some(num), Some(d)) =
                            (ep.episode_number, ep.air_date)
                            && !d.is_empty()
                        {
                            cache.put(
                                TmdbCacheKey::Episode {
                                    tmdb_id,
                                    season,
                                    episode: num,
                                },
                                (Some(d), false),
                            );
                        }
                    }
                    if let Some(cached) = cache.get(&key).cloned() {
                        debug!(
                            tmdb_id,
                            season,
                            episode,
                            date = ?cached,
                            "tmdb: episode date resolved via season prefetch"
                        );
                        return cached.0;
                    }
                }
                (true, None) => {
                    // Per-entry degraded flag: a season `None` pinned
                    // by this fetch's 401/403 is degraded; a 404
                    // season miss is deterministic.
                    let degraded = self.auth_error_count() > auth_before;
                    self.cache.lock().await.put(season_key, (None, degraded));
                }
                (false, _) => {}
            }
            // Local deviation (P1-2): the season fetch just failed
            // transiently (or the API key is rejected) — degrade the pass
            // and do not fall through to a per-episode fetch, which would
            // be the second blackholed request for this same episode.
            // A deterministic season miss (stable `None`, e.g. 404) keeps
            // the episode-endpoint fallback below.
            if !stable || self.auth_failed.load(Ordering::Acquire) {
                self.episode_date_degraded.store(true, Ordering::Release);
                return None;
            }
        }

        let errs_before = self.transient_error_count();
        let auth_before = self.auth_error_count();
        let result = self.fetch_episode_date(tmdb_id, season, episode).await;
        // Same rule as the movie/series date caches: only pin a `None` when the
        // failure was deterministic (e.g. 404), never after a transient error.
        // An auth-pinned `None` carries the per-entry degraded flag.
        if self.transient_error_count() == errs_before {
            let degraded = self.auth_error_count() > auth_before;
            self.cache.lock().await.put(key, (result.clone(), degraded));
        } else {
            // Local deviation (P1-2): first transient episode-date failure
            // degrades the rest of the pass (see `episode_date_degraded`).
            self.episode_date_degraded.store(true, Ordering::Release);
        }
        if self.auth_failed.load(Ordering::Acquire) {
            self.episode_date_degraded.store(true, Ordering::Release);
        }
        result
    }

    /// Fetch all alternate titles for a TV series.
    ///
    /// Japanese (`iso_3166_1 == "JP"`) entries come first — BGM's search
    /// Return alternative titles for a movie, JP first, then others.
    ///
    /// Used for tie-breaking BGM subject candidates when multiple subjects
    /// share the same release-date distance. Returns an empty vec on error.
    pub async fn movie_alternative_titles(&self, tmdb_id: u64) -> Vec<String> {
        if let Some(cached) = self
            .alt_titles_cache
            .lock()
            .await
            .get(&(true, tmdb_id))
            .cloned()
        {
            debug!(tmdb_id, "tmdb: movie alt titles cache hit");
            if cached.1 {
                self.note_degraded_consumption();
            }
            return cached.0;
        }
        let errs_before = self.degraded_error_count();
        let titles = self.fetch_movie_alternative_titles(tmdb_id).await;
        // Local deviation (P2-1 precision): remember per-id whether
        // the pinned result is degraded data; only later cache hits
        // for this same id count as degraded consumption.
        let degraded = self.degraded_error_count() > errs_before;
        // Local deviation (P1-2): cache even a transient empty result for
        // the rest of this pass (unlike the date/genre caches, which keep
        // mid-pass recovery). Alt titles are tie-break enrichment only,
        // the client is discarded after the pass, and an uncached empty
        // would re-pay one blackholed request per backfilled episode.
        self.alt_titles_cache
            .lock()
            .await
            .put((true, tmdb_id), (titles.clone(), degraded));
        titles
    }

    async fn fetch_movie_alternative_titles(
        &self,
        tmdb_id: u64,
    ) -> Vec<String> {
        let url = self.url(&format!("movie/{tmdb_id}/alternative_titles"));
        let builder = self
            .http
            .get(&url)
            .query(&[("api_key", self.api_key.as_str())]);
        let logged = match curl::send_logged_with_retries(
            DOMAIN,
            builder,
            READ_MAX_RETRIES,
        )
        .await
        {
            Ok(l) => l,
            Err(e) => {
                self.note_error("movie alt titles", &e);
                return Vec::new();
            }
        };
        match curl::json_logged::<TmdbMovieAltTitlesResponse>(DOMAIN, logged)
            .await
        {
            Ok(resp) => {
                let jp = resp
                    .titles
                    .iter()
                    .filter(|t| t.country == "JP" && !t.title.trim().is_empty())
                    .map(|t| t.title.trim().to_string());
                let others = resp
                    .titles
                    .iter()
                    .filter(|t| {
                        matches!(t.country.as_str(), "CN" | "TW" | "HK")
                            && !t.title.trim().is_empty()
                    })
                    .map(|t| t.title.trim().to_string());
                let mut seen = std::collections::HashSet::new();
                let mut titles = Vec::new();
                for title in jp.chain(others) {
                    if seen.insert(title.to_lowercase()) {
                        titles.push(title);
                    }
                }
                debug!(
                    tmdb_id,
                    count = titles.len(),
                    "tmdb: fetched movie alternate titles"
                );
                titles
            }
            Err(e) => {
                self.note_error("movie alt titles", &e);
                Vec::new()
            }
        }
    }

    /// Return alternative titles for a TV series, JP first, then others.
    ///
    /// The BGM search index is optimised for the original Japanese title. Returns an empty
    /// vec on any network or parse error so callers degrade gracefully.
    pub async fn series_alternative_titles(&self, tmdb_id: u64) -> Vec<String> {
        if let Some(cached) = self
            .alt_titles_cache
            .lock()
            .await
            .get(&(false, tmdb_id))
            .cloned()
        {
            debug!(tmdb_id, "tmdb: series alt titles cache hit");
            if cached.1 {
                self.note_degraded_consumption();
            }
            return cached.0;
        }
        let errs_before = self.degraded_error_count();
        let titles = self.fetch_series_alternative_titles(tmdb_id).await;
        // Local deviation (P2-1 precision): remember per-id whether
        // the pinned result is degraded data; only later cache hits
        // for this same id count as degraded consumption.
        let degraded = self.degraded_error_count() > errs_before;
        // Per-pass pinning of transient empties: see
        // `movie_alternative_titles` (local deviation P1-2).
        self.alt_titles_cache
            .lock()
            .await
            .put((false, tmdb_id), (titles.clone(), degraded));
        titles
    }

    async fn fetch_series_alternative_titles(
        &self,
        tmdb_id: u64,
    ) -> Vec<String> {
        let url = self.url(&format!("tv/{tmdb_id}/alternative_titles"));
        let builder = self
            .http
            .get(&url)
            .query(&[("api_key", self.api_key.as_str())]);
        let logged = match curl::send_logged_with_retries(
            DOMAIN,
            builder,
            READ_MAX_RETRIES,
        )
        .await
        {
            Ok(l) => l,
            Err(e) => {
                self.note_error("series alt titles", &e);
                return Vec::new();
            }
        };
        match curl::json_logged::<TmdbAltTitlesResponse>(DOMAIN, logged).await {
            Ok(resp) => {
                let jp = resp
                    .results
                    .iter()
                    .filter(|t| t.country == "JP" && !t.title.trim().is_empty())
                    .map(|t| t.title.trim().to_string());
                let others = resp
                    .results
                    .iter()
                    .filter(|t| {
                        matches!(t.country.as_str(), "CN" | "TW" | "HK")
                            && !t.title.trim().is_empty()
                    })
                    .map(|t| t.title.trim().to_string());
                let mut seen = std::collections::HashSet::new();
                let mut titles = Vec::new();
                for title in jp.chain(others) {
                    if seen.insert(title.to_lowercase()) {
                        titles.push(title);
                    }
                }
                debug!(
                    tmdb_id,
                    count = titles.len(),
                    "tmdb: fetched series alternate titles"
                );
                titles
            }
            Err(e) => {
                self.note_error("series alt titles", &e);
                Vec::new()
            }
        }
    }

    /// Return the genres of a movie as strings (including `"Animation"` and
    /// `"动画"` when the animation genre ID 16 is present).
    pub async fn movie_genres(&self, tmdb_id: u64) -> Vec<String> {
        let key = (true, tmdb_id);
        if let Some(cached) = self.genre_cache.lock().await.get(&key).cloned() {
            debug!(tmdb_id, "tmdb: movie genres cache hit");
            if cached.1 {
                self.note_degraded_consumption();
            }
            return cached.0;
        }
        // `fetch_movie_detail` pins the genre entry itself
        // (local deviation P2-6).
        self.fetch_movie_detail(tmdb_id).await.2
    }

    /// Return the genres of a TV series as strings (including
    /// `"Animation"` and `"动画"` when the animation genre ID 16 is present).
    pub async fn series_genres(&self, tmdb_id: u64) -> Vec<String> {
        let key = (false, tmdb_id);
        if let Some(cached) = self.genre_cache.lock().await.get(&key).cloned() {
            debug!(tmdb_id, "tmdb: series genres cache hit");
            if cached.1 {
                self.note_degraded_consumption();
            }
            return cached.0;
        }
        // See `movie_genres` (local deviation P2-6).
        self.fetch_series_detail(tmdb_id).await.2
    }

    // ── Private fetch helpers ─────────────────────────────────────────────────

    fn params(&self) -> [(&'static str, &str); 2] {
        [("api_key", self.api_key.as_str()), ("language", "zh-CN")]
    }

    /// Pin all three detail entry kinds (date / original title /
    /// genres) from one successful detail response (local
    /// deviation P2-6). Previously genres were pinned only by the
    /// date/genre callers, so an original-title-first lookup paid
    /// a second detail request when genres were asked later.
    async fn cache_detail_success(
        &self,
        is_movie: bool,
        tmdb_id: u64,
        date: &Option<String>,
        orig: &Option<String>,
        genres: &[String],
    ) {
        let (date_key, orig_key) = detail_cache_keys(is_movie, tmdb_id);
        {
            let mut cache = self.cache.lock().await;
            cache.put(date_key, (date.clone(), false));
            cache.put(orig_key, (orig.clone(), false));
        }
        self.genre_cache
            .lock()
            .await
            .put((is_movie, tmdb_id), (genres.to_vec(), false));
    }

    /// Pin all three detail entry kinds as empty after a stable
    /// detail error (local deviation P2-6): HTTP 401/403 (invalid
    /// API key — every later call fails identically) and 404 (no
    /// such id). Previously only the caller's own entry kind was
    /// pinned (and original title never was), so one bad id cost
    /// up to 3 detail requests across date/genres/original-title
    /// plus one per later original-title ask; now the first detail
    /// request pins all three and later asks of any kind cost 0.
    ///
    /// Per-entry degraded semantics are preserved: 401/403 pins
    /// carry `degraded = true` (later cache hits count as degraded
    /// consumption), 404 pins are deterministic (`false`).
    /// Transient errors (5xx/429/transport/parse) pin nothing, so
    /// a later ask in the same pass can still recover. Inserts are
    /// absent-only: an error must never overwrite a good entry
    /// pinned by an earlier or concurrent successful fetch (e.g.
    /// date/original-title cached, then the genres fetch 404s).
    async fn cache_detail_error(
        &self,
        is_movie: bool,
        tmdb_id: u64,
        err: &SyncError,
    ) {
        let degraded = match err {
            SyncError::Api {
                status: 401 | 403, ..
            } => true,
            SyncError::Api { status: 404, .. } => false,
            _ => return,
        };
        let (date_key, orig_key) = detail_cache_keys(is_movie, tmdb_id);
        {
            let mut cache = self.cache.lock().await;
            if !cache.contains(&date_key) {
                cache.put(date_key, (None, degraded));
            }
            if !cache.contains(&orig_key) {
                cache.put(orig_key, (None, degraded));
            }
        }
        let mut genre_cache = self.genre_cache.lock().await;
        if !genre_cache.contains(&(is_movie, tmdb_id)) {
            genre_cache.put((is_movie, tmdb_id), (Vec::new(), degraded));
        }
    }

    async fn fetch_movie_detail(
        &self,
        tmdb_id: u64,
    ) -> (Option<String>, Option<String>, Vec<String>) {
        let url = self.url(&format!("movie/{tmdb_id}"));
        let builder = self.http.get(&url).query(&self.params());
        let detail = match curl::send_logged_with_retries(
            DOMAIN,
            builder,
            READ_MAX_RETRIES,
        )
        .await
        {
            Ok(logged) => {
                match curl::json_logged::<TmdbMovieDetail>(DOMAIN, logged).await
                {
                    Ok(detail) => detail,
                    Err(e) => {
                        self.note_error("movie detail", &e);
                        self.cache_detail_error(true, tmdb_id, &e).await;
                        return (None, None, Vec::new());
                    }
                }
            }
            Err(e) => {
                self.note_error("movie detail", &e);
                self.cache_detail_error(true, tmdb_id, &e).await;
                return (None, None, Vec::new());
            }
        };
        let date = detail.release_date.filter(|d| !d.is_empty());
        let orig = detail.original_title.filter(|t| !t.trim().is_empty());
        if date.is_none() {
            warn!(tmdb_id, "tmdb: movie has no release_date");
        } else {
            debug!(tmdb_id, date = ?date, "tmdb: movie date resolved");
        }
        let genres = extract_genre_names(&detail.genres);
        self.cache_detail_success(true, tmdb_id, &date, &orig, &genres)
            .await;
        (date, orig, genres)
    }

    async fn fetch_series_detail(
        &self,
        tmdb_id: u64,
    ) -> (Option<String>, Option<String>, Vec<String>) {
        let url = self.url(&format!("tv/{tmdb_id}"));
        let builder = self.http.get(&url).query(&self.params());
        let detail = match curl::send_logged_with_retries(
            DOMAIN,
            builder,
            READ_MAX_RETRIES,
        )
        .await
        {
            Ok(logged) => {
                match curl::json_logged::<TmdbSeriesDetail>(DOMAIN, logged)
                    .await
                {
                    Ok(detail) => detail,
                    Err(e) => {
                        self.note_error("series detail", &e);
                        self.cache_detail_error(false, tmdb_id, &e).await;
                        return (None, None, Vec::new());
                    }
                }
            }
            Err(e) => {
                self.note_error("series detail", &e);
                self.cache_detail_error(false, tmdb_id, &e).await;
                return (None, None, Vec::new());
            }
        };
        let date = detail.first_air_date.filter(|d| !d.is_empty());
        let orig = detail.original_name.filter(|n| !n.trim().is_empty());
        if date.is_none() {
            warn!(tmdb_id, "tmdb: series has no first_air_date");
        } else {
            debug!(tmdb_id, date = ?date, "tmdb: series date resolved");
        }
        let genres = extract_genre_names(&detail.genres);
        self.cache_detail_success(false, tmdb_id, &date, &orig, &genres)
            .await;
        (date, orig, genres)
    }

    async fn fetch_season_episodes(
        &self,
        tmdb_id: u64,
        season: u32,
    ) -> Option<Vec<TmdbSeasonEpisodeItem>> {
        let url = self.url(&format!("tv/{tmdb_id}/season/{season}"));
        let builder = self.http.get(&url).query(&self.params());
        let logged = match curl::send_logged_with_retries(
            DOMAIN,
            builder,
            READ_MAX_RETRIES,
        )
        .await
        {
            Ok(l) => l,
            Err(e) => {
                self.note_error("season detail", &e);
                return None;
            }
        };
        match curl::json_logged::<TmdbSeasonDetail>(DOMAIN, logged).await {
            Ok(detail) => Some(detail.episodes),
            Err(e) => {
                self.note_error("season detail", &e);
                None
            }
        }
    }

    async fn fetch_episode_date(
        &self,
        tmdb_id: u64,
        season: u32,
        episode: u32,
    ) -> Option<String> {
        let url = self
            .url(&format!("tv/{tmdb_id}/season/{season}/episode/{episode}"));
        let builder = self.http.get(&url).query(&self.params());
        let logged = match curl::send_logged_with_retries(
            DOMAIN,
            builder,
            READ_MAX_RETRIES,
        )
        .await
        {
            Ok(l) => l,
            Err(e) => {
                self.note_error("episode detail", &e);
                return None;
            }
        };
        match curl::json_logged::<TmdbEpisodeDetail>(DOMAIN, logged).await {
            Ok(detail) => {
                let date = detail.air_date.filter(|d| !d.is_empty());
                if date.is_none() {
                    warn!(
                        tmdb_id,
                        season, episode, "tmdb: episode has no air_date"
                    );
                } else {
                    debug!(
                        tmdb_id,
                        season,
                        episode,
                        date = ?date,
                        "tmdb: episode date resolved"
                    );
                }
                date
            }
            Err(e) => {
                self.note_error("episode detail", &e);
                None
            }
        }
    }
}

/// The (date, original-title) string-cache keys for a detail id.
fn detail_cache_keys(
    is_movie: bool,
    tmdb_id: u64,
) -> (TmdbCacheKey, TmdbCacheKey) {
    if is_movie {
        (
            TmdbCacheKey::Movie { tmdb_id },
            TmdbCacheKey::MovieOriginalTitle { tmdb_id },
        )
    } else {
        (
            TmdbCacheKey::Series { tmdb_id },
            TmdbCacheKey::SeriesOriginalName { tmdb_id },
        )
    }
}

fn extract_genre_names(genres: &[TmdbGenre]) -> Vec<String> {
    let mut names = Vec::new();
    for g in genres {
        if g.id == 16 {
            names.push("Animation".to_owned());
            names.push("动画".to_owned());
        }
        if !g.name.is_empty() {
            names.push(g.name.clone());
        }
    }
    names
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    async fn make_client(server: &MockServer) -> TmdbClient {
        TmdbClient::new("test-key", server.uri(), crate::SyncProxy::default())
            .unwrap()
    }

    #[tokio::test]
    async fn series_genres_returns_animation_and_name_for_id_16() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/tv/106449"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "first_air_date": "2020-07-25",
                    "genres": [
                        { "id": 16, "name": "Animation" },
                        { "id": 10759, "name": "Action" }
                    ]
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        let client = make_client(&server).await;
        let genres = client.series_genres(106449).await;
        assert!(genres.contains(&"Animation".to_owned()));
        assert!(genres.contains(&"动画".to_owned()));
        assert!(genres.contains(&"Action".to_owned()));

        // Second call should hit genre_cache without second HTTP request
        let genres_cached = client.series_genres(106449).await;
        assert_eq!(genres, genres_cached);

        // series_first_air_date should hit date cache without new request
        let date = client.series_first_air_date(106449).await;
        assert_eq!(date.as_deref(), Some("2020-07-25"));
    }

    #[tokio::test]
    async fn movie_release_date_returns_date() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/movie/12345"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "release_date": "2024-07-01" }),
            ))
            .mount(&server)
            .await;

        let client = make_client(&server).await;
        let date = client.movie_release_date(12345).await;
        assert_eq!(date.as_deref(), Some("2024-07-01"));
    }

    #[tokio::test]
    async fn movie_release_date_cached_on_second_call() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/movie/99"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "release_date": "2023-03-15" }),
            ))
            .expect(1) // only one real request even after two calls
            .mount(&server)
            .await;

        let client = make_client(&server).await;
        let _ = client.movie_release_date(99).await;
        let second = client.movie_release_date(99).await;
        assert_eq!(second.as_deref(), Some("2023-03-15"));
    }

    #[tokio::test]
    async fn movie_release_date_returns_none_on_404() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/movie/0"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        let client = make_client(&server).await;
        assert!(client.movie_release_date(0).await.is_none());
    }

    #[tokio::test]
    async fn movie_release_date_returns_none_for_empty_field() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/movie/1"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "release_date": "" })),
            )
            .mount(&server)
            .await;

        let client = make_client(&server).await;
        assert!(client.movie_release_date(1).await.is_none());
    }

    #[tokio::test]
    async fn series_first_air_date_returns_date() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/tv/72517"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "first_air_date": "2017-07-12" }),
            ))
            .mount(&server)
            .await;

        let client = make_client(&server).await;
        let date = client.series_first_air_date(72517).await;
        assert_eq!(date.as_deref(), Some("2017-07-12"));
    }

    #[tokio::test]
    async fn series_first_air_date_returns_none_for_empty_field() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/tv/2"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "first_air_date": "" })),
            )
            .mount(&server)
            .await;

        let client = make_client(&server).await;
        assert!(client.series_first_air_date(2).await.is_none());
    }

    #[tokio::test]
    async fn episode_air_date_prefetches_and_caches_entire_season() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/tv/999/season/1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "episodes": [
                        { "episode_number": 1, "air_date": "2024-01-01" },
                        { "episode_number": 2, "air_date": "2024-01-08" },
                        { "episode_number": 3, "air_date": "2024-01-15" }
                    ]
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        let client = make_client(&server).await;
        let d1 = client.episode_air_date(999, 1, 1).await;
        assert_eq!(d1.as_deref(), Some("2024-01-01"));

        let d2 = client.episode_air_date(999, 1, 2).await;
        assert_eq!(d2.as_deref(), Some("2024-01-08"));

        let d3 = client.episode_air_date(999, 1, 3).await;
        assert_eq!(d3.as_deref(), Some("2024-01-15"));
    }

    #[tokio::test]
    async fn episode_air_date_returns_date() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/tv/79481/season/5/episode/50"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "air_date": "2023-06-25" }),
                ),
            )
            .mount(&server)
            .await;

        let client = make_client(&server).await;
        let date = client.episode_air_date(79481, 5, 50).await;
        assert_eq!(date.as_deref(), Some("2023-06-25"));
    }

    #[tokio::test]
    async fn episode_air_date_cached_on_second_call() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/tv/100/season/1/episode/1"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({ "air_date": "2024-01-07" }),
                ),
            )
            .expect(1)
            .mount(&server)
            .await;

        let client = make_client(&server).await;
        let _ = client.episode_air_date(100, 1, 1).await;
        let second = client.episode_air_date(100, 1, 1).await;
        assert_eq!(second.as_deref(), Some("2024-01-07"));
    }

    #[tokio::test]
    async fn episode_air_date_returns_none_on_404() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/tv/0/season/1/episode/1"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;

        let client = make_client(&server).await;
        assert!(client.episode_air_date(0, 1, 1).await.is_none());
    }

    #[tokio::test]
    async fn none_result_is_cached_to_avoid_retry() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/movie/42"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1) // only one real request
            .mount(&server)
            .await;

        let client = make_client(&server).await;
        let first = client.movie_release_date(42).await;
        let second = client.movie_release_date(42).await;
        assert!(first.is_none());
        assert!(second.is_none());
    }

    #[tokio::test]
    async fn series_alternative_titles_returns_jp_first() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/tv/286361/alternative_titles"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "id": 286361,
                    "results": [
                        { "iso_3166_1": "KR", "title": "루루와 리리",
                          "type": "" },
                        { "iso_3166_1": "DE", "title": "Lulu und Lili",
                          "type": "" },
                        { "iso_3166_1": "CN", "title": "魔法的姐妹露露和莉莉",
                          "type": "" },
                        { "iso_3166_1": "JP", "title": "魔法の姉妹ルルットリリィ",
                          "type": "" },
                        { "iso_3166_1": "CN", "title": "魔法姐妹露露特莉莉",
                          "type": "" },
                        { "iso_3166_1": "TW", "title": "魔法的姐妹露露和莉莉",
                          "type": "" },
                        { "iso_3166_1": "HK", "title": "魔法の姉妹ルルットリリィ",
                          "type": "" },
                    ],
                }),
            ))
            .mount(&server)
            .await;

        let client = make_client(&server).await;
        let titles = client.series_alternative_titles(286361).await;
        // JP title must come first, non-CJK (KR, DE) and cross-region duplicates (TW, HK) filtered out.
        assert_eq!(
            titles.first().map(String::as_str),
            Some("魔法の姉妹ルルットリリィ")
        );
        assert!(titles.contains(&"魔法姐妹露露特莉莉".to_owned()));
        assert!(!titles.contains(&"루루와 리리".to_owned()));
        assert!(!titles.contains(&"Lulu und Lili".to_owned()));
        assert_eq!(titles.len(), 3);
    }

    #[tokio::test]
    async fn series_alternative_titles_returns_empty_on_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/tv/999/alternative_titles"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;

        let client = make_client(&server).await;
        let titles = client.series_alternative_titles(999).await;
        assert!(titles.is_empty());
    }

    #[tokio::test]
    async fn invalid_api_key_degrades_gracefully() {
        // A 401 (invalid API key) must not crash or block the sync — every
        // enrichment call simply returns its empty/None fallback.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(401).set_body_json(
                serde_json::json!({
                    "status_code": 7,
                    "status_message": "Invalid API key.",
                    "success": false
                }),
            ))
            .mount(&server)
            .await;

        let client = make_client(&server).await;
        assert!(client.movie_alternative_titles(40123).await.is_empty());
        assert!(client.series_alternative_titles(40123).await.is_empty());
        assert!(client.movie_release_date(40123).await.is_none());
        assert!(client.series_first_air_date(40123).await.is_none());
        assert!(client.episode_air_date(40123, 1, 1).await.is_none());
    }

    #[tokio::test]
    async fn api_key_is_sent_as_query_param() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/movie/55"))
            .and(query_param("api_key", "test-key"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "release_date": "2025-01-01" }),
            ))
            .mount(&server)
            .await;

        let client = make_client(&server).await;
        let date = client.movie_release_date(55).await;
        assert!(date.is_some());
    }

    #[tokio::test]
    async fn series_original_name_cached_on_detail_fetch() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/tv/61415"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "id": 61415,
                    "first_air_date": "2014-10-12",
                    "original_name": "Fate/stay night [Unlimited Blade Works]",
                    "genres": []
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        let client = make_client(&server).await;
        let name = client.series_original_name(61415).await;
        assert_eq!(
            name.as_deref(),
            Some("Fate/stay night [Unlimited Blade Works]")
        );
        // Second call hits cache
        let name2 = client.series_original_name(61415).await;
        assert_eq!(
            name2.as_deref(),
            Some("Fate/stay night [Unlimited Blade Works]")
        );
        // first_air_date is also populated in cache without a second network call
        let date = client.series_first_air_date(61415).await;
        assert_eq!(date.as_deref(), Some("2014-10-12"));
    }

    #[tokio::test]
    async fn movie_original_title_cached_on_detail_fetch() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/movie/999"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({
                    "id": 999,
                    "release_date": "2010-01-23",
                    "original_title": "Fate/stay night UNLIMITED BLADE WORKS",
                    "genres": []
                }),
            ))
            .expect(1)
            .mount(&server)
            .await;

        let client = make_client(&server).await;
        let title = client.movie_original_title(999).await;
        assert_eq!(
            title.as_deref(),
            Some("Fate/stay night UNLIMITED BLADE WORKS")
        );
        let title2 = client.movie_original_title(999).await;
        assert_eq!(
            title2.as_deref(),
            Some("Fate/stay night UNLIMITED BLADE WORKS")
        );
        let date = client.movie_release_date(999).await;
        assert_eq!(date.as_deref(), Some("2010-01-23"));
    }

    #[tokio::test]
    async fn saw_transient_error_tracks_5xx_only_not_401_or_404() {
        let server_404 = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/movie/1"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server_404)
            .await;
        let c404 = make_client(&server_404).await;
        assert!(c404.movie_release_date(1).await.is_none());
        assert_eq!(c404.transient_error_count(), 0);

        let server_401 = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/movie/2"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server_401)
            .await;
        let c401 = make_client(&server_401).await;
        assert!(c401.movie_release_date(2).await.is_none());
        assert_eq!(c401.transient_error_count(), 0);

        let server_500 = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/movie/3"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server_500)
            .await;
        let c500 = make_client(&server_500).await;
        let before = c500.transient_error_count();
        assert!(c500.movie_release_date(3).await.is_none());
        assert!(c500.transient_error_count() > before);
        // Transient failure must not poison the LRU cache with `None`.
        let before2 = c500.transient_error_count();
        assert!(c500.movie_release_date(3).await.is_none());
        assert!(c500.transient_error_count() > before2);
    }

    #[tokio::test]
    async fn degraded_error_count_includes_auth_but_not_404() {
        // Local deviation (P1-3): 401/403 move the degraded snapshot
        // (so an auth-degraded judgment is not negative-cached) while
        // `transient_error_count` keeps its semantics for per-pass
        // cache pinning; 404 moves neither.
        for status in [401u16, 403] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/movie/2"))
                .respond_with(ResponseTemplate::new(status))
                .expect(1)
                .mount(&server)
                .await;
            let client = make_client(&server).await;
            let degraded_before = client.degraded_error_count();
            assert!(client.movie_release_date(2).await.is_none());
            assert_eq!(client.transient_error_count(), 0, "status {status}");
            assert_eq!(client.auth_error_count(), 1, "status {status}");
            assert_eq!(
                client.degraded_error_count(),
                degraded_before + 1,
                "status {status}"
            );
            // Per-pass pinning unchanged: the auth `None` is cached, so
            // a repeat lookup costs no request and records no new auth
            // error (it counts as degraded consumption instead — see
            // `auth_failure_none_cache_hit_counts_as_degraded_consumption`).
            assert!(client.movie_release_date(2).await.is_none());
            assert_eq!(client.auth_error_count(), 1, "status {status}");
        }

        let server_404 = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/movie/1"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server_404)
            .await;
        let c404 = make_client(&server_404).await;
        assert!(c404.movie_release_date(1).await.is_none());
        assert_eq!(c404.auth_error_count(), 0);
        assert_eq!(c404.degraded_error_count(), 0);

        // Transient failures count toward degraded exactly once (not
        // double-counted as auth).
        let server_500 = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/movie/3"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server_500)
            .await;
        let c500 = make_client(&server_500).await;
        assert!(c500.movie_release_date(3).await.is_none());
        assert_eq!(c500.auth_error_count(), 0);
        assert_eq!(c500.degraded_error_count(), c500.transient_error_count());
        assert!(c500.degraded_error_count() > 0);
    }

    #[tokio::test]
    async fn episode_air_date_short_circuits_pass_after_transient_failure() {
        // Local deviation (P1-2): the first transient season failure costs
        // exactly 1 request (no per-episode fallthrough, retry budget 0)
        // and degrades the rest of the pass — later episodes of any
        // season/series skip the network entirely.
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;
        let server = MockServer::start().await;
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = hits.clone();
        Mock::given(method("GET"))
            .respond_with(move |_req: &wiremock::Request| {
                hits_clone.fetch_add(1, Ordering::SeqCst);
                ResponseTemplate::new(503)
            })
            .mount(&server)
            .await;

        let client = make_client(&server).await;
        assert!(client.episode_air_date(7, 1, 1).await.is_none());
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        let errs = client.transient_error_count();
        assert!(errs > 0);

        // Same episode, next episode, other season, other series: all
        // served from the degraded flag, zero further requests.
        assert!(client.episode_air_date(7, 1, 1).await.is_none());
        assert!(client.episode_air_date(7, 1, 2).await.is_none());
        assert!(client.episode_air_date(7, 2, 1).await.is_none());
        assert!(client.episode_air_date(8, 1, 1).await.is_none());
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(client.transient_error_count(), errs);

        // The degradation is pass-scoped, not a pinned cache entry: a
        // fresh client (next settlement) retries the network.
        let fresh = make_client(&server).await;
        assert!(fresh.episode_air_date(7, 1, 1).await.is_none());
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn episode_date_failure_after_season_success_also_degrades() {
        // Season loads but lacks the episode; the per-episode fetch then
        // fails transiently. That first transient failure must degrade
        // the pass for episodes not already cached from the season.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/tv/9/season/1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "episodes": [
                    { "episode_number": 1, "air_date": "2024-01-01" }
                ] }),
            ))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/tv/9/season/1/episode/2"))
            .respond_with(ResponseTemplate::new(503))
            .expect(1)
            .mount(&server)
            .await;
        // No mock for episode 3: a request there would 404 via wiremock
        // and still return None, so count via transient errors instead —
        // a degraded skip records no new transient error.
        let client = make_client(&server).await;
        assert_eq!(
            client.episode_air_date(9, 1, 1).await.as_deref(),
            Some("2024-01-01")
        );
        assert!(client.episode_air_date(9, 1, 2).await.is_none());
        let errs = client.transient_error_count();
        assert!(errs > 0);
        // Cached season date still serves while degraded.
        assert_eq!(
            client.episode_air_date(9, 1, 1).await.as_deref(),
            Some("2024-01-01")
        );
        assert!(client.episode_air_date(9, 1, 3).await.is_none());
        assert_eq!(client.transient_error_count(), errs);
    }

    #[tokio::test]
    async fn read_endpoints_use_zero_retry_budget() {
        // Local deviation (P1-2): a transient 503 on a TMDB read is a
        // single attempt, aligned with the Bangumi read budget.
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;
        let server = MockServer::start().await;
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = hits.clone();
        Mock::given(method("GET"))
            .and(path("/movie/3"))
            .respond_with(move |_req: &wiremock::Request| {
                hits_clone.fetch_add(1, Ordering::SeqCst);
                ResponseTemplate::new(503)
            })
            .mount(&server)
            .await;
        let client = make_client(&server).await;
        assert!(client.movie_release_date(3).await.is_none());
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn alternative_titles_cached_per_pass() {
        // Local deviation (P1-2): 1 request per id per pass for both
        // series and movie alt titles, however often backfill asks.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/tv/5/alternative_titles"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "results": [
                    { "iso_3166_1": "JP", "title": "題名" }
                ] }),
            ))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/movie/5/alternative_titles"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "titles": [
                    { "iso_3166_1": "JP", "title": "映画" }
                ] }),
            ))
            .expect(1)
            .mount(&server)
            .await;
        let client = make_client(&server).await;
        for _ in 0..3 {
            assert_eq!(client.series_alternative_titles(5).await, ["題名"]);
            assert_eq!(client.movie_alternative_titles(5).await, ["映画"]);
        }
    }

    #[tokio::test]
    async fn alternative_titles_transient_empty_cached_for_pass_only() {
        // A blackholed alt-titles lookup costs 1 request per pass, not
        // one per backfilled episode; a fresh client retries.
        use std::sync::Arc;
        use std::sync::atomic::AtomicUsize;
        let server = MockServer::start().await;
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = hits.clone();
        Mock::given(method("GET"))
            .and(path("/tv/6/alternative_titles"))
            .respond_with(move |_req: &wiremock::Request| {
                hits_clone.fetch_add(1, Ordering::SeqCst);
                ResponseTemplate::new(503)
            })
            .mount(&server)
            .await;
        let client = make_client(&server).await;
        assert!(client.series_alternative_titles(6).await.is_empty());
        // Local deviation (P2-1 precision): the pinned empty is
        // degraded only for this id — a later cache hit for id 6
        // counts as degraded consumption (snapshot moves), while the
        // pass as a whole is not tainted for unrelated entries.
        assert!(!client.pass_degraded());
        let errs = client.degraded_error_count();
        assert!(client.series_alternative_titles(6).await.is_empty());
        assert_eq!(client.degraded_error_count(), errs + 1);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        let fresh = make_client(&server).await;
        assert!(fresh.series_alternative_titles(6).await.is_empty());
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }
    #[tokio::test]
    async fn deterministic_none_cache_hit_not_degraded_after_later_auth_failure()
     {
        // Per-entry degraded flag: a `None`/empty pinned by a 404 or by
        // empty fields in a 200 stays deterministic even after an auth
        // failure elsewhere in the pass sets the global flag — a later
        // cache hit must not count as degraded consumption.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/movie/42"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/tv/7"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                serde_json::json!({ "first_air_date": "", "genres": [] }),
            ))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/tv/8/season/1"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/tv/8/season/1/episode/1"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/movie/43"))
            .respond_with(ResponseTemplate::new(401))
            .expect(1)
            .mount(&server)
            .await;

        let client = make_client(&server).await;
        // Deterministic misses pinned before any auth failure.
        assert!(client.movie_release_date(42).await.is_none());
        assert!(client.series_first_air_date(7).await.is_none());
        assert!(client.episode_air_date(8, 1, 1).await.is_none());
        assert_eq!(client.degraded_error_count(), 0);

        // Auth failure on an unrelated id degrades the pass globally.
        assert!(client.movie_release_date(43).await.is_none());
        assert!(client.pass_degraded());
        let errs = client.degraded_error_count();
        assert_eq!(errs, 1);

        // Re-querying the deterministic entries (date/title/genre/
        // episode cache hits, zero new requests) moves nothing.
        assert!(client.movie_release_date(42).await.is_none());
        assert!(client.movie_genres(42).await.is_empty());
        assert!(client.series_first_air_date(7).await.is_none());
        assert!(client.series_original_name(7).await.is_none());
        assert!(client.series_genres(7).await.is_empty());
        assert!(client.episode_air_date(8, 1, 1).await.is_none());
        assert_eq!(client.degraded_error_count(), errs);
    }

    #[tokio::test]
    async fn auth_failure_none_cache_hit_counts_as_degraded_consumption() {
        // Per-entry degraded flag, other direction: a `None`/empty
        // pinned by its own 401/403 stays degraded — each later cache
        // hit counts as degraded consumption (snapshot-diff moves)
        // without a new request or a new auth error.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/movie/43"))
            .respond_with(ResponseTemplate::new(401))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/tv/44"))
            .respond_with(ResponseTemplate::new(403))
            .expect(1)
            .mount(&server)
            .await;

        let client = make_client(&server).await;
        assert!(client.movie_release_date(43).await.is_none());
        assert_eq!(client.degraded_error_count(), 1);
        let errs = client.degraded_error_count();
        assert!(client.movie_release_date(43).await.is_none());
        assert_eq!(client.degraded_error_count(), errs + 1);
        assert_eq!(client.auth_error_count(), 1);
        // The empty genres pinned by the same auth failure are
        // degraded too.
        let errs = client.degraded_error_count();
        assert!(client.movie_genres(43).await.is_empty());
        assert_eq!(client.degraded_error_count(), errs + 1);

        // Series sibling: same pinning via the series detail fetch.
        assert!(client.series_first_air_date(44).await.is_none());
        let errs = client.degraded_error_count();
        assert!(client.series_first_air_date(44).await.is_none());
        assert_eq!(client.degraded_error_count(), errs + 1);
        let errs = client.degraded_error_count();
        assert!(client.series_genres(44).await.is_empty());
        assert_eq!(client.degraded_error_count(), errs + 1);
        assert_eq!(client.auth_error_count(), 2);
    }

    // ── Local deviation (P2-6): detail error pins all entry kinds ──

    #[tokio::test]
    async fn detail_stable_error_pins_all_three_entry_kinds() {
        // One bad id, whichever entry kind is asked first: the
        // first detail request pins date + original title +
        // genres, so asking the other kinds (and re-asking the
        // original title, previously never pinned) costs 0 further
        // requests. First-id detail 3→1, later original-title 1→0.
        for status in [401u16, 403, 404] {
            for is_movie in [true, false] {
                for first in 0..3 {
                    let server = MockServer::start().await;
                    let hits = std::sync::Arc::new(
                        std::sync::atomic::AtomicUsize::new(0),
                    );
                    let hits_clone = hits.clone();
                    let detail_path =
                        if is_movie { "/movie/77" } else { "/tv/77" };
                    Mock::given(method("GET"))
                        .and(path(detail_path))
                        .respond_with(move |_req: &wiremock::Request| {
                            hits_clone.fetch_add(
                                1,
                                std::sync::atomic::Ordering::SeqCst,
                            );
                            ResponseTemplate::new(status)
                        })
                        .mount(&server)
                        .await;
                    let client = make_client(&server).await;
                    // Ask all three kinds starting at `first`, then
                    // re-ask the original title twice.
                    for step in 0..3 {
                        match (first + step) % 3 {
                            0 => {
                                let date = if is_movie {
                                    client.movie_release_date(77).await
                                } else {
                                    client.series_first_air_date(77).await
                                };
                                assert!(date.is_none());
                            }
                            1 => {
                                let title = if is_movie {
                                    client.movie_original_title(77).await
                                } else {
                                    client.series_original_name(77).await
                                };
                                assert!(title.is_none());
                            }
                            _ => {
                                let genres = if is_movie {
                                    client.movie_genres(77).await
                                } else {
                                    client.series_genres(77).await
                                };
                                assert!(genres.is_empty());
                            }
                        }
                    }
                    for _ in 0..2 {
                        let title = if is_movie {
                            client.movie_original_title(77).await
                        } else {
                            client.series_original_name(77).await
                        };
                        assert!(title.is_none());
                    }
                    assert_eq!(
                        hits.load(std::sync::atomic::Ordering::SeqCst),
                        1,
                        "status {status} is_movie {is_movie} first {first}"
                    );
                    // Per-entry degraded semantics: 401/403 pins
                    // are degraded (auth counted once, cache hits
                    // count as consumption); 404 pins are
                    // deterministic and move nothing.
                    if status == 404 {
                        assert_eq!(client.auth_error_count(), 0);
                        assert_eq!(client.degraded_error_count(), 0);
                    } else {
                        assert_eq!(client.auth_error_count(), 1);
                        assert!(
                            client.degraded_error_count() > 1,
                            "degraded cache hits must count as                              consumption (status {status})"
                        );
                    }
                    assert_eq!(client.transient_error_count(), 0);
                }
            }
        }
    }

    #[tokio::test]
    async fn detail_transient_error_pins_nothing() {
        // A 500 is not stable: no entry kind is pinned, so each
        // ask retries the detail endpoint and can recover later
        // in the same pass.
        for is_movie in [true, false] {
            let server = MockServer::start().await;
            let hits =
                std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let hits_clone = hits.clone();
            let detail_path = if is_movie { "/movie/78" } else { "/tv/78" };
            Mock::given(method("GET"))
                .and(path(detail_path))
                .respond_with(move |_req: &wiremock::Request| {
                    hits_clone
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    ResponseTemplate::new(500)
                })
                .mount(&server)
                .await;
            let client = make_client(&server).await;
            if is_movie {
                assert!(client.movie_original_title(78).await.is_none());
                assert!(client.movie_release_date(78).await.is_none());
                assert!(client.movie_genres(78).await.is_empty());
                assert!(client.movie_original_title(78).await.is_none());
            } else {
                assert!(client.series_original_name(78).await.is_none());
                assert!(client.series_first_air_date(78).await.is_none());
                assert!(client.series_genres(78).await.is_empty());
                assert!(client.series_original_name(78).await.is_none());
            }
            assert_eq!(
                hits.load(std::sync::atomic::Ordering::SeqCst),
                4,
                "transient detail error must pin nothing (is_movie {is_movie})"
            );
            assert!(client.transient_error_count() > 0);
        }
    }

    #[tokio::test]
    async fn detail_error_does_not_overwrite_cached_good_entries() {
        // Date/original-title pinned by a successful fetch, then
        // the genres fetch 404s: the error pin is absent-only, so
        // the good entries survive and only genres pin empty.
        let server = MockServer::start().await;
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_clone = hits.clone();
        Mock::given(method("GET"))
            .and(path("/movie/79"))
            .respond_with(move |_req: &wiremock::Request| {
                let n = hits_clone
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if n == 0 {
                    ResponseTemplate::new(200).set_body_json(
                        serde_json::json!({
                            "release_date": "2024-01-01",
                            "original_title": "原題",
                            "genres": [{ "id": 16, "name": "Animation" }]
                        }),
                    )
                } else {
                    ResponseTemplate::new(404)
                }
            })
            .mount(&server)
            .await;
        let client = make_client(&server).await;
        assert_eq!(
            client.movie_original_title(79).await.as_deref(),
            Some("原題")
        );
        // Genres were pinned by the same successful fetch (P2-6),
        // so this is a cache hit, not the 404 fetch. Evict the
        // genre entry to force the error path against the good
        // date/title entries.
        client.genre_cache.lock().await.pop(&(true, 79));
        assert!(client.movie_genres(79).await.is_empty());
        assert_eq!(
            client.movie_original_title(79).await.as_deref(),
            Some("原題"),
            "404 genre fetch must not overwrite the good title"
        );
        assert_eq!(
            client.movie_release_date(79).await.as_deref(),
            Some("2024-01-01"),
            "404 genre fetch must not overwrite the good date"
        );
        assert!(client.movie_genres(79).await.is_empty());
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(client.degraded_error_count(), 0);

        // Mirror: a good genre entry survives a detail 404 asked
        // via the original title.
        let server2 = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/movie/80"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server2)
            .await;
        let client2 = make_client(&server2).await;
        client2
            .genre_cache
            .lock()
            .await
            .put((true, 80), (vec!["Animation".to_owned()], false));
        assert!(client2.movie_original_title(80).await.is_none());
        assert_eq!(client2.movie_genres(80).await, ["Animation"]);
        assert!(client2.movie_release_date(80).await.is_none());
    }

    #[tokio::test]
    async fn detail_success_pins_genres_for_original_title_first() {
        // Success sibling of P2-6: original-title-first used to
        // leave genres unpinned, costing a second detail request.
        for is_movie in [true, false] {
            let server = MockServer::start().await;
            let detail_path = if is_movie { "/movie/81" } else { "/tv/81" };
            let body = if is_movie {
                serde_json::json!({
                    "release_date": "2024-02-02",
                    "original_title": "原題",
                    "genres": [{ "id": 16, "name": "Animation" }]
                })
            } else {
                serde_json::json!({
                    "first_air_date": "2024-02-02",
                    "original_name": "原題",
                    "genres": [{ "id": 16, "name": "Animation" }]
                })
            };
            Mock::given(method("GET"))
                .and(path(detail_path))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .expect(1)
                .mount(&server)
                .await;
            let client = make_client(&server).await;
            let (title, date, genres) = if is_movie {
                (
                    client.movie_original_title(81).await,
                    client.movie_release_date(81).await,
                    client.movie_genres(81).await,
                )
            } else {
                (
                    client.series_original_name(81).await,
                    client.series_first_air_date(81).await,
                    client.series_genres(81).await,
                )
            };
            assert_eq!(title.as_deref(), Some("原題"));
            assert_eq!(date.as_deref(), Some("2024-02-02"));
            assert!(genres.contains(&"Animation".to_owned()));
        }
    }
}
