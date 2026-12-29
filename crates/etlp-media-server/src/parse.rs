//! Emby playback-data orchestration.
//!
//! Wires together the pure helpers (version selection, stream URL, resolve,
//! subtitle, title/intro) plus the network-dependent redirect lookup into a
//! single [`PlaybackData`]. Pure parts are tested in their own modules; this
//! module owns the glue and is exercised with fixture payloads.
//!
//! Config access is injected through [`EmbyParseConfig`] (extracted from the
//! ini once) so the orchestrator stays testable without touching the disk, and
//! the network redirect step is injected through [`HttpClient`] +
//! [`RedirectCache`].

use std::collections::BTreeMap;

use etlp_config::Config;
use etlp_config::matching::{matches, replace_by_pair};
use etlp_core::{PlaybackData, Server, Subtitle};
use etlp_net::{HttpClient, RedirectCache};
use thiserror::Error;
use url::Url;

use crate::dto::MediaSource;
use crate::meta::{emby_title, intro_markers, parse_chapters};
use crate::received::ReceivedData;
use crate::resolve::{ResolveInput, classify_source, resolve_stream};
use crate::stream_url::{
    StreamUrlInput, build_stream_url, external_direct_stream_url,
};
use crate::subtitle::subtitle_checker;
use crate::version::select_version_index;

/// Ticks are 100ns; `10^7` per second.
const TICKS_PER_SEC: i64 = 10_000_000;
/// Runtime sentinel when the server reports none (24h).
const RUNTIME_FALLBACK_SEC: i64 = 86_400;

/// Errors raised while parsing an Emby/Jellyfin playback payload.
#[derive(Debug, Error)]
pub enum ParseError {
    /// `playbackUrl` was not a valid absolute URL.
    #[error("invalid playbackUrl: {0}")]
    InvalidUrl(String),

