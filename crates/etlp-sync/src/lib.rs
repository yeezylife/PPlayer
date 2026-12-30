//! Third-party watch-history sync for etlp: Trakt.tv and Bangumi (bgm.tv).
//!
//! # Trakt
//! [`trakt::TraktApi`] implements the OAuth 2.0 Device Flow and exposes
//! methods to add items to a user's watch history. [`trakt::sync_history`]
//! is the high-level orchestrator that skips already-watched items.
//!
//! # Bangumi
//! [`bangumi::BangumiApi`] authenticates with a personal Bearer token and
//! provides methods to search subjects, query episodes, and mark progress.
//! [`bangumi::sync_episode_by_bangumi_id`] is the entry point for the Emby
//! integration: it accepts a Bangumi subject ID from `ProviderIds.Bangumi`
//! and marks the given episode sort numbers as watched.

pub mod bangumi;
pub mod bangumi_map;
pub mod bangumi_web;
mod curl;
pub mod error;
pub mod tmdb;
pub mod trakt;

pub use bangumi::{
    BackfillBatchContext, BackfillCache, BackfillEpisode, BackfillMarkError,
    BackfillMarkOutcome, BackfillPrecompute, BangumiApi, BangumiResolveError,
    BangumiResolveOutcome, BgmReadCache, CollectionState, LockedSubjectHint,
    MovieSyncOutcome, SubjectCache, WebScrapeReq, mark_backfill_in_subject,
    mark_backfill_in_subject_ctx, mark_backfill_in_subject_ctx_episodes,
    new_bgm_read_cache, normalize_title, precompute_backfill,
    resolve_by_web_scrape_with_chain, resolve_by_web_scrape_with_chain_result,
    resolve_by_web_scrape_with_context,
    resolve_by_web_scrape_with_context_outcome, sync_episode_by_bangumi_id,
    sync_episodes, sync_movie_subject, sync_movie_subject_outcome,
    sync_movie_subject_outcome_with_wake_up,
};
pub use bangumi_map::{
    EpRange, MapError, MapProvider, SubjectMapping, match_mapping,
    parse_mapping, parse_mappings, strip_group_prefix,
};
pub use error::{Result, SyncError};
pub use tmdb::TmdbClient;
pub use trakt::{
    DeviceCodeResponse, PkcePair, ScrobbleAction, TraktApi, TraktEpisode,
    TraktHistoryItem, TraktIds, TraktItemKind, TraktResolvedIds,
    TraktShowHistory, TraktToken, TraktUserProfile, generate_pkce_pair,
    pkce_s256_challenge, sync_history, trakt_authorize_url,
    trakt_pkce_authorize_url,
};

/// Proxy configuration forwarded from the app config to sync HTTP clients.
///
/// Construct via [`SyncProxy::new`] or [`SyncProxy::default`] (no proxy).
#[derive(Debug, Clone, Default)]
pub struct SyncProxy {
    /// HTTP proxy URL (e.g. `"http://127.0.0.1:6152"`).
    pub http: Option<String>,
    /// HTTPS proxy URL (e.g. `"http://127.0.0.1:6152"`).
    pub https: Option<String>,
    /// When `false`, all proxy settings are ignored and connections are direct.
    pub enabled: bool,
}

impl SyncProxy {
    /// Create a proxy config from the three config fields.
    #[must_use]
    pub fn new(
        http: Option<String>,
        https: Option<String>,
        enabled: bool,
    ) -> Self {
        Self {
            http,
            https,
            enabled,
        }
    }
}

fn normalize_proxy_url(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.contains("://") {
        return Some(raw.to_owned());
    }
    Some(format!("http://{raw}"))
}

/// Build a `reqwest::Client` with the given `timeout` and optional proxy.
///
/// When `proxy.enabled` is `false` or no proxy URLs are configured, a direct
/// client is returned. HTTPS traffic is routed via `proxy.https`; HTTP via
/// `proxy.http`; if only one is set, it covers both schemes.
pub(crate) fn build_http_client(
    timeout: std::time::Duration,
    proxy: &SyncProxy,
) -> reqwest::Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .user_agent(etlp_core::UA_KISEKI)
        .timeout(timeout);

    if proxy.enabled {
        let ph = proxy.http.clone();
        let ps = proxy.https.clone();
        if ph.is_some() || ps.is_some() {
            tracing::debug!(
                http = ?ph.as_deref(),
                https = ?ps.as_deref(),
                "sync: proxy configured"
            );
            let custom = reqwest::Proxy::custom(move |url| {
                let candidate: Option<&str> = match url.scheme() {
                    "http" => ph.as_deref(),
                    _ => ps.as_deref().or(ph.as_deref()),
                };
                candidate.and_then(|u| {
                    normalize_proxy_url(u)
                        .and_then(|url| url.parse::<url::Url>().ok())
                })
            });
            builder = builder.proxy(custom);
        }
    }

    builder.build()
}

#[cfg(test)]
mod tests {
    use super::normalize_proxy_url;

    #[test]
    fn proxy_url_accepts_host_port_and_full_url() {
        assert_eq!(
            normalize_proxy_url("127.0.0.1:7890").as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(
            normalize_proxy_url("http://127.0.0.1:7890").as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(normalize_proxy_url("   "), None);
    }
}