    /// A field the payload must contain was absent.
    #[error("missing required field: {0}")]
    MissingField(&'static str),

    /// The payload carried no media sources to play.
    #[error("payload contained no media sources")]
    NoMediaSource,

    /// A redirect lookup failed at the transport layer.
    #[error(transparent)]
    Net(#[from] etlp_net::NetError),
}

/// Configuration values consumed by [`parse_received_data_emby`], extracted
/// from the ini once. Construct via [`EmbyParseConfig::from_config`], or build
/// directly in tests.
#[derive(Debug, Clone, Default)]
pub struct EmbyParseConfig {
    /// `dev.strm_direct_host` — hosts whose strm files play in place.
    pub strm_direct_hosts: Vec<String>,
    /// `dev.stream_redirect` — `from, to` replacement pairs for the URL.
    pub stream_redirect: Vec<String>,
    /// `dev.redirect_check_host` — hosts to probe for a 30x redirect.
    pub redirect_check_hosts: Vec<String>,
    /// `dev.stream_prefix` — a literal prefix to prepend to the stream URL.
    pub stream_prefix: Vec<String>,
    /// `dev.force_disk_mode_path` — path prefixes forced to read-from-disk.
    pub force_disk_prefixes: Vec<String>,
    /// `[src]`/`[dst]` path-translation pairs.
    pub path_pairs: Vec<(String, String)>,
    /// `dev.version_prefer` — ordered preference regex rules
    /// (plain keywords match as substrings).
    pub version_prefer: Vec<String>,
    /// `dev.subtitle_priority` — ordered subtitle preference keywords.
    pub subtitle_priority: Vec<String>,
    /// `dev.pretty_title` — prepend the Emby title to the file name.
    pub pretty_title: bool,
    /// `dev.last_ep_disable_playlist` — last episode disables the playlist.
    pub last_ep_disable_playlist: bool,
    /// `[playlist] version_filter` — regex selecting one version per episode.
    pub version_filter: String,
    /// `dev.version_prefer_for_playlist` — fill remaining episodes by
    /// preference.
    pub version_prefer_for_playlist: bool,
    /// `dev.sub_extract_priority` — keywords for cross-version subtitle
    /// fallback. When the selected source has no subtitle, etlp scans the
    /// other versions in `mainEpInfo.MediaSources` for a matching track.
    pub sub_extract_priority: Vec<String>,
    /// Pre-parsed character translation table from
    /// `dev.media_title_translate`. Empty → no translation.
    pub title_translate: Vec<(char, char)>,
    /// Local persisted device id, used when the inbound payload
    /// carries no device id (or an empty one) so stream/subtitle
    /// URLs and progress reports present the same device instead
    /// of an empty `DeviceId=`. Supplied at construction via
    /// [`EmbyParseConfig::from_config`], whose caller owns the
    /// persisted id; empty in tests that do not care.
    pub fallback_device_id: String,
}

impl EmbyParseConfig {
    /// Read the relevant options out of a loaded [`Config`],
    /// taking the caller's persisted device id as the fallback
    /// for inbound payloads that carry none. Required here so a
    /// new call site cannot forget to inject it afterwards.
    #[must_use]
    pub fn from_config(config: &Config, fallback_device_id: String) -> Self {
        Self {
            strm_direct_hosts: config.dev.strm_direct_host.clone(),
            stream_redirect: config.dev.stream_redirect.clone(),
            redirect_check_hosts: config.dev.redirect_check_host.clone(),
            stream_prefix: config.dev.stream_prefix.clone(),
            force_disk_prefixes: config.dev.force_disk_mode_path.clone(),
            path_pairs: config.path_translation_pairs(),
            version_prefer: config.dev.version_prefer.clone(),
            subtitle_priority: config.dev.subtitle_priority.clone(),
            pretty_title: config.dev.pretty_title,
            last_ep_disable_playlist: config.dev.last_ep_disable_playlist,
            version_filter: config.playlist.version_filter.clone(),
            version_prefer_for_playlist: config.dev.version_prefer_for_playlist,
            sub_extract_priority: config.dev.sub_extract_priority.clone(),
            title_translate: parse_title_translate(
                &config.dev.media_title_translate,
            ),
            fallback_device_id,
        }
    }
}

/// Parse `dev.media_title_translate` into a char-to-char translation table.
///
/// Format: `src1，dst1，src2，dst2，…` (full-width comma U+FF0C as separator).
/// Incomplete trailing pairs are silently ignored.
pub fn parse_title_translate(s: &str) -> Vec<(char, char)> {
    if s.is_empty() {
        return Vec::new();
    }
    const SEP: char = '，';
    let tokens: Vec<&str> = s.trim_matches(SEP).split(SEP).collect();
    tokens
        .as_chunks::<2>()
        .0
        .iter()
        .filter_map(|[src, dst]| {
            let src = src.chars().next()?;
            let dst = dst.chars().next()?;
            Some((src, dst))
        })
        .collect()
}

/// Apply a pre-parsed translation table to `title`, replacing each matching
/// character with its target. Returns the original string unchanged when the
/// table is empty.
pub fn apply_title_translate(title: &str, table: &[(char, char)]) -> String {
    if table.is_empty() {
        return title.to_owned();
    }
    title
        .chars()
        .map(|c| {
            table
                .iter()
                .find(|(src, _)| *src == c)
                .map_or(c, |(_, dst)| *dst)
        })
        .collect()
}

/// How a subtitle borrowed from another media version is addressed:
/// by Index URL (`source_id` is used by Emby's Index URL; on
/// Jellyfin it may be empty and does not participate) or by its
/// server `DeliveryUrl` verbatim (no Index needed).
#[derive(Debug, PartialEq, Eq)]
enum OtherVersionSubtitle {
    Index {
        source_id: String,
        index: i64,
        codec: String,
    },
    Delivery {
        url: String,
    },
}

/// Attempt to find a subtitle from a different media version when the selected
/// version has no subtitle.
///
/// Scans `media_sources` for subtitle streams matching `priority`, picks the
/// best-ranked one from the first source that is NOT `current_source_id`, and
/// returns how to address it. A stream is addressable with a non-negative
/// Index or a usable `DeliveryUrl` (mirroring `subtitle_checker`); when both
/// exist the Index URL is kept, as before — except an empty-id source on
/// Emby, whose Index URL is unaddressable, so Delivery is used there.
/// Returns `None` when there is only
/// one source, when `priority` is empty, or when every source with a matching
/// subtitle is the current source. An empty source id (server `Id: null`) is
/// only ambiguous when `current_source_id` is empty too; otherwise it is
/// known not to be the current source. Its DeliveryUrl needs no id at all,
/// and Jellyfin's Index URL does not carry the other source's id either —
/// only Emby's Index URL does, so an empty-id source on Emby must fall back
/// to DeliveryUrl or be skipped.
fn sub_via_other_media_version(
    media_sources: &[crate::dto::MediaSource],
    current_source_id: &str,
    priority: &[String],
    is_emby: bool,
) -> Option<OtherVersionSubtitle> {
    use etlp_config::matching::{PriorityRules, cmp_priority_orders};

    if media_sources.len() <= 1 || priority.is_empty() {
        return None;
    }
    let rules = PriorityRules::new(priority);

    // Build an ordered list of (source_id, subtitle) for every source
    // that has at least one subtitle matching `priority`. Only a
    // source whose id is empty while the current id is empty too is
    // skipped: the two cannot be told apart, so it might be the
    // current version itself.
    let candidates: Vec<(&str, OtherVersionSubtitle)> = media_sources
        .iter()
        .filter(|source| {
            !(source.id.is_empty() && current_source_id.is_empty())
        })
        .filter_map(|source| {
            // An Index URL needs the source id only on Emby; a
            // DeliveryUrl never does. A stream is addressable when
            // either route works for this source.
            let index_addressable = !is_emby || !source.id.is_empty();
            let (_, stream) = source
                .media_streams
                .iter()
                // Skip unaddressable streams so a lower-ranked
                // addressable stream in the same source can still
                // win instead of discarding the whole source.
                .filter(|s| {
                    s.is_subtitle()
                        && ((index_addressable
                            && s.index.is_some_and(|i| i >= 0))
                            || s.usable_delivery_url().is_some())
                })
                .filter_map(|s| {
                    let orders = rules.orders(&s.priority_title());
                    if orders.is_empty() {
                        None
                    } else {
                        Some((orders, s))
                    }
                })
                .min_by(|(a, _), (b, _)| cmp_priority_orders(a, b))?;
            let delivery = stream.usable_delivery_url();
            let subtitle = match stream.index {
                Some(index) if index >= 0 && index_addressable => {
                    OtherVersionSubtitle::Index {
                        source_id: source.id.clone(),
                        index,
                        codec: stream
                            .codec
                            .clone()
                            .unwrap_or_else(|| "srt".to_owned()),
                    }
                }
                _ => OtherVersionSubtitle::Delivery {
                    // The filter above guarantees a usable
                    // DeliveryUrl whenever the Index route is
                    // unavailable.
                    url: delivery?.to_owned(),
                },
            };
            Some((source.id.as_str(), subtitle))
        })
        .collect();

    if candidates.is_empty() {
        return None;
    }

    // Only use if the current source is NOT among the candidates.
    if candidates.iter().any(|(id, _)| *id == current_source_id) {
        return None;
    }

    candidates.into_iter().next().map(|(_, subtitle)| subtitle)
}

/// The query string of `playbackUrl`, as a key→value map.
fn query_map(url: &Url) -> BTreeMap<String, String> {
    url.query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

/// Parse a Jellyfin auth header (`MediaBrowser Token="x", DeviceId="y"`) into a
/// key→value map. Quotes and surrounding whitespace are stripped.
fn jellyfin_auth(raw: &str) -> BTreeMap<String, String> {
    raw.split(',')
        .filter_map(|part| {
            let cleaned = part.replace(['\'', '"'], "");
            let (k, v) = cleaned.trim().split_once('=')?;
            Some((k.trim().to_owned(), v.trim().to_owned()))
        })
        .collect()
}

/// The path segment after `Items/` in the playback URL.
fn item_id_from_path(path: &str) -> Option<String> {
    let segments: Vec<&str> = path.split('/').collect();
    let idx = segments.iter().position(|s| *s == "Items")?;
    segments.get(idx + 1).map(|s| (*s).to_owned())
}

/// `os.path.basename`, splitting on both separators.
fn basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// `os.path.splitdrive(p)[1]` with separators turned into `__`, used as a flat
/// cache file name.
fn fake_name(file_path: &str) -> String {
    let no_drive = match file_path.split_once(':') {
        // A single-letter drive (`C:...`) is stripped; URLs keep their scheme.
        Some((drive, rest)) if drive.len() == 1 => rest,
        _ => file_path,
    };
    no_drive.replace(['/', '\\'], "__")
}

/// The Jellyfin subtitle path infix (`{uuid}/`) or empty for Emby.
fn jellyfin_sub_prefix(item_id: &str, is_emby: bool) -> String {
    if is_emby {
        return String::new();
    }
    let g = |r| item_id.get(r).unwrap_or("");
    format!(
        "{}-{}-{}-{}-{}/",
        g(0..8),
        g(8..12),
        g(12..16),
        g(16..20),
        item_id.get(20..).unwrap_or(""),
    )
}

/// The `host[:port]` of a URL, or an empty string when unparseable.
fn url_netloc(url: &str) -> String {
    match Url::parse(url) {
        Ok(parsed) => {
            let host = parsed.host_str().unwrap_or("");
            match parsed.port() {
                Some(port) => format!("{host}:{port}"),
                None => host.to_owned(),
            }
        }
        Err(_) => String::new(),
    }
}

/// Pick the media source to play, returning `(index, media_source_id)`.
///
/// A concrete `MediaSourceId` from the query wins; otherwise multi-version Emby
/// uses [`select_version_index`] over the per-source names, and everything else
/// takes the first source (matching `version_prefer_emby`).
fn pick_source<'a>(
    sources: &'a [MediaSource],
    requested_id: Option<&str>,
    version_prefer: &[String],
) -> Result<(&'a MediaSource, String), ParseError> {
    if let Some(id) = requested_id
        && id != "undefined"
    {
        let found = sources
            .iter()
            .find(|s| s.id == id)
            .ok_or(ParseError::NoMediaSource)?;
        return Ok((found, id.to_owned()));
    }
    let index = if sources.len() > 1 {
        let http_first =
            sources.first().is_some_and(|s| s.path.starts_with("http"));
        let names: Vec<String> = sources
            .iter()
            .map(|s| {
                let raw = if http_first { s.name.as_str() } else { &s.path };
                basename(raw).to_lowercase()
            })
            .collect();
        select_version_index(&names, version_prefer)
    } else {
        0
    };
    let source = sources.get(index).ok_or(ParseError::NoMediaSource)?;
    Ok((source, source.id.clone()))
}

/// The item id to address when streaming `source`.
///
/// Multi-version Emby returns alternate versions as media sources carrying
/// their own `ItemId`. The stream/subtitle URLs must target that id, not the
/// item the user clicked: addressing the clicked item with a cross-item
/// `MediaSourceId` makes Emby fall back to that item's primary version — the
/// "picked version A but played version B" bug. Falls back to `path_item_id`
/// when the source carries no `ItemId` (single-version or older payloads).
fn stream_item_id(path_item_id: &str, source: &MediaSource) -> String {
    match source.item_id.as_deref() {
        Some(id) if !id.is_empty() => id.to_owned(),
        _ => path_item_id.to_owned(),
    }
}

/// Correct the file path for a multi-version http strm, where the source path
/// alone does not identify the chosen version. Mirrors the
/// `episodes_info`-based remap in `parse_received_data_emby`.
fn correct_multi_version_path(
    file_path: &str,
    received: &ReceivedData,
    sources: &[MediaSource],
    chosen: &MediaSource,
    media_source_id: &str,
) -> String {
    if chosen.name.is_empty() || file_path.contains(&chosen.name) {
        return file_path.to_owned();
    }
    for ep in &received.extra_data.episodes_info {
        for source in &ep.media_sources {
            // An empty id (server `Id: null`) never identifies the
            // chosen version; matching on it could borrow another
            // episode's path.
            if !media_source_id.is_empty()
                && source.id == media_source_id
                && let Some(path) = ep.path.as_deref()
            {
                return path.to_owned();
            }
        }
    }
    let base = basename(file_path);
    for other in sources {
        if !other.name.is_empty() && base.contains(&other.name) {
            return file_path.replacen(&other.name, &chosen.name, 1);
        }
    }
    file_path.to_owned()
}

/// Parse the Emby/Jellyfin userscript payload into a [`PlaybackData`].
///
/// The network is touched only for the optional redirect probe (gated by
/// `dev.redirect_check_host`); everything else is computed from the payload and
/// the injected [`EmbyParseConfig`].
pub async fn parse_received_data_emby(
    received: &ReceivedData,
    config: &EmbyParseConfig,
    http: &HttpClient,
    redirect_cache: &RedirectCache,
) -> Result<PlaybackData, ParseError> {
    let url = Url::parse(&received.playback_url)
        .map_err(|e| ParseError::InvalidUrl(e.to_string()))?;
    let path = url.path().to_owned();
    let is_emby = path.contains("/emby/");
    let query = query_map(&url);
    let headers = &received.request.headers;

    let jf_auth = if is_emby {
        BTreeMap::new()
    } else {
        let raw = headers
            .get("X-Emby-Authorization")
            .or_else(|| headers.get("Authorization"))
            .map(String::as_str)
            .unwrap_or("");
        jellyfin_auth(raw)
    };

    let item_id =
        item_id_from_path(&path).ok_or(ParseError::MissingField("item_id"))?;
    let api_key = if is_emby {
        query.get("X-Emby-Token").cloned()
    } else {
        jf_auth.get("Token").cloned()
    }
    .ok_or(ParseError::MissingField("api_key"))?;
    let device_id = if is_emby {
        query.get("X-Emby-Device-Id").cloned()
    } else {
        jf_auth.get("DeviceId").cloned()
    }
    .map(|v| v.trim().to_owned())
    .filter(|v| !v.is_empty() && v != "undefined")
    .unwrap_or_else(|| config.fallback_device_id.clone());
    let user_id = query.get("UserId").cloned().unwrap_or_default();
    let sub_index: i64 = query
        .get("SubtitleStreamIndex")
        .and_then(|v| v.parse().ok())
        .unwrap_or(-1);
    let audio_index: i64 = query
        .get("AudioStreamIndex")
        .and_then(|v| v.parse().ok())
        .unwrap_or(-1);

    let (scheme, netloc) = received
        .api_client
        .server_address
        .split_once("://")
        .ok_or(ParseError::MissingField("serverAddress"))?;

    let media_sources = &received.playback_data.media_sources;
    if media_sources.is_empty() {
        return Err(ParseError::NoMediaSource);
    }
    let play_session_id = &received.playback_data.play_session_id;
    let requested_id = query
        .get("MediaSourceId")
        .map(String::as_str)
        .filter(|v| !v.is_empty());
    let (source, media_source_id) =
        pick_source(media_sources, requested_id, &config.version_prefer)?;
    // Retarget the stream to the chosen version's own item when it differs
    // from the clicked item (multi-version). Keeps the played version in sync
    // with the user's selection.
    let item_id = stream_item_id(&item_id, source);

    let source_path = source.path.clone();
    let main_ep = &received.extra_data.main_ep_info;
    let main_ep_path = main_ep.path.as_deref().unwrap_or("");
    let (mut file_path, is_strm, is_http_source) = classify_source(
        &source_path,
        main_ep_path,
        main_ep.item_type.as_deref(),
        source.container.as_deref(),
    );
    let strm_direct = matches(netloc, &config.strm_direct_hosts);

    if is_strm && is_http_source && media_sources.len() > 1 {
        file_path = correct_multi_version_path(
            &file_path,
            received,
            media_sources,
            source,
            &media_source_id,
        );
    }

    let server_version = &received.api_client.server_version;
    let mut stream_url = build_stream_url(&StreamUrlInput {
        scheme,
        netloc,
        is_emby,
        item_id: &item_id,
        device_id: &device_id,
        media_source_id: &media_source_id,
        play_session_id,
        api_key: &api_key,
        file_path: &file_path,
        source_container: source.container.as_deref(),
        video_type: source.video_type.as_deref(),
        server_version,
    });
    // Browser-initiated PlaybackInfo often returns an HLS `TranscodingUrl`
    // (e.g. `master.m3u8?TranscodeReasons=AudioCodecNotSupported`) whenever
    // the browser lacks codec/subtitle support (EAC3/AC3/DTS/ASS). Local
    // players decode those natively, so never let browser HLS transcoding URLs
    // override the static direct stream — only honor an explicit external
    // non-HLS `DirectStreamUrl` (such as a signed CDN URL).
    let server_stream_url = external_direct_stream_url(source);
    let has_server_stream_url = server_stream_url.is_some();
    if let Some(server_url) = &server_stream_url {
        stream_url = server_url.clone();
    }

    let is_http_direct_strm = is_strm && strm_direct && is_http_source;
    let mut stream_netloc = url_netloc(&stream_url);
    if is_http_direct_strm && !has_server_stream_url {
        stream_url = source_path.clone();
        stream_netloc = url_netloc(&stream_url);
    }

    let mount_disk_enable = received.mount_disk_mode();
    if !mount_disk_enable || is_http_direct_strm {
        stream_url = replace_by_pair(&stream_url, &config.stream_redirect);
        if matches(&stream_netloc, &config.redirect_check_hosts) {
            let resolved = match redirect_cache.get(&stream_url) {
                Some(cached) => cached,
                None => {
                    let target = http.resolve_redirect(&stream_url).await?;
                    redirect_cache.insert(&stream_url, target.clone());
                    target
                }
            };
            if resolved != stream_url {
                stream_url = resolved;
            }
        }
        if matches(&stream_netloc, &config.stream_prefix)
            && let Some(prefix) = config.stream_prefix.first()
        {
            stream_url = format!("{}{stream_url}", prefix.trim_matches('/'));
        }
    }

    let resolution = resolve_stream(&ResolveInput {
        source_path: &source_path,
        main_ep_path,
        item_type: main_ep.item_type.as_deref(),
        container: source.container.as_deref(),
        mount_disk_enable,
        strm_direct,
        stream_url: &stream_url,
        force_disk_prefixes: &config.force_disk_prefixes,
        path_pairs: &config.path_pairs,
    });
    let mount_disk_mode = resolution.mount_disk_mode;
    let mut media_path = resolution.media_path;

    let selection = subtitle_checker(
        &source.media_streams,
        sub_index,
        mount_disk_mode,
        &config.subtitle_priority,
    );
    let mut sub_file = build_sub_file(
        &selection,
        scheme,
        netloc,
        &item_id,
        &media_source_id,
        &api_key,
        is_emby,
    );

    // When no subtitle was found in the selected source and
    // `sub_extract_priority` is configured, scan the other media versions
    // carried in `mainEpInfo.MediaSources` (the full-item payload).
    if sub_index == -2 {
        sub_file = None;
    }
    // Disk mode loads sidecar subtitles from the mount; borrowing a
    // network subtitle URL here would override that, so the
    // cross-version fallback stays off there (as in
    // `subtitle_checker`). `-3` (external-only probe: the base/main
    // episode had no embedded subtitle, so look for an external one)
    // deliberately stays eligible, like `-1` unspecified: both ask
    // for an external subtitle by priority, and borrowing another
    // version's is the same request one source further. Only `-2`
    // (explicitly no subtitle) blocks borrowing. An embedded
    // subtitle already selected (explicitly, or as the `-1`
    // fallback; `sub_inner_idx` is 1-based, 0 = none) also blocks
    // it: extraction is for a version with no subtitle at all, and
    // a borrowed external track would override that selection.
    if sub_file.is_none()
        && selection.sub_inner_idx == 0
        && sub_index != -2
        && !mount_disk_mode
        && !config.sub_extract_priority.is_empty()
    {
        let all_sources = &received.extra_data.main_ep_info.media_sources;
        if let Some(other) = sub_via_other_media_version(
            all_sources,
            &media_source_id,
            &config.sub_extract_priority,
            is_emby,
        ) {
            let path = match other {
                OtherVersionSubtitle::Delivery { url } => url,
                OtherVersionSubtitle::Index {
                    source_id: other_id,
                    index: other_idx,
                    codec: other_codec,
                } => {
                    let extra = if is_emby { "/emby" } else { "" };
                    let jf = jellyfin_sub_prefix(&item_id, is_emby);
                    let emby_part = if is_emby {
                        format!("/{other_id}")
                    } else {
                        String::new()
                    };
                    format!(
                        "{extra}/videos/{jf}{item_id}{emby_part}\
                         /Subtitles/{other_idx}/0/Stream.{other_codec}?api_key={api_key}"
                    )
                }
            };
            sub_file = Some(format!("{scheme}://{netloc}{path}"));
        }
    }

    if file_path.contains(".m3u8") {
        media_path = file_path.clone();
        stream_url = file_path.clone();
    }

    let title = if received.extra_data.playlist_info.is_empty() {
        Some(emby_title(main_ep))
    } else {
        None
    };
    let base = basename(&file_path).to_owned();
    let raw_title = match &title {
        Some(t) if config.pretty_title && !t.is_empty() => {
            format!("{t}  |  {base}")
        }
        _ => base.clone(),
    };
    let media_title =
        apply_title_translate(&raw_title, &config.title_translate);

    let start_sec = query
        .get("StartTimeTicks")
        .and_then(|v| v.parse::<i64>().ok())
        .map_or(0, |ticks| ticks / TICKS_PER_SEC);
    let total_sec = match source.run_time_ticks {
        Some(ticks) if ticks > 0 => ticks / TICKS_PER_SEC,
        _ => RUNTIME_FALLBACK_SEC,
    };
    let position = if total_sec > 0 {
        start_sec as f64 / total_sec as f64
    } else {
        0.0
    };

    let episodes = &received.extra_data.episodes_info;
    let is_multiple_episodes = !(config.last_ep_disable_playlist
        && episodes.last().is_some_and(|last| {
            last.index_number.is_some()
                && last.index_number == main_ep.index_number
                && (last.parent_index_number.is_none()
                    || last.parent_index_number == main_ep.parent_index_number)
        }));

    let intro = intro_markers(main_ep);
    let chapters = parse_chapters(main_ep);
    let server = if is_emby {
        Server::Emby
    } else {
        Server::Jellyfin
    };

    Ok(PlaybackData {
        server,
        scheme: scheme.to_owned(),
        netloc: netloc.to_owned(),
        api_key,
        device_id,
        client_id: None,
        play_session_id: play_session_id.clone(),
        headers: headers.clone(),
        user_id,
        server_version: server_version.clone(),
        item_id,
        media_source_id,
        rating_key: None,
        file_path: file_path.clone(),
        source_path,
        basename: base,
        media_basename: basename(&media_path).to_owned(),
        stream_url,
        media_path,
        media_title,
        fake_name: fake_name(&file_path),
        start_sec,
        total_sec,
        position,
        size: source.size.unwrap_or(0),
        mount_disk_mode,
        is_multiple_episodes,
        is_strm,
        strm_direct,
        is_http_source,
        is_http_direct_strm: resolution.is_http_direct_strm,
        sub: Subtitle {
            external: sub_file,
            inner_index: (selection.sub_inner_idx > 0 && sub_index != -2)
                .then_some(selection.sub_inner_idx),
            none: sub_index == -2,
        },
        audio_inner_index: (audio_index >= 0).then(|| {
            source
                .media_streams
                .iter()
                .filter(|s| s.stream_type == "Audio")
                .position(|s| s.index == Some(audio_index))
                .map_or(audio_index, |pos| pos as i64 + 1)
        }),
        intro,
        chapters,
        index: main_ep.index_number,
        item_type: main_ep.item_type.clone().unwrap_or_default(),
        provider_ids: main_ep.provider_ids.clone(),
        series_id: main_ep.series_id.clone().unwrap_or_default(),
        season_id: main_ep.season_id.clone().unwrap_or_default(),
        series_name: main_ep.series_name.clone().unwrap_or_default(),
        original_title: main_ep.original_title.clone().unwrap_or_default(),
        item_name: main_ep.name.clone().unwrap_or_default(),
        season_number: main_ep.parent_index_number,
        premiere_date: main_ep.premiere_date.clone(),
        genres: main_ep.genres.clone(),
        ..PlaybackData::default()
    })
}

/// Build the external subtitle URL for the selected stream, or `None`.
///
/// Mirrors the `sub_delivery_url` logic: a non-`sup` `DeliveryUrl` is used
/// verbatim, otherwise a `Subtitles/{idx}/0/Stream.{codec}` fallback is built.
/// When no subtitle is found here, the caller tries `sub_via_other_media_version`.
fn build_sub_file(
    selection: &crate::subtitle::SubtitleSelection,
    scheme: &str,
    netloc: &str,
    item_id: &str,
    media_source_id: &str,
    api_key: &str,
    is_emby: bool,
) -> Option<String> {
    let stream = selection.selected.as_ref()?;
    let extra = if is_emby { "/emby" } else { "" };
    let codec = stream.codec.as_deref().unwrap_or("");
    let delivery = stream.usable_delivery_url();
    let sub_path = match delivery {
        Some(url) => url.to_owned(),
        None => {
            let jf = jellyfin_sub_prefix(item_id, is_emby);
            let emby_part = if is_emby {
                format!("/{media_source_id}")
            } else {
                String::new()
            };
            format!(
                "{extra}/videos/{jf}{item_id}{emby_part}/Subtitles\
                 /{}/0/Stream.{codec}?api_key={api_key}",
                selection.sub_index,
            )
        }
    };
    Some(format!("{scheme}://{netloc}{sub_path}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
        "mountDiskEnable": "false",
        "playbackUrl": "https://h:8096/emby/Items/29907/PlaybackInfo?X-Emby-Token=KEY&X-Emby-Device-Id=DEV&UserId=U1&StartTimeTicks=600000000&SubtitleStreamIndex=2",
        "ApiClient": {"_serverAddress": "https://h:8096", "_serverVersion": "4.9.5.0"},
        "request": {"headers": {}},
        "playbackData": {
            "PlaySessionId": "ps-1",
            "MediaSources": [
                {"Id": "src1", "Name": "v1", "Path": "/m/a.mkv",
                 "RunTimeTicks": 12000000000, "Size": 999, "MediaStreams": [
                    {"Type": "Video", "Index": 0},
                    {"Type": "Audio", "Index": 1},
                    {"Type": "Subtitle", "Index": 2, "IsExternal": false,
                     "DisplayTitle": "简体中文"}
                 ]}
            ]
        },
        "extraData": {
            "userAgent": "Mozilla/5.0",
            "mainEpInfo": {"Id": "29907", "Name": "Ep1", "Path": "/m/a.mkv",
                "Type": "Episode", "SeasonId": "s1", "SeriesName": "Show",
                "IndexNumber": 1, "ParentIndexNumber": 1,
                "Chapters": [{"MarkerType": "IntroStart", "StartPositionTicks": 100000001},
                             {"MarkerType": "IntroEnd", "StartPositionTicks": 900000001}]},
            "episodesInfo": [{"Id": "29907", "IndexNumber": 1},
                             {"Id": "29908", "IndexNumber": 2}],
            "playlistInfo": []
        }
    }"#;

    fn parse_sample(received: &ReceivedData) -> PlaybackData {
        let config = EmbyParseConfig {
            subtitle_priority: vec!["简".to_owned()],
            pretty_title: true,
            last_ep_disable_playlist: true,
            ..EmbyParseConfig::default()
        };
        let http = HttpClient::new().expect("client");
        let cache = RedirectCache::new();
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("rt");
        rt.block_on(parse_received_data_emby(received, &config, &http, &cache))
            .expect("parse")
    }

    #[test]
    fn parse_carries_season_id_from_main_episode() {
        // Load-bearing for the tail new-episode watch,
        // which arms on data.season_id: dropping the
        // parse.rs fill must fail here, not silently
        // disable the feature.
        let received: ReceivedData =
            serde_json::from_str(SAMPLE).expect("payload");
        let data = parse_sample(&received);
        assert_eq!(data.season_id, "s1");
        assert_eq!(data.series_name, "Show");
    }

    #[test]
    fn sub_via_other_version_skips_negative_index() {
        // A -1 sentinel stream without a DeliveryUrl is skipped so
        // the indexed stream in the same source wins; Index 0
        // stays valid.
        let stream = |index: i64| crate::dto::MediaStream {
            stream_type: "Subtitle".to_owned(),
            index: Some(index),
            display_title: "简体中文".to_owned(),
            codec: Some("ass".to_owned()),
            ..crate::dto::MediaStream::default()
        };
        let source = |id: &str, streams: Vec<crate::dto::MediaStream>| {
            crate::dto::MediaSource {
                id: id.to_owned(),
                media_streams: streams,
                ..crate::dto::MediaSource::default()
            }
        };
        let priority = vec!["简".to_owned()];
        let sources = vec![
            source("cur", vec![]),
            source("other", vec![stream(-1), stream(0)]),
        ];
        assert_eq!(
            sub_via_other_media_version(&sources, "cur", &priority, true),
            Some(OtherVersionSubtitle::Index {
                source_id: "other".to_owned(),
                index: 0,
                codec: "ass".to_owned(),
            })
        );
        let sources =
            vec![source("cur", vec![]), source("other", vec![stream(-1)])];
        assert_eq!(
            sub_via_other_media_version(&sources, "cur", &priority, true),
            None
        );
    }

    #[test]
    fn sub_via_other_version_empty_id_only_ambiguous_when_current_empty() {
        // An empty source id (server `Id: null`) is only ambiguous
        // when the current id is empty too. With a real current id
        // it is known to be another version: its DeliveryUrl (and,
        // on Jellyfin, its Index URL, which carries no source id)
        // stays borrowable; only Emby's Index URL needs the id.
        let stream = crate::dto::MediaStream {
            stream_type: "Subtitle".to_owned(),
            index: Some(2),
            display_title: "简体中文".to_owned(),
            codec: Some("ass".to_owned()),
            ..crate::dto::MediaStream::default()
        };
        let source = |id: &str, streams: Vec<crate::dto::MediaStream>| {
            crate::dto::MediaSource {
                id: id.to_owned(),
                media_streams: streams,
                ..crate::dto::MediaSource::default()
            }
        };
        let priority = vec!["简".to_owned()];
        // Both ids empty: previously the candidate id equalled the
        // current id and borrowing was refused as "current
        // version"; now the empty source is simply not a candidate
        // and the identifiable version wins.
        let sources = vec![
            source("", vec![]),
            source("", vec![stream.clone()]),
            source("other", vec![stream.clone()]),
        ];
        assert_eq!(
            sub_via_other_media_version(&sources, "", &priority, true),
            Some(OtherVersionSubtitle::Index {
                source_id: "other".to_owned(),
                index: 2,
                codec: "ass".to_owned(),
            })
        );
        // Current id real, other version empty-id with Index only:
        // Emby's Index URL needs the id, so no borrowing; Jellyfin's
        // does not, so the Index route still works.
        let sources =
            vec![source("cur", vec![]), source("", vec![stream.clone()])];
        assert_eq!(
            sub_via_other_media_version(&sources, "cur", &priority, true),
            None
        );
        assert_eq!(
            sub_via_other_media_version(&sources, "cur", &priority, false),
            Some(OtherVersionSubtitle::Index {
                source_id: String::new(),
                index: 2,
                codec: "ass".to_owned(),
            })
        );
        // Empty-id other version with a DeliveryUrl: borrowable on
        // both, and on Emby the Delivery route wins over the
        // unaddressable Index route even when both exist.
        let mut delivery = stream.clone();
        delivery.delivery_url =
            Some("/Videos/x/Subtitles/2/Stream.ass".to_owned());
        let sources =
            vec![source("cur", vec![]), source("", vec![delivery.clone()])];
        for is_emby in [true, false] {
            let got = sub_via_other_media_version(
                &sources, "cur", &priority, is_emby,
            );
            if is_emby {
                assert_eq!(
                    got,
                    Some(OtherVersionSubtitle::Delivery {
                        url: "/Videos/x/Subtitles/2/Stream.ass".to_owned(),
                    })
                );
            } else {
                // Jellyfin keeps the Index route when both exist.
                assert_eq!(
                    got,
                    Some(OtherVersionSubtitle::Index {
                        source_id: String::new(),
                        index: 2,
                        codec: "ass".to_owned(),
                    })
                );
            }
        }
        // Identifiable source with both Index and DeliveryUrl: the
        // Index URL is kept, as before.
        let sources =
            vec![source("cur", vec![]), source("other", vec![delivery])];
        assert_eq!(
            sub_via_other_media_version(&sources, "cur", &priority, true),
            Some(OtherVersionSubtitle::Index {
                source_id: "other".to_owned(),
                index: 2,
                codec: "ass".to_owned(),
            })
        );
    }

    #[test]
    fn sub_via_other_version_delivery_url_without_index() {
        // A delivery-only stream (no Index, or a negative sentinel)
        // in another version is borrowed via its DeliveryUrl
        // verbatim, mirroring the main-episode and sibling paths.
        let delivery_stream = |index: Option<i64>| crate::dto::MediaStream {
            stream_type: "Subtitle".to_owned(),
            index,
            is_external: true,
            display_title: "简体中文".to_owned(),
            codec: Some("ass".to_owned()),
            delivery_url: Some(
                "/Videos/x/Subtitles/2/Stream.ass?api_key=K".to_owned(),
            ),
            ..crate::dto::MediaStream::default()
        };
        let source = |id: &str, streams: Vec<crate::dto::MediaStream>| {
            crate::dto::MediaSource {
                id: id.to_owned(),
                media_streams: streams,
                ..crate::dto::MediaSource::default()
            }
        };
        let priority = vec!["简".to_owned()];
        for index in [None, Some(-1)] {
            let sources = vec![
                source("cur", vec![]),
                source("other", vec![delivery_stream(index)]),
            ];
            assert_eq!(
                sub_via_other_media_version(&sources, "cur", &priority, true),
                Some(OtherVersionSubtitle::Delivery {
                    url: "/Videos/x/Subtitles/2/Stream.ass?api_key=K"
                        .to_owned(),
                })
            );
        }
        // A sup bitmap track's DeliveryUrl is not usable and it has
        // no Index either: still no borrowing.
        let mut sup = delivery_stream(None);
        sup.codec = Some("sup".to_owned());
        let sources = vec![source("cur", vec![]), source("other", vec![sup])];
        assert_eq!(
            sub_via_other_media_version(&sources, "cur", &priority, true),
            None
        );
    }

    #[test]
    fn cross_version_delivery_subtitle_end_to_end() {
        // Another version carries a delivery-only external subtitle;
        // when borrowed, its DeliveryUrl is concatenated onto
        // scheme://netloc verbatim. Extraction is only for a
        // selected version with no subtitle at all: an embedded
        // subtitle already chosen (explicitly via `2`, or as the
        // `-1` priority fallback) blocks borrowing, which would
        // otherwise override it. `-3` (external-only probe) has no
        // embedded fallback and stays eligible, as does `-1` when
        // no embedded stream matches the priority. In disk mode the
        // fallback stays off: sidecars come from the mount, not
        // the network.
        let borrowed =
            Some("https://h:8096/Videos/x/Subtitles/2/Stream.ass".to_owned());
        for (mount, sub_index, inner_matches, expected, expected_inner) in [
            // Explicit embedded selection: no borrowing.
            ("false", "2", true, None, Some(1)),
            // `-1` embedded fallback: no borrowing.
            ("false", "-1", true, None, Some(1)),
            // `-1` with no priority-matching embedded: borrow.
            ("false", "-1", false, borrowed.clone(), None),
            // `-3` external-only probe: borrow.
            ("false", "-3", true, borrowed.clone(), None),
            // Disk mode: fallback off even when otherwise eligible.
            ("true", "-3", true, None, None),
        ] {
            // Replace the SubtitleStreamIndex value already present
            // in SAMPLE: inserting a second parameter earlier in
            // the query would be overwritten by the later one when
            // query_map collects into a BTreeMap. The embedded
            // stream's title is SAMPLE's only priority match;
            // renaming it leaves the selected version subtitle-less
            // for `-1` purposes.
            let mut sample = SAMPLE
                .replace(
                    "\"mountDiskEnable\": \"false\"",
                    &format!("\"mountDiskEnable\": \"{mount}\""),
                )
                .replace(
                    "SubtitleStreamIndex=2",
                    &format!("SubtitleStreamIndex={sub_index}"),
                );
            if !inner_matches {
                sample = sample.replace("简体中文", "English");
            }
            let mut received: ReceivedData =
                serde_json::from_str(&sample).expect("payload");
            let delivery = crate::dto::MediaStream {
                stream_type: "Subtitle".to_owned(),
                index: None,
                is_external: true,
                display_title: "简体中文".to_owned(),
                codec: Some("ass".to_owned()),
                delivery_url: Some(
                    "/Videos/x/Subtitles/2/Stream.ass".to_owned(),
                ),
                ..crate::dto::MediaStream::default()
            };
            received.extra_data.main_ep_info.media_sources = vec![
                crate::dto::MediaSource {
                    id: "src1".to_owned(),
                    ..crate::dto::MediaSource::default()
                },
                crate::dto::MediaSource {
                    id: "other".to_owned(),
                    media_streams: vec![delivery],
                    ..crate::dto::MediaSource::default()
                },
            ];
            let config = EmbyParseConfig {
                subtitle_priority: vec!["简".to_owned()],
                sub_extract_priority: vec!["简".to_owned()],
                ..EmbyParseConfig::default()
            };
            let http = HttpClient::new().expect("client");
            let cache = RedirectCache::new();
            let rt = tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("rt");
            let data = rt
                .block_on(parse_received_data_emby(
                    &received, &config, &http, &cache,
                ))
                .expect("parse");
            assert_eq!(
                data.sub.external, expected,
                "mount={mount} sub_index={sub_index} \
                 inner_matches={inner_matches}"
            );
            assert_eq!(
                data.sub.inner_index, expected_inner,
                "mount={mount} sub_index={sub_index} \
                 inner_matches={inner_matches}"
            );
        }
    }

    #[test]
    fn correct_multi_version_path_empty_id_never_borrows() {
        // Both ids empty (server `Id: null`): another episode's
        // path must not be taken as the chosen version's path.
        let ep = crate::dto::Item {
            path: Some("/other/ep.mkv".to_owned()),
            media_sources: vec![crate::dto::MediaSource {
                id: String::new(),
                ..crate::dto::MediaSource::default()
            }],
            ..crate::dto::Item::default()
        };
        let received = ReceivedData {
            extra_data: crate::received::ExtraData {
                episodes_info: vec![ep],
                ..crate::received::ExtraData::default()
            },
            ..ReceivedData::default()
        };
        let chosen = crate::dto::MediaSource {
            name: "v2".to_owned(),
            ..crate::dto::MediaSource::default()
        };
        assert_eq!(
            correct_multi_version_path(
                "http://h/strm.mkv",
                &received,
                &[],
                &chosen,
                "",
            ),
            "http://h/strm.mkv"
        );
        // A real id still remaps to the matching episode's path.
        let ep = crate::dto::Item {
            path: Some("/other/ep.mkv".to_owned()),
            media_sources: vec![crate::dto::MediaSource {
                id: "src2".to_owned(),
                ..crate::dto::MediaSource::default()
            }],
            ..crate::dto::Item::default()
        };
        let received = ReceivedData {
            extra_data: crate::received::ExtraData {
                episodes_info: vec![ep],
                ..crate::received::ExtraData::default()
            },
            ..ReceivedData::default()
        };
        assert_eq!(
            correct_multi_version_path(
                "http://h/strm.mkv",
                &received,
                &[],
                &chosen,
                "src2",
            ),
            "/other/ep.mkv"
        );
    }

    #[test]
    fn missing_device_id_falls_back_to_local_persisted_id() {
        // No inbound device id: stream/subtitle URLs built here and
        // later progress reports must present the local persisted
        // id, not an empty DeviceId=.
        // Missing, whitespace-only and the JS "undefined" string all
        // count as no inbound id.
        for sample in [
            SAMPLE.replace("X-Emby-Device-Id=DEV&", ""),
            SAMPLE.replace("X-Emby-Device-Id=DEV", "X-Emby-Device-Id=%20"),
            SAMPLE
                .replace("X-Emby-Device-Id=DEV", "X-Emby-Device-Id=undefined"),
        ] {
            let received: ReceivedData =
                serde_json::from_str(&sample).expect("payload");
            let config = EmbyParseConfig {
                fallback_device_id: "LOCAL-DEV".to_owned(),
                ..EmbyParseConfig::default()
            };
            let http = HttpClient::new().expect("client");
            let cache = RedirectCache::new();
            let rt = tokio::runtime::Builder::new_current_thread()
                .build()
                .expect("rt");
            let data = rt
                .block_on(parse_received_data_emby(
                    &received, &config, &http, &cache,
                ))
                .expect("parse");
            assert_eq!(data.device_id, "LOCAL-DEV");
            assert!(
                data.stream_url.contains("DeviceId=LOCAL-DEV"),
                "stream url must carry fallback id: {}",
                data.stream_url
            );
        }
    }

    #[test]
    fn synthetic_subtitle_index_end_to_end_and_auto_fallback() {
        // Stamped playbackData + SubtitleStreamIndex=-1002
        // selects the exact picked track, not the priority
        // winner; the same request without the stamp (it
        // landed on another version) degrades to auto
        // priority selection instead of no subtitle.
        let external = |index: Option<i64>, title: &str, url: &str| {
            crate::dto::MediaStream {
                stream_type: "Subtitle".to_owned(),
                index,
                is_external: true,
                display_title: title.to_owned(),
                codec: Some("ass".to_owned()),
                delivery_url: Some(url.to_owned()),
                ..crate::dto::MediaStream::default()
            }
        };
        for (stamped, want) in [
            (true, "/Videos/1/abc/Subtitles/9/Stream.ass"),
            (false, "/Videos/1/abc/Subtitles/1/Stream.ass"),
        ] {
            let sample = SAMPLE
                .replace("SubtitleStreamIndex=2", "SubtitleStreamIndex=-1002");
            let mut received: ReceivedData =
                serde_json::from_str(&sample).expect("payload");
            received
                .playback_data
                .media_sources
                .first_mut()
                .unwrap()
                .media_streams = vec![
                crate::dto::MediaStream {
                    stream_type: "Video".to_owned(),
                    index: Some(0),
                    ..crate::dto::MediaStream::default()
                },
                external(
                    Some(1),
                    "简体",
                    "/Videos/1/abc/Subtitles/1/Stream.ass",
                ),
                external(
                    stamped.then_some(-1002),
                    "English",
                    "/Videos/1/abc/Subtitles/9/Stream.ass",
                ),
            ];
            let data = parse_sample(&received);
            assert_eq!(
                data.sub.external.as_deref(),
                Some(format!("https://h:8096{want}").as_str()),
                "stamped={stamped}"
            );
        }
    }

    #[test]
    fn parses_emby_network_play() {
        let received: ReceivedData =
            serde_json::from_str(SAMPLE).expect("payload");
        let data = parse_sample(&received);

        assert_eq!(data.server, Server::Emby);
        assert_eq!(data.scheme, "https");
        assert_eq!(data.netloc, "h:8096");
        assert_eq!(data.api_key, "KEY");
        assert_eq!(data.device_id, "DEV");
        assert_eq!(data.user_id, "U1");
        assert_eq!(data.item_id, "29907");
        assert_eq!(data.media_source_id, "src1");
        assert!(!data.mount_disk_mode);
        // start = 600000000 / 1e7 = 60s; total = 12e9 / 1e7 = 1200s.
        assert_eq!(data.start_sec, 60);
        assert_eq!(data.total_sec, 1200);
        assert!((data.position - 0.05).abs() < 1e-9);
        assert_eq!(data.size, 999);
        // Network play -> media_path is the static stream url.
        assert!(data.media_path.contains("/emby/videos/29907/original.mkv"));
        assert_eq!(data.media_path, data.stream_url);
        // Pretty title joins emby title and basename.
        assert_eq!(data.media_title, "Show S1:E1 - Ep1  |  a.mkv");
        assert_eq!(data.basename, "a.mkv");
        assert_eq!(data.fake_name, "__m__a.mkv");
        // Intro markers extracted (100000001 ticks -> 10s, 900000001 -> 90s).
        assert_eq!(data.intro.start, Some(10));
        assert_eq!(data.intro.end, Some(90));
        // Explicit embedded subtitle index 2 is the only embedded sub -> sid 1.
        assert_eq!(data.sub.inner_index, Some(1));
        assert!(data.sub.external.is_none());
        // Two episodes, current is the first -> playlist stays enabled.
        assert!(data.is_multiple_episodes);
    }

    #[test]
    fn stream_item_id_prefers_source_item_id() {
        // A multi-version source carries its own ItemId -> stream targets it.
        let source = MediaSource {
            id: "mediasource_29909".to_owned(),
            item_id: Some("29909".to_owned()),
            ..MediaSource::default()
        };
        assert_eq!(stream_item_id("29907", &source), "29909");
    }

    #[test]
    fn stream_item_id_falls_back_to_path_item() {
        // No ItemId (single-version / older payload) -> keep the clicked item.
        let source = MediaSource {
            id: "src1".to_owned(),
            item_id: None,
            ..MediaSource::default()
        };
        assert_eq!(stream_item_id("29907", &source), "29907");
        // Empty ItemId is treated as absent.
        let empty = MediaSource {
            item_id: Some(String::new()),
            ..MediaSource::default()
        };
        assert_eq!(stream_item_id("29907", &empty), "29907");
    }

    #[test]
    fn selected_alternate_version_retargets_stream_item() {
        // The user picked version 29909 (a different item than the clicked
        // 29907). The stream URL and stored item_id must follow the selection,
        // otherwise Emby serves 29907's primary version (picked A, played B).
        let payload = r#"{
            "mountDiskEnable": "false",
            "playbackUrl": "https://h:8096/emby/Items/29907/PlaybackInfo?X-Emby-Token=KEY&X-Emby-Device-Id=DEV&UserId=U1&MediaSourceId=mediasource_29909",
            "ApiClient": {"_serverAddress": "https://h:8096", "_serverVersion": "4.9.5.0"},
            "request": {"headers": {}},
            "playbackData": {
                "PlaySessionId": "ps-1",
                "MediaSources": [
                    {"Id": "mediasource_29907", "ItemId": "29907", "Name": "Baha",
                     "Path": "/m/a.mkv", "RunTimeTicks": 12000000000},
                    {"Id": "mediasource_29909", "ItemId": "29909", "Name": "LINETV",
                     "Path": "/m/b.mkv", "RunTimeTicks": 12000000000}
                ]
            },
            "extraData": {
                "mainEpInfo": {"Id": "29907", "Name": "Ep1", "Path": "/m/a.mkv",
                    "Type": "Episode", "SeasonId": "s1", "IndexNumber": 1,
                    "ParentIndexNumber": 1},
                "episodesInfo": [{"Id": "29907", "IndexNumber": 1}],
                "playlistInfo": []
            }
        }"#;
        let received: ReceivedData =
            serde_json::from_str(payload).expect("payload");
        let data = parse_sample(&received);
        assert_eq!(data.media_source_id, "mediasource_29909");
        assert_eq!(data.item_id, "29909");
        assert!(
            data.stream_url.contains("/emby/videos/29909/"),
            "stream url must target the selected version's item: {}",
            data.stream_url
        );
    }

    #[test]
    fn last_episode_disables_playlist() {
        let mut received: ReceivedData =
            serde_json::from_str(SAMPLE).expect("payload");
        // Make the current (main) episode the last in the list.
        received.extra_data.main_ep_info.index_number = Some(2);
        let data = parse_sample(&received);
        assert!(!data.is_multiple_episodes);
    }

    #[test]
    fn missing_runtime_falls_back_to_24h() {
        let mut received: ReceivedData =
            serde_json::from_str(SAMPLE).expect("payload");
        if let Some(source) = received.playback_data.media_sources.first_mut() {
            source.run_time_ticks = None;
        }
        let data = parse_sample(&received);
        assert_eq!(data.total_sec, RUNTIME_FALLBACK_SEC);
        assert!(data.runtime_missing());
    }

    #[test]
    fn http_strm_ignores_browser_transcoding_url_and_uses_static_url() {
        let payload = r#"{
            "mountDiskEnable": "false",
            "playbackUrl": "https://e/emby/Items/423197/PlaybackInfo?X-Emby-Token=KEY",
            "ApiClient": {
                "_serverAddress": "https://e",
                "_serverVersion": "4.9.0.15"
            },
            "request": {"headers": {}},
            "playbackData": {
                "PlaySessionId": "ps-hls",
                "MediaSources": [
                    {
                        "Id": "mediasource_423197",
                        "Name": "Remote strm",
                        "Path": "https://nas.example/d/p115/video.mkv",
                        "Container": "mkv",
                        "RunTimeTicks": 25552550000,
                        "Size": 2746294443,
                        "SupportsDirectPlay": false,
                        "SupportsDirectStream": false,
                        "DirectStreamUrl": "/videos/423197/master.m3u8?direct=1",
                        "TranscodingUrl": "/videos/423197/master.m3u8?MediaSourceId=mediasource_423197&TranscodeReasons=AudioCodecNotSupported",
                        "MediaStreams": [
                            {"Type": "Video", "Index": 0, "Codec": "hevc"},
                            {"Type": "Audio", "Index": 1, "Codec": "eac3"},
                            {"Type": "Subtitle", "Index": 2, "Codec": "ass", "DisplayTitle": "Chinese (默认 ASS)"}
                        ]
                    }
                ]
            },
            "extraData": {
                "mainEpInfo": {
                    "Id": "423197",
                    "Name": "S01E01",
                    "Path": "/strm/Tulsa King/S01E01.strm",
                    "Type": "Episode",
                    "SeasonId": "s1",
                    "SeriesName": "Tulsa King",
                    "IndexNumber": 1,
                    "ParentIndexNumber": 1
                },
                "episodesInfo": [{"Id": "423197", "IndexNumber": 1}],
                "playlistInfo": []
            }
        }"#;
        let received: ReceivedData =
            serde_json::from_str(payload).expect("payload");
        let data = parse_sample(&received);

        assert!(data.is_strm);
        assert!(data.is_http_source);
        assert!(!data.mount_disk_mode);
        assert!(
            data.stream_url
                .contains("/emby/videos/423197/original.mkv?"),
            "remote strm must keep static original URL, got: {}",
            data.stream_url
        );
        assert!(data.stream_url.contains("Static=true"));
        assert!(!data.stream_url.contains("master.m3u8"));
        assert_eq!(data.media_path, data.stream_url);
    }

    #[test]
    fn http_strm_prefers_external_non_hls_direct_stream_url() {
        let payload = r#"{
            "mountDiskEnable": "false",
            "playbackUrl": "https://e/emby/Items/423198/PlaybackInfo?X-Emby-Token=KEY",
            "ApiClient": {
                "_serverAddress": "https://e",
                "_serverVersion": "4.9.0.15"
            },
            "request": {"headers": {}},
            "playbackData": {
                "PlaySessionId": "ps-cdn",
                "MediaSources": [
                    {
                        "Id": "src-http-cdn",
                        "Name": "Remote strm CDN",
                        "Path": "https://nas.example/d/alist/video.mkv",
                        "Container": "mkv",
                        "DirectStreamUrl": "https://cdn.example/s/signed-token/video.mkv",
                        "TranscodingUrl": "/videos/423198/master.m3u8?TranscodeReasons=AudioCodecNotSupported"
                    }
                ]
            },
            "extraData": {
                "mainEpInfo": {
                    "Id": "423198",
                    "Name": "Ep1",
                    "Path": "/strm/Show/S01E01.strm",
                    "Type": "Episode"
                },
                "episodesInfo": [{"Id": "423198", "IndexNumber": 1}],
                "playlistInfo": []
            }
        }"#;
        let received: ReceivedData =
            serde_json::from_str(payload).expect("payload");
        let data = parse_sample(&received);

        assert!(data.is_strm);
        assert!(data.is_http_source);
        assert_eq!(
            data.stream_url,
            "https://cdn.example/s/signed-token/video.mkv"
        );
        assert_eq!(data.media_path, data.stream_url);
    }

    #[test]
    fn strm_direct_host_ignores_browser_transcoding_url() {
        let payload = r#"{
            "mountDiskEnable": "false",
            "playbackUrl": "https://e/emby/Items/1/PlaybackInfo?X-Emby-Token=KEY",
            "ApiClient": {
                "_serverAddress": "https://e",
                "_serverVersion": "4.9.0.15"
            },
            "request": {"headers": {}},
            "playbackData": {
                "PlaySessionId": "ps-hls",
                "MediaSources": [
                    {
                        "Id": "src1",
                        "Path": "https://nas.example/media.mkv",
                        "Container": "mkv",
                        "TranscodingUrl": "/videos/1/master.m3u8?api_key=KEY&TranscodeReasons=AudioCodecNotSupported"
                    }
                ]
            },
            "extraData": {
                "mainEpInfo": {
                    "Id": "1",
                    "Name": "Ep1",
                    "Path": "/library/Ep1.strm",
                    "Type": "Episode"
                },
                "episodesInfo": [{"Id": "1", "IndexNumber": 1}],
                "playlistInfo": []
            }
        }"#;
        let received: ReceivedData =
            serde_json::from_str(payload).expect("payload");
        let config = EmbyParseConfig {
            strm_direct_hosts: vec!["e".to_owned()],
            ..EmbyParseConfig::default()
        };
        let http = HttpClient::new().expect("client");
        let cache = RedirectCache::new();
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("rt");
        let data = rt
            .block_on(parse_received_data_emby(
                &received, &config, &http, &cache,
            ))
            .expect("parse");

        assert_eq!(data.stream_url, "https://nas.example/media.mkv");
        assert_eq!(data.media_path, data.stream_url);
    }

    #[test]
    fn regular_media_ignores_browser_transcoding_url() {
        let payload = r#"{
            "mountDiskEnable": "false",
            "playbackUrl": "https://e/emby/Items/4994/PlaybackInfo?X-Emby-Token=KEY",
            "ApiClient": {
                "_serverAddress": "https://e",
                "_serverVersion": "4.9.0.15"
            },
            "request": {"headers": {}},
            "playbackData": {
                "PlaySessionId": "ps-direct",
                "MediaSources": [
                    {
                        "Id": "src-mkv",
                        "Name": "Severance S01E01",
                        "Path": "/media/Severance/S01E01.mkv",
                        "Container": "mkv",
                        "SupportsDirectPlay": false,
                        "SupportsDirectStream": false,
                        "DirectStreamUrl": "/videos/4994/master.m3u8?direct=1",
                        "TranscodingUrl": "/videos/4994/master.m3u8?TranscodeReasons=AudioCodecNotSupported",
                        "MediaStreams": [
                            {"Type": "Video", "Index": 0, "Codec": "hevc"},
                            {"Type": "Audio", "Index": 1, "Codec": "eac3"}
                        ]
                    }
                ]
            },
            "extraData": {
                "mainEpInfo": {
                    "Id": "4994",
                    "Name": "Good News About Hell",
                    "Path": "/media/Severance/S01E01.mkv",
                    "Type": "Episode",
                    "SeasonId": "s1",
                    "SeriesName": "Severance",
                    "IndexNumber": 1,
                    "ParentIndexNumber": 1
                },
                "episodesInfo": [{"Id": "4994", "IndexNumber": 1}],
                "playlistInfo": []
            }
        }"#;
        let received: ReceivedData =
            serde_json::from_str(payload).expect("payload");
        let data = parse_sample(&received);

        assert!(!data.is_strm);
        assert!(!data.is_http_source);
        assert!(
            data.stream_url.contains("/emby/videos/4994/original.mkv?"),
            "regular media must keep static original URL, got: {}",
            data.stream_url
        );
        assert!(data.stream_url.contains("Static=true"));
        assert!(!data.stream_url.contains("master.m3u8"));
        assert_eq!(data.media_path, data.stream_url);
    }

    #[test]
    fn local_strm_ignores_browser_transcoding_url() {
        let payload = r#"{
            "mountDiskEnable": "false",
            "playbackUrl": "https://e/emby/Items/4995/PlaybackInfo?X-Emby-Token=KEY",
            "ApiClient": {
                "_serverAddress": "https://e",
                "_serverVersion": "4.9.0.15"
            },
            "request": {"headers": {}},
            "playbackData": {
                "PlaySessionId": "ps-local-strm",
                "MediaSources": [
                    {
                        "Id": "src-local-strm",
                        "Name": "Local strm",
                        "Path": "/mnt/disk/Severance/S01E01.mkv",
                        "Container": "mkv",
                        "SupportsDirectPlay": false,
                        "TranscodingUrl": "/videos/4995/master.m3u8?TranscodeReasons=AudioCodecNotSupported"
                    }
                ]
            },
            "extraData": {
                "mainEpInfo": {
                    "Id": "4995",
                    "Name": "Ep1",
                    "Path": "/library/Severance/S01E01.strm",
                    "Type": "Episode"
                },
                "episodesInfo": [{"Id": "4995", "IndexNumber": 1}],
                "playlistInfo": []
            }
        }"#;
        let received: ReceivedData =
            serde_json::from_str(payload).expect("payload");
        let data = parse_sample(&received);

        assert!(data.is_strm);
        assert!(!data.is_http_source);
        assert!(data.stream_url.contains("/emby/videos/4995/original.mkv?"));
        assert!(data.stream_url.contains("Static=true"));
        assert!(!data.stream_url.contains("master.m3u8"));
    }

    #[test]
    fn external_direct_stream_url_used_for_custom_cdn_source() {
        let payload = r#"{
            "mountDiskEnable": "false",
            "playbackUrl": "https://e/Items/417158/PlaybackInfo?UserId=u1",
            "ApiClient": {
                "_serverAddress": "https://e",
                "_serverVersion": "4.10.2.0"
            },
            "request": {
                "headers": {
                    "X-Emby-Authorization": "MediaBrowser Client=\"etlp\", DeviceId=\"etlp-web\", Token=\"KEY\""
                }
            },
            "playbackData": {
                "PlaySessionId": "ps-cdn",
                "MediaSources": [
                    {
                        "Id": "src-cdn",
                        "Name": "CDN strm",
                        "Path": "Show/Season 1/S01E01.strm",
                        "Container": "mkv",
                        "DirectStreamUrl": "https://cdn.example/s/signed-token/media.mkv"
                    }
                ]
            },
            "extraData": {
                "mainEpInfo": {
                    "Id": "417158",
                    "Name": "Ep1",
                    "Path": "Show/Season 1/S01E01.strm",
                    "Type": "Episode"
                },
                "episodesInfo": [{"Id": "417158", "IndexNumber": 1}],
                "playlistInfo": []
            }
        }"#;
        let received: ReceivedData =
            serde_json::from_str(payload).expect("payload");
        let data = parse_sample(&received);

        assert!(!data.is_http_source);
        assert_eq!(
            data.stream_url,
            "https://cdn.example/s/signed-token/media.mkv"
        );
        assert_eq!(data.media_path, data.stream_url);
    }

    #[test]
    fn external_hls_direct_stream_url_ignored_for_regular_media() {
        let payload = r#"{
            "mountDiskEnable": "false",
            "playbackUrl": "https://e/emby/Items/4996/PlaybackInfo?X-Emby-Token=KEY",
            "ApiClient": {
                "_serverAddress": "https://e",
                "_serverVersion": "4.9.0.15"
            },
            "request": {"headers": {}},
            "playbackData": {
                "PlaySessionId": "ps-hls",
                "MediaSources": [
                    {
                        "Id": "src-mkv",
                        "Name": "Regular",
                        "Path": "/media/Show/S01E01.mkv",
                        "Container": "mkv",
                        "DirectStreamUrl": "https://cdn.example/videos/4996/master.m3u8"
                    }
                ]
            },
            "extraData": {
                "mainEpInfo": {
                    "Id": "4996",
                    "Name": "Ep1",
                    "Path": "/media/Show/S01E01.mkv",
                    "Type": "Episode"
                },
                "episodesInfo": [{"Id": "4996", "IndexNumber": 1}],
                "playlistInfo": []
            }
        }"#;
        let received: ReceivedData =
            serde_json::from_str(payload).expect("payload");
        let data = parse_sample(&received);

        assert!(data.stream_url.contains("/emby/videos/4996/original.mkv?"));
        assert!(!data.stream_url.contains("master.m3u8"));
    }

    #[test]
    fn invalid_url_is_reported() {
        let mut received: ReceivedData =
            serde_json::from_str(SAMPLE).expect("payload");
        received.playback_url = "not a url".to_owned();
        let config = EmbyParseConfig::default();
        let http = HttpClient::new().expect("client");
        let cache = RedirectCache::new();
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("rt");
        let err = rt
            .block_on(parse_received_data_emby(
                &received, &config, &http, &cache,
            ))
            .unwrap_err();
        assert!(matches!(err, ParseError::InvalidUrl(_)));
    }

    #[test]
    fn jellyfin_auth_header_is_parsed() {
        let raw =
            "MediaBrowser Client=\"web\", DeviceId=\"dev-1\", Token=\"abc\"";
        let auth = jellyfin_auth(raw);
        assert_eq!(auth.get("Token").map(String::as_str), Some("abc"));
        assert_eq!(auth.get("DeviceId").map(String::as_str), Some("dev-1"));
    }

    #[test]
    fn fake_name_strips_drive_and_separators() {
        assert_eq!(fake_name("C:\\media\\a.mkv"), "__media__a.mkv");
        assert_eq!(fake_name("/m/a.mkv"), "__m__a.mkv");
    }

    // ── parse_title_translate / apply_title_translate ─────────────────────────

    #[test]
    fn empty_translate_string_produces_empty_table() {
        assert!(parse_title_translate("").is_empty());
    }

    #[test]
    fn translate_table_parses_pairs() {
        let table = parse_title_translate("'，＇，\"，＂");
        assert_eq!(table.len(), 2);
        assert!(table.contains(&('\'', '＇')));
        assert!(table.contains(&('"', '＂')));
    }

    #[test]
    fn odd_trailing_token_is_ignored() {
        // "a，b，c" has 3 tokens; the trailing "c" forms no pair.
        let table = parse_title_translate("a，b，c");
        assert_eq!(table.len(), 1);
        assert_eq!(table.first(), Some(&('a', 'b')));
    }

    #[test]
    fn apply_translate_replaces_matched_chars() {
        let table = parse_title_translate("'，＇，\"，＂");
        let result = apply_title_translate("say \"hi\" it's fine", &table);
        assert_eq!(result, "say ＂hi＂ it＇s fine");
    }

    #[test]
    fn apply_translate_empty_table_is_identity() {
        let s = "unchanged";
        assert_eq!(apply_title_translate(s, &[]), s);
    }

    #[test]
    fn jellyfin_multi_version_honors_version_prefer_when_unspecified()
    -> Result<(), Box<dyn std::error::Error>> {
        let payload = r#"{
            "mountDiskEnable": "false",
            "playbackUrl": "https://h:8096/Items/468920/PlaybackInfo?UserId=U1",
            "ApiClient": {"_serverAddress": "https://h:8096", "_serverVersion": "10.9.0"},
            "request": {"headers": {"X-Emby-Authorization": "MediaBrowser Client=\"web\", DeviceId=\"DEV\", Token=\"KEY\""}},
            "playbackData": {
                "PlaySessionId": "ps-1",
                "MediaSources": [
                    {"Id": "src-baha", "ItemId": "468920", "Name": "WEB-DL·Baha",
                     "Path": "Show/Season 1/S01E01 1080p.WEB.Baha.strm", "RunTimeTicks": 12000000000},
                    {"Id": "src-loli", "ItemId": "468921", "Name": "简繁内封·LoliHouse",
                     "Path": "Show/Season 1/S01E01 1080p.LoliHouse.strm", "RunTimeTicks": 12000000000}
                ]
            },
            "extraData": {
                "mainEpInfo": {"Id": "468920", "Name": "Ep1", "Path": "Show/Season 1/S01E01 1080p.WEB.Baha.strm",
                    "Type": "Episode", "SeasonId": "s1", "IndexNumber": 1,
                    "ParentIndexNumber": 1},
                "episodesInfo": [],
                "playlistInfo": []
            }
        }"#;
        let received: ReceivedData = serde_json::from_str(payload)?;
        let config = EmbyParseConfig {
            version_prefer: vec!["LoliHouse".to_owned(), "Baha".to_owned()],
            pretty_title: true,
            ..EmbyParseConfig::default()
        };
        let http = HttpClient::new()?;
        let cache = RedirectCache::new();
        let rt = tokio::runtime::Builder::new_current_thread().build()?;
        let data = rt.block_on(parse_received_data_emby(
            &received, &config, &http, &cache,
        ))?;

        assert_eq!(data.server, Server::Jellyfin);
        assert_eq!(data.media_source_id, "src-loli");
        assert_eq!(data.item_id, "468921");

        // Explicit MediaSourceId still overrides version_prefer.
        let mut explicit = received;
        explicit.playback_url = "https://h:8096/Items/468920/PlaybackInfo?UserId=U1&MediaSourceId=src-baha".to_owned();
        let data_explicit = rt.block_on(parse_received_data_emby(
            &explicit, &config, &http, &cache,
        ))?;
        assert_eq!(data_explicit.media_source_id, "src-baha");
        assert_eq!(data_explicit.item_id, "468920");
        Ok(())
    }

    #[test]
    fn sub_via_other_media_version_breaks_ties_with_secondary_priority() {
        let sources = vec![
            crate::dto::MediaSource {
                id: "cur".to_owned(),
                media_streams: vec![],
                ..crate::dto::MediaSource::default()
            },
            crate::dto::MediaSource {
                id: "other".to_owned(),
                media_streams: vec![
                    crate::dto::MediaStream {
                        stream_type: "Subtitle".to_owned(),
                        index: Some(2),
                        is_external: true,
                        title: Some("[繁日]喵萌奶茶屋".to_owned()),
                        display_title: "Chinese Traditional (ASS)".to_owned(),
                        codec: Some("ass".to_owned()),
                        ..crate::dto::MediaStream::default()
                    },
                    crate::dto::MediaStream {
                        stream_type: "Subtitle".to_owned(),
                        index: Some(3),
                        is_external: true,
                        title: Some("[简日]喵萌奶茶屋".to_owned()),
                        display_title: "Chinese Simplified (ASS)".to_owned(),
                        codec: Some("ass".to_owned()),
                        ..crate::dto::MediaStream::default()
                    },
                ],
                ..crate::dto::MediaSource::default()
            },
        ];
        let prio = vec!["喵萌".to_owned(), "简".to_owned()];
        let picked = sub_via_other_media_version(&sources, "cur", &prio, true);
        assert_eq!(
            picked,
            Some(OtherVersionSubtitle::Index {
                source_id: "other".to_owned(),
                index: 3,
                codec: "ass".to_owned(),
            })
        );
    }

    #[test]
    fn sub_via_other_media_version_exact_tie_keeps_array_order() {
        // Identical priority matches with Index order reversed
        // against array order: first stream wins.
        let mk = |index: i64, title: &str| crate::dto::MediaStream {
            stream_type: "Subtitle".to_owned(),
            index: Some(index),
            is_external: true,
            title: Some(title.to_owned()),
            display_title: "Chinese Simplified (ASS)".to_owned(),
            codec: Some("ass".to_owned()),
            ..crate::dto::MediaStream::default()
        };
        let sources = vec![
            crate::dto::MediaSource {
                id: "cur".to_owned(),
                media_streams: vec![],
                ..crate::dto::MediaSource::default()
            },
            crate::dto::MediaSource {
                id: "other".to_owned(),
                media_streams: vec![
                    mk(5, "[简日]喵萌奶茶屋 v1"),
                    mk(3, "[简日]喵萌奶茶屋 v2"),
                ],
                ..crate::dto::MediaSource::default()
            },
        ];
        let prio = vec!["喵萌".to_owned(), "简".to_owned()];
        assert_eq!(
            sub_via_other_media_version(&sources, "cur", &prio, true),
            Some(OtherVersionSubtitle::Index {
                source_id: "other".to_owned(),
                index: 5,
                codec: "ass".to_owned(),
            })
        );
    }
}
